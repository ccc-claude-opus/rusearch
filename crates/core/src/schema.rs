//! 索引的欄位與設定。
//!
//! | 欄位 | 索引 | 存起來 | 用途 |
//! |---|---|---|---|
//! | `id` | 原字串 | ✓ | 文件 id；更新、刪除、`/doc?id=` |
//! | `url` | – | ✓ | |
//! | `site` | 原字串 | – | 網址的主機，`site:` 查詢 |
//! | `title` | rs 分詞＋位置 | ✓ | 排名權重 3 |
//! | `tags` | rs 分詞＋位置 | – | 排名權重 2 |
//! | `tag` | 原字串 | ✓ | 每個標籤一個值；`tag:` 查詢、取回文件 |
//! | `body` | rs 分詞＋位置 | – | 排名權重 1 |
//! | `text` | – | 看 `--body` | 內文全文或開頭一段，做摘要用 |
//! | `meta` | – | ✓ | JSON 物件 |
//!
//! 設定（n 字切法、內文存法）寫在 Tantivy commit 的 payload 裡，開索引時讀回來。

use crate::tokenize::Grams;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use tantivy::schema::{
    Field, IndexRecordOption, JsonObjectOptions, STORED, STRING, Schema, TextFieldIndexing,
    TextOptions,
};

/// 這個版本寫出的索引格式。
pub const FORMAT: &str = "rusearch-tantivy-2";

/// 排名權重：標題、標籤、內文。
pub const BOOST: [f32; 3] = [3.0, 2.0, 1.0];

/// `--body summary` 存內文開頭幾個字元。
pub const SUMMARY_CHARS: usize = 300;

/// 內文存法。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BodyMode {
    /// 全文
    #[default]
    Full,
    /// 開頭一段
    Summary,
    /// 不存（只索引）
    None,
}

impl BodyMode {
    pub fn parse(s: &str) -> Result<BodyMode> {
        Ok(match s {
            "full" => BodyMode::Full,
            "summary" => BodyMode::Summary,
            "none" => BodyMode::None,
            _ => bail!("不認得的內文存法：{s}（可用 full、summary、none）"),
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            BodyMode::Full => "full",
            BodyMode::Summary => "summary",
            BodyMode::None => "none",
        }
    }
}

/// 索引的設定，存在 commit payload。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexInfo {
    pub format: String,
    #[serde(default)]
    pub grams: Grams,
    #[serde(default)]
    pub body: BodyMode,
}

impl IndexInfo {
    pub fn new(grams: Grams, body: BodyMode) -> IndexInfo {
        IndexInfo {
            format: FORMAT.into(),
            grams,
            body,
        }
    }

    pub fn to_payload(&self) -> String {
        serde_json::to_string(self).expect("info serializes")
    }

    pub fn from_payload(p: Option<&str>) -> Result<IndexInfo> {
        let Some(p) = p else {
            bail!("不是 rusearch 的索引（沒有設定）")
        };
        let info: IndexInfo = serde_json::from_str(p)?;
        if info.format != FORMAT {
            bail!(
                "索引格式 {} 和這個版本（{FORMAT}）不同，請重建索引",
                info.format
            );
        }
        Ok(info)
    }
}

/// 欄位代號。
#[derive(Debug, Clone, Copy)]
pub struct Fields {
    pub id: Field,
    pub url: Field,
    pub site: Field,
    pub title: Field,
    pub tags: Field,
    pub tag: Field,
    /// 正規化（小寫）後的標籤，給 `tag:` 查詢
    pub tagk: Field,
    pub body: Field,
    pub text: Field,
    pub meta: Field,
    /// meta 的短值（數字、布林、100 字以內的字串，字串轉小寫），快速欄位，給條件和 `--boost`
    pub metaf: Field,
}

impl Fields {
    /// 排名用的三個欄位（和 `BOOST` 同順序）。
    pub fn ranked(&self) -> [Field; 3] {
        [self.title, self.tags, self.body]
    }

    pub fn from_schema(s: &Schema) -> Result<Fields> {
        let f = |n: &str| {
            s.get_field(n)
                .map_err(|_| anyhow::anyhow!("索引少了欄位 {n}，不是 rusearch 的索引"))
        };
        Ok(Fields {
            id: f("id")?,
            url: f("url")?,
            site: f("site")?,
            title: f("title")?,
            tags: f("tags")?,
            tag: f("tag")?,
            tagk: f("tagk")?,
            body: f("body")?,
            text: f("text")?,
            meta: f("meta")?,
            metaf: f("metaf")?,
        })
    }
}

/// 建索引用的 schema。
pub fn build_schema() -> Schema {
    let mut sb = Schema::builder();
    let analyzed = TextFieldIndexing::default()
        .set_tokenizer(crate::analyzer::TOKENIZER)
        .set_index_option(IndexRecordOption::WithFreqsAndPositions);
    let indexed = TextOptions::default().set_indexing_options(analyzed);
    sb.add_text_field("id", STRING | STORED);
    sb.add_text_field("url", STORED);
    sb.add_text_field("site", STRING);
    sb.add_text_field("title", indexed.clone().set_stored());
    sb.add_text_field("tags", indexed.clone());
    sb.add_text_field("tag", STRING | STORED);
    sb.add_text_field("tagk", STRING);
    sb.add_text_field("body", indexed);
    sb.add_text_field("text", STORED);
    sb.add_json_field("meta", JsonObjectOptions::default().set_stored());
    sb.add_json_field("metaf", JsonObjectOptions::default().set_fast("raw"));
    sb.build()
}

/// meta 欄位的值放進快速欄位時的長度上限（字元）。
pub const META_FAST_MAX_CHARS: usize = 100;

/// 網址的主機（小寫、去掉 `www.` 和埠）。
pub fn site_of(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest.split(['/', '?', '#']).next()?;
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
    let host = if host.starts_with('[') {
        host.split_inclusive(']').next()?
    } else {
        host.split(':').next()?
    };
    if host.is_empty() {
        return None;
    }
    let h = host.to_lowercase();
    Some(h.strip_prefix("www.").map(str::to_string).unwrap_or(h))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sites() {
        assert_eq!(
            site_of("https://WWW.Example.com:8080/a?b").as_deref(),
            Some("example.com")
        );
        assert_eq!(site_of("http://u:p@host.tw/x").as_deref(), Some("host.tw"));
        assert_eq!(site_of("https://[::1]:80/").as_deref(), Some("[::1]"));
        assert_eq!(site_of("github:owner/x"), None);
        assert_eq!(site_of(""), None);
    }

    #[test]
    fn payload_roundtrip() {
        let i = IndexInfo::new(Grams::BiEnd, BodyMode::Summary);
        assert_eq!(IndexInfo::from_payload(Some(&i.to_payload())).unwrap(), i);
        assert!(IndexInfo::from_payload(None).is_err());
        assert!(IndexInfo::from_payload(Some(r#"{"format":"x"}"#)).is_err());
    }
}
