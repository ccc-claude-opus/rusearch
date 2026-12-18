//! 分詞：直接掃 UTF-8，不轉成字元陣列。
//!
//! - 英數字（含帶重音的字母等非中日韓文字）連成一個詞，轉小寫。
//! - 中日韓文字：建索引時切成單字加雙字（bigram）；查詢時只用雙字（只有一個字時用單字）。
//! - 其他字元（標點、空白、符號）是分隔。
//!
//! 每個詞有一個「位置」：英數字詞每個加一，中日韓文字每個字加一，雙字和它的第一個字同位置。
//! 片語比對用位置差，所以中英文用同一套規則。

/// 超過這個位元組數的詞（多半是雜訊，例如 base64）略過，但位置照樣前進。
pub const MAX_TOKEN_BYTES: usize = 64;

#[inline]
pub fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x3400..=0x4DBF      // CJK 擴充 A
        | 0x4E00..=0x9FFF    // CJK 統一漢字
        | 0xF900..=0xFAFF    // 相容漢字
        | 0x20000..=0x2FA1F  // 擴充 B 以後
        | 0x3040..=0x309F    // 平假名
        | 0x30A0..=0x30FF    // 片假名
        | 0x31F0..=0x31FF    // 片假名擴充
        | 0x1100..=0x11FF    // 諺文字母
        | 0x3130..=0x318F    // 諺文相容字母
        | 0xAC00..=0xD7AF    // 諺文音節
    )
}

#[inline]
fn is_word_char(c: char) -> bool {
    if c.is_ascii() {
        c.is_ascii_alphanumeric()
    } else {
        c.is_alphanumeric() && !is_cjk(c)
    }
}

/// 一個詞的位置與它在原文中的位元組範圍。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub pos: u32,
    pub start: usize,
    pub end: usize,
}

/// 分詞模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// 建索引：中日韓文字輸出單字和雙字。
    Index,
    /// 查詢：中日韓文字只輸出雙字（只有一個字時輸出單字）。
    Query,
}

/// 逐一回呼每個詞。`tok` 是轉小寫後的詞（借用內部緩衝區），`span` 是位置和原文範圍。
pub fn for_each_token<F: FnMut(&str, Span)>(text: &str, mode: Mode, mut f: F) {
    let bytes = text.as_bytes();
    let mut buf = String::with_capacity(32);
    let mut pos: u32 = 0;
    let mut i = 0;
    let n = bytes.len();
    // 中日韓連續字的緩衝：(開始位元組, 結束位元組)
    let mut cjk: Vec<(usize, usize)> = Vec::new();

    let flush_cjk = |cjk: &mut Vec<(usize, usize)>, pos: &mut u32, f: &mut F| {
        if cjk.is_empty() {
            return;
        }
        let base = *pos;
        match mode {
            Mode::Index => {
                for (k, &(s, e)) in cjk.iter().enumerate() {
                    let p = base + k as u32;
                    f(
                        &text[s..e],
                        Span {
                            pos: p,
                            start: s,
                            end: e,
                        },
                    );
                    if k + 1 < cjk.len() {
                        let e2 = cjk[k + 1].1;
                        f(
                            &text[s..e2],
                            Span {
                                pos: p,
                                start: s,
                                end: e2,
                            },
                        );
                    }
                }
            }
            Mode::Query => {
                if cjk.len() == 1 {
                    let (s, e) = cjk[0];
                    f(
                        &text[s..e],
                        Span {
                            pos: base,
                            start: s,
                            end: e,
                        },
                    );
                } else {
                    for k in 0..cjk.len() - 1 {
                        let (s, _) = cjk[k];
                        let e2 = cjk[k + 1].1;
                        f(
                            &text[s..e2],
                            Span {
                                pos: base + k as u32,
                                start: s,
                                end: e2,
                            },
                        );
                    }
                }
            }
        }
        *pos += cjk.len() as u32;
        cjk.clear();
    };

    while i < n {
        let b = bytes[i];
        if b < 0x80 {
            if b.is_ascii_alphanumeric() {
                flush_cjk(&mut cjk, &mut pos, &mut f);
                // 英數字詞（可能接著非 ASCII 字母，例如 café）
                let start = i;
                let mut all_lower_ascii = true;
                let mut j = i;
                while j < n {
                    let c = bytes[j];
                    if c < 0x80 {
                        if c.is_ascii_alphanumeric() {
                            if c.is_ascii_uppercase() {
                                all_lower_ascii = false;
                            }
                            j += 1;
                        } else {
                            break;
                        }
                    } else {
                        let ch = text[j..].chars().next().unwrap();
                        if is_word_char(ch) {
                            all_lower_ascii = false;
                            j += ch.len_utf8();
                        } else {
                            break;
                        }
                    }
                }
                emit_word(text, start, j, all_lower_ascii, &mut buf, pos, &mut f);
                pos += 1;
                i = j;
            } else {
                flush_cjk(&mut cjk, &mut pos, &mut f);
                i += 1;
            }
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        let len = ch.len_utf8();
        if is_cjk(ch) {
            cjk.push((i, i + len));
            i += len;
        } else if ch.is_alphanumeric() {
            flush_cjk(&mut cjk, &mut pos, &mut f);
            let start = i;
            let mut j = i;
            while j < n {
                let c2 = text[j..].chars().next().unwrap();
                if is_word_char(c2) {
                    j += c2.len_utf8();
                } else {
                    break;
                }
            }
            emit_word(text, start, j, false, &mut buf, pos, &mut f);
            pos += 1;
            i = j;
        } else {
            flush_cjk(&mut cjk, &mut pos, &mut f);
            i += len;
        }
    }
    flush_cjk(&mut cjk, &mut pos, &mut f);
}

#[inline]
fn emit_word<F: FnMut(&str, Span)>(
    text: &str,
    start: usize,
    end: usize,
    lower_ascii: bool,
    buf: &mut String,
    pos: u32,
    f: &mut F,
) {
    if end - start > MAX_TOKEN_BYTES {
        return;
    }
    let span = Span { pos, start, end };
    let w = &text[start..end];
    if lower_ascii {
        f(w, span);
    } else {
        buf.clear();
        for c in w.chars() {
            if c.is_ascii() {
                buf.push(c.to_ascii_lowercase());
            } else {
                buf.extend(c.to_lowercase());
            }
        }
        f(buf, span);
    }
}

/// 建索引模式的詞串列（測試與小工具用；大量資料請用 [`for_each_token`]）。
pub fn tokenize(text: &str) -> Vec<String> {
    let mut v = Vec::new();
    for_each_token(text, Mode::Index, |t, _| v.push(t.to_string()));
    v
}

/// 查詢模式的詞串列。
pub fn tokenize_query(text: &str) -> Vec<String> {
    let mut v = Vec::new();
    for_each_token(text, Mode::Query, |t, _| v.push(t.to_string()));
    v
}

/// 查詢模式的詞與位置（片語用）。
pub fn tokenize_query_pos(text: &str) -> Vec<(String, u32)> {
    let mut v = Vec::new();
    for_each_token(text, Mode::Query, |t, s| v.push((t.to_string(), s.pos)));
    v
}

/// 查詢裡三個字以上的中日韓連續字：它的雙字要在文件裡相鄰出現（當片語），
/// 不然「自然數」會配到「自然」和「然數」分開出現的文件。回傳每段的 (雙字, 相對位置)。
pub fn query_cjk_runs(text: &str) -> Vec<Vec<(String, u32)>> {
    let mut runs: Vec<Vec<(String, u32)>> = Vec::new();
    let mut cur: Vec<(String, u32)> = Vec::new();
    let mut last_pos: Option<u32> = None;
    for_each_token(text, Mode::Query, |t, s| {
        let is_bigram = t.chars().count() == 2 && t.chars().all(is_cjk);
        if is_bigram && last_pos == Some(s.pos.wrapping_sub(1)) && !cur.is_empty() {
            cur.push((t.to_string(), s.pos));
        } else {
            if cur.len() >= 2 {
                runs.push(std::mem::take(&mut cur));
            }
            cur.clear();
            if is_bigram {
                cur.push((t.to_string(), s.pos));
            }
        }
        last_pos = if is_bigram { Some(s.pos) } else { None };
    });
    if cur.len() >= 2 {
        runs.push(cur);
    }
    for r in &mut runs {
        let base = r[0].1;
        for x in r.iter_mut() {
            x.1 -= base;
        }
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_words() {
        assert_eq!(
            tokenize("Hello, World! Nat.add_comm"),
            vec!["hello", "world", "nat", "add", "comm"]
        );
    }

    #[test]
    fn accents() {
        assert_eq!(tokenize("Café Ünïcode"), vec!["café", "ünïcode"]);
    }

    #[test]
    fn cjk_index() {
        assert_eq!(
            tokenize("證明自然數"),
            vec!["證", "證明", "明", "明自", "自", "自然", "然", "然數", "數"]
        );
    }

    #[test]
    fn cjk_query() {
        assert_eq!(tokenize_query("自然數"), vec!["自然", "然數"]);
        assert_eq!(tokenize_query("數"), vec!["數"]);
    }

    #[test]
    fn mixed() {
        assert_eq!(tokenize("Lean證明"), vec!["lean", "證", "證明", "明"]);
        assert_eq!(
            tokenize_query("用Lean 4證明"),
            vec!["用", "lean", "4", "證明"]
        );
    }

    #[test]
    fn positions() {
        let mut v = Vec::new();
        for_each_token("ab 搜尋引擎 cd", Mode::Index, |t, s| {
            v.push((t.to_string(), s.pos))
        });
        assert_eq!(v[0], ("ab".into(), 0));
        assert_eq!(v[1], ("搜".into(), 1));
        assert_eq!(v[2], ("搜尋".into(), 1));
        assert_eq!(v.last().unwrap(), &("cd".to_string(), 5));
        let q = tokenize_query_pos("搜尋引擎");
        assert_eq!(
            q,
            vec![("搜尋".into(), 0), ("尋引".into(), 1), ("引擎".into(), 2)]
        );
    }

    #[test]
    fn spans() {
        let text = "Lean 定理";
        let mut v = Vec::new();
        for_each_token(text, Mode::Index, |t, s| {
            v.push((t.to_string(), &text[s.start..s.end]))
        });
        assert_eq!(v[0], ("lean".to_string(), "Lean"));
        assert_eq!(v[2], ("定理".to_string(), "定理"));
    }

    #[test]
    fn cjk_runs() {
        assert!(query_cjk_runs("自然").is_empty());
        assert_eq!(
            query_cjk_runs("自然數"),
            vec![vec![("自然".to_string(), 0), ("然數".to_string(), 1)]]
        );
        let r = query_cjk_runs("lean 搜尋引擎 和 定理證明器");
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].len(), 3);
        assert_eq!(r[1][3], ("明器".to_string(), 3));
    }

    #[test]
    fn long_token_skipped() {
        let long = "a".repeat(100);
        assert_eq!(tokenize(&format!("x {long} y")), vec!["x", "y"]);
        let mut v = Vec::new();
        for_each_token(&format!("x {long} y"), Mode::Index, |_, s| v.push(s.pos));
        assert_eq!(v, vec![0, 2]);
    }
}
