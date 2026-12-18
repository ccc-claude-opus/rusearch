//! rusearch：用 Rust 寫的通用搜尋引擎，包含爬蟲、索引和搜尋。

pub mod build;
pub mod doc;
pub mod render;
pub mod score;
pub mod search;
pub mod snippet;
pub mod tokenize;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
