//! rusearch 的核心：Unicode 分詞、Tantivy 索引與搜尋、摘要。
//!
//! 這個 crate 不用執行緒以外的系統功能（mmap 是選用的 `mmap` feature），
//! 所以可以編成 wasm，在 rucloud / Cloudflare Workers 裡搜尋。

pub mod analyzer;
pub mod doc;
pub mod engine;
pub mod glob;
pub mod pack;
pub mod query;
pub mod rank;
pub mod render;
pub mod schema;
pub mod snippet;
pub mod tokenize;
pub mod writer;

pub use engine::{EXPORT_MAX, Engine, SearchOptions, export_record, parse_boost};
pub use query::{MatchMode, Query};
pub use schema::BodyMode;
pub use tokenize::Grams;
pub use writer::Writer;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub use tantivy;
