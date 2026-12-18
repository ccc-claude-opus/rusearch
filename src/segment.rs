//! 分段：一個完整、不再改動的小索引（一個目錄）。
//!
//! ```text
//! seg-000001/
//!   meta.json       格式版本、文件數、詞數、內文存法、各欄位總長度（最後寫，有它才算完整）
//!   terms.fst       詞 → postings.bin 裡這個詞的記錄位置
//!   postings.bin    每個詞一筆記錄：df、postings 長度（varint）、
//!                   df > 128 時再接各欄位最大詞頻與最短長度（6 個 varint）、
//!                   postings、位置（格式見 postings.rs）。沒有另外的詞典檔，
//!                   出現一兩次的詞（中文雙字大多如此）只多 2 位元組。
//!   norms.bin       "RSN1" + 每份文件三個 u32（標題、標籤、內文的詞數）
//!   ids.fst         文件 id → 文件編號
//!   head.zst/.idx   文件（不含內文）的 JSON
//!   body.zst/.idx   內文（--body none 時沒有）
//! ```

use crate::build::MemIndex;
use crate::doc::Doc;
use crate::postings::{BLOCK, Bound, Cursor, EncodedTerm, encode_term};
use crate::score::{CorpusStats, NUM_FIELDS, Norms, Tf};
use crate::search::IndexRead;
use crate::snippet::prefix_chars;
use crate::store::{Bytes, Store, write_store};
use crate::tokenize::Grams;
use crate::varint;
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const FORMAT: u32 = 2;
/// `--body summary` 留的字數
pub const SUMMARY_CHARS: usize = 300;
const NORMS_MAGIC: &[u8; 4] = b"RSN1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyMode {
    #[default]
    Full,
    Summary,
    None,
}

impl BodyMode {
    pub fn parse(s: &str) -> Result<BodyMode> {
        Ok(match s {
            "full" => BodyMode::Full,
            "summary" => BodyMode::Summary,
            "none" => BodyMode::None,
            _ => bail!("--body 只能是 full、summary 或 none"),
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            BodyMode::Full => "full",
            BodyMode::Summary => "summary",
            BodyMode::None => "none",
        }
    }
    /// 兩種存法合併時用留得少的那種。
    pub fn min(self, other: BodyMode) -> BodyMode {
        fn rank(b: BodyMode) -> u8 {
            match b {
                BodyMode::Full => 2,
                BodyMode::Summary => 1,
                BodyMode::None => 0,
            }
        }
        if rank(self) <= rank(other) {
            self
        } else {
            other
        }
    }
    /// 依存法處理內文。
    pub fn apply(self, body: &str) -> Option<String> {
        match self {
            BodyMode::Full => Some(body.to_string()),
            BodyMode::Summary => Some(prefix_chars(body, SUMMARY_CHARS)),
            BodyMode::None => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SegmentMeta {
    pub format: u32,
    pub num_docs: u32,
    pub num_terms: u64,
    pub body: BodyMode,
    pub total_len: [u64; NUM_FIELDS],
    /// 不分詞文字的 n 字切法（舊索引沒有這欄，是單字加雙字）
    #[serde(default = "old_grams")]
    pub grams: Grams,
}

fn old_grams() -> Grams {
    Grams::UniBi
}

/// 文件庫裡的文件（不含內文）。
#[derive(Serialize)]
struct HeadRef<'a> {
    id: &'a str,
    url: &'a str,
    title: &'a str,
    tags: &'a [String],
    meta: &'a Map<String, Value>,
}

#[derive(Deserialize)]
struct HeadOwned {
    id: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    meta: Map<String, Value>,
}

/// 一個詞的資料。
#[derive(Debug, Clone, Copy)]
pub struct TermInfo {
    pub df: u32,
    /// postings 在 postings.bin 裡的起點
    pub post_off: u64,
    /// 位置資料的起點
    pub pos_off: u64,
    /// 分數上限；只有超過一塊的詞有存
    pub bound: Option<Bound>,
}

fn encode_term_record(out: &mut Vec<u8>, e: &EncodedTerm) {
    varint::put(out, e.df as u64);
    varint::put(out, e.post.len() as u64);
    if e.df as usize > BLOCK {
        for f in 0..NUM_FIELDS {
            varint::put(out, e.max_tf[f] as u64);
        }
        for f in 0..NUM_FIELDS {
            varint::put(out, e.min_norm[f] as u64);
        }
    }
}

fn decode_term_record(buf: &[u8], at: usize) -> TermInfo {
    let mut p = at;
    let df = varint::get32(buf, &mut p);
    let post_len = varint::get(buf, &mut p);
    let bound = if df as usize > BLOCK {
        let mut b = Bound::new();
        for f in 0..NUM_FIELDS {
            b.max_tf[f] = varint::get32(buf, &mut p);
        }
        for f in 0..NUM_FIELDS {
            b.min_norm[f] = varint::get32(buf, &mut p);
        }
        Some(b)
    } else {
        None
    };
    TermInfo {
        df,
        post_off: p as u64,
        pos_off: p as u64 + post_len,
        bound,
    }
}

/// 建一個分段。文件編號就是 `docs` 的順序；`docs` 裡的 id 要不重複。
pub fn write_segment(dir: &Path, docs: &[Doc], body: BodyMode) -> Result<SegmentMeta> {
    write_segment_with(dir, docs, body, Grams::default())
}

pub fn write_segment_with(
    dir: &Path,
    docs: &[Doc],
    body: BodyMode,
    grams: Grams,
) -> Result<SegmentMeta> {
    let mem = MemIndex::build_with(docs, grams);
    write_segment_from(dir, docs, &mem, body)
}

/// 用已經建好的記憶體索引寫分段。
pub fn write_segment_from(
    dir: &Path,
    docs: &[Doc],
    mem: &MemIndex,
    body: BodyMode,
) -> Result<SegmentMeta> {
    std::fs::create_dir_all(dir).with_context(|| format!("建不了 {}", dir.display()))?;
    let order = mem.sorted_term_ids();

    // 平行編 postings
    let encoded: Vec<EncodedTerm> = order
        .par_iter()
        .map(|&t| {
            let tp = &mem.postings[t as usize];
            encode_term(&tp.docs, &tp.tfs, &tp.positions, &mem.norms)
        })
        .collect();

    // 依字典順序寫出
    let mut post = std::io::BufWriter::new(std::fs::File::create(dir.join("postings.bin"))?);
    let mut fstb = fst::MapBuilder::new(std::io::BufWriter::new(std::fs::File::create(
        dir.join("terms.fst"),
    )?))?;
    let mut off = 0u64;
    let mut head = Vec::with_capacity(64);
    for (&t, e) in order.iter().zip(&encoded) {
        fstb.insert(mem.terms[t as usize].as_bytes(), off)?;
        head.clear();
        encode_term_record(&mut head, e);
        post.write_all(&head)?;
        post.write_all(&e.post)?;
        post.write_all(&e.pos)?;
        off += (head.len() + e.post.len() + e.pos.len()) as u64;
    }
    fstb.finish()?;
    post.flush()?;
    drop(encoded);

    // 欄位長度
    let mut nb = Vec::with_capacity(4 + 12 * docs.len());
    nb.extend_from_slice(NORMS_MAGIC);
    for n in &mem.norms {
        for v in n {
            varint::put_u32le(&mut nb, *v);
        }
    }
    std::fs::write(dir.join("norms.bin"), &nb)?;

    // id → 文件編號
    let mut ids: Vec<(&str, u32)> = docs
        .iter()
        .enumerate()
        .map(|(i, d)| (d.id.as_str(), i as u32))
        .collect();
    ids.par_sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut idb = fst::MapBuilder::new(std::io::BufWriter::new(std::fs::File::create(
        dir.join("ids.fst"),
    )?))?;
    for w in ids.windows(2) {
        if w[0].0 == w[1].0 {
            bail!("文件 id 重複：{}", w[0].0);
        }
    }
    for (id, i) in &ids {
        idb.insert(id.as_bytes(), *i as u64)?;
    }
    idb.finish()?;

    // 文件庫
    let heads: Vec<Vec<u8>> = docs
        .par_iter()
        .map(|d| {
            serde_json::to_vec(&HeadRef {
                id: &d.id,
                url: &d.url,
                title: &d.title,
                tags: &d.tags,
                meta: &d.meta,
            })
            .expect("head serializes")
        })
        .collect();
    write_store(dir, "head", &heads, 16 * 1024)?;
    drop(heads);
    if body != BodyMode::None {
        let bodies: Vec<Vec<u8>> = docs
            .par_iter()
            .map(|d| body.apply(&d.body).unwrap_or_default().into_bytes())
            .collect();
        write_store(dir, "body", &bodies, 64 * 1024)?;
    }

    let meta = SegmentMeta {
        format: FORMAT,
        num_docs: docs.len() as u32,
        num_terms: mem.terms.len() as u64,
        body,
        total_len: mem.stats.total_len,
        grams: mem.grams,
    };
    std::fs::write(dir.join("meta.json"), serde_json::to_vec_pretty(&meta)?)?;
    Ok(meta)
}

/// 開好的分段（全部 mmap）。
pub struct Segment {
    pub dir: PathBuf,
    pub meta: SegmentMeta,
    terms: fst::Map<Bytes>,
    post: Bytes,
    norms: Bytes,
    ids: fst::Map<Bytes>,
    head: Store,
    body: Option<Store>,
}

impl Segment {
    pub fn open(dir: &Path) -> Result<Segment> {
        let meta_path = dir.join("meta.json");
        let meta: SegmentMeta = serde_json::from_slice(
            &std::fs::read(&meta_path)
                .with_context(|| format!("{} 不是完整的分段", dir.display()))?,
        )?;
        if meta.format > FORMAT {
            bail!("{} 的格式 {} 比這個版本新", dir.display(), meta.format);
        }
        let norms = Bytes::open(&dir.join("norms.bin"))?;
        if norms.len() != 4 + 12 * meta.num_docs as usize || &norms[..4] != NORMS_MAGIC {
            bail!("{} 的 norms.bin 不對", dir.display());
        }
        let body = if meta.body == BodyMode::None {
            None
        } else {
            Some(Store::open(dir, "body")?)
        };
        Ok(Segment {
            dir: dir.to_path_buf(),
            terms: fst::Map::new(Bytes::open(&dir.join("terms.fst"))?)?,
            post: Bytes::open(&dir.join("postings.bin"))?,
            norms,
            ids: fst::Map::new(Bytes::open(&dir.join("ids.fst"))?)?,
            head: Store::open(dir, "head")?,
            body,
            meta,
        })
    }

    pub fn num_docs(&self) -> u32 {
        self.meta.num_docs
    }

    pub fn term(&self, term: &str) -> Option<TermInfo> {
        self.terms
            .get(term)
            .map(|off| decode_term_record(&self.post, off as usize))
    }

    pub fn cursor(&self, ti: &TermInfo) -> Cursor<'_> {
        let mut c = Cursor::new(
            &self.post[ti.post_off as usize..],
            &self.post[ti.pos_off as usize..],
            ti.df,
        );
        c.start();
        c
    }

    /// 所有詞（依字典順序）與它們的資料，合併分段用。
    pub fn terms_stream(&self) -> fst::map::Stream<'_> {
        self.terms.stream()
    }

    pub fn term_info_at(&self, off: u64) -> TermInfo {
        decode_term_record(&self.post, off as usize)
    }

    #[inline]
    pub fn norms_of(&self, doc: u32) -> Norms {
        let at = 4 + 12 * doc as usize;
        [
            varint::u32le(&self.norms, at),
            varint::u32le(&self.norms, at + 4),
            varint::u32le(&self.norms, at + 8),
        ]
    }

    pub fn doc_by_id(&self, id: &str) -> Option<u32> {
        self.ids.get(id).map(|v| v as u32)
    }

    /// 所有 id（依字典順序）。
    pub fn ids_stream(&self) -> fst::map::Stream<'_> {
        self.ids.stream()
    }

    /// 讀文件（不含內文）。
    pub fn head(&self, doc: u32) -> Result<Doc> {
        Ok(head_to_doc(serde_json::from_slice(&self.head.get(doc)?)?))
    }

    pub fn heads(&self, docs: &[u32]) -> Result<Vec<Doc>> {
        self.head
            .get_many(docs)?
            .into_iter()
            .map(|b| Ok(head_to_doc(serde_json::from_slice(&b)?)))
            .collect()
    }

    /// 讀內文（沒有存時是空字串）。
    pub fn body(&self, doc: u32) -> Result<String> {
        match &self.body {
            Some(s) => Ok(String::from_utf8(s.get(doc)?)?),
            None => Ok(String::new()),
        }
    }

    pub fn bodies(&self, docs: &[u32]) -> Result<Vec<String>> {
        match &self.body {
            Some(s) => s
                .get_many(docs)?
                .into_iter()
                .map(|b| Ok(String::from_utf8(b)?))
                .collect(),
            None => Ok(vec![String::new(); docs.len()]),
        }
    }

    /// 讀整份文件。
    pub fn doc(&self, doc: u32) -> Result<Doc> {
        let mut d = self.head(doc)?;
        d.body = self.body(doc)?;
        Ok(d)
    }

    pub fn head_store(&self) -> &Store {
        &self.head
    }

    pub fn body_store(&self) -> Option<&Store> {
        self.body.as_ref()
    }

    /// 這個分段所有檔案的大小。
    pub fn disk_bytes(&self) -> u64 {
        dir_bytes(&self.dir)
    }
}

fn head_to_doc(h: HeadOwned) -> Doc {
    Doc {
        id: h.id,
        url: h.url,
        title: h.title,
        body: String::new(),
        tags: h.tags,
        meta: h.meta,
    }
}

pub fn dir_bytes(dir: &Path) -> u64 {
    let mut n = 0;
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                if m.is_dir() {
                    n += dir_bytes(&e.path());
                } else {
                    n += m.len();
                }
            }
        }
    }
    n
}

impl IndexRead for Segment {
    fn stats(&self) -> CorpusStats {
        CorpusStats {
            num_docs: self.meta.num_docs as u64,
            total_len: self.meta.total_len,
        }
    }
    fn doc_slots(&self) -> u32 {
        self.meta.num_docs
    }
    fn norms(&self, doc: u32) -> Norms {
        self.norms_of(doc)
    }
    fn positions(&self, term: &str, doc: u32, out: &mut Vec<u32>) {
        out.clear();
        if let Some(ti) = self.term(term) {
            let mut c = self.cursor(&ti);
            c.seek(doc);
            if c.doc() == doc {
                c.positions(out);
            }
        }
    }
    fn grams(&self) -> Grams {
        self.meta.grams
    }
    fn prefix_terms(&self, prefix: &str, out: &mut Vec<String>) {
        use fst::{IntoStreamer, Streamer, automaton::Automaton};
        out.clear();
        let aut = fst::automaton::Str::new(prefix).starts_with();
        let mut st = self.terms.search(aut).into_stream();
        while let Some((k, _)) = st.next() {
            if let Ok(t) = std::str::from_utf8(k) {
                out.push(t.to_string());
            }
        }
    }
    fn for_each_prefix_posting(&self, prefix: &str, f: &mut dyn FnMut(u32, &Tf)) {
        use fst::{IntoStreamer, Streamer, automaton::Automaton};
        let aut = fst::automaton::Str::new(prefix).starts_with();
        let mut st = self.terms.search(aut).into_stream();
        while let Some((_, off)) = st.next() {
            let ti = decode_term_record(&self.post, off as usize);
            let mut c = self.cursor(&ti);
            while c.doc() != u32::MAX {
                f(c.doc(), c.tf());
                c.advance();
            }
        }
    }
    fn for_each_posting(&self, term: &str, f: &mut dyn FnMut(u32, &Tf)) {
        if let Some(ti) = self.term(term) {
            let mut c = self.cursor(&ti);
            while c.doc() != u32::MAX {
                f(c.doc(), c.tf());
                c.advance();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::{MatchMode, Query, search_query};

    fn docs() -> Vec<Doc> {
        (0..500)
            .map(|i| {
                let mut d = Doc::new(
                    &format!("doc{i}"),
                    &format!("https://example.org/{i}"),
                    &format!("title {}", i % 11),
                    &format!(
                        "common body text number{} 中文內容 {}",
                        i % 17,
                        "filler ".repeat(i % 9)
                    ),
                );
                d.tags = vec![format!("tag{}", i % 4)];
                d.meta.insert("stars".into(), Value::from(i));
                d
            })
            .collect()
    }

    #[test]
    fn same_results_as_memory() {
        let ds = docs();
        let dir = tempfile::tempdir().unwrap();
        write_segment(dir.path(), &ds, BodyMode::Full).unwrap();
        let seg = Segment::open(dir.path()).unwrap();
        let mem = MemIndex::build(&ds);
        assert_eq!(seg.stats(), mem.stats);
        for q in [
            "common",
            "title 3",
            "number5 tag1",
            "中文",
            "filler number2",
            "nothing",
        ] {
            let t = Query::parse(q, Grams::default());
            let a = search_query(&seg, &t, MatchMode::Auto, 0, 20);
            let b = search_query(&mem, &t, MatchMode::Auto, 0, 20);
            assert_eq!(a.total, b.total, "{q}");
            assert_eq!(a.hits, b.hits, "{q}");
        }
        let d = seg.doc(42).unwrap();
        assert_eq!(d, ds[42]);
        assert_eq!(seg.doc_by_id("doc42"), Some(42));
        assert_eq!(seg.doc_by_id("nope"), None);
    }

    #[test]
    fn body_modes() {
        let mut ds = docs();
        ds[0].body = "x".repeat(1000);
        for mode in [BodyMode::Summary, BodyMode::None] {
            let dir = tempfile::tempdir().unwrap();
            write_segment(dir.path(), &ds, mode).unwrap();
            let seg = Segment::open(dir.path()).unwrap();
            let b = seg.body(0).unwrap();
            match mode {
                BodyMode::Summary => assert_eq!(b.chars().count(), SUMMARY_CHARS + 1),
                _ => assert_eq!(b, ""),
            }
            // 索引照樣用全文建
            let t = Query::parse("filler", Grams::default());
            assert!(search_query(&seg, &t, MatchMode::Auto, 0, 10).total > 0);
        }
    }
}
