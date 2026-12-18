//! 把搜尋結果印成文字或 JSON。

use crate::doc::Doc;
use serde::Serialize;
use serde_json::{Map, Value};

#[derive(Debug, Clone, Serialize)]
pub struct HitView {
    pub id: String,
    pub url: String,
    pub title: String,
    pub score: f64,
    pub snippet: String,
    pub tags: Vec<String>,
    pub meta: Map<String, Value>,
}

impl HitView {
    pub fn new(doc: &Doc, score: f32, snippet: String) -> HitView {
        HitView {
            id: doc.id.clone(),
            url: doc.url.clone(),
            title: doc.title.clone(),
            score: round2(score),
            snippet,
            tags: doc.tags.clone(),
            meta: doc.meta.clone(),
        }
    }
}

pub fn round2(x: f32) -> f64 {
    ((x as f64) * 100.0).round() / 100.0
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResultsView {
    pub query: String,
    pub total: usize,
    pub relaxed: bool,
    pub offset: usize,
    pub count: usize,
    pub took_ms: f64,
    pub hits: Vec<HitView>,
}

/// 文字格式。
pub fn text(r: &ResultsView) -> String {
    let mut s = String::new();
    if r.relaxed {
        s.push_str("（沒有文件包含全部的詞，改列出包含任一個詞的文件）\n");
    }
    s.push_str(&format!("共 {} 筆，{:.1} ms\n", r.total, r.took_ms));
    for (i, h) in r.hits.iter().enumerate() {
        let title = if h.title.is_empty() { &h.id } else { &h.title };
        s.push_str(&format!(
            "\n{}. {}  ({:.2})\n",
            r.offset + i + 1,
            title,
            h.score
        ));
        if !h.url.is_empty() {
            s.push_str(&format!("   {}\n", h.url));
        }
        if !h.snippet.is_empty() {
            s.push_str(&format!("   {}\n", h.snippet));
        }
    }
    s
}
