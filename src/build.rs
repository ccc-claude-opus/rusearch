//! 建倒排索引（記憶體內）。用 rayon 把文件分成多塊平行分詞，再依序合併，
//! 所以每個詞的文件編號自然是遞增的。
//!
//! 每個詞存：文件編號、三個欄位的詞頻、所有出現位置（標題、標籤、內文接成一條，中間留空隙）。

use crate::doc::Doc;
use crate::score::{CorpusStats, FIELD_GAP, NUM_FIELDS, Norms, Tf};
use crate::tokenize::{Grams, for_each_token};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

/// 一個詞的 postings。`positions` 依文件分組，每份文件的個數是三個欄位詞頻的和。
#[derive(Debug, Default, Clone, PartialEq)]
pub struct TermPostings {
    pub docs: Vec<u32>,
    pub tfs: Vec<Tf>,
    pub positions: Vec<u32>,
}

impl TermPostings {
    pub fn df(&self) -> usize {
        self.docs.len()
    }
}

/// 記憶體內的倒排索引。
#[derive(Debug, Default)]
pub struct MemIndex {
    /// 詞（依建立順序，不排序）
    pub terms: Vec<String>,
    pub term_ids: FxHashMap<String, u32>,
    pub postings: Vec<TermPostings>,
    pub norms: Vec<Norms>,
    pub stats: CorpusStats,
    pub grams: Grams,
}

/// 一份文件分詞的結果：(本地詞編號, 位置, 欄位)
struct DocTokens {
    occ: Vec<(u32, u32, u8)>,
    norms: Norms,
}

/// 一塊文件的部分索引。
struct Chunk {
    terms: Vec<String>,
    postings: Vec<TermPostings>,
    norms: Vec<Norms>,
}

fn tokenize_doc(
    d: &Doc,
    grams: Grams,
    ids: &mut FxHashMap<String, u32>,
    terms: &mut Vec<String>,
    out: &mut DocTokens,
) {
    out.occ.clear();
    out.norms = [0; NUM_FIELDS];
    let tags = d.tags_text();
    let fields: [&str; NUM_FIELDS] = [&d.title, &tags, &d.body];
    let mut base = 0u32;
    for (f, text) in fields.iter().enumerate() {
        let mut maxpos = 0u32;
        for_each_token(text, grams, |t, span| {
            let tid = match ids.get(t) {
                Some(&id) => id,
                None => {
                    let id = terms.len() as u32;
                    terms.push(t.to_string());
                    ids.insert(t.to_string(), id);
                    id
                }
            };
            out.occ.push((tid, base + span.pos, f as u8));
            maxpos = maxpos.max(span.pos + 1);
        });
        // 欄位長度用位置數（詞和字的個數），和 n 字切法無關
        out.norms[f] = maxpos;
        base += maxpos + FIELD_GAP;
    }
}

fn build_chunk(docs: &[Doc], first_doc: u32, grams: Grams) -> Chunk {
    let mut ids: FxHashMap<String, u32> = FxHashMap::default();
    let mut terms = Vec::new();
    let mut postings: Vec<TermPostings> = Vec::new();
    let mut norms = Vec::with_capacity(docs.len());
    let mut dt = DocTokens {
        occ: Vec::new(),
        norms: [0; NUM_FIELDS],
    };
    for (i, d) in docs.iter().enumerate() {
        tokenize_doc(d, grams, &mut ids, &mut terms, &mut dt);
        norms.push(dt.norms);
        if postings.len() < terms.len() {
            postings.resize_with(terms.len(), TermPostings::default);
        }
        dt.occ.sort_unstable_by_key(|&(t, p, _)| (t, p));
        let doc = first_doc + i as u32;
        let mut k = 0;
        while k < dt.occ.len() {
            let tid = dt.occ[k].0;
            let tp = &mut postings[tid as usize];
            let mut tf: Tf = [0; NUM_FIELDS];
            while k < dt.occ.len() && dt.occ[k].0 == tid {
                let (_, p, f) = dt.occ[k];
                tf[f as usize] += 1;
                tp.positions.push(p);
                k += 1;
            }
            tp.docs.push(doc);
            tp.tfs.push(tf);
        }
    }
    Chunk {
        terms,
        postings,
        norms,
    }
}

impl MemIndex {
    /// 平行建索引。文件編號就是 `docs` 的順序。
    pub fn build(docs: &[Doc]) -> MemIndex {
        Self::build_with(docs, Grams::default())
    }

    pub fn build_with(docs: &[Doc], grams: Grams) -> MemIndex {
        let threads = rayon::current_num_threads().max(1);
        let chunk_size = (docs.len() / (threads * 4)).clamp(64, 4096);
        let chunks: Vec<Chunk> = docs
            .par_chunks(chunk_size)
            .enumerate()
            .map(|(ci, c)| build_chunk(c, (ci * chunk_size) as u32, grams))
            .collect();
        let mut idx = MemIndex {
            grams,
            ..Default::default()
        };
        for c in chunks {
            idx.norms.extend_from_slice(&c.norms);
            for (t, tp) in c.terms.into_iter().zip(c.postings) {
                let gid = match idx.term_ids.get(&t) {
                    Some(&g) => g,
                    None => {
                        let g = idx.terms.len() as u32;
                        idx.term_ids.insert(t.clone(), g);
                        idx.terms.push(t);
                        idx.postings.push(TermPostings::default());
                        g
                    }
                };
                let dst = &mut idx.postings[gid as usize];
                if dst.docs.is_empty() {
                    *dst = tp;
                } else {
                    dst.docs.extend_from_slice(&tp.docs);
                    dst.tfs.extend_from_slice(&tp.tfs);
                    dst.positions.extend_from_slice(&tp.positions);
                }
            }
        }
        idx.stats.num_docs = docs.len() as u64;
        for n in &idx.norms {
            for f in 0..NUM_FIELDS {
                idx.stats.total_len[f] += n[f] as u64;
            }
        }
        idx
    }

    pub fn num_terms(&self) -> usize {
        self.terms.len()
    }

    pub fn get(&self, term: &str) -> Option<&TermPostings> {
        self.term_ids.get(term).map(|&i| &self.postings[i as usize])
    }

    /// 依字典順序排好的詞編號（寫磁碟索引時用）。
    pub fn sorted_term_ids(&self) -> Vec<u32> {
        let mut v: Vec<u32> = (0..self.terms.len() as u32).collect();
        v.par_sort_unstable_by(|&a, &b| {
            self.terms[a as usize]
                .as_bytes()
                .cmp(self.terms[b as usize].as_bytes())
        });
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn docs() -> Vec<Doc> {
        (0..300)
            .map(|i| {
                let mut d = Doc::new(
                    &format!("d{i}"),
                    "",
                    &format!("title {}", i % 7),
                    &format!("body word{} common", i % 13),
                );
                d.tags = vec![format!("t{}", i % 3)];
                d
            })
            .collect()
    }

    #[test]
    fn build_matches_sequential() {
        let ds = docs();
        let idx = MemIndex::build(&ds);
        assert_eq!(idx.stats.num_docs, 300);
        let common = idx.get("common").unwrap();
        assert_eq!(common.df(), 300);
        assert!(common.docs.windows(2).all(|w| w[0] < w[1]));
        let t0 = idx.get("t0").unwrap();
        assert_eq!(t0.df(), 100);
        assert_eq!(t0.tfs[0], [0, 1, 0]);
        let title = idx.get("title").unwrap();
        assert_eq!(title.positions.len(), 300);
        // 內文的位置在標題和標籤之後
        let body = idx.get("body").unwrap();
        assert!(body.positions[0] > 2 * FIELD_GAP);
    }

    #[test]
    fn positions_grouped() {
        let ds = vec![Doc::new("a", "", "", "x y x y x")];
        let idx = MemIndex::build(&ds);
        let x = idx.get("x").unwrap();
        assert_eq!(x.tfs[0], [0, 0, 3]);
        let base = x.positions[0];
        assert_eq!(x.positions, vec![base, base + 2, base + 4]);
    }
}

impl crate::search::IndexRead for MemIndex {
    fn stats(&self) -> CorpusStats {
        self.stats
    }
    fn doc_slots(&self) -> u32 {
        self.norms.len() as u32
    }
    fn norms(&self, doc: u32) -> Norms {
        self.norms[doc as usize]
    }
    fn positions(&self, term: &str, doc: u32, out: &mut Vec<u32>) {
        out.clear();
        if let Some(tp) = self.get(term)
            && let Ok(k) = tp.docs.binary_search(&doc)
        {
            let start: u32 = tp.tfs[..k].iter().map(|t| t.iter().sum::<u32>()).sum();
            let cnt: u32 = tp.tfs[k].iter().sum();
            out.extend_from_slice(&tp.positions[start as usize..(start + cnt) as usize]);
        }
    }
    fn grams(&self) -> Grams {
        self.grams
    }
    fn prefix_terms(&self, prefix: &str, out: &mut Vec<String>) {
        out.clear();
        out.extend(self.terms.iter().filter(|t| t.starts_with(prefix)).cloned());
        out.sort_unstable();
    }
    fn for_each_posting(&self, term: &str, f: &mut dyn FnMut(u32, &Tf)) {
        if let Some(tp) = self.get(term) {
            for (d, tf) in tp.docs.iter().zip(&tp.tfs) {
                f(*d, tf);
            }
        }
    }
}
