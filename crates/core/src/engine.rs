//! 開索引、搜尋、取文件。命令列、wasm（rucloud Worker）共用。

use crate::analyzer;
use crate::doc::Doc;
use crate::query::{MatchMode, Query};
use crate::render::{HitView, ResultsView};
use crate::schema::{BodyMode, Fields, IndexInfo};
use crate::snippet::{SNIPPET_CHARS, prefix_chars, snippet};
use crate::tokenize::QPiece;
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::{Map, Value};
use tantivy::collector::{Count, TopDocs};
use tantivy::schema::{IndexRecordOption, Value as _};
use tantivy::{DocAddress, Index, IndexReader, ReloadPolicy, Searcher, TantivyDocument, Term};

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub n: usize,
    pub offset: usize,
    pub mode: MatchMode,
}

impl Default for SearchOptions {
    fn default() -> Self {
        SearchOptions {
            n: 10,
            offset: 0,
            mode: MatchMode::Auto,
        }
    }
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

    pub fn parse(&self, text: &str) -> Query {
        Query::parse(text, self.info.grams)
    }

    /// 搜尋並做摘要。
    pub fn search(&self, text: &str, opts: &SearchOptions) -> Result<ResultsView> {
        let t0 = now_ms();
        let q = self.parse(text);
        let s = self.searcher();
        let mut relaxed = false;
        let (mut total, mut top) = (0, Vec::new());
        if !q.is_empty() {
            let run = |all: bool| -> Result<(usize, Vec<(f32, DocAddress)>)> {
                let tq = q.to_tantivy(&self.fields, all);
                let c = (
                    Count,
                    TopDocs::with_limit(opts.n.max(1))
                        .and_offset(opts.offset)
                        .order_by_score(),
                );
                Ok(s.search(&*tq, &c)?)
            };
            (total, top) = run(opts.mode != MatchMode::Or)?;
            if total == 0 && opts.mode == MatchMode::Auto && q.clauses.len() > 1 {
                (total, top) = run(false)?;
                relaxed = total > 0;
            }
        }
        if opts.n == 0 {
            top.clear();
        }
        let mut hits = Vec::with_capacity(top.len());
        for (score, addr) in top {
            let d = self.doc_at(&s, addr)?;
            hits.push(HitView::new(&d, score, make_snippet(&d, &q.pieces)));
        }
        Ok(ResultsView {
            query: text.to_string(),
            total,
            relaxed,
            offset: opts.offset,
            count: hits.len(),
            took_ms: ((now_ms() - t0) * 100.0).round() / 100.0,
            hits,
        })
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
