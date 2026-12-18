//! 第二輪排名：讀出前面幾名的文件，片語整段出現、查詢詞靠得近的加分。
//!
//! - 片語：查詢的一般詞照順序連在一起出現（位置規則和建索引一樣） ×1.3。
//! - 詞距：包含每個詞各一次的最短範圍，越短越好，最多 ×1.3（剛好連在一起時）。
//! - 只看標題和內文的前 [`RANK_CHARS`] 個字；沒存內文時看 `meta.description`。

use crate::doc::Doc;
use crate::snippet::prefix_chars;
use crate::tokenize::{Piece, QPiece, for_each_piece};

/// 第二輪最多看幾名。
pub const RERANK: usize = 100;
/// 每份文件看前幾個字。
pub const RANK_CHARS: usize = 5000;
pub const PHRASE_BONUS: f32 = 1.3;
pub const NEAR_BONUS: f32 = 0.3;

/// 文件的單位：位置 → 詞或不分詞文字的一個字。
fn units(text: &str) -> Vec<Option<String>> {
    let mut v: Vec<Option<String>> = Vec::new();
    let mut put = |pos: u32, s: &str| {
        let p = pos as usize;
        if v.len() <= p {
            v.resize(p + 1, None);
        }
        v[p] = Some(s.to_string());
    };
    for_each_piece(text, |p| match p {
        Piece::Word { term, span } => put(span.pos, term),
        Piece::Run { units, norm, base } => {
            for (i, u) in units.iter().enumerate() {
                put(base + i as u32, &norm[u.ns..u.ne]);
            }
        }
    });
    v
}

/// 片段的長度（佔幾個位置）和它後面下一個片段的位置差。
fn piece_len(p: &QPiece) -> (usize, usize) {
    match p {
        QPiece::Word(_) => (1, 1),
        QPiece::Run(us) => (us.len(), us.len() + 1),
    }
}

/// 片段在文件裡出現的開始位置。
fn occurrences(u: &[Option<String>], p: &QPiece) -> Vec<usize> {
    let at = |i: usize, s: &str| u.get(i).and_then(|x| x.as_deref()) == Some(s);
    match p {
        QPiece::Word(w) => (0..u.len()).filter(|&i| at(i, w)).collect(),
        QPiece::Run(us) => (0..u.len())
            .filter(|&i| us.iter().enumerate().all(|(k, s)| at(i + k, s)))
            .collect(),
    }
}

/// 一份文件的加分倍數（≥ 1）。`pieces` 是查詢的一般詞，依查詢順序。
pub fn bonus(d: &Doc, pieces: &[QPiece]) -> f32 {
    let mut ps: Vec<&QPiece> = Vec::new();
    for p in pieces {
        if !ps.contains(&p) {
            ps.push(p);
        }
    }
    if ps.len() < 2 {
        return 1.0;
    }
    let body = if d.body.is_empty() {
        d.meta
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
    } else {
        &d.body
    };
    // 標題和內文分開切，中間空幾個位置，不會連成片語
    let mut u = units(&d.title);
    u.extend(std::iter::repeat_n(None, 4));
    u.extend(units(&prefix_chars(body, RANK_CHARS)));
    let occ: Vec<Vec<usize>> = ps.iter().map(|p| occurrences(&u, p)).collect();
    if occ.iter().any(Vec::is_empty) {
        return 1.0;
    }
    // 片語：照順序一個接一個
    let phrase = occ[0].iter().any(|&start| {
        let mut pos = start;
        for (i, p) in ps.iter().enumerate() {
            if i > 0 && !occ[i].contains(&pos) {
                return false;
            }
            pos += piece_len(p).1;
        }
        true
    });
    // 詞距：包含每個片段各一次的最短範圍
    let mut all: Vec<(usize, usize)> = occ
        .iter()
        .enumerate()
        .flat_map(|(k, v)| v.iter().map(move |&p| (p, k)))
        .collect();
    all.sort_unstable();
    // 照查詢順序連在一起時佔的位置數
    let ideal: usize = ps[..ps.len() - 1]
        .iter()
        .map(|p| piece_len(p).1)
        .sum::<usize>()
        + piece_len(ps[ps.len() - 1]).0;
    let mut best = usize::MAX;
    let mut cnt = vec![0usize; ps.len()];
    let mut have = 0;
    let mut lo = 0;
    for hi in 0..all.len() {
        let (_, k) = all[hi];
        if cnt[k] == 0 {
            have += 1;
        }
        cnt[k] += 1;
        while have == ps.len() {
            let (start, ks) = all[lo];
            let end = (lo..=hi)
                .map(|j| all[j].0 + piece_len(ps[all[j].1]).0)
                .max()
                .unwrap();
            best = best.min(end - start);
            cnt[ks] -= 1;
            if cnt[ks] == 0 {
                have -= 1;
            }
            lo += 1;
        }
    }
    let near = 1.0 + NEAR_BONUS * (ideal as f32 / best.max(1) as f32).min(1.0);
    near * if phrase { PHRASE_BONUS } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenize::query_pieces;

    fn b(title: &str, body: &str, q: &str) -> f32 {
        bonus(&Doc::new("x", "", title, body), &query_pieces(q))
    }

    #[test]
    fn phrase_and_proximity() {
        let q = "proof search";
        let adjacent = b("", "a proof search tool", q);
        let near = b("", "proof by search", q);
        let far = b("", &format!("proof {} search", "x ".repeat(50)), q);
        let reversed = b("", "search proof", q);
        assert!((adjacent - 1.3 * 1.3).abs() < 1e-5, "{adjacent}");
        assert!(near < adjacent && near > far && far > 1.0, "{near} {far}");
        assert!((reversed - 1.3).abs() < 1e-5, "{reversed}");
        assert_eq!(b("", "only proof here", q), 1.0);
        assert_eq!(b("", "proof search", "proof"), 1.0);
        // 中文：一段不分詞文字之後位置多跳一格
        assert!((b("", "全文搜尋 engine 很快", "搜尋 engine") - 1.69).abs() < 1e-5);
        assert!(b("", "搜尋引擎 engine", "搜尋 engine") < 1.69);
        assert!((b("自然數", "", "自然 數") - 1.3).abs() < 1e-5);
        // 標題和內文不會連成片語
        assert!(b("proof", "search", q) < 1.69);
    }
}
