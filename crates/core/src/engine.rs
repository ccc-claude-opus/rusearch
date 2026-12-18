//! 開索引、搜尋、取文件。命令列、wasm（rucloud Worker）共用。

use crate::analyzer;
use crate::doc::Doc;
use crate::query::{MatchMode, Query, meta_columns, meta_number};
use crate::rank::{self, RERANK};
use crate::render::{HitView, ResultsView};
use crate::schema::{BodyMode, Fields, IndexInfo};
use crate::snippet::{SNIPPET_CHARS, prefix_chars, snippet};
use crate::tokenize::QPiece;
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Map, Value};
use tantivy::collector::{Count, TopDocs};
use tantivy::columnar::DynamicColumn;
use tantivy::schema::{IndexRecordOption, Value as _};
use tantivy::{
    DocAddress, DocId, Index, IndexReader, ReloadPolicy, Score, Searcher, SegmentReader,
    TantivyDocument, Term,
};

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub n: usize,
    pub offset: usize,
    pub mode: MatchMode,
    /// `meta` 數字欄位加權：分數乘上 1 + 權重 × log10(1 + 值)
    pub boost: Vec<(String, f32)>,
    /// 第二輪排名（片語、詞距加分）
    pub rerank: bool,
}

impl Default for SearchOptions {
    fn default() -> Self {
        SearchOptions {
            n: 10,
            offset: 0,
            mode: MatchMode::Auto,
            boost: Vec::new(),
            rerank: true,
        }
    }
}

/// 解析 `--boost` 的寫法：`stars`、`stars=0.3`、`stars=0.3,forks=0.1`。
pub fn parse_boost(s: &str) -> Result<Vec<(String, f32)>> {
    let mut v = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (k, w) = match part.split_once('=') {
            Some((k, w)) => (
                k.trim(),
                w.trim()
                    .parse::<f32>()
                    .map_err(|_| anyhow::anyhow!("boost 的權重不是數字：{part}"))?,
            ),
            None => (part, 1.0),
        };
        if k.is_empty() || !w.is_finite() || w < 0.0 {
            anyhow::bail!("boost 寫法是 欄位=權重（權重 ≥ 0）：{part}");
        }
        v.push((k.to_string(), w));
    }
    Ok(v)
}

/// [`Engine::ranked`] 的結果。
pub struct Ranked {
    pub query: Query,
    pub total: usize,
    pub relaxed: bool,
    pub docs: Vec<(f32, Doc)>,
}

/// 一次最多匯出幾筆。
pub const EXPORT_MAX: usize = 100_000;

/// 一份文件的匯出紀錄（`leansearch-export/1`）。
pub fn export_record(d: &Doc, score: f32) -> Value {
    let m = |k: &str| d.meta.get(k).cloned().unwrap_or(Value::Null);
    let description = match d.meta.get("description").and_then(|v| v.as_str()) {
        Some(s) if !s.trim().is_empty() => s.to_string(),
        _ => d.body.chars().take(300).collect::<String>(),
    };
    serde_json::json!({
        "id": d.id,
        "url": d.url,
        "title": d.title,
        "tags": d.tags,
        "description": description,
        "stars": m("stars"),
        "forks": m("forks"),
        "lean": m("lean"),
        "toolchain": m("toolchain"),
        "license": m("license"),
        "updated": m("pushedAt"),
        "score": (score as f64 * 1000.0).round() / 1000.0,
    })
}

/// 索引的統計。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Stats {
    pub docs: u64,
    pub segments: usize,
    pub terms: u64,
    pub grams: String,
    pub body: String,
    pub format: String,
}

pub struct Engine {
    pub index: Index,
    pub reader: IndexReader,
    pub fields: Fields,
    pub info: IndexInfo,
}

impl Engine {
    /// 從 Tantivy 的 Index（任何 Directory）開。
    pub fn from_index(index: Index) -> Result<Engine> {
        let metas = index.load_metas()?;
        let info = IndexInfo::from_payload(metas.payload.as_deref())?;
        let fields = Fields::from_schema(&index.schema())?;
        analyzer::register(&index, info.grams);
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Engine {
            index,
            reader,
            fields,
            info,
        })
    }

    /// 開索引目錄（mmap）。
    #[cfg(feature = "mmap")]
    pub fn open(dir: &std::path::Path) -> Result<Engine> {
        if !dir.join("meta.json").exists() {
            anyhow::bail!("{} 不是索引目錄（沒有 meta.json）", dir.display());
        }
        let index =
            Index::open_in_dir(dir).with_context(|| format!("開不了索引 {}", dir.display()))?;
        Engine::from_index(index)
    }

    /// 索引改過之後重新讀。
    pub fn reload(&self) -> Result<()> {
        self.reader.reload()?;
        Ok(())
    }

    pub fn searcher(&self) -> Searcher {
        self.reader.searcher()
    }

    pub fn num_docs(&self) -> u64 {
        self.searcher().num_docs()
    }

    /// 解析查詢；索引裡沒有的 meta 欄位當一般的詞。
    pub fn parse(&self, text: &str) -> Query {
        let mut q = Query::parse(text, self.info.grams);
        let keys = q.meta_keys();
        if !keys.is_empty() {
            let s = self.searcher();
            let known: Vec<String> = keys
                .into_iter()
                .filter(|k| {
                    s.segment_readers()
                        .iter()
                        .any(|seg| !meta_columns(seg, k).is_empty())
                })
                .collect();
            q.resolve_meta(self.info.grams, |k| known.iter().any(|x| x == k));
        }
        q
    }

    /// 搜尋並做摘要。
    pub fn search(&self, text: &str, opts: &SearchOptions) -> Result<ResultsView> {
        let t0 = now_ms();
        let r = self.ranked(text, opts, false)?;
        let hits = r
            .docs
            .iter()
            .map(|(score, d)| HitView::new(d, *score, make_snippet(d, &r.query.pieces)))
            .collect::<Vec<_>>();
        Ok(ResultsView {
            query: text.to_string(),
            total: r.total,
            relaxed: r.relaxed,
            offset: opts.offset,
            count: hits.len(),
            took_ms: ((now_ms() - t0) * 100.0).round() / 100.0,
            hits,
        })
    }

    /// 排好名的文件（`offset..offset+n`）。`all_if_empty` 時空查詢等於全部文件（匯出用）。
    pub fn ranked(&self, text: &str, opts: &SearchOptions, all_if_empty: bool) -> Result<Ranked> {
        let q = self.parse(text);
        let s = self.searcher();
        let mut relaxed = false;
        let (mut total, mut top) = (0, Vec::new());
        let want = opts.offset + opts.n;
        let limit = if opts.rerank { want.max(RERANK) } else { want }.max(1);
        if !q.is_empty() || all_if_empty {
            let run = |all: bool| -> Result<(usize, Vec<(f32, DocAddress)>)> {
                let tq: Box<dyn tantivy::query::Query> = if q.is_empty() {
                    Box::new(tantivy::query::AllQuery)
                } else {
                    q.to_tantivy(&self.fields, all)
                };
                let td = TopDocs::with_limit(limit);
                if opts.boost.is_empty() {
                    Ok(s.search(&*tq, &(Count, td.order_by_score()))?)
                } else {
                    let boosts = opts.boost.clone();
                    let c = td.tweak_score(move |seg: &SegmentReader| {
                        let cols: Vec<(Vec<DynamicColumn>, f32)> = boosts
                            .iter()
                            .map(|(k, w)| (meta_columns(seg, k), *w))
                            .collect();
                        move |doc: DocId, score: Score| {
                            let mut m = 1.0f32;
                            for (c, w) in &cols {
                                let v = meta_number(c, doc).unwrap_or(0.0).max(0.0);
                                m *= 1.0 + w * (1.0 + v as f32).log10();
                            }
                            score * m
                        }
                    });
                    Ok(s.search(&*tq, &(Count, c))?)
                }
            };
            (total, top) = run(opts.mode != MatchMode::Or)?;
            if total == 0 && opts.mode == MatchMode::Auto && q.default_groups() > 1 {
                (total, top) = run(false)?;
                relaxed = total > 0;
            }
        }
        // 第二輪：前 RERANK 名讀出文件，片語、詞距加分
        let mut docs: Vec<Option<Doc>> = vec![None; top.len()];
        if opts.rerank && q.default_pieces.len() > 1 {
            let k = top.len().min(RERANK);
            for i in 0..k {
                let d = self.doc_at(&s, top[i].1)?;
                top[i].0 *= rank::bonus(&d, &q.default_pieces);
                docs[i] = Some(d);
            }
            let mut idx: Vec<usize> = (0..k).collect();
            idx.sort_by(|&a, &b| top[b].0.total_cmp(&top[a].0).then(a.cmp(&b)));
            let (t2, d2): (Vec<_>, Vec<_>) = idx.iter().map(|&i| (top[i], docs[i].take())).unzip();
            top.splice(0..k, t2);
            docs.splice(0..k, d2);
        }
        let mut out = Vec::new();
        for i in opts.offset.min(top.len())..want.min(top.len()) {
            let d = match docs[i].take() {
                Some(d) => d,
                None => self.doc_at(&s, top[i].1)?,
            };
            out.push((top[i].0, d));
        }
        Ok(Ranked {
            query: q,
            total,
            relaxed,
            docs: out,
        })
    }

    /// 匯出（格式 `leansearch-export/1`，見 doc/api.md）：一份文件一個 JSON 物件。
    /// `text` 空白時匯出全部；`max` 最多 [`EXPORT_MAX`]。
    pub fn export(&self, text: &str, max: usize, boost: &[(String, f32)]) -> Result<Vec<Value>> {
        let opts = SearchOptions {
            n: max.min(EXPORT_MAX),
            boost: boost.to_vec(),
            ..Default::default()
        };
        let r = self.ranked(text, &opts, true)?;
        Ok(r.docs
            .iter()
            .map(|(score, d)| export_record(d, *score))
            .collect())
    }

    /// 用 id 取一份文件。
    pub fn get(&self, id: &str) -> Result<Option<Doc>> {
        let s = self.searcher();
        let tq = tantivy::query::TermQuery::new(
            Term::from_field_text(self.fields.id, id),
            IndexRecordOption::Basic,
        );
        let top = s.search(&tq, &TopDocs::with_limit(1).order_by_score())?;
        match top.first() {
            Some((_, a)) => Ok(Some(self.doc_at(&s, *a)?)),
            None => Ok(None),
        }
    }

    /// 依序走過所有還有效的文件（匯出用）。
    pub fn for_each_doc<F: FnMut(Doc) -> Result<()>>(&self, mut f: F) -> Result<()> {
        let s = self.searcher();
        for (si, seg) in s.segment_readers().iter().enumerate() {
            let alive = seg.alive_bitset();
            for d in 0..seg.max_doc() {
                if alive.is_some_and(|a| !a.is_alive(d)) {
                    continue;
                }
                f(self.doc_at(&s, DocAddress::new(si as u32, d))?)?;
            }
        }
        Ok(())
    }

    pub fn stats(&self) -> Result<Stats> {
        let s = self.searcher();
        let mut terms = 0u64;
        for seg in s.segment_readers() {
            for f in self.fields.ranked() {
                terms += seg.inverted_index(f)?.terms().num_terms() as u64;
            }
        }
        Ok(Stats {
            docs: s.num_docs(),
            segments: s.segment_readers().len(),
            terms,
            grams: self.info.grams.name().into(),
            body: self.info.body.name().into(),
            format: self.info.format.clone(),
        })
    }

    fn doc_at(&self, s: &Searcher, addr: DocAddress) -> Result<Doc> {
        let td: TantivyDocument = s.doc(addr).context("讀不到文件")?;
        Ok(stored_to_doc(&self.fields, &td))
    }

    pub fn body_mode(&self) -> BodyMode {
        self.info.body
    }
}

/// 存起來的欄位 → 文件。
pub fn stored_to_doc(f: &Fields, td: &TantivyDocument) -> Doc {
    let s = |field| {
        td.get_first(field)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    let tags = td
        .get_all(f.tag)
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let meta = match td.get_first(f.meta) {
        Some(v) => match serde_json::to_value(tantivy::schema::OwnedValue::from(v)) {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        },
        None => Map::new(),
    };
    Doc {
        id: s(f.id),
        url: s(f.url),
        title: s(f.title),
        body: s(f.text),
        tags,
        meta,
    }
}

/// 摘要：有內文用內文；沒存內文時用 `meta.description`。
pub fn make_snippet(d: &Doc, pieces: &[QPiece]) -> String {
    if !d.body.is_empty() {
        return snippet(&d.body, pieces, SNIPPET_CHARS);
    }
    match d.meta.get("description").and_then(|v| v.as_str()) {
        Some(desc) if !desc.is_empty() => {
            let s = snippet(desc, pieces, SNIPPET_CHARS);
            if s.is_empty() {
                prefix_chars(desc, SNIPPET_CHARS)
            } else {
                s
            }
        }
        _ => String::new(),
    }
}

/// 毫秒時間；wasm 裡沒有時鐘就回 0。
fn now_ms() -> f64 {
    #[cfg(not(target_arch = "wasm32"))]
    {
        use std::sync::OnceLock;
        use std::time::Instant;
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_secs_f64() * 1000.0
    }
    #[cfg(target_arch = "wasm32")]
    {
        0.0
    }
}
