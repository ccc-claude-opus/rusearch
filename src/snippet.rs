//! 搜尋結果摘要：在內文裡找查詢詞最密的一段，命中處用 `【】` 標出。

use crate::tokenize::{Piece, QPiece, for_each_piece};
use std::collections::HashSet;

/// 摘要預設長度（字元數）。
pub const SNIPPET_CHARS: usize = 160;
/// 只看內文前面這麼多位元組。
const SCAN_BYTES: usize = 200_000;

/// 把連續空白合成一個空格。
pub fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut sp = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !sp && !out.is_empty() {
                out.push(' ');
            }
            sp = true;
        } else {
            out.push(c);
            sp = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn cut(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut e = max_bytes;
    while !s.is_char_boundary(e) {
        e -= 1;
    }
    &s[..e]
}

/// 開頭 `n` 個字元，太長時加「…」。
pub fn prefix_chars(s: &str, n: usize) -> String {
    let t = collapse_ws(cut(s, n * 4 + 16));
    match t.char_indices().nth(n) {
        Some((i, _)) => format!("{}…", &t[..i]),
        None => t,
    }
}

/// 文字裡符合查詢片段的地方：(開始位元組, 結束位元組, 片段編號)。
/// 詞要整個相同；不分詞文字的一段要在同一段裡連續出現。
pub fn find_hits(text: &str, pieces: &[QPiece]) -> Vec<(usize, usize, usize)> {
    let words: Vec<(usize, &str)> = pieces
        .iter()
        .enumerate()
        .filter_map(|(i, p)| match p {
            QPiece::Word(w) => Some((i, w.as_str())),
            _ => None,
        })
        .collect();
    let runs: Vec<(usize, &[String])> = pieces
        .iter()
        .enumerate()
        .filter_map(|(i, p)| match p {
            QPiece::Run(u) if !u.is_empty() => Some((i, u.as_slice())),
            _ => None,
        })
        .collect();
    let mut hits = Vec::new();
    if words.is_empty() && runs.is_empty() {
        return hits;
    }
    for_each_piece(text, |p| match p {
        Piece::Word { term, span } => {
            if let Some(&(i, _)) = words.iter().find(|w| w.1 == term) {
                hits.push((span.start, span.end, i));
            }
        }
        Piece::Run { units, norm, .. } => {
            for &(qi, q) in &runs {
                if q.len() > units.len() {
                    continue;
                }
                for s in 0..=units.len() - q.len() {
                    if q
                        .iter()
                        .enumerate()
                        .all(|(k, u)| &norm[units[s + k].ns..units[s + k].ne] == u)
                    {
                        hits.push((units[s].start, units[s + q.len() - 1].end, qi));
                    }
                }
            }
        }
    });
    hits.sort_unstable();
    hits
}

/// 做摘要。`pieces` 是查詢片段（[`crate::tokenize::query_pieces`]）。
pub fn snippet(body: &str, pieces: &[QPiece], max_chars: usize) -> String {
    let text = collapse_ws(cut(body, SCAN_BYTES));
    if text.is_empty() {
        return String::new();
    }
    let hits = find_hits(&text, pieces);
    if hits.is_empty() {
        return prefix_chars(&text, max_chars);
    }
    // 位元組 → 字元位置
    let char_starts: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let total_chars = char_starts.len();
    let to_char = |b: usize| char_starts.partition_point(|&x| x < b);
    let hc: Vec<(usize, usize)> = hits.iter().map(|h| (to_char(h.0), to_char(h.1))).collect();

    // 找一個長度 max_chars 的窗格，包含最多不同的詞，其次最多命中
    let mut best = (0usize, 0usize, 0usize); // (不同詞數, 命中數, 開始字元)
    let mut j = 0;
    for i in 0..hc.len() {
        let start = hc[i].0;
        if j < i {
            j = i;
        }
        while j + 1 < hc.len() && hc[j + 1].1 <= start + max_chars {
            j += 1;
        }
        let distinct: HashSet<usize> = hits[i..=j].iter().map(|h| h.2).collect();
        let cand = (distinct.len(), j - i + 1, start);
        if cand.0 > best.0 || (cand.0 == best.0 && cand.1 > best.1) {
            best = cand;
        }
    }
    // 往前留一點上下文
    let ctx = (max_chars / 6).min(30);
    let mut ws = best.2.saturating_sub(ctx);
    if ws + max_chars > total_chars {
        ws = total_chars.saturating_sub(max_chars);
    }
    // 開頭盡量從詞的邊界開始
    if ws > 0 {
        let first_hit = hc
            .iter()
            .map(|h| h.0)
            .filter(|&s| s >= ws)
            .min()
            .unwrap_or(ws);
        let mut k = ws;
        while k < first_hit && k < ws + 12 {
            if text[char_starts[k]..].starts_with(' ') {
                ws = k + 1;
                break;
            }
            k += 1;
        }
    }
    let we = (ws + max_chars).min(total_chars);

    // 合併重疊的命中範圍（例如中文的單字和雙字）
    let mut marks: Vec<(usize, usize)> = hc
        .iter()
        .copied()
        .filter(|&(s, e)| s >= ws && e <= we)
        .collect();
    marks.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (s, e) in marks {
        if let Some(last) = merged.last_mut() {
            if s <= last.1 {
                last.1 = last.1.max(e);
                continue;
            }
        }
        merged.push((s, e));
    }

    let byte_at = |c: usize| {
        if c >= total_chars {
            text.len()
        } else {
            char_starts[c]
        }
    };
    let mut out = String::with_capacity(max_chars * 4);
    if ws > 0 {
        out.push('…');
    }
    let mut cur = ws;
    for (s, e) in merged {
        out.push_str(&text[byte_at(cur)..byte_at(s)]);
        out.push('【');
        out.push_str(&text[byte_at(s)..byte_at(e)]);
        out.push('】');
        cur = e;
    }
    out.push_str(&text[byte_at(cur)..byte_at(we)]);
    if we < total_chars {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokenize::query_pieces;

    fn sn(body: &str, q: &str, n: usize) -> String {
        snippet(body, &query_pieces(q), n)
    }

    #[test]
    fn highlight() {
        let s = sn("A proof search tactic for Lean 4.", "proof lean", 160);
        assert_eq!(s, "A 【proof】 search tactic for 【Lean】 4.");
    }

    #[test]
    fn cjk_runs() {
        assert_eq!(sn("中文常用雙字切詞", "雙字 字", 160), "中文常用【雙字】切詞");
        assert_eq!(sn("東京タワーに行く", "ﾀﾜｰ", 160), "東京【タワー】に行く");
    }

    #[test]
    fn window() {
        let body = format!("{} needle here {}", "x ".repeat(200), "y ".repeat(200));
        let s = sn(&body, "needle", 40);
        assert!(s.starts_with('…') && s.ends_with('…'));
        assert!(s.contains("【needle】"));
    }

    #[test]
    fn no_hit_prefix() {
        assert_eq!(sn("abc   def", "zzz", 160), "abc def");
        assert_eq!(prefix_chars("一二三四五", 3), "一二三…");
    }
}
