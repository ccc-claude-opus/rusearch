//! 爬蟲：從起始網址出發，大致廣度優先，同時抓多個主機。
//!
//! - **允許的主機**：`allowHosts` 是主機樣式（可用 `*`），空的話只爬起始網址的主機。
//! - **網址樣式**：`include` 有設定時網址要符合其中之一；符合 `exclude` 的一律不收。
//! - **上限**：`maxPages` 最多抓幾頁，`maxDepth` 從起始網址最多跟幾層連結，`maxQueue` 佇列上限。
//! - **禮貌**：同一個主機（含埠）同時只有一個請求，兩次請求之間至少隔 `delayMs` 毫秒；
//!   robots.txt 的 Crawl-delay 較長時用它。不同主機同時抓，最多 `concurrency` 個。
//! - **robots.txt**：預設遵守；頁面的 robots meta noindex 不收、nofollow 不跟連結。
//! - **過濾條件**：呼叫端給的 `accept`，不符合的頁面不收，但它的連結照跟。
//!
//! 狀態（還沒抓的佇列、看過的網址、計數）可以存成 JSON，之後接著爬。格式和 leansearch 相同。

use crate::doc::Doc;
use crate::fetch::{FetchOptions, Fetcher, Response, response_to_page};
use crate::glob::glob_any;
use crate::robots::Robots;
use crate::urlx;
use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};
use tokio::task::JoinSet;

fn d_max_pages() -> usize {
    100
}
fn d_max_depth() -> usize {
    3
}
fn d_max_queue() -> usize {
    100_000
}
fn d_delay() -> u64 {
    1000
}
fn d_true() -> bool {
    true
}
fn d_agent() -> String {
    "rusearch".into()
}
fn d_timeout() -> u64 {
    20
}
fn d_max_bytes() -> usize {
    5_000_000
}
fn d_concurrency() -> usize {
    8
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CrawlConfig {
    pub seeds: Vec<String>,
    #[serde(default)]
    pub allow_hosts: Vec<String>,
    #[serde(default)]
    pub include: Vec<String>,
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default = "d_max_pages")]
    pub max_pages: usize,
    #[serde(default = "d_max_depth")]
    pub max_depth: usize,
    #[serde(default = "d_max_queue")]
    pub max_queue: usize,
    #[serde(default = "d_delay")]
    pub delay_ms: u64,
    #[serde(default = "d_true")]
    pub respect_robots: bool,
    #[serde(default)]
    pub follow_nofollow: bool,
    /// robots.txt 用的名稱，也是 User-Agent 的開頭。
    #[serde(default = "d_agent")]
    pub user_agent: String,
    #[serde(default = "d_timeout")]
    pub timeout_sec: u64,
    #[serde(default = "d_max_bytes")]
    pub max_bytes: usize,
    /// 同時抓幾個網址（不同主機）。
    #[serde(default = "d_concurrency")]
    pub concurrency: usize,
    /// 內容過濾條件，由呼叫端解讀。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
}

impl CrawlConfig {
    pub fn from_json(text: &str) -> Result<CrawlConfig> {
        let c: CrawlConfig = serde_json::from_str(text)?;
        if c.seeds.is_empty() {
            bail!("seeds 不能是空的");
        }
        for s in &c.seeds {
            if urlx::normalize(s).is_none() {
                bail!("起始網址不合法（要 http 或 https）：{s}");
            }
        }
        Ok(c)
    }

    /// 實際允許的主機樣式：沒設定時用起始網址的主機。
    pub fn host_patterns(&self) -> Vec<String> {
        if !self.allow_hosts.is_empty() {
            self.allow_hosts.iter().map(|h| h.to_lowercase()).collect()
        } else {
            self.seeds.iter().filter_map(|s| urlx::host(s)).collect()
        }
    }

    pub fn fetch_options(&self) -> FetchOptions {
        FetchOptions {
            user_agent: format!(
                "{}/{} (+https://github.com/ccc-claude-opus/rusearch)",
                self.user_agent,
                crate::VERSION
            ),
            timeout: Duration::from_secs(self.timeout_sec),
            max_bytes: self.max_bytes,
            ..Default::default()
        }
    }
}

/// 網址是否符合條件（主機、include、exclude）。`hosts` 是 [`CrawlConfig::host_patterns`]。
pub fn url_allowed(cfg: &CrawlConfig, hosts: &[String], url: &str) -> bool {
    let Some(h) = urlx::host(url) else {
        return false;
    };
    glob_any(hosts, &h)
        && (cfg.include.is_empty() || glob_any(&cfg.include, url))
        && !glob_any(&cfg.exclude, url)
}

/// 爬蟲狀態：還沒抓的佇列（網址、深度）、看過的網址、計數。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CrawlState {
    pub queue: VecDeque<(String, usize)>,
    pub seen: Vec<String>,
    pub fetched: usize,
    pub emitted: usize,
}

impl CrawlState {
    pub fn init(cfg: &CrawlConfig) -> CrawlState {
        let mut st = CrawlState::default();
        let mut seen = HashSet::new();
        for s in &cfg.seeds {
            if let Some(u) = urlx::normalize(s)
                && seen.insert(u.clone())
            {
                st.queue.push_back((u.clone(), 0));
                st.seen.push(u);
            }
        }
        st
    }
}

/// 爬蟲執行時的回呼。
pub struct CrawlEnv<'a> {
    /// 收下一份文件。
    pub emit: &'a mut dyn FnMut(&Doc) -> Result<()>,
    /// 過濾條件：不收時回傳原因。
    pub accept: &'a dyn Fn(&Doc) -> Option<String>,
    pub log: &'a mut dyn FnMut(&str),
    /// 每抓幾頁存一次狀態（0 表示只在最後存）。
    pub checkpoint_every: usize,
    pub checkpoint: &'a mut dyn FnMut(&CrawlState) -> Result<()>,
}

#[derive(Default)]
struct Host {
    busy: bool,
    ready_at: Option<Instant>,
    robots: Option<Robots>,
}

enum Job {
    Robots(String),
    Page(String, usize),
}

/// 每次挑網址時最多往佇列裡看幾個（主機都在忙時跳過它們）。
const SCAN: usize = 2048;

/// 執行爬蟲，直到佇列空了或抓滿 `maxPages`。回傳最後的狀態（也會傳給 `checkpoint`）。
pub async fn crawl(cfg: &CrawlConfig, env: CrawlEnv<'_>, st: CrawlState) -> Result<CrawlState> {
    let fetcher = Fetcher::new(cfg.fetch_options())?;
    let hosts_pat = cfg.host_patterns();
    let concurrency = cfg.concurrency.max(1);
    let base_delay = Duration::from_millis(cfg.delay_ms);
    let mut queue = st.queue;
    let mut seen: HashSet<String> = st.seen.into_iter().collect();
    let (mut fetched, mut emitted) = (st.fetched, st.emitted);
    let mut hosts: HashMap<String, Host> = HashMap::new();
    // 進行中的頁面（存狀態時放回佇列，接著爬時不會漏掉）
    let mut inflight: HashMap<String, usize> = HashMap::new();
    let mut set: JoinSet<(Job, Response)> = JoinSet::new();
    let mut since_checkpoint = 0;

    let snapshot = |queue: &VecDeque<(String, usize)>,
                    inflight: &HashMap<String, usize>,
                    seen: &HashSet<String>,
                    fetched: usize,
                    emitted: usize| {
        let mut q: VecDeque<(String, usize)> =
            inflight.iter().map(|(u, d)| (u.clone(), *d)).collect();
        q.extend(queue.iter().cloned());
        let mut s: Vec<String> = seen.iter().cloned().collect();
        s.sort();
        CrawlState {
            queue: q,
            seen: s,
            fetched,
            emitted,
        }
    };

    loop {
        // 1. 盡量發出新的請求
        let now = Instant::now();
        let mut next_ready: Option<Instant> = None;
        let mut i = 0;
        while set.len() < concurrency && i < queue.len().min(SCAN) {
            let pages_inflight = inflight.len();
            if fetched + pages_inflight >= cfg.max_pages {
                break;
            }
            let url = queue[i].0.clone();
            let Some(origin) = urlx::origin(&url) else {
                queue.remove(i);
                continue;
            };
            let h = hosts.entry(origin.clone()).or_default();
            if let Some(r) = &h.robots
                && !r.allowed(&urlx::path_and_query(&url))
            {
                (env.log)(&format!("robots.txt 不允許：{url}"));
                queue.remove(i);
                continue;
            }
            if h.busy {
                i += 1;
                continue;
            }
            if let Some(t) = h.ready_at
                && t > now
            {
                next_ready = Some(next_ready.map_or(t, |n| n.min(t)));
                i += 1;
                continue;
            }
            h.busy = true;
            let f = fetcher.clone();
            if cfg.respect_robots && h.robots.is_none() {
                set.spawn(async move {
                    let r = f.fetch(&format!("{origin}/robots.txt"), &[]).await;
                    (Job::Robots(origin), r)
                });
                i += 1;
            } else {
                let (url, depth) = queue.remove(i).unwrap();
                inflight.insert(url.clone(), depth);
                set.spawn(async move {
                    let r = f.fetch(&url, &[]).await;
                    (Job::Page(url, depth), r)
                });
            }
        }
        if set.is_empty() {
            // 沒有進行中的請求：佇列空了、抓滿了，或都在等禮貌延遲
            let more = !queue.is_empty() && fetched < cfg.max_pages;
            match next_ready {
                Some(t) if more => {
                    tokio::time::sleep_until(t.into()).await;
                    continue;
                }
                _ => break,
            }
        }
        // 2. 等一個請求完成
        let joined = match next_ready {
            Some(t) => tokio::select! {
                r = set.join_next() => r,
                _ = tokio::time::sleep_until(t.into()) => continue,
            },
            None => set.join_next().await,
        };
        let Some(joined) = joined else { continue };
        let (job, resp) = joined?;
        match job {
            Job::Robots(origin) => {
                let r = Robots::from_response(
                    resp.status,
                    resp.error.is_some(),
                    &resp.text(),
                    &cfg.user_agent,
                );
                if r.disallow_all {
                    (env.log)(&format!(
                        "robots.txt 讀不到（{}），不爬 {origin}",
                        resp.error
                            .clone()
                            .unwrap_or_else(|| format!("HTTP {}", resp.status))
                    ));
                }
                let h = hosts.entry(origin).or_default();
                let delay = r
                    .crawl_delay_secs
                    .map(|s| Duration::from_secs_f64(s.min(600.0)))
                    .unwrap_or_default()
                    .max(base_delay);
                h.robots = Some(r);
                h.busy = false;
                h.ready_at = Some(Instant::now() + delay);
            }
            Job::Page(url, depth) => {
                inflight.remove(&url);
                if let Some(origin) = urlx::origin(&url) {
                    let h = hosts.entry(origin).or_default();
                    let delay = h
                        .robots
                        .as_ref()
                        .and_then(|r| r.crawl_delay_secs)
                        .map(|s| Duration::from_secs_f64(s.min(600.0)))
                        .unwrap_or_default()
                        .max(base_delay);
                    h.busy = false;
                    h.ready_at = Some(Instant::now() + delay);
                }
                fetched += 1;
                since_checkpoint += 1;
                if let Some(e) = &resp.error {
                    (env.log)(&format!("失敗 {url}：{e}"));
                } else if !resp.ok() {
                    (env.log)(&format!("HTTP {} {url}", resp.status));
                } else {
                    let (doc, msgs) = handle_page(
                        cfg, &hosts_pat, env.accept, &url, depth, &resp, &mut queue, &mut seen,
                    );
                    for m in msgs {
                        (env.log)(&m);
                    }
                    if let Some(doc) = doc {
                        (env.emit)(&doc)?;
                        emitted += 1;
                    }
                }
                if env.checkpoint_every > 0 && since_checkpoint >= env.checkpoint_every {
                    since_checkpoint = 0;
                    (env.checkpoint)(&snapshot(&queue, &inflight, &seen, fetched, emitted))?;
                }
            }
        }
    }
    let st = snapshot(&queue, &inflight, &seen, fetched, emitted);
    (env.checkpoint)(&st)?;
    Ok(st)
}

/// 處理抓到的頁面：檢查轉址、noindex、過濾條件，把連結加進佇列。
/// 回傳要收的文件和要記的訊息。
#[allow(clippy::too_many_arguments)]
fn handle_page(
    cfg: &CrawlConfig,
    hosts_pat: &[String],
    accept: &dyn Fn(&Doc) -> Option<String>,
    url: &str,
    depth: usize,
    resp: &Response,
    queue: &mut VecDeque<(String, usize)>,
    seen: &mut HashSet<String>,
) -> (Option<Doc>, Vec<String>) {
    let mut msgs: Vec<String> = Vec::new();
    let final_url = urlx::normalize(&resp.final_url).unwrap_or_else(|| url.to_string());
    if final_url != url {
        if !url_allowed(cfg, hosts_pat, &final_url) {
            msgs.push(format!("轉址到不允許的網址：{url} → {final_url}"));
            return (None, msgs);
        }
        // 轉址到看過的網址：已經抓過或之後會抓
        if !seen.insert(final_url.clone()) {
            msgs.push(format!("轉址到看過的網址：{url} → {final_url}"));
            return (None, msgs);
        }
    }
    let Some(page) = response_to_page(resp) else {
        msgs.push(format!("略過（內容型別 {}）：{url}", resp.content_type));
        return (None, msgs);
    };
    let mut out = None;
    if page.noindex {
        msgs.push(format!("noindex：{url}"));
    } else if let Some(why) = accept(&page.doc) {
        msgs.push(format!("過濾掉（{why}）：{url}"));
    } else {
        out = Some(page.doc);
    }
    if !page.nofollow && depth < cfg.max_depth {
        for l in page.links {
            if l.nofollow && !cfg.follow_nofollow {
                continue;
            }
            if queue.len() >= cfg.max_queue {
                break;
            }
            if seen.contains(&l.url) || !url_allowed(cfg, hosts_pat, &l.url) {
                continue;
            }
            seen.insert(l.url.clone());
            queue.push_back((l.url, depth + 1));
        }
    }
    (out, msgs)
}
