//! 搜尋：對任何實作 [`IndexRead`] 的索引做 BM25F 排名，取前 k 名。
//!
//! 用「一次一個詞」累加：每個詞的 postings 解一次，分數加進稠密的累加陣列，
//! 同時記每份文件命中了幾個詞（AND 用）。前 k 名用 `select_nth_unstable` 選。

use crate::score::{Bm25f, CorpusStats, NUM_FIELDS, Norms, Tf, idf};
use crate::tokenize::{Grams, QPiece, query_cover, query_pieces};

/// 搜尋需要的索引操作。文件編號是 0..doc_slots()，可能有已刪除的。
pub trait IndexRead {
    /// 有效文件的統計（算 avglen 和 idf 用）。
    fn stats(&self) -> CorpusStats;
    /// 文件編號的範圍。
    fn doc_slots(&self) -> u32;
    fn norms(&self, doc: u32) -> Norms;
    fn is_live(&self, _doc: u32) -> bool {
        true
    }
    /// 逐一回呼一個詞的 postings（含已刪除文件，呼叫端自己過濾）。
    fn for_each_posting(&self, term: &str, f: &mut dyn FnMut(u32, &Tf));
    /// 一個詞在一份文件裡的位置（遞增）。
    fn positions(&self, term: &str, doc: u32, out: &mut Vec<u32>);
    /// 不分詞文字的 n 字切法。
    fn grams(&self) -> Grams;
    /// 所有以 `prefix` 開頭的詞（依字典順序，不重複）。
    fn prefix_terms(&self, prefix: &str, out: &mut Vec<String>);
    /// 所有以 `prefix` 開頭的詞的 postings（同一份文件可能出現多次）。
    fn for_each_prefix_posting(&self, prefix: &str, f: &mut dyn FnMut(u32, &Tf)) {
        let mut v = Vec::new();
        self.prefix_terms(prefix, &mut v);
        for t in &v {
            self.for_each_posting(t, f);
        }
    }

    /// 文件裡有沒有這個片語：每個 (詞, 相對位置) 都要出現在「起點 + 相對位置」。
    fn has_phrase(&self, phrase: &[(String, u32)], doc: u32) -> bool {
        if phrase.is_empty() {
            return true;
        }
        let mut lists: Vec<Vec<u32>> = Vec::with_capacity(phrase.len());
        for (t, _) in phrase {
            let mut v = Vec::new();
            self.positions(t, doc, &mut v);
            if v.is_empty() {
                return false;
            }
            lists.push(v);
        }
        phrase_in_lists(phrase, &lists)
    }
}

/// `lists[i]` 是 `phrase[i]` 的位置；找一個起點讓每個詞都在對的位置。
pub fn phrase_in_lists(phrase: &[(String, u32)], lists: &[Vec<u32>]) -> bool {
    let (_, r0) = phrase[0];
    'outer: for &p in &lists[0] {
        if p < r0 {
            continue;
        }
        let start = p - r0;
        for (i, (_, r)) in phrase.iter().enumerate().skip(1) {
            if lists[i].binary_search(&(start + r)).is_err() {
                continue 'outer;
            }
        }
        return true;
    }
    false
}

/// 一個查詢條件。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Clause {
    /// 一個索引詞
    Term(String),
    /// 所有以它開頭的索引詞合起來當一個詞（雙字索引裡查單字用）
    Prefix(String),
}

impl Clause {
    pub fn text(&self) -> &str {
        match self {
            Clause::Term(t) | Clause::Prefix(t) => t,
        }
    }
}

/// 查詢：條件（排名用）、必須成立的片語、做摘要時要標出來的片段。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    pub clauses: Vec<Clause>,
    pub phrases: Vec<Vec<(String, u32)>>,
    pub pieces: Vec<QPiece>,
}

impl Query {
    /// 一般文字查詢。不分詞文字的一段：一個字用單字（或前綴），
    /// 兩字以上用最少的 n 字詞蓋住，再要求它們在文件裡的位置連在一起。
    pub fn parse(text: &str, grams: Grams) -> Query {
        let pieces = query_pieces(text);
        let mut q = Query::default();
        let add = |q: &mut Query, c: Clause| {
            if !q.clauses.contains(&c) {
                q.clauses.push(c);
            }
        };
        for p in &pieces {
            match p {
                QPiece::Word(w) => add(&mut q, Clause::Term(w.clone())),
                QPiece::Run(units) => {
                    let m = units.len();
                    if m == 1 {
                        let c = if grams == Grams::BiEnd {
                            Clause::Prefix(units[0].clone())
                        } else {
                            Clause::Term(units[0].clone())
                        };
                        add(&mut q, c);
                        continue;
                    }
                    let cover = query_cover(m, grams);
                    let mut phrase = Vec::with_capacity(cover.len());
                    for (i, k) in cover {
                        let g: String = units[i..i + k].concat();
                        add(&mut q, Clause::Term(g.clone()));
                        phrase.push((g, i as u32));
                    }
                    if phrase.len() > 1 {
                        q.phrases.push(phrase);
                    }
                }
            }
        }
        q.pieces = pieces;
        q
    }

    /// 只有詞、沒有片語的查詢。
    pub fn from_terms(terms: &[String]) -> Query {
        Query {
            clauses: terms.iter().map(|t| Clause::Term(t.clone())).collect(),
            phrases: Vec::new(),
            pieces: terms.iter().map(|t| QPiece::Word(t.clone())).collect(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchMode {
    /// 每個詞都要有；一份都沒有時放寬成任一個詞
    #[default]
    Auto,
    And,
    Or,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hit {
    pub doc: u32,
    pub score: f32,
}

#[derive(Debug, Clone, Default)]
pub struct SearchOutput {
    /// 符合的文件數
    pub total: usize,
    /// 有沒有從 AND 放寬成 OR
    pub relaxed: bool,
    /// 依分數排好的結果（已經套用 offset 和 n）
    pub hits: Vec<Hit>,
}

/// 一個查詢條件解出來的 postings（只含有效文件）。
pub struct TermHits {
    pub clause: Clause,
    pub idf: f32,
    pub docs: Vec<u32>,
    pub tfs: Vec<Tf>,
}

/// 解出每個條件的 postings，算 idf（用有效文件的 df）。
/// 前綴條件：把所有符合的詞的詞頻加在一起，當成一個詞。
pub fn collect_terms<I: IndexRead + ?Sized>(idx: &I, clauses: &[Clause]) -> Vec<TermHits> {
    let stats = idx.stats();
    let mut out = Vec::new();
    for c in clauses {
        let mut docs = Vec::new();
        let mut tfs = Vec::new();
        match c {
            Clause::Term(t) => idx.for_each_posting(t, &mut |d, tf| {
                if idx.is_live(d) {
                    docs.push(d);
                    tfs.push(*tf);
                }
            }),
            Clause::Prefix(p) => {
                // 先收 (文件, 詞頻)，排序後把同一份文件的詞頻加起來
                let mut pairs: Vec<(u32, Tf)> = Vec::new();
                idx.for_each_prefix_posting(p, &mut |d, tf| pairs.push((d, *tf)));
                pairs.sort_unstable_by_key(|x| x.0);
                for (d, tf) in pairs {
                    if docs.last() == Some(&d) {
                        let x: &mut Tf = tfs.last_mut().unwrap();
                        for f in 0..NUM_FIELDS {
                            x[f] += tf[f];
                        }
                    } else if idx.is_live(d) {
                        docs.push(d);
                        tfs.push(tf);
                    }
                }
            }
        }
        let i = idf(stats.num_docs, docs.len() as u64);
        out.push(TermHits {
            clause: c.clone(),
            idf: i,
            docs,
            tfs,
        });
    }
    out
}

/// 把分數累加進陣列；回傳每份文件的分數與命中詞數。
pub struct Accum {
    pub score: Vec<f32>,
    pub count: Vec<u16>,
}

pub fn accumulate<I: IndexRead + ?Sized>(idx: &I, th: &[TermHits]) -> Accum {
    let n = idx.doc_slots() as usize;
    let scorer = Bm25f::new(&idx.stats());
    let mut acc = Accum {
        score: vec![0.0; n],
        count: vec![0; n],
    };
    for t in th {
        for (k, &d) in t.docs.iter().enumerate() {
            let s = scorer.score(t.idf, &t.tfs[k], &idx.norms(d));
            acc.score[d as usize] += s;
            acc.count[d as usize] += 1;
        }
    }
    acc
}

/// 從候選文件選出前 `offset + n` 名，排序後切出 `[offset, offset+n)`。
pub fn top_k(mut cands: Vec<Hit>, offset: usize, n: usize) -> Vec<Hit> {
    let k = offset + n;
    let cmp = |a: &Hit, b: &Hit| b.score.total_cmp(&a.score).then(a.doc.cmp(&b.doc));
    if cands.len() > k && k > 0 {
        cands.select_nth_unstable_by(k - 1, cmp);
        cands.truncate(k);
    }
    cands.sort_unstable_by(cmp);
    cands.into_iter().skip(offset).take(n).collect()
}

/// 搜尋一個查詢。AND 時片語也要成立；放寬成 OR 時不看片語。
pub fn search_query<I: IndexRead + ?Sized>(
    idx: &I,
    q: &Query,
    mode: MatchMode,
    offset: usize,
    n: usize,
) -> SearchOutput {
    let th = collect_terms(idx, &q.clauses);
    if th.is_empty() {
        return SearchOutput::default();
    }
    let acc = accumulate(idx, &th);
    let need = th.len() as u16;
    let gather = |need: u16, phrases: bool| -> Vec<Hit> {
        acc.count
            .iter()
            .enumerate()
            .filter(|&(_, &c)| c >= need)
            .filter(|&(d, _)| !phrases || q.phrases.iter().all(|ph| idx.has_phrase(ph, d as u32)))
            .map(|(d, _)| Hit {
                doc: d as u32,
                score: acc.score[d],
            })
            .collect()
    };
    let (cands, relaxed) = match mode {
        MatchMode::Or => (gather(1, false), false),
        MatchMode::And => (gather(need, true), false),
        MatchMode::Auto => {
            let c = gather(need, true);
            if c.is_empty() && (need > 1 || !q.phrases.is_empty()) {
                (gather(1, false), true)
            } else {
                (c, false)
            }
        }
    };
    SearchOutput {
        total: cands.len(),
        relaxed,
        hits: top_k(cands, offset, n),
    }
}

/// 用一串詞搜尋（沒有片語）。
pub fn search_terms<I: IndexRead + ?Sized>(
    idx: &I,
    terms: &[String],
    mode: MatchMode,
    offset: usize,
    n: usize,
) -> SearchOutput {
    search_query(idx, &Query::from_terms(terms), mode, offset, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topk_order() {
        let c = vec![
            Hit { doc: 0, score: 1.0 },
            Hit { doc: 1, score: 3.0 },
            Hit { doc: 2, score: 2.0 },
            Hit { doc: 3, score: 3.0 },
        ];
        let t = top_k(c.clone(), 0, 2);
        assert_eq!(t.iter().map(|h| h.doc).collect::<Vec<_>>(), vec![1, 3]);
        let t = top_k(c, 1, 2);
        assert_eq!(t.iter().map(|h| h.doc).collect::<Vec<_>>(), vec![3, 2]);
    }
}
