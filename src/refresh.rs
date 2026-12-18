//! 用條件請求（ETag / Last-Modified）重新檢查爬過的頁面。
//!
//! - 只檢查 id 就是 http/https 網址的文件（爬蟲產生的）；`github:…` 等其他文件原樣略過。
//! - 帶 `If-None-Match`（`meta.etag`）、`If-Modified-Since`（`meta.lastModified`）。304 是沒變；
//!   200 時比較標題、內文、標籤和這兩個驗證值，有不同才算有變。
//! - 404、410、頁面變成 noindex、robots.txt 現在不准：算不見了（要從索引刪掉）。
//!   轉到別的網址：舊的算不見，新網址的文件算有變。
//! - 其他錯誤（逾時、5xx、403…）不動，下次再試。
//! - 禮貌同爬蟲：同一主機一次一個請求、間隔 `delay`，不同主機同時抓（最多 `concurrency` 個）。

use crate::doc::Doc;
use crate::fetch::{FetchOptions, Fetcher, Response, response_to_page};
use crate::robots::Robots;
use crate::urlx;
use anyhow::Result;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc};

#[derive(Debug, Clone)]
pub struct RefreshOptions {
    pub fetch: FetchOptions,
    /// robots.txt 用的名稱
    pub agent: String,
    pub respect_robots: bool,
    pub delay: Duration,
    pub concurrency: usize,
}

impl Default for RefreshOptions {
    fn default() -> Self {
        RefreshOptions {
            fetch: FetchOptions::default(),
            agent: "rusearch".into(),
            respect_robots: true,
            delay: Duration::from_millis(1000),
            concurrency: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// 304，或內容一樣
    Unchanged,
    /// 內容變了；新的文件
    Changed(Doc),
    /// 要從索引刪掉；原因
    Gone(String),
    /// 轉到別的網址：舊 id 要刪，新文件要加
    Moved(Doc),
    /// 這次沒辦法判斷，先不動
    Error(String),
    /// 不是網頁文件
    Skipped,
}

impl Outcome {
    pub fn label(&self) -> &'static str {
        match self {
            Outcome::Unchanged => "沒變",
            Outcome::Changed(_) => "有變",
            Outcome::Gone(_) => "不見了",
            Outcome::Moved(_) => "搬家",
            Outcome::Error(_) => "錯誤",
            Outcome::Skipped => "略過",
        }
    }
}

/// 檢查的結果：每種幾個。
#[derive(Debug, Default, Clone)]
pub struct Counts(pub BTreeMap<&'static str, usize>);

/// 條件請求的標頭。
pub fn conditional_headers(d: &Doc) -> Vec<(String, String)> {
    let mut h = Vec::new();
    let s = |k: &str| {
        d.meta
            .get(k)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
    };
    if let Some(e) = s("etag") {
        h.push(("If-None-Match".into(), e.to_string()));
    }
    if let Some(l) = s("lastModified") {
        h.push(("If-Modified-Since".into(), l.to_string()));
    }
    h
}

fn same_content(a: &Doc, b: &Doc) -> bool {
    let m = |d: &Doc, k: &str| d.meta.get(k).cloned();
    a.title == b.title
        && a.body == b.body
        && a.tags == b.tags
        && m(a, "etag") == m(b, "etag")
        && m(a, "lastModified") == m(b, "lastModified")
}

/// 一個回應對舊文件的意思。
pub fn judge(old: &Doc, r: &Response) -> Outcome {
    if let Some(e) = &r.error {
        return Outcome::Error(e.clone());
    }
    match r.status {
        304 => return Outcome::Unchanged,
        404 | 410 => return Outcome::Gone(format!("HTTP {}", r.status)),
        200..=299 => {}
        s => return Outcome::Error(format!("HTTP {s}")),
    }
    let Some(page) = response_to_page(r) else {
        return Outcome::Error(format!("不支援的內容型別 {}", r.content_type));
    };
    if page.noindex {
        return Outcome::Gone("noindex".into());
    }
    let mut new = page.doc;
    if new.id != old.id {
        return Outcome::Moved(new);
    }
    // 爬蟲沒有給的欄位（標籤等）保留舊的
    if new.tags.is_empty() {
        new.tags = old.tags.clone();
    }
    if same_content(old, &new) {
        Outcome::Unchanged
    } else {
        Outcome::Changed(new)
    }
}

/// 檢查所有文件，每有結果就呼叫 `on(舊文件, 結果)`（順序不固定）。
pub async fn refresh(
    docs: Vec<Doc>,
    opts: &RefreshOptions,
    on: &mut dyn FnMut(&Doc, &Outcome) -> Result<()>,
) -> Result<Counts> {
    let mut counts = Counts::default();
    let mut by_origin: BTreeMap<String, Vec<Doc>> = BTreeMap::new();
    for d in docs {
        let web = d.id.starts_with("http://") || d.id.starts_with("https://");
        match urlx::origin(&d.id).filter(|_| web) {
            Some(o) => by_origin.entry(o).or_default().push(d),
            None => {
                on(&d, &Outcome::Skipped)?;
                *counts.0.entry(Outcome::Skipped.label()).or_default() += 1;
            }
        }
    }
    let fetcher = Fetcher::new(opts.fetch.clone())?;
    let sem = Arc::new(Semaphore::new(opts.concurrency.max(1)));
    let (tx, mut rx) = mpsc::unbounded_channel::<(Doc, Outcome)>();
    for (origin, docs) in by_origin {
        let (f, sem, tx, o) = (fetcher.clone(), sem.clone(), tx.clone(), opts.clone());
        tokio::spawn(async move {
            let Ok(_permit) = sem.acquire_owned().await else {
                return;
            };
            let robots = if o.respect_robots {
                let r = f.fetch(&format!("{origin}/robots.txt"), &[]).await;
                tokio::time::sleep(o.delay).await;
                let err = r.error.is_some();
                if err || r.status >= 500 {
                    // 讀不到 robots.txt：這次整個主機都先不動
                    let why = format!(
                        "robots.txt 讀不到（{}）",
                        r.error
                            .clone()
                            .unwrap_or_else(|| format!("HTTP {}", r.status))
                    );
                    for d in docs {
                        let _ = tx.send((d, Outcome::Error(why.clone())));
                    }
                    return;
                }
                Robots::from_response(r.status, false, &r.text(), &o.agent)
            } else {
                Robots::allow_all()
            };
            let delay = o.delay.max(Duration::from_secs_f64(
                robots.crawl_delay_secs.unwrap_or(0.0).min(600.0),
            ));
            let n = docs.len();
            for (i, d) in docs.into_iter().enumerate() {
                if !robots.allowed(&urlx::path_and_query(&d.id)) {
                    let _ = tx.send((d, Outcome::Gone("robots.txt 不允許".into())));
                    continue;
                }
                let r = f.fetch(&d.id, &conditional_headers(&d)).await;
                let out = judge(&d, &r);
                if tx.send((d, out)).is_err() {
                    return;
                }
                if i + 1 < n {
                    tokio::time::sleep(delay).await;
                }
            }
        });
    }
    drop(tx);
    while let Some((d, out)) = rx.recv().await {
        on(&d, &out)?;
        *counts.0.entry(out.label()).or_default() += 1;
    }
    Ok(counts)
}
