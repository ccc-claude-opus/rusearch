//! rusearch 的 wasm 介面，給 rucloud / Cloudflare Workers 的 JavaScript 呼叫。
//!
//! 沒有用 wasm-bindgen：只有幾個 `extern "C"` 函式，字串和位元組都經過線性記憶體傳遞。
//!
//! ```text
//! p = alloc(n)            // 配置 n 位元組，JS 把資料寫進 memory[p..p+n]
//! load(p, n)              // 載入索引包（RSPACK01）；回傳 0 成功，否則看 out
//! search(p, n)            // 參數 JSON：{"q":"…","n":10,"offset":0,"mode":"auto|and|or"}
//! doc(p, n)               // 參數是文件 id（UTF-8）
//! export(p, n)          // 參數 JSON：{"q":"…","max":1000,"boost":"stars"}；結果是 JSONL（leansearch-export/1）
//! stats()
//! out_ptr(), out_len()    // 上一個呼叫的結果（JSON，UTF-8）
//! ```
//!
//! 每個呼叫都回傳結果長度（`load` 例外），錯誤時結果是 `{"error":"…"}`，回傳值加上最高位元。

use rusearch_core::{Engine, MatchMode, SearchOptions};
use serde::Deserialize;
use std::cell::RefCell;

thread_local! {
    static ENGINE: RefCell<Option<Engine>> = const { RefCell::new(None) };
    static OUT: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
}

const ERR_BIT: u32 = 1 << 31;

fn set_out(s: String) -> u32 {
    let n = s.len() as u32;
    OUT.with(|o| *o.borrow_mut() = s.into_bytes());
    n
}

fn finish(r: anyhow::Result<String>) -> u32 {
    match r {
        Ok(s) => set_out(s),
        Err(e) => set_out(serde_json::json!({ "error": format!("{e:#}") }).to_string()) | ERR_BIT,
    }
}

/// 取回 JS 寫進來的資料（同時釋放）。
unsafe fn take(p: *mut u8, n: usize) -> Vec<u8> {
    if n == 0 {
        return Vec::new();
    }
    unsafe { Vec::from_raw_parts(p, n, n) }
}

#[unsafe(no_mangle)]
pub extern "C" fn alloc(n: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(n.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

#[unsafe(no_mangle)]
pub extern "C" fn out_ptr() -> *const u8 {
    OUT.with(|o| o.borrow().as_ptr())
}

#[unsafe(no_mangle)]
pub extern "C" fn out_len() -> u32 {
    OUT.with(|o| o.borrow().len() as u32)
}

/// 載入索引包。成功回 0；失敗回錯誤訊息長度加最高位元。
///
/// # Safety
/// `p` 要是 `alloc(n)` 拿到、寫好 n 位元組的位址。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn load(p: *mut u8, n: usize) -> u32 {
    let b = unsafe { take(p, n) };
    match rusearch_core::pack::open_packed_owned(b) {
        Ok(e) => {
            ENGINE.with(|g| *g.borrow_mut() = Some(e));
            set_out(String::new());
            0
        }
        Err(e) => set_out(serde_json::json!({ "error": format!("{e:#}") }).to_string()) | ERR_BIT,
    }
}

fn with_engine<T>(f: impl FnOnce(&Engine) -> anyhow::Result<T>) -> anyhow::Result<T> {
    ENGINE.with(|g| match g.borrow().as_ref() {
        Some(e) => f(e),
        None => anyhow::bail!("還沒載入索引"),
    })
}

#[derive(Deserialize)]
struct SearchReq {
    q: String,
    #[serde(default = "ten")]
    n: usize,
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    mode: String,
    /// `stars=0.3,forks=0.1`
    #[serde(default)]
    boost: String,
}

fn ten() -> usize {
    10
}

/// 搜尋。
///
/// # Safety
/// 同 [`load`]。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn search(p: *mut u8, n: usize) -> u32 {
    let b = unsafe { take(p, n) };
    finish((|| {
        let req: SearchReq = serde_json::from_slice(&b)?;
        let mode = match req.mode.as_str() {
            "" | "auto" => MatchMode::Auto,
            "and" => MatchMode::And,
            "or" => MatchMode::Or,
            m => anyhow::bail!("不認得的 mode：{m}"),
        };
        let opts = SearchOptions {
            n: req.n.min(100),
            offset: req.offset.min(10_000),
            mode,
            boost: rusearch_core::parse_boost(&req.boost)?,
            ..Default::default()
        };
        with_engine(|e| Ok(serde_json::to_string(&e.search(&req.q, &opts)?)?))
    })())
}

/// 用 id 取文件；沒有時結果是 `null`。
///
/// # Safety
/// 同 [`load`]。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn doc(p: *mut u8, n: usize) -> u32 {
    let b = unsafe { take(p, n) };
    finish((|| {
        let id = std::str::from_utf8(&b)?;
        with_engine(|e| Ok(serde_json::to_string(&e.get(id)?)?))
    })())
}

#[derive(Deserialize)]
struct ExportReq {
    #[serde(default)]
    q: String,
    #[serde(default = "thousand")]
    max: usize,
    #[serde(default)]
    boost: String,
}

fn thousand() -> usize {
    1000
}

/// 匯出；結果是 JSONL。
///
/// # Safety
/// 同 [`load`]。
#[unsafe(no_mangle)]
pub unsafe extern "C" fn export(p: *mut u8, n: usize) -> u32 {
    let b = unsafe { take(p, n) };
    finish((|| {
        let req: ExportReq = serde_json::from_slice(&b)?;
        let boost = rusearch_core::parse_boost(&req.boost)?;
        with_engine(|e| {
            let mut s = String::new();
            for r in e.export(&req.q, req.max, &boost)? {
                s.push_str(&serde_json::to_string(&r)?);
                s.push('\n');
            }
            Ok(s)
        })
    })())
}

/// 索引統計。
#[unsafe(no_mangle)]
pub extern "C" fn stats() -> u32 {
    finish(with_engine(|e| Ok(serde_json::to_string(&e.stats()?)?)))
}

/// wasm32-unknown-unknown 沒有系統亂數；Tantivy 只在建新分段時用到，
/// 這裡只讀索引，用簡單的 xorshift 就夠。
#[cfg(target_arch = "wasm32")]
#[unsafe(no_mangle)]
unsafe extern "Rust" fn __getrandom_v03_custom(
    dest: *mut u8,
    len: usize,
) -> Result<(), getrandom::Error> {
    use std::cell::Cell;
    thread_local!(static S: Cell<u64> = const { Cell::new(0x9E37_79B9_7F4A_7C15) });
    for i in 0..len {
        let x = S.with(|s| {
            let mut x = s.get();
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            s.set(x);
            x
        });
        unsafe { *dest.add(i) = x as u8 };
    }
    Ok(())
}
