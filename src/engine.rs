//! 把查詢、排名、讀文件、做摘要串起來，命令列和 HTTP 伺服器共用。

use crate::doc::Doc;
use crate::index::Index;
use crate::render::{HitView, ResultsView};
use crate::search::{Hit, IndexRead, MatchMode, Query, search_query};
use crate::tokenize::QPiece;
use crate::segment::BodyMode;
use crate::snippet::{SNIPPET_CHARS, prefix_chars, snippet};
use anyhow::Result;
use std::time::Instant;

#[derive(Debug, Clone)]
pub struct QueryOptions {
    pub n: usize,
    pub offset: usize,
    pub mode: MatchMode,
}

impl Default for QueryOptions {
    fn default() -> Self {
        QueryOptions {
            n: 10,
            offset: 0,
            mode: MatchMode::Auto,
        }
    }
}

/// 摘要：有內文用內文；沒存內文時用 `meta.description`。
pub fn make_snippet(d: &Doc, terms: &[QPiece]) -> String {
    if !d.body.is_empty() {
        return snippet(&d.body, terms, SNIPPET_CHARS);
    }
    match d.meta.get("description").and_then(|v| v.as_str()) {
        Some(desc) if !desc.is_empty() => {
            let s = snippet(desc, terms, SNIPPET_CHARS);
            if s.is_empty() {
                prefix_chars(desc, SNIPPET_CHARS)
            } else {
                s
            }
        }
        _ => String::new(),
    }
}

/// 在索引上跑一個查詢，回傳要顯示的結果。
pub fn run_query(idx: &Index, query: &str, opts: &QueryOptions) -> Result<ResultsView> {
    let t0 = Instant::now();
    let q = Query::parse(query, idx.grams());
    let out = search_query(idx, &q, opts.mode, opts.offset, opts.n);
    let hits = views(idx, &out.hits, &q.pieces)?;
    Ok(ResultsView {
        query: query.to_string(),
        total: out.total,
        relaxed: out.relaxed,
        offset: opts.offset,
        count: hits.len(),
        took_ms: t0.elapsed().as_secs_f64() * 1000.0,
        hits,
    })
}

/// 讀出命中的文件並做摘要。
pub fn views(idx: &Index, hits: &[Hit], terms: &[QPiece]) -> Result<Vec<HitView>> {
    let ids: Vec<u32> = hits.iter().map(|h| h.doc).collect();
    let with_body = idx.body_mode() != BodyMode::None;
    let docs = idx.docs(&ids, with_body)?;
    Ok(docs
        .iter()
        .zip(hits)
        .map(|(d, h)| HitView::new(d, h.score, make_snippet(d, terms)))
        .collect())
}
