//! rusearch：用 Rust 寫的通用搜尋引擎，包含爬蟲、索引和搜尋。
//!
//! 核心（分詞、索引、搜尋）在 [`rusearch_core`]，可以編成 wasm 在 rucloud 上跑；
//! 這個 crate 是命令列和需要網路、檔案系統的部分（抓網頁、爬蟲、GitHub 轉接器）。

pub use rusearch_core::*;

pub mod crawl;
pub mod fetch;
pub mod filter;
pub mod github;
pub mod glob;
pub mod html;
pub mod refresh;
pub mod robots;
pub mod urlx;
pub mod util;

/// 建好的索引目錄大小。
pub fn dir_bytes(dir: &std::path::Path) -> u64 {
    std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}
