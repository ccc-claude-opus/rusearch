//! GitHub 轉接器：用搜尋 API 列出 repo，再從 raw.githubusercontent.com 抓 README
//! （和 `lean-toolchain`），每個 repo 轉成一份文件。設定與狀態檔格式同 leansearch。
//!
//! - **一千筆上限**：一個查詢最多給 1000 筆。超過時把建立日期（`created:`）的範圍對半切，
//!   直到每段不超過 1000 筆。
//! - **速率限制**：兩次搜尋至少隔 `searchDelayMs`；403/429/5xx 依 `Retry-After` 或指數退避重試。
//!   token 從環境變數（預設 `GITHUB_TOKEN`）讀，只送給 API，不送給 raw。
//! - **README**：一頁的 repo 同時抓（最多 `concurrency` 個），收滿 `maxRepos` 就停。
//! - **續抓**：狀態（還沒處理的日期範圍、目前範圍的頁數、看過的 repo）每頁存一次。

use crate::doc::Doc;
use crate::fetch::{FetchOptions, Fetcher, Response};
use crate::util::{format_date, parse_date};
use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::task::JoinSet;

fn d_from() -> String {
    "2008-01-01".into()
}
fn d_max() -> usize {
    1_000_000
}
fn d_per_page() -> usize {
    100
}
fn d_true() -> bool {
    true
}
fn d_readmes() -> Vec<String> {
    [
        "README.md",
        "readme.md",
        "Readme.md",
        "README",
        "README.markdown",
        "README.rst",
        "README.org",
        "README.txt",
    ]
    .map(String::from)
    .to_vec()
}
fn d_readme_max() -> usize {
    100_000
}
fn d_search_delay() -> u64 {
    2100
}
fn d_raw_delay() -> u64 {
    50
}
fn d_conc() -> usize {
    4
}
fn d_token_env() -> String {
    "GITHUB_TOKEN".into()
}
fn d_api() -> String {
    "https://api.github.com".into()
}
fn d_raw() -> String {
    "https://raw.githubusercontent.com".into()
}
fn d_retries() -> u32 {
    8
}
fn d_per_query() -> usize {
    1000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct GhConfig {
    /// GitHub 搜尋語法，例如 `language:Lean`、`topic:lean4 stars:>=10`。
    pub query: String,
    #[serde(default = "d_from")]
    pub created_from: String,
    /// 空的話是今天。
    #[serde(default)]
    pub created_to: String,
    #[serde(default = "d_max")]
    pub max_repos: usize,
    #[serde(default = "d_per_page")]
    pub per_page: usize,
    #[serde(default = "d_true")]
    pub fetch_readme: bool,
    #[serde(default = "d_readmes")]
    pub readme_names: Vec<String>,
    #[serde(default = "d_readme_max")]
    pub readme_max_chars: usize,
    /// 看 `lean-toolchain` / `leanpkg.toml` 判斷 Lean 4 或 3。
    #[serde(default)]
    pub detect_lean: bool,
    #[serde(default = "d_true")]
    pub skip_forks: bool,
    #[serde(default)]
    pub skip_archived: bool,
    #[serde(default = "d_search_delay")]
    pub search_delay_ms: u64,
    #[serde(default = "d_raw_delay")]
    pub raw_delay_ms: u64,
    #[serde(default = "d_conc")]
    pub concurrency: usize,
    #[serde(default = "d_token_env")]
    pub token_env: String,
    #[serde(default = "d_api")]
    pub api_base: String,
    #[serde(default = "d_raw")]
    pub raw_base: String,
    #[serde(default = "d_retries")]
    pub max_retries: u32,
    /// 一個查詢最多拿得到幾筆（GitHub 是 1000）；測試時可以調小。
    #[serde(default = "d_per_query")]
    pub max_per_query: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Value>,
}

impl GhConfig {
    pub fn from_json(text: &str) -> Result<GhConfig> {
        let c: GhConfig = serde_json::from_str(text)?;
        if c.query.trim().is_empty() {
            bail!("query 不能是空的");
        }
        if parse_date(&c.created_from).is_none() {
            bail!("createdFrom 不是日期：{}", c.created_from);
        }
        if !c.created_to.is_empty() && parse_date(&c.created_to).is_none() {
            bail!("createdTo 不是日期：{}", c.created_to);
        }
        if c.per_page == 0 || c.per_page > 100 {
            bail!("perPage 要在 1 到 100 之間");
        }
        Ok(c)
    }

    /// 日期範圍（天數）。`createdTo` 空的話用今天。
    pub fn range(&self) -> (i64, i64) {
        let lo = parse_date(&self.created_from).unwrap_or(0);
        let hi = parse_date(&self.created_to)
            .unwrap_or_else(|| parse_date(&crate::util::today()).unwrap_or(lo));
        (lo, hi)
    }
}

/// 網址參數編碼（RFC 3986 unreserved 以外都編碼）。
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Repo {
    pub full_name: String,
    pub html_url: String,
    pub description: String,
    pub topics: Vec<String>,
    pub stars: u64,
    pub forks: u64,
    pub language: String,
    pub default_branch: String,
    pub created_at: String,
    pub pushed_at: String,
    pub license: String,
    pub archived: bool,
    pub fork: bool,
}

impl Repo {
    pub fn from_json(j: &Value) -> Result<Repo> {
        let s = |k: &str| j.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let full = s("full_name");
        if full.is_empty() {
            bail!("repo 缺少 full_name");
        }
        let license = j
            .get("license")
            .and_then(|l| l.get("spdx_id"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let html = s("html_url");
        let branch = s("default_branch");
        Ok(Repo {
            html_url: if html.is_empty() {
                format!("https://github.com/{full}")
            } else {
                html
            },
            description: s("description"),
            topics: j
                .get("topics")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|t| t.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
            stars: j
                .get("stargazers_count")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            forks: j.get("forks_count").and_then(Value::as_u64).unwrap_or(0),
            language: s("language"),
            default_branch: if branch.is_empty() {
                "HEAD".into()
            } else {
                branch
            },
            created_at: s("created_at"),
            pushed_at: s("pushed_at"),
            license: if license == "NOASSERTION" {
                String::new()
            } else {
                license.to_string()
            },
            archived: j.get("archived").and_then(Value::as_bool).unwrap_or(false),
            fork: j.get("fork").and_then(Value::as_bool).unwrap_or(false),
            full_name: full,
        })
    }
}

pub struct SearchPage {
    pub total: usize,
    pub repos: Vec<Repo>,
}

pub fn parse_search_page(body: &str) -> Result<SearchPage> {
    let j: Value = serde_json::from_str(body)?;
    let items = j
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("沒有 items"))?;
    Ok(SearchPage {
        total: j.get("total_count").and_then(Value::as_u64).unwrap_or(0) as usize,
        repos: items.iter().map(Repo::from_json).collect::<Result<_>>()?,
    })
}

pub fn slice_query(q: &str, lo: i64, hi: i64) -> String {
    format!("{q} created:{}..{}", format_date(lo), format_date(hi))
}

/// 只收某天以後有 push 的 repo（增量更新用）。
pub fn since_query(q: &str, day: &str) -> String {
    format!("{q} pushed:>={day}")
}

/// 取 `leanpkg.toml` 裡的 `lean_version`。
pub fn leanpkg_version(toml: &str) -> String {
    toml.lines()
        .map(str::trim)
        .find(|l| l.starts_with("lean_version"))
        .and_then(|l| l.split_once('='))
        .map(|(_, v)| v.trim().replace('"', ""))
        .unwrap_or_default()
}

/// repo 轉成文件：id `github:owner/name`，內文是描述加 README，標籤是 topics 和語言。
pub fn repo_doc(r: &Repo, readme: &str, readme_name: &str, lean: &str, toolchain: &str) -> Doc {
    let body = match (r.description.is_empty(), readme.is_empty()) {
        (_, true) => r.description.clone(),
        (true, false) => readme.to_string(),
        (false, false) => format!("{}\n\n{readme}", r.description),
    };
    let mut tags: Vec<String> = Vec::new();
    for t in r
        .topics
        .iter()
        .cloned()
        .chain((!r.language.is_empty()).then(|| r.language.to_lowercase()))
    {
        if !tags.contains(&t) {
            tags.push(t);
        }
    }
    let meta = json!({
        "source": "github", "description": r.description, "stars": r.stars, "forks": r.forks,
        "language": r.language, "license": r.license, "createdAt": r.created_at,
        "pushedAt": r.pushed_at, "defaultBranch": r.default_branch, "archived": r.archived,
        "fork": r.fork, "readme": readme_name, "lean": lean, "toolchain": toolchain,
    });
    Doc {
        id: format!("github:{}", r.full_name),
        url: r.html_url.clone(),
        title: r.full_name.clone(),
        body,
        tags,
        meta: meta.as_object().cloned().unwrap_or_default(),
    }
}

/// 狀態：還沒處理的日期範圍、目前範圍的下一頁、看過的 repo。格式同 leansearch。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GhState {
    pub ranges: Vec<(String, String)>,
    pub current: Option<Current>,
    pub seen: Vec<String>,
    pub searches: usize,
    pub emitted: usize,
    #[serde(default)]
    pub skipped: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Current {
    pub from: String,
    pub to: String,
    pub page: usize,
    pub total: usize,
}

impl GhState {
    pub fn init(lo: i64, hi: i64) -> GhState {
        GhState {
            ranges: vec![(format_date(lo), format_date(hi))],
            ..Default::default()
        }
    }

    pub fn done(&self) -> bool {
        self.ranges.is_empty() && self.current.is_none()
    }
}

/// 被限速或伺服器錯誤時要等多久；`None` 表示不用重試。
pub fn retry_delay(r: &Response, attempt: u32) -> Option<Duration> {
    let backoff = Duration::from_millis((1000u64 << attempt.min(6)).min(60_000));
    if r.error.is_some() {
        return Some(backoff);
    }
    match r.status {
        403 | 429 => {
            if let Some(s) = r
                .header("retry-after")
                .and_then(|v| v.trim().parse::<u64>().ok())
            {
                Some(Duration::from_millis(s * 1000 + 500))
            } else if r.header("x-ratelimit-remaining") == Some("0") {
                // 主要限速：等到重設時間（最多 15 分鐘），不知道時等一分鐘
                let reset = r
                    .header("x-ratelimit-reset")
                    .and_then(|v| v.trim().parse::<i64>().ok())
                    .map(|t| (t - crate::util::now_secs()).clamp(1, 900) as u64);
                Some(Duration::from_secs(reset.unwrap_or(60) + 1))
            } else if String::from_utf8_lossy(&r.body)
                .to_lowercase()
                .contains("rate limit")
            {
                // 次要限速沒有 Retry-After，至少等一分鐘
                Some(Duration::from_secs(60))
            } else {
                None
            }
        }
        s if s >= 500 => Some(backoff),
        _ => None,
    }
}

/// 執行時的回呼。
pub struct GhEnv<'a> {
    pub emit: &'a mut dyn FnMut(&Doc) -> Result<()>,
    pub accept: &'a dyn Fn(&Doc) -> Option<String>,
    pub log: &'a mut dyn FnMut(&str),
    pub checkpoint: &'a mut dyn FnMut(&GhState) -> Result<()>,
    /// 只送給 API 的標頭（例如 token）。
    pub api_headers: Vec<(String, String)>,
}

struct Ctx {
    cfg: GhConfig,
    fetcher: Fetcher,
}

impl Ctx {
    /// 抓一個網址，需要時等待後重試。回傳回應和重試時的訊息。
    async fn fetch_retry(&self, url: &str, hs: &[(String, String)]) -> (Response, Vec<String>) {
        let mut logs = Vec::new();
        let mut attempt = 0;
        loop {
            let r = self.fetcher.fetch(url, hs).await;
            match retry_delay(&r, attempt) {
                Some(d) if attempt < self.cfg.max_retries => {
                    logs.push(format!(
                        "等 {:.0} 秒再試（{}）：{url}",
                        d.as_secs_f64(),
                        r.error
                            .clone()
                            .unwrap_or_else(|| format!("HTTP {}", r.status))
                    ));
                    tokio::time::sleep(d).await;
                    attempt += 1;
                }
                _ => return (r, logs),
            }
        }
    }

    async fn raw(&self, r: &Repo, path: &str, logs: &mut Vec<String>) -> Option<String> {
        if self.cfg.raw_delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.cfg.raw_delay_ms)).await;
        }
        let url = format!(
            "{}/{}/{}/{}",
            self.cfg.raw_base, r.full_name, r.default_branch, path
        );
        let (resp, l) = self.fetch_retry(&url, &[]).await;
        logs.extend(l);
        resp.ok().then(|| resp.text())
    }

    /// 抓一個 repo 的 README 和 Lean 版本，轉成文件。
    async fn repo_to_doc(&self, r: &Repo) -> (Doc, Vec<String>) {
        let mut logs = Vec::new();
        let (mut readme, mut readme_name) = (String::new(), String::new());
        if self.cfg.fetch_readme {
            for n in &self.cfg.readme_names {
                if let Some(t) = self.raw(r, n, &mut logs).await {
                    readme = match t.char_indices().nth(self.cfg.readme_max_chars) {
                        Some((i, _)) => t[..i].to_string(),
                        None => t,
                    };
                    readme_name = n.clone();
                    break;
                }
            }
        }
        let (mut lean, mut toolchain) = (String::new(), String::new());
        if self.cfg.detect_lean {
            if let Some(t) = self.raw(r, "lean-toolchain", &mut logs).await {
                lean = "4".into();
                toolchain = t.trim().to_string();
            } else if let Some(t) = self.raw(r, "leanpkg.toml", &mut logs).await {
                lean = "3".into();
                toolchain = leanpkg_version(&t);
            }
        }
        (repo_doc(r, &readme, &readme_name, &lean, &toolchain), logs)
    }
}

/// 執行轉接器，直到所有日期範圍都處理完或收滿 `maxRepos`。
pub async fn run_github(cfg: &GhConfig, env: GhEnv<'_>, mut st: GhState) -> Result<GhState> {
    let ctx = Arc::new(Ctx {
        cfg: cfg.clone(),
        fetcher: Fetcher::new(FetchOptions {
            max_bytes: 20 << 20,
            ..Default::default()
        })?,
    });
    let day = |s: &str| parse_date(s).ok_or_else(|| anyhow!("狀態檔的日期不對：{s}"));
    let mut seen: HashSet<String> = std::mem::take(&mut st.seen).into_iter().collect();
    let mut last_search: Option<Instant> = None;
    let save = |st: &GhState, seen: &HashSet<String>| {
        let mut s = st.clone();
        s.seen = seen.iter().cloned().collect();
        s.seen.sort();
        s
    };
    while !st.done() && st.emitted < cfg.max_repos {
        let (lo, hi, page, known_total) = match st.current.take() {
            Some(c) => (day(&c.from)?, day(&c.to)?, c.page, c.total),
            None => {
                let (a, b) = st.ranges.pop().unwrap();
                (day(&a)?, day(&b)?, 1, 0)
            }
        };
        if let Some(t) = last_search {
            let wait = Duration::from_millis(cfg.search_delay_ms).saturating_sub(t.elapsed());
            tokio::time::sleep(wait).await;
        }
        let q = slice_query(&cfg.query, lo, hi);
        let url = format!(
            "{}/search/repositories?q={}&sort=stars&order=desc&per_page={}&page={page}",
            cfg.api_base,
            percent_encode(&q),
            cfg.per_page
        );
        let (resp, logs) = ctx.fetch_retry(&url, &env.api_headers).await;
        for l in logs {
            (env.log)(&l);
        }
        last_search = Some(Instant::now());
        st.searches += 1;
        if !resp.ok() {
            let why = resp
                .error
                .clone()
                .unwrap_or_else(|| format!("HTTP {}", resp.status));
            // 這一頁還沒做，存回狀態再結束，下次接著
            st.current = Some(Current {
                from: format_date(lo),
                to: format_date(hi),
                page,
                total: known_total,
            });
            (env.checkpoint)(&save(&st, &seen))?;
            let body = resp.text();
            bail!(
                "搜尋失敗（{why}）：{q} 第 {page} 頁\n{}",
                body.chars().take(300).collect::<String>()
            );
        }
        let sp = parse_search_page(&resp.text()).context("搜尋結果看不懂")?;
        let total = if page == 1 { sp.total } else { known_total };
        if page == 1 && total > cfg.max_per_query && lo < hi {
            let mid = lo + (hi - lo) / 2;
            (env.log)(&format!(
                "{}..{} 有 {total} 筆，切成兩段",
                format_date(lo),
                format_date(hi)
            ));
            st.ranges.push((format_date(mid + 1), format_date(hi)));
            st.ranges.push((format_date(lo), format_date(mid)));
            continue;
        }
        if page == 1 {
            if total > cfg.max_per_query {
                (env.log)(&format!(
                    "警告：{} 一天就有 {total} 筆，只能拿到前 {} 筆",
                    format_date(lo),
                    cfg.max_per_query
                ));
            }
            (env.log)(&format!(
                "{}..{}：{total} 筆",
                format_date(lo),
                format_date(hi)
            ));
        }
        let mut cands: Vec<Repo> = Vec::new();
        for r in &sp.repos {
            if seen.contains(&r.full_name) {
                continue;
            }
            if (cfg.skip_forks && r.fork) || (cfg.skip_archived && r.archived) {
                seen.insert(r.full_name.clone());
                st.skipped += 1;
                continue;
            }
            cands.push(r.clone());
        }
        // 同時抓 README，最多 concurrency 個；進行中的加上已收的不超過 maxRepos
        let mut set: JoinSet<(Repo, Doc, Vec<String>)> = JoinSet::new();
        let mut it = cands.into_iter();
        let mut full = false;
        loop {
            while set.len() < cfg.concurrency.max(1) && st.emitted + set.len() < cfg.max_repos {
                let Some(r) = it.next() else { break };
                let c = ctx.clone();
                set.spawn(async move {
                    let (d, l) = c.repo_to_doc(&r).await;
                    (r, d, l)
                });
            }
            let Some(j) = set.join_next().await else {
                break;
            };
            let (r, d, logs) = j?;
            for l in logs {
                (env.log)(&l);
            }
            seen.insert(r.full_name.clone());
            if let Some(why) = (env.accept)(&d) {
                (env.log)(&format!("過濾掉（{why}）：{}", r.full_name));
                st.skipped += 1;
                continue;
            }
            (env.emit)(&d)?;
            st.emitted += 1;
            if st.emitted >= cfg.max_repos && it.len() > 0 {
                full = true;
            }
        }
        let last_page = total.min(cfg.max_per_query).div_ceil(cfg.per_page);
        let more = page < last_page && sp.repos.len() == cfg.per_page;
        let cur = |p| {
            Some(Current {
                from: format_date(lo),
                to: format_date(hi),
                page: p,
                total,
            })
        };
        // 收滿時這頁還沒看完：下次從同一頁接著（看過的會跳過）
        st.current = if full {
            cur(page)
        } else if more {
            cur(page + 1)
        } else {
            None
        };
        (env.checkpoint)(&save(&st, &seen))?;
    }
    let fin = save(&st, &seen);
    (env.checkpoint)(&fin)?;
    Ok(fin)
}

/// API 標頭：Accept、版本，有 token 時加 Authorization。回傳標頭和是否有 token。
pub fn api_headers(token: Option<&str>) -> (Vec<(String, String)>, bool) {
    let mut h = vec![
        (
            "Accept".to_string(),
            "application/vnd.github+json".to_string(),
        ),
        ("X-GitHub-Api-Version".to_string(), "2022-11-28".to_string()),
    ];
    let t = token.map(str::trim).filter(|t| !t.is_empty());
    if let Some(t) = t {
        h.push(("Authorization".into(), format!("Bearer {t}")));
    }
    (h, t.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encoding_and_queries() {
        assert_eq!(
            percent_encode("language:Lean stars:>=10"),
            "language%3ALean%20stars%3A%3E%3D10"
        );
        let lo = parse_date("2020-01-01").unwrap();
        assert_eq!(
            slice_query("language:Lean", lo, lo + 30),
            "language:Lean created:2020-01-01..2020-01-31"
        );
        assert_eq!(since_query("q", "2026-12-18"), "q pushed:>=2026-12-18");
        assert_eq!(
            leanpkg_version("[package]\nlean_version = \"leanprover-community/lean:3.51.1\"\n"),
            "leanprover-community/lean:3.51.1"
        );
    }

    #[test]
    fn repo_to_document() {
        let j = json!({"full_name": "a/b", "description": "證明助手", "topics": ["lean4", "math"],
            "stargazers_count": 7, "language": "Lean", "license": {"spdx_id": "NOASSERTION"},
            "default_branch": "main", "fork": false});
        let r = Repo::from_json(&j).unwrap();
        assert_eq!(r.html_url, "https://github.com/a/b");
        assert_eq!(r.license, "");
        let d = repo_doc(
            &r,
            "# B\nreadme",
            "README.md",
            "4",
            "leanprover/lean4:v4.15.0",
        );
        assert_eq!(d.id, "github:a/b");
        assert_eq!(d.body, "證明助手\n\n# B\nreadme");
        assert_eq!(d.tags, ["lean4", "math", "lean"]);
        assert_eq!(d.meta["stars"], 7);
        assert_eq!(d.meta["lean"], "4");
    }

    #[test]
    fn retries() {
        let r = |status, hs: Vec<(&str, &str)>, body: &str| Response {
            status,
            headers: hs.into_iter().map(|(a, b)| (a.into(), b.into())).collect(),
            body: body.as_bytes().to_vec(),
            ..Default::default()
        };
        assert_eq!(
            retry_delay(&r(403, vec![("retry-after", "3")], ""), 0),
            Some(Duration::from_millis(3500))
        );
        assert_eq!(
            retry_delay(
                &r(403, vec![], "You have exceeded a secondary rate limit"),
                0
            ),
            Some(Duration::from_secs(60))
        );
        assert_eq!(retry_delay(&r(403, vec![], "forbidden"), 0), None);
        assert_eq!(
            retry_delay(&r(502, vec![], ""), 2),
            Some(Duration::from_secs(4))
        );
        assert_eq!(retry_delay(&r(404, vec![], ""), 0), None);
        assert!(api_headers(Some("  ")).0.len() == 2);
        assert!(api_headers(Some("t")).1);
    }
}
