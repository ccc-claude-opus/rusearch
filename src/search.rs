//! 搜尋：對任何實作 [`IndexRead`] 的索引做 BM25F 排名，取前 k 名。
//!
//! 用「一次一個詞」累加：每個詞的 postings 解一次，分數加進稠密的累加陣列，
//! 同時記每份文件命中了幾個詞（AND 用）。前 k 名用 `select_nth_unstable` 選。

use crate::score::{Bm25f, CorpusStats, Norms, Tf, idf};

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

/// 查詢：詞（排名用）加上必須成立的片語。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    pub terms: Vec<String>,
    pub phrases: Vec<Vec<(String, u32)>>,
}

impl Query {
    /// 一般文字查詢：分詞，三個字以上的中文連續字當片語。
    pub fn parse(text: &str) -> Query {
        Query {
            terms: crate::tokenize::tokenize_query(text),
            phrases: crate::tokenize::query_cjk_runs(text),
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

/// 一個查詢詞解出來的 postings（只含有效文件）。
pub struct TermHits {
    pub term: String,
    pub idf: f32,
    pub docs: Vec<u32>,
    pub tfs: Vec<Tf>,
}

/// 解出每個詞的 postings，算 idf（用有效文件的 df）。
pub fn collect_terms<I: IndexRead + ?Sized>(idx: &I, terms: &[String]) -> Vec<TermHits> {
    let stats = idx.stats();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for t in terms {
        if !seen.insert(t.as_str()) {
            continue;
        }
        let mut docs = Vec::new();
        let mut tfs = Vec::new();
        idx.for_each_posting(t, &mut |d, tf| {
            if idx.is_live(d) {
                docs.push(d);
                tfs.push(*tf);
            }
        });
        let i = idf(stats.num_docs, docs.len() as u64);
        out.push(TermHits {
            term: t.clone(),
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
    let th = collect_terms(idx, &q.terms);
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
    let th = collect_terms(idx, terms);
    if th.is_empty() {
        return SearchOutput::default();
    }
    let acc = accumulate(idx, &th);
    let need = th.len() as u16;
    let gather = |need: u16| -> Vec<Hit> {
        acc.count
            .iter()
            .enumerate()
            .filter(|&(_, &c)| c >= need)
            .map(|(d, _)| Hit {
                doc: d as u32,
                score: acc.score[d],
            })
            .collect()
    };
    let (cands, relaxed) = match mode {
        MatchMode::Or => (gather(1), false),
        MatchMode::And => (gather(need), false),
        MatchMode::Auto => {
            let c = gather(need);
            if c.is_empty() && need > 1 {
                (gather(1), true)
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
