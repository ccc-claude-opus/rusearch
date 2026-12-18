//! 查詢：解析查詢語法，再轉成 Tantivy 的查詢。
//!
//! | 寫法 | 意思 |
//! |---|---|
//! | `lean tactic` | 每個詞都要有（找不到時放寬成任一個，見 [`MatchMode`]） |
//! | `tactic OR proof` | 有一個就好（`AND` 可寫可不寫） |
//! | `+word` / `-word` | 一定要有 / 有就不要 |
//! | `"proof assistant"`、`-"a b"` | 片語：要連在一起出現 / 有這個片語就不要 |
//! | `title:sat`、`tag:logic` | 詞要出現在標題 / 有這個標籤 |
//! | `site:github.com` | 網址主機是它或它的子網域 |
//! | `stars:>=100`、`lean:4`、`license:apache*` | `meta` 欄位：數字可用 `> >= < <= =`，字串不分大小寫、可用 `*` `?` |
//!
//! 每個詞或不分詞文字的一段是一個條件，在標題、標籤、內文三個欄位任一個出現就算（各欄位加權）。
//! 不分詞文字的一段：一個字用前綴（雙字索引裡「數」＝所有以「數」開頭的詞），
//! 兩字以上用最少的 n 字詞蓋住，再用位置要求它們連在一起（片語）。

use crate::glob::glob_match;
use crate::schema::{BOOST, Fields};
use crate::tokenize::{Grams, QPiece, normalize, query_cover, query_pieces};
use tantivy::Term;
use tantivy::columnar::DynamicColumn;
use tantivy::query::doc_predicate_query::{DocPredicateQuery, FunctionPredicate};
use tantivy::query::{
    AllQuery, BooleanQuery, BoostQuery, Occur, PhraseQuery, Query as TQuery, RegexQuery, TermQuery,
};
use tantivy::schema::{Field, IndexRecordOption};
use tantivy::{DocId, SegmentReader};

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

/// meta 條件的比較方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// 字串樣式（`*`、`?`，不分大小寫）；數字時要相等
    Glob,
    Eq,
    Gt,
    Ge,
    Lt,
    Le,
}

impl Op {
    fn show(self) -> &'static str {
        match self {
            Op::Glob => ":",
            Op::Eq => ":=",
            Op::Gt => ":>",
            Op::Ge => ":>=",
            Op::Lt => ":<",
            Op::Le => ":<=",
        }
    }
}

/// `key:值` 的 meta 條件。
#[derive(Debug, Clone, PartialEq)]
pub struct MetaCond {
    pub key: String,
    pub op: Op,
    /// 小寫後的值
    pub value: String,
    pub num: Option<f64>,
    /// 原來的寫法（索引裡沒有這個欄位時當一般的詞）
    pub raw: String,
}

impl MetaCond {
    fn cmp_num(&self, x: f64) -> bool {
        let Some(n) = self.num else {
            return false;
        };
        match self.op {
            Op::Glob | Op::Eq => x == n,
            Op::Gt => x > n,
            Op::Ge => x >= n,
            Op::Lt => x < n,
            Op::Le => x <= n,
        }
    }

    /// 字串值（已小寫）是否符合。
    pub fn matches_str(&self, s: &str) -> bool {
        match self.op {
            Op::Glob => {
                glob_match(&self.value, s) || s.parse::<f64>().is_ok_and(|x| self.cmp_num(x))
            }
            Op::Eq => s == self.value || s.parse::<f64>().is_ok_and(|x| self.cmp_num(x)),
            _ => s.parse::<f64>().is_ok_and(|x| self.cmp_num(x)),
        }
    }

    fn matches_bool(&self, b: bool) -> bool {
        matches!(self.op, Op::Glob | Op::Eq) && self.value == if b { "true" } else { "false" }
    }
}

/// 查詢裡的一個項目。
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    /// 在標題、標籤、內文任一個出現
    Text(Clause),
    /// 在標題出現
    Title(Clause),
    /// 有這個標籤（正規化後相同）
    Tag(String),
    /// 網址主機是它或它的子網域
    Site(String),
    Meta(MetaCond),
}

impl Item {
    pub fn show(&self) -> String {
        match self {
            Item::Text(c) => c.show(),
            Item::Title(c) => format!("title:{}", c.show()),
            Item::Tag(t) => format!("tag:{t}"),
            Item::Site(s) => format!("site:{s}"),
            Item::Meta(m) => format!("{}{}{}", m.key, m.op.show(), m.value),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Occ {
    /// 一般的詞：全部都要（找不到時可以放寬）
    Default,
    /// `+`：一定要
    Must,
    /// `-`：不要
    Not,
}

/// 一組條件：幾個選項（`OR`）擇一，每個選項裡的項目都要有。
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub occ: Occ,
    pub alts: Vec<Vec<Item>>,
}

impl Group {
    pub fn show(&self) -> String {
        let alt = |a: &Vec<Item>| {
            let v: Vec<String> = a.iter().map(Item::show).collect();
            if v.len() > 1 {
                format!("({})", v.join(" "))
            } else {
                v.join(" ")
            }
        };
        let body = if self.alts.len() > 1 {
            let v: Vec<String> = self.alts.iter().map(alt).collect();
            format!("({})", v.join(" | "))
        } else {
            alt(&self.alts[0])
        };
        match self.occ {
            Occ::Default => body,
            Occ::Must => format!("+{body}"),
            Occ::Not => format!("-{body}"),
        }
    }

    fn items(&self) -> impl Iterator<Item = &Item> {
        self.alts.iter().flatten()
    }
}

/// 解析好的查詢。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Query {
    pub groups: Vec<Group>,
    /// 做摘要和排名時要找的片段（要有的詞）
    pub pieces: Vec<QPiece>,
    /// 一般的詞的片段，依查詢順序（片語加分用）
    pub default_pieces: Vec<QPiece>,
}

/// 詞法單位。
#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Or,
    Term {
        sign: Option<char>,
        key: Option<String>,
        value: String,
        quoted: bool,
        /// 去掉正負號的原文
        raw: String,
    },
}

fn closer(c: char) -> Option<char> {
    match c {
        '"' => Some('"'),
        '“' => Some('”'),
        '「' => Some('」'),
        '『' => Some('』'),
        _ => None,
    }
}

fn is_key(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn lex(text: &str) -> Vec<Tok> {
    let cs: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        if cs[i].is_whitespace() {
            i += 1;
            continue;
        }
        let mut sign = None;
        if (cs[i] == '+' || cs[i] == '-') && cs.get(i + 1).is_some_and(|c| !c.is_whitespace()) {
            sign = Some(cs[i]);
            i += 1;
        }
        let start = i;
        let read_quoted = |i: &mut usize, close: char| -> String {
            let s = *i;
            while *i < cs.len() && cs[*i] != close {
                *i += 1;
            }
            let v: String = cs[s..*i].iter().collect();
            *i += 1; // 跳過結尾引號（沒有也沒關係）
            v
        };
        if let Some(close) = closer(cs[i]) {
            i += 1;
            let v = read_quoted(&mut i, close);
            let raw: String = cs[start..i.min(cs.len())].iter().collect();
            out.push(Tok::Term {
                sign,
                key: None,
                value: v,
                quoted: true,
                raw,
            });
            continue;
        }
        if sign.is_none() && cs[i] == '|' {
            // `a|b`、`a || b`：直線本身就是 OR
            while i < cs.len() && cs[i] == '|' {
                i += 1;
            }
            out.push(Tok::Or);
            continue;
        }
        let mut key = None;
        let mut value_start = start;
        let mut quoted = None;
        while i < cs.len() && !cs[i].is_whitespace() && (cs[i] != '|' || i == start) {
            if cs[i] == ':' && key.is_none() {
                let k: String = cs[start..i].iter().collect();
                if is_key(&k) && i + 1 < cs.len() && !cs[i + 1].is_whitespace() {
                    key = Some(k);
                    value_start = i + 1;
                    if let Some(close) = closer(cs[i + 1]) {
                        i += 2;
                        quoted = Some(read_quoted(&mut i, close));
                        break;
                    }
                }
            }
            i += 1;
        }
        let end = i.min(cs.len());
        let raw: String = cs[start..end].iter().collect();
        let value: String = match &quoted {
            Some(q) => q.clone(),
            None => cs[value_start.min(end)..end].iter().collect(),
        };
        // `https://…` 之類不是欄位
        let key = key.filter(|_| quoted.is_some() || !value.starts_with('/'));
        let value = if key.is_some() { value } else { raw.clone() };
        if sign.is_none() && key.is_none() && quoted.is_none() {
            match raw.as_str() {
                "OR" | "|" | "||" => {
                    out.push(Tok::Or);
                    continue;
                }
                "AND" | "&&" => continue,
                _ => {}
            }
        }
        out.push(Tok::Term {
            sign,
            key,
            value,
            quoted: quoted.is_some(),
            raw,
        });
    }
    out
}

/// 一個片段變成條件。
fn piece_clause(p: &QPiece, grams: Grams) -> Clause {
    match p {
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
    }
}

/// 幾個片段當一個片語：位置要和建索引時一樣（不分詞文字一段之後多跳一格）。
fn phrase_clause(pieces: &[QPiece], grams: Grams) -> Option<Clause> {
    match pieces {
        [] => None,
        [p] => Some(piece_clause(p, grams)),
        _ => {
            let mut v = Vec::new();
            let mut pos = 0;
            for p in pieces {
                match p {
                    QPiece::Word(w) => {
                        v.push((w.clone(), pos));
                        pos += 1;
                    }
                    QPiece::Run(units) => {
                        for (i, k) in query_cover(units.len(), grams) {
                            v.push((units[i..i + k].concat(), pos + i));
                        }
                        pos += units.len() + 1;
                    }
                }
            }
            Some(Clause::Phrase(v))
        }
    }
}

impl Query {
    pub fn parse(text: &str, grams: Grams) -> Query {
        let mut q = Query::default();
        let toks = lex(text);
        let mut pending_or = false;
        for t in toks {
            let Tok::Term {
                sign,
                key,
                value,
                quoted,
                raw,
            } = t
            else {
                pending_or = !q.groups.is_empty();
                continue;
            };
            let occ = match sign {
                Some('+') => Occ::Must,
                Some('-') => Occ::Not,
                _ => Occ::Default,
            };
            let positive = occ != Occ::Not;
            let mut items = Vec::new();
            let add_pieces = |q: &mut Query, ps: &[QPiece], default: bool| {
                if positive {
                    q.pieces.extend(ps.iter().cloned());
                    if default {
                        q.default_pieces.extend(ps.iter().cloned());
                    }
                }
            };
            match key.as_deref().map(str::to_ascii_lowercase).as_deref() {
                Some("title") => {
                    let ps = query_pieces(&value);
                    add_pieces(&mut q, &ps, false);
                    items.extend(phrase_clause(&ps, grams).map(Item::Title));
                }
                Some("tag") => {
                    let t = normalize(&value).trim().to_string();
                    if !t.is_empty() {
                        items.push(Item::Tag(t));
                    }
                }
                Some("site") => {
                    let s = value.trim().to_lowercase();
                    let s = s.strip_prefix("www.").unwrap_or(&s).trim_end_matches('/');
                    if !s.is_empty() {
                        items.push(Item::Site(s.to_string()));
                    }
                }
                Some(_) => {
                    let k = key.unwrap();
                    let v = value.trim();
                    let (op, rest) = [
                        (">=", Op::Ge),
                        ("<=", Op::Le),
                        (">", Op::Gt),
                        ("<", Op::Lt),
                        ("=", Op::Eq),
                    ]
                    .iter()
                    .find_map(|(p, op)| v.strip_prefix(p).map(|r| (*op, r)))
                    .unwrap_or((Op::Glob, v));
                    let rest = rest.trim().to_lowercase();
                    items.push(Item::Meta(MetaCond {
                        key: k,
                        op,
                        num: rest.parse().ok(),
                        value: rest,
                        raw: raw.clone(),
                    }));
                }
                None => {
                    let ps = query_pieces(&value);
                    if quoted || occ == Occ::Not {
                        add_pieces(&mut q, &ps, false);
                        items.extend(phrase_clause(&ps, grams).map(Item::Text));
                    } else {
                        add_pieces(&mut q, &ps, occ == Occ::Default);
                        items.extend(ps.iter().map(|p| Item::Text(piece_clause(p, grams))));
                    }
                }
            }
            if items.is_empty() {
                continue;
            }
            if pending_or {
                let g = q.groups.last_mut().unwrap();
                g.alts.push(items);
                pending_or = false;
            } else {
                q.groups.push(Group {
                    occ,
                    alts: vec![items],
                });
            }
        }
        q.split_defaults();
        q
    }

    /// 一個沒有 OR 的一般詞切出好幾段（如 `lean4-proof`）：每段各自是一個條件。重複的去掉。
    fn split_defaults(&mut self) {
        let mut groups: Vec<Group> = Vec::new();
        for g in self.groups.drain(..) {
            if g.occ == Occ::Default && g.alts.len() == 1 && g.alts[0].len() > 1 {
                for it in g.alts.into_iter().next().unwrap() {
                    let g1 = Group {
                        occ: Occ::Default,
                        alts: vec![vec![it]],
                    };
                    if !groups.contains(&g1) {
                        groups.push(g1);
                    }
                }
            } else if !groups.contains(&g) {
                groups.push(g);
            }
        }
        self.groups = groups;
    }

    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// 一般的詞有幾組（多於一組時才能放寬）。
    pub fn default_groups(&self) -> usize {
        self.groups.iter().filter(|g| g.occ == Occ::Default).count()
    }

    /// 給人看的寫法。
    pub fn show(&self) -> String {
        let v: Vec<String> = self.groups.iter().map(Group::show).collect();
        v.join(" ")
    }

    /// 用到的 meta 欄位名稱。
    pub fn meta_keys(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for g in &self.groups {
            for it in g.items() {
                if let Item::Meta(m) = it
                    && !v.contains(&m.key)
                {
                    v.push(m.key.clone());
                }
            }
        }
        v
    }

    /// 索引裡沒有的 meta 欄位（`known` 回答有沒有）當一般的詞。
    pub fn resolve_meta(&mut self, grams: Grams, known: impl Fn(&str) -> bool) {
        for g in &mut self.groups {
            let mut extra_pieces = Vec::new();
            for alt in &mut g.alts {
                let mut out = Vec::new();
                for it in alt.drain(..) {
                    match it {
                        Item::Meta(m) if !known(&m.key) => {
                            let ps = query_pieces(&m.raw);
                            if g.occ == Occ::Not {
                                out.extend(phrase_clause(&ps, grams).map(Item::Text));
                            } else {
                                out.extend(ps.iter().map(|p| Item::Text(piece_clause(p, grams))));
                                extra_pieces.extend(ps);
                            }
                        }
                        it => out.push(it),
                    }
                }
                *alt = out;
            }
            g.alts.retain(|a| !a.is_empty());
            self.pieces.extend(extra_pieces.iter().cloned());
            if g.occ == Occ::Default {
                self.default_pieces.extend(extra_pieces);
            }
        }
        self.groups.retain(|g| !g.alts.is_empty());
        self.split_defaults();
    }

    /// 轉成 Tantivy 查詢。`all` 為真時每個一般的詞都要有，否則有一個就好。
    pub fn to_tantivy(&self, f: &Fields, all: bool) -> Box<dyn TQuery> {
        let mut subs: Vec<(Occur, Box<dyn TQuery>)> = Vec::new();
        let mut defaults = Vec::new();
        let mut scoring = false;
        for g in &self.groups {
            let gq = group_query(f, g);
            match g.occ {
                Occ::Default => {
                    scoring |= g.items().any(scores);
                    defaults.push(gq);
                }
                Occ::Must => {
                    scoring |= g.items().any(scores);
                    subs.push((Occur::Must, gq));
                }
                Occ::Not => subs.push((Occur::MustNot, gq)),
            }
        }
        if all {
            subs.extend(defaults.into_iter().map(|q| (Occur::Must, q)));
        } else if !defaults.is_empty() {
            let any = defaults.into_iter().map(|q| (Occur::Should, q)).collect();
            subs.push((Occur::Must, Box::new(BooleanQuery::new(any))));
        }
        // 只有條件、沒有計分的詞：每份文件同分（給 --boost 排序）
        if !scoring {
            subs.push((Occur::Must, Box::new(AllQuery)));
        }
        Box::new(BooleanQuery::new(subs))
    }
}

/// 會計分的項目（meta、site 條件只篩選）。
fn scores(it: &Item) -> bool {
    matches!(it, Item::Text(_) | Item::Title(_) | Item::Tag(_))
}

fn group_query(f: &Fields, g: &Group) -> Box<dyn TQuery> {
    let mut alts: Vec<Box<dyn TQuery>> = g
        .alts
        .iter()
        .map(|a| {
            let mut v: Vec<Box<dyn TQuery>> = a.iter().map(|it| item_query(f, it)).collect();
            if v.len() == 1 {
                v.pop().unwrap()
            } else {
                Box::new(BooleanQuery::new(
                    v.into_iter().map(|q| (Occur::Must, q)).collect(),
                ))
            }
        })
        .collect();
    if alts.len() == 1 {
        alts.pop().unwrap()
    } else {
        Box::new(BooleanQuery::new(
            alts.into_iter().map(|q| (Occur::Should, q)).collect(),
        ))
    }
}

fn item_query(f: &Fields, it: &Item) -> Box<dyn TQuery> {
    match it {
        Item::Text(c) => any_field(f, c),
        Item::Title(c) => Box::new(BoostQuery::new(in_field(f.title, c), BOOST[0])),
        Item::Tag(t) => Box::new(TermQuery::new(
            Term::from_field_text(f.tagk, t),
            IndexRecordOption::WithFreqs,
        )),
        Item::Site(s) => {
            let pat = format!("(.*\\.)?{}", regex_escape(s));
            match RegexQuery::from_pattern(&pat, f.site) {
                Ok(q) => Box::new(BoostQuery::new(Box::new(q), 0.0)),
                Err(_) => Box::new(TermQuery::new(
                    Term::from_field_text(f.site, s),
                    IndexRecordOption::Basic,
                )),
            }
        }
        Item::Meta(m) => Box::new(BoostQuery::new(Box::new(meta_query(m)), 0.0)),
    }
}

/// meta 欄位的快速欄位名稱。
pub fn meta_column(key: &str) -> String {
    format!("metaf.{key}")
}

/// 一個分段裡某個 meta 欄位的各種型別的欄。
pub fn meta_columns(seg: &SegmentReader, key: &str) -> Vec<DynamicColumn> {
    let Ok(hs) = seg.fast_fields().dynamic_column_handles(&meta_column(key)) else {
        return Vec::new();
    };
    hs.iter().filter_map(|h| h.open().ok()).collect()
}

/// 一個分段裡某份文件的 meta 數值（第一個數字）。
pub fn meta_number(cols: &[DynamicColumn], doc: DocId) -> Option<f64> {
    for c in cols {
        let v = match c {
            DynamicColumn::I64(c) => c.first(doc).map(|x| x as f64),
            DynamicColumn::U64(c) => c.first(doc).map(|x| x as f64),
            DynamicColumn::F64(c) => c.first(doc),
            _ => None,
        };
        if v.is_some() {
            return v;
        }
    }
    None
}

fn meta_query(m: &MetaCond) -> DocPredicateQuery {
    let m = m.clone();
    let pred = FunctionPredicate::from(move |seg: &SegmentReader| {
        let cols = meta_columns(seg, &m.key);
        // 字串欄：先把詞典裡符合的值找出來（每個分段一次）
        let mut strs = Vec::new();
        let mut nums = Vec::new();
        let mut bools = Vec::new();
        for c in cols {
            match c {
                DynamicColumn::Str(sc) => {
                    let mut ok = Vec::new();
                    let mut st = sc.dictionary().stream()?;
                    while st.advance() {
                        let s = String::from_utf8_lossy(st.key());
                        ok.push(m.matches_str(&s));
                    }
                    strs.push((sc, ok));
                }
                DynamicColumn::Bool(b) => bools.push(b),
                c @ (DynamicColumn::I64(_) | DynamicColumn::U64(_) | DynamicColumn::F64(_)) => {
                    nums.push(c)
                }
                _ => {}
            }
        }
        let m = m.clone();
        Ok(move |doc: DocId| {
            if meta_number(&nums, doc).is_some_and(|x| m.cmp_num(x)) {
                return true;
            }
            if bools
                .iter()
                .any(|b| b.values_for_doc(doc).any(|v| m.matches_bool(v)))
            {
                return true;
            }
            strs.iter().any(|(sc, ok)| {
                sc.term_ords(doc)
                    .any(|o| ok.get(o as usize).copied().unwrap_or(false))
            })
        })
    });
    DocPredicateQuery::from(pred)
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
        if "\\.+*?()|[]{}^$#&-~\"<>@".contains(c) {
            o.push('\\');
        }
        o.push(c);
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(q: &str, g: Grams) -> String {
        Query::parse(q, g).show()
    }

    #[test]
    fn clauses() {
        let g = Grams::BiEnd;
        assert_eq!(show("數", g), "數*");
        assert_eq!(show("自然", g), "自然");
        assert_eq!(show("自然數", g), "\"自然@0 然數@1\"");
        assert_eq!(show("搜尋引擎", g), "\"搜尋@0 引擎@2\"");
        assert_eq!(show("Lean 證明 lean", g), "lean 證明");
        assert_eq!(show("數", Grams::UniBi), "數");
        assert_eq!(show("自然數", Grams::UniBiTri), "自然數");
        assert!(Query::parse("。，！", g).is_empty());
    }

    #[test]
    fn syntax() {
        let g = Grams::BiEnd;
        assert_eq!(show("tactic OR proof", g), "(tactic | proof)");
        assert_eq!(show("a OR b OR c d", g), "(a | b | c) d");
        assert_eq!(show("+lean -mathlib4 x AND y", g), "+lean -mathlib4 x y");
        assert_eq!(
            show("\"proof assistant\" -\"a b\"", g),
            "\"proof@0 assistant@1\" -\"a@0 b@1\""
        );
        // 不分詞文字之後位置多跳一格，和建索引時一樣
        assert_eq!(show("“搜尋 engine”", g), "\"搜尋@0 engine@3\"");
        assert_eq!(
            show("title:sat tag:Logic site:www.GitHub.com/", g),
            "title:sat tag:logic site:github.com"
        );
        assert_eq!(
            show("title:\"proof search\"", g),
            "title:\"proof@0 search@1\""
        );
        assert_eq!(
            show("stars:>=100 lean:4 license:Apache* x:<3 y:=v", g),
            "stars:>=100 lean:4 license:apache* x:<3 y:=v"
        );
        // 網址、冒號結尾、標點開頭不是欄位
        assert_eq!(show("https://a.org/x", g), "https a org x");
        assert_eq!(show("note: x", g), "note x");
        assert_eq!(show("lean4-proof", g), "lean4 proof");
        assert_eq!(show("-lean4-proof", g), "-\"lean4@0 proof@1\"");
        assert_eq!(show("OR", g), "");
        assert_eq!(show("a|b c||d", g), "(a | b) (c | d)");
        let q = Query::parse("a -b +c OR d stars:>1", g);
        assert_eq!(q.default_groups(), 2);
        assert_eq!(q.meta_keys(), vec!["stars"]);
        assert_eq!(q.pieces.len(), 3);
    }

    #[test]
    fn unknown_meta_becomes_text() {
        let mut q = Query::parse("foo:bar stars:>1 -nope:x", Grams::BiEnd);
        q.resolve_meta(Grams::BiEnd, |k| k == "stars");
        assert_eq!(q.show(), "foo bar stars:>1 -\"nope@0 x@1\"");
        assert_eq!(q.default_groups(), 3);
    }

    #[test]
    fn meta_compare() {
        let m = |s: &str| match &Query::parse(s, Grams::BiEnd).groups[0].alts[0][0] {
            Item::Meta(m) => m.clone(),
            _ => panic!(),
        };
        assert!(m("stars:>=100").cmp_num(100.0));
        assert!(!m("stars:>100").cmp_num(100.0));
        assert!(m("lean:4").cmp_num(4.0));
        assert!(m("lean:4").matches_str("4"));
        assert!(m("license:apache*").matches_str("apache-2.0"));
        assert!(!m("license:apache*").matches_str("mit"));
        assert!(m("stars:<10").matches_str("9"));
        assert!(m("fork:false").matches_bool(false));
    }

    #[test]
    fn escape() {
        assert_eq!(regex_escape("a.b*"), "a\\.b\\*");
        assert_eq!(regex_escape("數"), "數");
    }
}
