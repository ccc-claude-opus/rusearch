//! 查詢：把使用者輸入切成條件，再轉成 Tantivy 的查詢。
//!
//! 每個詞或不分詞文字的一段是一個條件，條件在標題、標籤、內文三個欄位任一個出現就算（各欄位加權）。
//! 不分詞文字的一段：一個字用前綴（雙字索引裡「數」＝所有以「數」開頭的詞），
//! 兩字以上用最少的 n 字詞蓋住，再用位置要求它們連在一起（片語）。

use crate::schema::{BOOST, Fields};
use crate::tokenize::{Grams, QPiece, query_cover, query_pieces};
use tantivy::Term;
use tantivy::query::{
    BooleanQuery, BoostQuery, Occur, PhraseQuery, Query as TQuery, RegexQuery, TermQuery,
};
use tantivy::schema::{Field, IndexRecordOption};

/// 一個條件在一個欄位裡要找什麼。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Clause {
    /// 一個索引詞
    Term(String),
    /// 所有以它開頭的索引詞（雙字索引裡查單字）
    Prefix(String),
    /// 幾個索引詞，位置要符合（詞, 相對位置）
    Phrase(Vec<(String, usize)>),
}

impl Clause {
    /// 給人看的寫法。
    pub fn show(&self) -> String {
        match self {
            Clause::Term(t) => t.clone(),
            Clause::Prefix(p) => format!("{p}*"),
            Clause::Phrase(v) => {
                let s: Vec<String> = v.iter().map(|(t, p)| format!("{t}@{p}")).collect();
                format!("\"{}\"", s.join(" "))
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MatchMode {
    /// 全部條件都要有；一份都沒有時放寬成任一個
    #[default]
    Auto,
    And,
    Or,
}

/// 解析好的查詢。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    pub clauses: Vec<Clause>,
    /// 做摘要時要標出的片段
    pub pieces: Vec<QPiece>,
}

impl Query {
    pub fn parse(text: &str, grams: Grams) -> Query {
        let pieces = query_pieces(text);
        let mut q = Query::default();
        for p in &pieces {
            let c = match p {
                QPiece::Word(w) => Clause::Term(w.clone()),
                QPiece::Run(units) if units.len() == 1 => {
                    if grams == Grams::BiEnd {
                        Clause::Prefix(units[0].clone())
                    } else {
                        Clause::Term(units[0].clone())
                    }
                }
                QPiece::Run(units) => {
                    let mut v: Vec<(String, usize)> = query_cover(units.len(), grams)
                        .into_iter()
                        .map(|(i, k)| (units[i..i + k].concat(), i))
                        .collect();
                    if v.len() == 1 {
                        Clause::Term(v.pop().unwrap().0)
                    } else {
                        Clause::Phrase(v)
                    }
                }
            };
            if !q.clauses.contains(&c) {
                q.clauses.push(c);
            }
        }
        q.pieces = pieces;
        q
    }

    pub fn is_empty(&self) -> bool {
        self.clauses.is_empty()
    }

    /// 轉成 Tantivy 查詢。`all` 為真時每個條件都要有。
    pub fn to_tantivy(&self, f: &Fields, all: bool) -> Box<dyn TQuery> {
        let occur = if all { Occur::Must } else { Occur::Should };
        let subs = self
            .clauses
            .iter()
            .map(|c| (occur, any_field(f, c)))
            .collect();
        Box::new(BooleanQuery::new(subs))
    }
}

/// 一個條件在三個排名欄位擇一（加權）。
fn any_field(f: &Fields, c: &Clause) -> Box<dyn TQuery> {
    let subs = f
        .ranked()
        .into_iter()
        .zip(BOOST)
        .map(|(field, b)| {
            (
                Occur::Should,
                Box::new(BoostQuery::new(in_field(field, c), b)) as Box<dyn TQuery>,
            )
        })
        .collect();
    Box::new(BooleanQuery::new(subs))
}

fn in_field(field: Field, c: &Clause) -> Box<dyn TQuery> {
    match c {
        Clause::Term(t) => Box::new(TermQuery::new(
            Term::from_field_text(field, t),
            IndexRecordOption::WithFreqs,
        )),
        Clause::Prefix(p) => {
            let pat = format!("{}.*", regex_escape(p));
            match RegexQuery::from_pattern(&pat, field) {
                Ok(q) => Box::new(q),
                Err(_) => Box::new(TermQuery::new(
                    Term::from_field_text(field, p),
                    IndexRecordOption::WithFreqs,
                )),
            }
        }
        Clause::Phrase(v) => Box::new(PhraseQuery::new_with_offset(
            v.iter()
                .map(|(t, p)| (*p, Term::from_field_text(field, t)))
                .collect(),
        )),
    }
}

/// 正規表示式的特殊字元前面加反斜線。
pub fn regex_escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 4);
    for c in s.chars() {
        if "\\.+*?()|[]{}^$#&-~".contains(c) {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(q: &str, g: Grams) -> Vec<String> {
        Query::parse(q, g)
            .clauses
            .iter()
            .map(Clause::show)
            .collect()
    }

    #[test]
    fn clauses() {
        let g = Grams::BiEnd;
        assert_eq!(show("數", g), vec!["數*"]);
        assert_eq!(show("自然", g), vec!["自然"]);
        assert_eq!(show("自然數", g), vec!["\"自然@0 然數@1\""]);
        assert_eq!(show("搜尋引擎", g), vec!["\"搜尋@0 引擎@2\""]);
        assert_eq!(show("Lean 證明 lean", g), vec!["lean", "證明"]);
        assert_eq!(show("數", Grams::UniBi), vec!["數"]);
        assert_eq!(show("自然數", Grams::UniBiTri), vec!["自然數"]);
        assert!(Query::parse("。，！", g).is_empty());
    }

    #[test]
    fn escape() {
        assert_eq!(regex_escape("a.b*"), "a\\.b\\*");
        assert_eq!(regex_escape("數"), "數");
    }
}
