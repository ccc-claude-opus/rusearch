//! 索引目錄：`index.json` 列出分段，搜尋時把所有分段當成一個索引。
//!
//! ```text
//! idx/
//!   index.json     {"format": 1, "next": 2, "segments": [{"name": "seg-000001"}]}
//!   seg-000001/
//! ```
//!
//! 文件編號是全域的：第 k 個分段的文件編號加上前面分段的文件數。

use crate::doc::Doc;
use crate::score::{CorpusStats, NUM_FIELDS, Norms, Tf};
use crate::search::IndexRead;
use crate::segment::{BodyMode, Segment, write_segment_with};
use crate::tokenize::Grams;
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MANIFEST: &str = "index.json";
pub const MANIFEST_FORMAT: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SegEntry {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Manifest {
    pub format: u32,
    pub next: u32,
    pub segments: Vec<SegEntry>,
}

impl Manifest {
    pub fn empty() -> Manifest {
        Manifest {
            format: MANIFEST_FORMAT,
            next: 1,
            segments: Vec::new(),
        }
    }

    pub fn read(dir: &Path) -> Result<Manifest> {
        let p = dir.join(MANIFEST);
        let m: Manifest = serde_json::from_slice(
            &std::fs::read(&p).with_context(|| format!("{} 不是索引目錄", dir.display()))?,
        )
        .with_context(|| format!("{} 格式不對", p.display()))?;
        if m.format > MANIFEST_FORMAT {
            bail!("{} 的格式比這個版本新", p.display());
        }
        Ok(m)
    }

    /// 先寫暫存檔再改名，寫到一半中斷也不會壞。
    pub fn write(&self, dir: &Path) -> Result<()> {
        let tmp = dir.join(format!("{MANIFEST}.tmp"));
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, dir.join(MANIFEST))?;
        Ok(())
    }

    /// 下一個分段的名字，並把計數加一。
    pub fn new_segment_name(&mut self) -> String {
        let n = format!("seg-{:06}", self.next);
        self.next += 1;
        n
    }
}

/// 開好的索引。
pub struct Index {
    pub dir: PathBuf,
    pub manifest: Manifest,
    pub segments: Vec<Segment>,
    /// 每個分段第一份文件的全域編號，最後多一個總數
    pub bases: Vec<u32>,
    stats: CorpusStats,
}

impl Index {
    pub fn open(dir: &Path) -> Result<Index> {
        let manifest = Manifest::read(dir)?;
        let mut segments = Vec::new();
        for e in &manifest.segments {
            segments.push(Segment::open(&dir.join(&e.name))?);
        }
        let mut bases = Vec::with_capacity(segments.len() + 1);
        let mut acc = 0u32;
        let mut stats = CorpusStats::default();
        for s in &segments {
            bases.push(acc);
            acc += s.num_docs();
            stats.num_docs += s.num_docs() as u64;
            for f in 0..NUM_FIELDS {
                stats.total_len[f] += s.meta.total_len[f];
            }
        }
        bases.push(acc);
        if let Some(s0) = segments.first()
            && let Some(s) = segments.iter().find(|s| s.meta.grams != s0.meta.grams)
        {
            bail!(
                "{} 的分段 n 字切法不一致（{} 和 {}），請重建索引",
                dir.display(),
                s0.meta.grams.name(),
                s.meta.grams.name()
            );
        }
        Ok(Index {
            dir: dir.to_path_buf(),
            manifest,
            segments,
            bases,
            stats,
        })
    }

    /// 建新索引（目錄裡原有的索引會被換掉）。`docs` 的 id 要不重複。
    pub fn create(dir: &Path, docs: &[Doc], body: BodyMode) -> Result<Index> {
        Self::create_with(dir, docs, body, Grams::default())
    }

    /// 指定不分詞文字的 n 字切法建索引。
    pub fn create_with(dir: &Path, docs: &[Doc], body: BodyMode, grams: Grams) -> Result<Index> {
        prepare_dir(dir)?;
        let mut m = Manifest::empty();
        if let Ok(old) = Manifest::read(dir) {
            m.next = old.next;
        }
        let name = m.new_segment_name();
        let seg_dir = dir.join(&name);
        if seg_dir.exists() {
            std::fs::remove_dir_all(&seg_dir)?;
        }
        write_segment_with(&seg_dir, docs, body, grams)?;
        m.segments.push(SegEntry { name });
        m.write(dir)?;
        remove_unlisted(dir, &m)?;
        Index::open(dir)
    }

    pub fn num_docs(&self) -> u32 {
        *self.bases.last().unwrap()
    }

    /// 全域編號 → (分段, 分段內編號)
    #[inline]
    pub fn locate(&self, doc: u32) -> (usize, u32) {
        let s = self.bases.partition_point(|&b| b <= doc) - 1;
        (s, doc - self.bases[s])
    }

    /// 內文存法（各分段不同時取留得最少的）。
    pub fn body_mode(&self) -> BodyMode {
        self.segments
            .iter()
            .map(|s| s.meta.body)
            .fold(BodyMode::Full, BodyMode::min)
    }

    pub fn num_terms(&self) -> Vec<u64> {
        self.segments.iter().map(|s| s.meta.num_terms).collect()
    }

    pub fn doc(&self, doc: u32) -> Result<Doc> {
        let (s, d) = self.locate(doc);
        self.segments[s].doc(d)
    }

    pub fn doc_by_id(&self, id: &str) -> Option<u32> {
        for (k, s) in self.segments.iter().enumerate().rev() {
            if let Some(d) = s.doc_by_id(id) {
                return Some(self.bases[k] + d);
            }
        }
        None
    }

    /// 讀多份文件（同一塊只解壓一次）；`with_body` 時也讀內文。
    pub fn docs(&self, docs: &[u32], with_body: bool) -> Result<Vec<Doc>> {
        let mut out: Vec<Option<Doc>> = vec![None; docs.len()];
        for (k, seg) in self.segments.iter().enumerate() {
            let idx: Vec<usize> = (0..docs.len())
                .filter(|&i| self.locate(docs[i]).0 == k)
                .collect();
            if idx.is_empty() {
                continue;
            }
            let local: Vec<u32> = idx.iter().map(|&i| docs[i] - self.bases[k]).collect();
            let mut heads = seg.heads(&local)?;
            if with_body {
                for (h, b) in heads.iter_mut().zip(seg.bodies(&local)?) {
                    h.body = b;
                }
            }
            for (i, h) in idx.into_iter().zip(heads) {
                out[i] = Some(h);
            }
        }
        Ok(out.into_iter().map(|d| d.unwrap()).collect())
    }

    pub fn disk_bytes(&self) -> u64 {
        crate::segment::dir_bytes(&self.dir)
    }
}

impl IndexRead for Index {
    fn stats(&self) -> CorpusStats {
        self.stats
    }
    fn doc_slots(&self) -> u32 {
        self.num_docs()
    }
    fn norms(&self, doc: u32) -> Norms {
        let (s, d) = self.locate(doc);
        self.segments[s].norms_of(d)
    }
    fn positions(&self, term: &str, doc: u32, out: &mut Vec<u32>) {
        let (s, d) = self.locate(doc);
        self.segments[s].positions(term, d, out);
    }
    fn grams(&self) -> Grams {
        self.segments.first().map(|s| s.meta.grams).unwrap_or_default()
    }
    fn prefix_terms(&self, prefix: &str, out: &mut Vec<String>) {
        out.clear();
        let mut tmp = Vec::new();
        for s in &self.segments {
            s.prefix_terms(prefix, &mut tmp);
            out.append(&mut tmp);
        }
        if self.segments.len() > 1 {
            out.sort_unstable();
            out.dedup();
        }
    }
    fn for_each_prefix_posting(&self, prefix: &str, f: &mut dyn FnMut(u32, &Tf)) {
        for (k, s) in self.segments.iter().enumerate() {
            let base = self.bases[k];
            s.for_each_prefix_posting(prefix, &mut |d, tf| f(base + d, tf));
        }
    }
    fn for_each_posting(&self, term: &str, f: &mut dyn FnMut(u32, &Tf)) {
        for (k, s) in self.segments.iter().enumerate() {
            let base = self.bases[k];
            s.for_each_posting(term, &mut |d, tf| f(base + d, tf));
        }
    }
}

/// 確認目錄可以放索引：不存在、空的，或已經是索引。
fn prepare_dir(dir: &Path) -> Result<()> {
    if dir.exists() {
        let empty = std::fs::read_dir(dir)?.next().is_none();
        if !empty && !dir.join(MANIFEST).exists() {
            bail!("{} 不是空目錄，也不是索引目錄", dir.display());
        }
    }
    std::fs::create_dir_all(dir)?;
    Ok(())
}

/// 刪掉 index.json 沒列到的分段目錄。
pub fn remove_unlisted(dir: &Path, m: &Manifest) -> Result<()> {
    for e in std::fs::read_dir(dir)?.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("seg-")
            && e.path().is_dir()
            && !m.segments.iter().any(|s| s.name == name)
        {
            std::fs::remove_dir_all(e.path())?;
        }
    }
    Ok(())
}
