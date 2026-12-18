//! 分詞：依 Unicode 文字系統（script）分兩種處理。
//!
//! - **用空白分詞的文字**（拉丁、希臘、西里爾、阿拉伯、希伯來、天城文、泰米爾……）：
//!   字母、數字和後面的組合記號連成一個「詞」。
//! - **不用空白分詞的文字**（漢字、平假名、片假名、注音、諺文、泰、寮、高棉、緬甸、
//!   傣、爪哇、峇里、布吉、彝）：不分詞，每個字（基本字加上後面的組合記號）是一個「單位」，
//!   連續的單位組成一段（run），依 [`Grams`] 切成 n 字詞（n-gram）建索引。
//!   日文的漢字和假名算同一段，所以「東京タワー」是一段。
//! - 其他字元（標點、空白、符號）是分隔。
//!
//! 正規化：NFKC（全形英數字變半形、半形片假名變全形、相容漢字變統一漢字）、
//! 轉小寫，再加上 `ß→ss`、`ς→σ`，並去掉零寬連接字元、軟連字號、阿拉伯延長線和異體字選擇器。
//! 重音、聲調等組合記號保留（越南文、法文的重音有意義）。
//!
//! 位置：每個詞加一，每個單位加一，一段不分詞文字結束後再空一個位置；
//! n 字詞和它的第一個字同位置。片語比對靠位置差，所以各種文字用同一套規則。

use serde::{Deserialize, Serialize};
use unicode_normalization::char::is_combining_mark;
use unicode_normalization::{IsNormalized, UnicodeNormalization, is_nfkc_quick};
use unicode_script::{Script, UnicodeScript};

/// 超過這個位元組數的詞（多半是雜訊，例如 base64）略過，但位置照樣前進。
pub const MAX_TOKEN_BYTES: usize = 64;

/// 不用空白分詞的文字怎麼切 n 字詞。存在每個分段的 meta.json，查詢用同一種切法。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Grams {
    /// 只建單字；兩字以上靠位置比對。
    Uni,
    /// 單字和雙字。
    UniBi,
    /// 雙字，加上每段最後一個字的單字。單字查詢用前綴展開（「數」= 「數*」）。
    #[default]
    BiEnd,
    /// 單字、雙字、三字。
    UniBiTri,
}

impl Grams {
    pub fn parse(s: &str) -> Option<Grams> {
        Some(match s {
            "uni" | "1" => Grams::Uni,
            "unibi" | "1+2" => Grams::UniBi,
            "biend" | "2" => Grams::BiEnd,
            "unibitri" | "1+2+3" => Grams::UniBiTri,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Grams::Uni => "uni",
            Grams::UniBi => "unibi",
            Grams::BiEnd => "biend",
            Grams::UniBiTri => "unibitri",
        }
    }

    pub const ALL: [Grams; 4] = [Grams::Uni, Grams::UniBi, Grams::BiEnd, Grams::UniBiTri];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Class {
    Sep,
    Word,
    /// 不分詞文字；數字是文字群組
    Gram(u8),
    /// 接在前一個字後面（組合記號、零寬連接字元、諺文中聲與終聲字母、半形濁音記號）
    Attach,
}

#[inline]
fn classify(c: char) -> Class {
    if c.is_ascii() {
        return if c.is_ascii_alphanumeric() {
            Class::Word
        } else {
            Class::Sep
        };
    }
    let u = c as u32;
    if is_combining_mark(c)
        || matches!(u, 0x200C | 0x200D | 0x00AD | 0xFF9E | 0xFF9F | 0x1160..=0x11FF | 0xD7B0..=0xD7FF)
    {
        return Class::Attach;
    }
    if u == 0x30FC || u == 0xFF70 {
        return Class::Gram(1); // 長音記號「ー」
    }
    if !c.is_alphanumeric() {
        return Class::Sep;
    }
    match c.script() {
        Script::Han | Script::Hiragana | Script::Katakana | Script::Bopomofo => Class::Gram(1),
        Script::Hangul => Class::Gram(2),
        Script::Thai => Class::Gram(3),
        Script::Lao => Class::Gram(4),
        Script::Khmer => Class::Gram(5),
        Script::Myanmar => Class::Gram(6),
        Script::Tai_Tham => Class::Gram(7),
        Script::Tai_Le => Class::Gram(8),
        Script::New_Tai_Lue => Class::Gram(9),
        Script::Tai_Viet => Class::Gram(10),
        Script::Javanese => Class::Gram(11),
        Script::Balinese => Class::Gram(12),
        Script::Buginese => Class::Gram(13),
        Script::Yi => Class::Gram(14),
        _ => Class::Word,
    }
}

/// 這個字是不是「不用空白分詞」的文字（中日韓泰等）。
pub fn is_gram_char(c: char) -> bool {
    matches!(classify(c), Class::Gram(_))
}

/// 正規化一段文字，接在 `out` 後面。
pub fn normalize_into(s: &str, out: &mut String) {
    if s.is_ascii() {
        out.extend(s.bytes().map(|b| b.to_ascii_lowercase() as char));
        return;
    }
    let mut push = |c: char| match c {
        '\u{200C}' | '\u{200D}' | '\u{00AD}' | '\u{0640}' => {}
        '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}' => {} // 異體字選擇器
        'ß' | 'ẞ' => out.push_str("ss"),
        'ς' => out.push('σ'),
        c if c.is_ascii() => out.push(c.to_ascii_lowercase()),
        c => {
            for l in c.to_lowercase() {
                out.push(if l == 'ς' { 'σ' } else { l });
            }
        }
    };
    if is_nfkc_quick(s.chars()) == IsNormalized::Yes {
        s.chars().for_each(&mut push);
    } else {
        s.nfkc().for_each(&mut push);
    }
}

pub fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    normalize_into(s, &mut out);
    out
}

/// 一個詞（或 n 字詞）的位置與它在原文中的位元組範圍。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Span {
    pub pos: u32,
    pub start: usize,
    pub end: usize,
}

/// 不分詞文字的一個單位：原文範圍 `start..end`，正規化後在 `norm` 裡的範圍 `ns..ne`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unit {
    pub start: usize,
    pub end: usize,
    pub ns: usize,
    pub ne: usize,
}

/// 分詞的基本片段。
pub enum Piece<'a> {
    /// 一個詞（已正規化）
    Word { term: &'a str, span: Span },
    /// 一段連續的單位；第 i 個單位的位置是 `base + i`
    Run {
        units: &'a [Unit],
        norm: &'a str,
        base: u32,
    },
}

/// 逐一回呼每個片段。太長的詞略過，但位置照樣前進。
#[allow(unused_assignments)]
pub fn for_each_piece<F: FnMut(Piece<'_>)>(text: &str, mut f: F) {
    let bytes = text.as_bytes();
    let n = bytes.len();
    let mut word = String::with_capacity(32);
    let mut units: Vec<Unit> = Vec::new();
    let mut norm = String::new();
    let mut group = 0u8;
    let mut pos: u32 = 0;
    let mut i = 0;

    macro_rules! flush_run {
        () => {
            if !units.is_empty() {
                f(Piece::Run {
                    units: &units,
                    norm: &norm,
                    base: pos,
                });
                // 段與段之間空一個位置，片語不會跨過標點
                pos += units.len() as u32 + 1;
                units.clear();
                norm.clear();
            }
        };
    }

    while i < n {
        // ASCII 快速路徑
        let b = bytes[i];
        let (c, len) = if b < 0x80 {
            (b as char, 1)
        } else {
            let c = text[i..].chars().next().unwrap();
            (c, c.len_utf8())
        };
        match classify(c) {
            Class::Sep | Class::Attach => {
                // 開頭沒有東西可接的組合記號當分隔
                flush_run!();
                i += len;
            }
            Class::Word => {
                flush_run!();
                let start = i;
                let mut j = i + len;
                let mut ascii = b < 0x80;
                while j < n {
                    let b2 = bytes[j];
                    if b2 < 0x80 {
                        if b2.is_ascii_alphanumeric() {
                            j += 1;
                            continue;
                        }
                        break;
                    }
                    let c2 = text[j..].chars().next().unwrap();
                    match classify(c2) {
                        Class::Word | Class::Attach => {
                            ascii = false;
                            j += c2.len_utf8();
                        }
                        _ => break,
                    }
                }
                let w = &text[start..j];
                word.clear();
                if ascii {
                    word.extend(w.bytes().map(|b| b.to_ascii_lowercase() as char));
                } else {
                    normalize_into(w, &mut word);
                }
                if !word.is_empty() && word.len() <= MAX_TOKEN_BYTES {
                    f(Piece::Word {
                        term: &word,
                        span: Span {
                            pos,
                            start,
                            end: j,
                        },
                    });
                }
                pos += 1;
                i = j;
            }
            Class::Gram(g) => {
                if g != group {
                    flush_run!();
                    group = g;
                }
                let start = i;
                let mut j = i + len;
                while j < n && bytes[j] >= 0x80 {
                    let c2 = text[j..].chars().next().unwrap();
                    if classify(c2) == Class::Attach {
                        j += c2.len_utf8();
                    } else {
                        break;
                    }
                }
                let ns = norm.len();
                if g == 1 && j > start + len {
                    // 漢字、假名後面的組合記號多半是雜訊，只留假名的濁音、半濁音記號
                    let mut tmp = String::with_capacity(j - start);
                    tmp.push(c);
                    tmp.extend(text[start + len..j].chars().filter(|&m| {
                        matches!(m, '\u{3099}' | '\u{309A}' | '\u{FF9E}' | '\u{FF9F}')
                    }));
                    normalize_into(&tmp, &mut norm);
                } else {
                    normalize_into(&text[start..j], &mut norm);
                }
                units.push(Unit {
                    start,
                    end: j,
                    ns,
                    ne: norm.len(),
                });
                i = j;
            }
        }
    }
    flush_run!();
}

/// 一段單位的第 `i..i+k` 個合成一個 n 字詞。
#[inline]
fn gram<'a>(units: &[Unit], norm: &'a str, i: usize, k: usize) -> (&'a str, usize, usize) {
    let a = &units[i];
    let b = &units[i + k - 1];
    (&norm[a.ns..b.ne], a.start, b.end)
}

/// 建索引用：逐一回呼每個詞與 n 字詞。
pub fn for_each_token<F: FnMut(&str, Span)>(text: &str, grams: Grams, mut f: F) {
    for_each_piece(text, |p| match p {
        Piece::Word { term, span } => f(term, span),
        Piece::Run { units, norm, base } => {
            let m = units.len();
            let mut emit = |i: usize, k: usize| {
                let (t, start, end) = gram(units, norm, i, k);
                if t.len() <= MAX_TOKEN_BYTES {
                    f(
                        t,
                        Span {
                            pos: base + i as u32,
                            start,
                            end,
                        },
                    );
                }
            };
            for i in 0..m {
                match grams {
                    Grams::Uni => emit(i, 1),
                    Grams::UniBi => {
                        emit(i, 1);
                        if i + 1 < m {
                            emit(i, 2);
                        }
                    }
                    Grams::BiEnd => {
                        if i + 1 < m {
                            emit(i, 2);
                        } else {
                            emit(i, 1);
                        }
                    }
                    Grams::UniBiTri => {
                        emit(i, 1);
                        if i + 1 < m {
                            emit(i, 2);
                        }
                        if i + 2 < m {
                            emit(i, 3);
                        }
                    }
                }
            }
        }
    });
}

/// 建索引模式的詞串列（測試與小工具用；大量資料請用 [`for_each_token`]）。
pub fn tokenize(text: &str, grams: Grams) -> Vec<String> {
    let mut v = Vec::new();
    for_each_token(text, grams, |t, _| v.push(t.to_string()));
    v
}

/// 查詢的片段：一個詞，或一段不分詞文字的單位（已正規化）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QPiece {
    Word(String),
    Run(Vec<String>),
}

pub fn query_pieces(text: &str) -> Vec<QPiece> {
    let mut v = Vec::new();
    for_each_piece(text, |p| match p {
        Piece::Word { term, .. } => v.push(QPiece::Word(term.to_string())),
        Piece::Run { units, norm, .. } => v.push(QPiece::Run(
            units.iter().map(|u| norm[u.ns..u.ne].to_string()).collect(),
        )),
    });
    v
}

/// 查一段 `m` 個單位要用哪些 n 字詞：回傳 (開始單位, 長度)。
/// 用最少的 n 字詞蓋住整段（最後一個可以和前一個重疊），其他的靠位置比對。
pub fn query_cover(m: usize, grams: Grams) -> Vec<(usize, usize)> {
    let n = match grams {
        Grams::Uni => 1,
        Grams::UniBi | Grams::BiEnd => 2,
        Grams::UniBiTri => 3,
    }
    .min(m);
    if n == 0 {
        return Vec::new();
    }
    let mut v: Vec<(usize, usize)> = (0..m / n).map(|k| (k * n, n)).collect();
    if m % n != 0 {
        v.push((m - n, n));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(s: &str) -> Vec<String> {
        tokenize(s, Grams::UniBi)
    }

    #[test]
    fn ascii_words() {
        assert_eq!(
            tok("Hello, World! Nat.add_comm"),
            vec!["hello", "world", "nat", "add", "comm"]
        );
    }

    #[test]
    fn latin_and_others() {
        assert_eq!(tok("Café Ünïcode"), vec!["café", "ünïcode"]);
        // 組合記號：e + U+0301 經 NFKC 變成 é
        assert_eq!(tok("Cafe\u{301}"), vec!["café"]);
        assert_eq!(tok("STRASSE Straße"), vec!["strasse", "strasse"]);
        assert_eq!(tok("ΟΔΟΣ οδός"), vec!["οδοσ", "οδόσ"]);
        assert_eq!(tok("Москва, Россия"), vec!["москва", "россия"]);
        assert_eq!(tok("مرحبا بالعالم"), vec!["مرحبا", "بالعالم"]);
        assert_eq!(tok("שלום עולם"), vec!["שלום", "עולם"]);
        assert_eq!(tok("नमस्ते दुनिया"), vec!["नमस्ते", "दुनिया"]);
        assert_eq!(tok("Tiếng Việt"), vec!["tiếng", "việt"]);
        // 全形英數字
        assert_eq!(tok("ＡＢＣ１２３"), vec!["abc123"]);
    }

    #[test]
    fn cjk_schemes() {
        assert_eq!(tokenize("自然數", Grams::Uni), vec!["自", "然", "數"]);
        assert_eq!(
            tokenize("自然數", Grams::UniBi),
            vec!["自", "自然", "然", "然數", "數"]
        );
        assert_eq!(tokenize("自然數", Grams::BiEnd), vec!["自然", "然數", "數"]);
        assert_eq!(tokenize("數", Grams::BiEnd), vec!["數"]);
        assert_eq!(
            tokenize("自然數", Grams::UniBiTri),
            vec!["自", "自然", "自然數", "然", "然數", "數"]
        );
    }

    #[test]
    fn japanese_korean_thai() {
        // 漢字和假名是同一段；半形片假名正規化成全形
        assert_eq!(
            tokenize("東京ﾀﾜｰ", Grams::BiEnd),
            vec!["東京", "京タ", "タワ", "ワー", "ー"]
        );
        assert_eq!(tokenize("ｶﾞ", Grams::Uni), vec!["ガ"]);
        // 異體字選擇器不影響比對
        assert_eq!(tokenize("葛\u{E0100}城", Grams::Uni), vec!["葛", "城"]);
        assert_eq!(tokenize("很\u{F35}凉", Grams::Uni), vec!["很", "凉"]);
        assert_eq!(tokenize("か\u{3099}", Grams::Uni), vec!["が"]);
        assert_eq!(tokenize("한국어 검색", Grams::BiEnd), vec!["한국", "국어", "어", "검색", "색"]);
        // 泰文：母音記號接在子音後面
        assert_eq!(tokenize("กิน", Grams::Uni), vec!["กิ", "น"]);
        // 不同文字系統不連在一起
        assert_eq!(tokenize("中ไทย", Grams::Uni), vec!["中", "ไ", "ท", "ย"]);
    }

    #[test]
    fn mixed_and_positions() {
        assert_eq!(tok("Lean證明"), vec!["lean", "證", "證明", "明"]);
        let mut v = Vec::new();
        for_each_token("ab 搜尋引擎 cd", Grams::UniBi, |t, s| {
            v.push((t.to_string(), s.pos))
        });
        assert_eq!(v[0], ("ab".into(), 0));
        assert_eq!(v[1], ("搜".into(), 1));
        assert_eq!(v[2], ("搜尋".into(), 1));
        assert_eq!(v.last().unwrap(), &("cd".to_string(), 6));
    }

    #[test]
    fn spans() {
        let text = "Lean 定理";
        let mut v = Vec::new();
        for_each_token(text, Grams::UniBi, |t, s| {
            v.push((t.to_string(), &text[s.start..s.end]))
        });
        assert_eq!(v[0], ("lean".to_string(), "Lean"));
        assert_eq!(v[2], ("定理".to_string(), "定理"));
    }

    #[test]
    fn pieces_and_cover() {
        assert_eq!(
            query_pieces("用Lean 4證明"),
            vec![
                QPiece::Run(vec!["用".into()]),
                QPiece::Word("lean".into()),
                QPiece::Word("4".into()),
                QPiece::Run(vec!["證".into(), "明".into()]),
            ]
        );
        assert_eq!(query_cover(1, Grams::BiEnd), vec![(0, 1)]);
        assert_eq!(query_cover(2, Grams::BiEnd), vec![(0, 2)]);
        assert_eq!(query_cover(3, Grams::BiEnd), vec![(0, 2), (1, 2)]);
        assert_eq!(query_cover(4, Grams::BiEnd), vec![(0, 2), (2, 2)]);
        assert_eq!(query_cover(5, Grams::BiEnd), vec![(0, 2), (2, 2), (3, 2)]);
        assert_eq!(query_cover(3, Grams::Uni), vec![(0, 1), (1, 1), (2, 1)]);
        assert_eq!(query_cover(2, Grams::UniBiTri), vec![(0, 2)]);
        assert_eq!(query_cover(4, Grams::UniBiTri), vec![(0, 3), (1, 3)]);
    }

    #[test]
    fn long_token_skipped() {
        let long = "a".repeat(100);
        assert_eq!(tok(&format!("x {long} y")), vec!["x", "y"]);
        let mut v = Vec::new();
        for_each_token(&format!("x {long} y"), Grams::UniBi, |_, s| v.push(s.pos));
        assert_eq!(v, vec![0, 2]);
    }
}
