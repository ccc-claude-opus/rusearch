//! 過濾條件：決定一份文件要不要收。爬蟲（收錄前）、`rusearch filter`、`rusearch index --filter`
//! 都用同一套條件。所有條件都要符合才收；沒設定的不檢查。欄位和 leansearch 相同：
//!
//! ```json
//! {
//!   "minChars": 50,                       標題加內文至少幾個字
//!   "maxChars": 200000,                   最多幾個字
//!   "mustContainAny": ["lean", "定理"],   至少出現其中一個詞
//!   "mustContainAll": ["theorem"],        每個詞都要出現
//!   "mustNotContain": ["lean3"],          出現任何一個就不收
//!   "include": ["https://github.com/*"],  網址要符合其中一個樣式
//!   "exclude": ["*/issues/*"],            網址符合就不收
//!   "languages": ["en", "zh"],            meta.lang 的開頭（沒有 lang 的文件照收）
//!   "tagsAny": ["lean4", "lean"],         標籤至少有一個
//!   "meta": {"language": "Lean*"},        meta 欄位要符合樣式
//!   "metaMin": {"stars": 1}               meta 數值欄位的下限
//! }
//! ```
//!
//! 詞的比對跟搜尋一樣先正規化（NFKC、大小寫）：英文等以詞為單位（`lean` 不會配到 `leanprover`），
//! 中日韓泰等不分詞的文字要整段連續出現（「搜尋引擎」不會配到「搜尋。引擎」）。

use crate::doc::Doc;
use crate::glob::{glob_any, glob_match};
use crate::tokenize::{Piece, QPiece, for_each_piece, query_pieces};
use anyhow::{Result, bail};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DocFilter {
    #[serde(default)]
    pub min_chars: usize,
    #[serde(default)]
    pub max_chars: Option<usize>,
    #[serde(default)]
    pub must_contain_any: Vec<String>,
    #[serde(default)]
    pub must_contain_all: Vec<String>,
    #[serde(default)]
    pub must_not_contain: Vec<String>,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub tags_any: Vec<String>,
    #[serde(default)]
    pub meta: BTreeMap<String, String>,
    #[serde(default)]
    pub meta_min: BTreeMap<String, f64>,
}

impl DocFilter {
    pub fn from_value(v: &Value) -> Result<DocFilter> {
        Ok(serde_json::from_value(v.clone())?)
    }

    /// 讀過濾條件檔：可以是條件本身，或含 `filter` 欄位的爬蟲設定檔。
    pub fn from_config_json(text: &str) -> Result<DocFilter> {
        let v: Value = serde_json::from_str(text)?;
        match v.get("filter") {
            Some(f) => DocFilter::from_value(f),
            None if v.get("seeds").is_some() => bail!("爬蟲設定檔裡沒有 filter"),
            None => DocFilter::from_value(&v),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.min_chars == 0
            && self.max_chars.is_none()
            && self.must_contain_any.is_empty()
            && self.must_contain_all.is_empty()
            && self.must_not_contain.is_empty()
            && self.include.is_empty()
            && self.exclude.is_empty()
            && self.languages.is_empty()
            && self.tags_any.is_empty()
            && self.meta.is_empty()
            && self.meta_min.is_empty()
    }

    /// 檢查文件；收的話回傳 `None`，不收時回傳原因。原因的「（」之前是類別，統計用。
    pub fn check(&self, d: &Doc) -> Option<String> {
        let chars = d.title.chars().count() + d.body.chars().count();
        if chars < self.min_chars {
            return Some(format!("太短（{chars} 字）"));
        }
        if let Some(m) = self.max_chars
            && chars > m
        {
            return Some(format!("太長（{chars} 字）"));
        }
        if !self.include.is_empty() && !glob_any(&self.include, &d.url) {
            return Some("網址不符合 include".into());
        }
        if glob_any(&self.exclude, &d.url) {
            return Some("網址符合 exclude".into());
        }
        if !self.languages.is_empty()
            && let Some(lang) = meta_str(&d.meta, "lang")
        {
            let lang = lang.to_lowercase();
            if !lang.is_empty()
                && !self.languages.iter().any(|l| {
                    let l = l.to_lowercase();
                    lang == l
                        || lang.starts_with(&format!("{l}-"))
                        || lang.starts_with(&format!("{l}_"))
                })
            {
                return Some(format!("語言不符（{lang}）"));
            }
        }
        if !self.tags_any.is_empty()
            && !self
                .tags_any
                .iter()
                .any(|t| d.tags.iter().any(|x| x.to_lowercase() == t.to_lowercase()))
        {
            return Some("沒有指定的標籤".into());
        }
        for (k, pat) in &self.meta {
            match meta_str(&d.meta, k) {
                Some(v) if glob_match(pat, &v) => {}
                Some(v) => return Some(format!("meta 不符（{k} = {v}）")),
                None => return Some(format!("沒有 meta（{k}）")),
            }
        }
        for (k, lo) in &self.meta_min {
            match d.meta.get(k).and_then(Value::as_f64) {
                Some(v) if v >= *lo => {}
                Some(v) => return Some(format!("meta 太小（{k} = {v} < {lo}）")),
                None => return Some(format!("沒有 meta（{k}）")),
            }
        }
        if self.must_contain_any.is_empty()
            && self.must_contain_all.is_empty()
            && self.must_not_contain.is_empty()
        {
            return None;
        }
        let t = DocText::new(d);
        if !self.must_contain_any.is_empty() && !self.must_contain_any.iter().any(|w| t.has(w)) {
            return Some("沒有出現任何必要的詞".into());
        }
        for w in &self.must_contain_all {
            if !t.has(w) {
                return Some(format!("缺少必要的詞（{w}）"));
            }
        }
        for w in &self.must_not_contain {
            if t.has(w) {
                return Some(format!("出現排除的詞（{w}）"));
            }
        }
        None
    }

    pub fn accepts(&self, d: &Doc) -> bool {
        self.check(d).is_none()
    }
}

fn meta_str(m: &Map<String, Value>, k: &str) -> Option<String> {
    match m.get(k)? {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// 一份文件正規化後的詞與不分詞文字段。
struct DocText {
    words: HashSet<String>,
    runs: Vec<String>,
}

impl DocText {
    fn new(d: &Doc) -> DocText {
        let mut t = DocText {
            words: HashSet::new(),
            runs: Vec::new(),
        };
        for s in [d.title.as_str(), &d.tags.join(" "), d.body.as_str()] {
            for_each_piece(s, |p| match p {
                Piece::Word { term, .. } => {
                    t.words.insert(term.to_string());
                }
                Piece::Run { units, norm, .. } => {
                    t.runs
                        .push(units.iter().map(|u| &norm[u.ns..u.ne]).collect::<String>());
                }
            });
        }
        t
    }

    /// 詞的每一段都要出現：英文等整個詞在詞集合裡，不分詞文字整段是某一段的子字串。
    fn has(&self, w: &str) -> bool {
        let ps = query_pieces(w);
        !ps.is_empty()
            && ps.iter().all(|p| match p {
                QPiece::Word(x) => self.words.contains(x),
                QPiece::Run(units) => {
                    let s: String = units.concat();
                    self.runs.iter().any(|r| r.contains(&s))
                }
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn doc(url: &str, title: &str, body: &str) -> Doc {
        Doc::new(url, url, title, body)
    }

    fn f(v: Value) -> DocFilter {
        DocFilter::from_value(&v).unwrap()
    }

    #[test]
    fn words_and_cjk_runs() {
        let d = doc(
            "https://a.org/x",
            "Lean4 定理證明",
            "用 leanprover 寫的搜尋。引擎 ＬＥＡＮ",
        );
        let any = |w: &str| f(json!({"mustContainAny": [w]})).accepts(&d);
        assert!(any("lean"));
        assert!(any("LEAN4"));
        assert!(any("定理"));
        assert!(any("理證"));
        assert!(any("定理證明"));
        assert!(!any("搜尋引擎"), "跨標點不算");
        assert!(!any("prover"));
        assert!(any("leanprover"));
        let all = f(json!({"mustContainAll": ["lean", "搜尋"]}));
        assert!(all.accepts(&d));
        let not = f(json!({"mustNotContain": ["引擎"]}));
        assert_eq!(not.check(&d).unwrap(), "出現排除的詞（引擎）");
    }

    #[test]
    fn urls_lengths_langs() {
        let mut d = doc("https://github.com/a/b/issues/1", "t", "0123456789");
        assert!(
            f(json!({"minChars": 20}))
                .check(&d)
                .unwrap()
                .starts_with("太短")
        );
        assert!(
            f(json!({"maxChars": 5}))
                .check(&d)
                .unwrap()
                .starts_with("太長")
        );
        assert!(!f(json!({"exclude": ["*/issues/*"]})).accepts(&d));
        assert!(f(json!({"include": ["https://github.com/*"]})).accepts(&d));
        let langs = f(json!({"languages": ["zh", "en"]}));
        assert!(langs.accepts(&d), "沒有 lang 照收");
        d.meta.insert("lang".into(), json!("zh-TW"));
        assert!(langs.accepts(&d));
        d.meta.insert("lang".into(), json!("zhx"));
        assert!(!langs.accepts(&d));
        d.meta.insert("lang".into(), json!("ja"));
        assert_eq!(langs.check(&d).unwrap(), "語言不符（ja）");
    }

    #[test]
    fn tags_and_meta() {
        let mut d = doc("u", "t", "b");
        d.tags = vec!["Lean4".into()];
        d.meta.insert("language".into(), json!("Lean"));
        d.meta.insert("stars".into(), json!(12));
        assert!(f(json!({"tagsAny": ["lean4"]})).accepts(&d));
        assert!(!f(json!({"tagsAny": ["rust"]})).accepts(&d));
        assert!(f(json!({"meta": {"language": "Lean*"}})).accepts(&d));
        assert!(!f(json!({"meta": {"language": "Rust"}})).accepts(&d));
        assert!(!f(json!({"meta": {"license": "*"}})).accepts(&d));
        assert!(f(json!({"metaMin": {"stars": 10}})).accepts(&d));
        assert_eq!(
            f(json!({"metaMin": {"stars": 20}})).check(&d).unwrap(),
            "meta 太小（stars = 12 < 20）"
        );
    }

    #[test]
    fn config_files() {
        assert!(
            DocFilter::from_config_json(r#"{"minChars": 3}"#)
                .unwrap()
                .min_chars
                == 3
        );
        let c = r#"{"seeds": ["https://a.org/"], "filter": {"tagsAny": ["x"]}}"#;
        assert_eq!(DocFilter::from_config_json(c).unwrap().tags_any, ["x"]);
        assert!(DocFilter::from_config_json(r#"{"seeds": ["https://a.org/"]}"#).is_err());
        assert!(DocFilter::from_config_json(r#"{"mustContain": ["x"]}"#).is_err());
        assert!(DocFilter::default().is_empty());
    }
}
