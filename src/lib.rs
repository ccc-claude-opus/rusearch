//! rusearch：用 Rust 寫的通用搜尋引擎，包含爬蟲、索引和搜尋。

pub mod build;
pub mod doc;
pub mod engine;
pub mod html;
pub mod index;
pub mod postings;
pub mod render;
pub mod score;
pub mod search;
pub mod segment;
pub mod snippet;
pub mod store;
pub mod tokenize;
pub mod urlx;
pub mod util;
pub mod varint;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
