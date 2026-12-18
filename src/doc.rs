//! 文件格式與 JSONL 讀取。
//!
//! 一行一份文件：`{"id", "url", "title", "body", "tags", "meta"}`，只有 `id` 必填。
//! 空行和 `#` 開頭的行略過。同一個 id 出現多次時以後面的為準。

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};
use std::io::{BufRead, Write};
use std::path::Path;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Doc {
    pub id: String,
    #[serde(default, deserialize_with = "null_default")]
    pub url: String,
    #[serde(default, deserialize_with = "null_default")]
    pub title: String,
    #[serde(default, deserialize_with = "null_default")]
    pub body: String,
    #[serde(default, deserialize_with = "null_default")]
    pub tags: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub meta: Map<String, Value>,
}

fn null_default<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

impl Doc {
    pub fn new(id: &str, url: &str, title: &str, body: &str) -> Doc {
        Doc {
            id: id.into(),
            url: url.into(),
            title: title.into(),
            body: body.into(),
            ..Default::default()
        }
    }

    /// 寫成一行 JSON（不含換行）。
    pub fn to_json_line(&self) -> String {
        serde_json::to_string(self).expect("doc serializes")
    }

    /// 標籤合成一段文字，分詞用。
    pub fn tags_text(&self) -> String {
        self.tags.join(" ")
    }
}

/// 解析一行。空行與註解行回傳 `None`。
pub fn parse_line(line: &str) -> Result<Option<Doc>> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') {
        return Ok(None);
    }
    let d: Doc = serde_json::from_str(t)?;
    if d.id.is_empty() {
        bail!("文件沒有 id");
    }
    Ok(Some(d))
}

/// 平行解析一大段 JSONL 文字。保留原本順序，同 id 以後面的為準。
pub fn parse_jsonl(text: &str) -> Result<Vec<Doc>> {
    let lines: Vec<&str> = text.lines().collect();
    let parsed: Vec<Result<Option<Doc>>> = lines
        .par_iter()
        .enumerate()
        .map(|(i, l)| parse_line(l).with_context(|| format!("第 {} 行", i + 1)))
        .collect();
    let mut docs = Vec::with_capacity(parsed.len());
    for p in parsed {
        if let Some(d) = p? {
            docs.push(d);
        }
    }
    Ok(dedup_last(docs))
}

/// 同 id 只留最後一份，位置用最後一份出現的位置。
pub fn dedup_last(docs: Vec<Doc>) -> Vec<Doc> {
    let mut last: FxHashMap<&str, usize> = FxHashMap::default();
    for (i, d) in docs.iter().enumerate() {
        last.insert(d.id.as_str(), i);
    }
    if last.len() == docs.len() {
        return docs;
    }
    let keep: Vec<bool> = docs
        .iter()
        .enumerate()
        .map(|(i, d)| last[d.id.as_str()] == i)
        .collect();
    docs.into_iter()
        .zip(keep)
        .filter_map(|(d, k)| k.then_some(d))
        .collect()
}

/// 讀 JSONL 檔（`-` 表示標準輸入）。
pub fn read_jsonl(path: &Path) -> Result<Vec<Doc>> {
    let text = if path.as_os_str() == "-" {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
        s
    } else {
        std::fs::read_to_string(path).with_context(|| format!("讀不到 {}", path.display()))?
    };
    parse_jsonl(&text).with_context(|| format!("{}", path.display()))
}

/// 逐行讀 JSONL（不一次讀進整個檔案）。
pub fn for_each_doc<F: FnMut(Doc) -> Result<()>>(path: &Path, mut f: F) -> Result<()> {
    let file = std::fs::File::open(path).with_context(|| format!("讀不到 {}", path.display()))?;
    let r = std::io::BufReader::new(file);
    for (i, line) in r.lines().enumerate() {
        let line = line?;
        if let Some(d) =
            parse_line(&line).with_context(|| format!("{} 第 {} 行", path.display(), i + 1))?
        {
            f(d)?;
        }
    }
    Ok(())
}

/// 把文件寫成 JSONL。
pub fn write_jsonl<W: Write>(w: &mut W, docs: &[Doc]) -> Result<()> {
    for d in docs {
        w.write_all(d.to_json_line().as_bytes())?;
        w.write_all(b"\n")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basic() {
        let d = parse_line(r#"{"id":"a","title":"T","body":null,"tags":["x"],"meta":{"stars":3}}"#)
            .unwrap()
            .unwrap();
        assert_eq!(d.id, "a");
        assert_eq!(d.body, "");
        assert_eq!(d.tags, vec!["x"]);
        assert_eq!(d.meta["stars"], 3);
        assert!(parse_line("  ").unwrap().is_none());
        assert!(parse_line("# comment").unwrap().is_none());
        assert!(parse_line(r#"{"title":"x"}"#).is_err());
    }

    #[test]
    fn dedup() {
        let text =
            "{\"id\":\"a\",\"title\":\"1\"}\n{\"id\":\"b\"}\n{\"id\":\"a\",\"title\":\"2\"}\n";
        let docs = parse_jsonl(text).unwrap();
        assert_eq!(docs.len(), 2);
        assert_eq!(docs[0].id, "b");
        assert_eq!(docs[1].title, "2");
    }

    #[test]
    fn error_line_number() {
        let err = parse_jsonl("{\"id\":\"a\"}\n{bad\n").unwrap_err();
        assert!(format!("{err:#}").contains("第 2 行"));
    }
}
