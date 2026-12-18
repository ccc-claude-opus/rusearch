//! GitHub 轉接器測試：本機假的搜尋 API 和 raw 伺服器。

use rusearch::doc::Doc;
use rusearch::github::{GhConfig, GhEnv, GhState, api_headers, run_github};
use rusearch::util::{days_from_civil, format_date, parse_date};
use serde_json::json;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// 假資料：2020 年每 15 天建一個 repo，共 25 個；第 3 個是 fork。
fn repos() -> Vec<serde_json::Value> {
    (0..25)
        .map(|i| {
            let day = days_from_civil(2020, 1, 1) + i * 15;
            json!({
                "full_name": format!("o/r{i:02}"),
                "description": if i % 2 == 0 { format!("第 {i} 個專案") } else { String::new() },
                "topics": ["lean4"],
                "stargazers_count": 100 - i,
                "language": "Lean",
                "default_branch": "main",
                "created_at": format!("{}T00:00:00Z", format_date(day)),
                "fork": i == 3,
            })
        })
        .collect()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(if b[i] == b'+' { b' ' } else { b[i] });
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

struct Log {
    /// (路徑, 有沒有 Authorization)
    reqs: Vec<(String, bool)>,
}

async fn serve() -> (String, Arc<Mutex<Log>>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Log { reqs: Vec::new() }));
    let limited = Arc::new(AtomicBool::new(false));
    let lg = log.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let log = lg.clone();
            let limited = limited.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let mut n = 0;
                while !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf[n..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(k) => n += k,
                    }
                }
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let auth = req
                    .to_ascii_lowercase()
                    .contains("\r\nauthorization: bearer t0ken");
                log.lock().unwrap().reqs.push((path.clone(), auth));
                let (status, extra, body) = if let Some(qs) =
                    path.strip_prefix("/search/repositories?")
                {
                    // 第一次搜尋先回限速，測重試
                    if !limited.swap(true, Ordering::SeqCst) {
                        (
                            "403 Forbidden",
                            "retry-after: 0\r\n",
                            "rate limit".to_string(),
                        )
                    } else {
                        let p = |k: &str| {
                            qs.split('&')
                                .find_map(|kv| kv.strip_prefix(&format!("{k}=")))
                                .map(percent_decode)
                                .unwrap_or_default()
                        };
                        let q = p("q");
                        let page: usize = p("page").parse().unwrap();
                        let per: usize = p("per_page").parse().unwrap();
                        let range = q.split("created:").nth(1).unwrap();
                        let (a, b) = range.split_once("..").unwrap();
                        let (a, b) = (parse_date(a).unwrap(), parse_date(b).unwrap());
                        let hits: Vec<_> = repos()
                            .into_iter()
                            .filter(|r| {
                                let d = parse_date(r["created_at"].as_str().unwrap()).unwrap();
                                a <= d && d <= b
                            })
                            .collect();
                        let items: Vec<_> = hits
                            .iter()
                            .skip((page - 1) * per)
                            .take(per)
                            .cloned()
                            .collect();
                        (
                            "200 OK",
                            "",
                            json!({"total_count": hits.len(), "incomplete_results": false, "items": items})
                                .to_string(),
                        )
                    }
                } else if let Some(rest) = path.strip_prefix("/raw/o/") {
                    let parts: Vec<&str> = rest.split('/').collect();
                    let i: usize = parts[0][1..].parse().unwrap();
                    match parts[2] {
                        "README.md" if !i.is_multiple_of(3) => {
                            ("200 OK", "", format!("# r{i}\n搜尋引擎的說明"))
                        }
                        "README" if i.is_multiple_of(3) => {
                            ("200 OK", "", format!("plain readme {i}"))
                        }
                        "lean-toolchain" if i < 10 => {
                            ("200 OK", "", "leanprover/lean4:v4.15.0\n".into())
                        }
                        "leanpkg.toml" if i >= 20 => {
                            ("200 OK", "", "lean_version = \"3.4.2\"\n".into())
                        }
                        _ => ("404 Not Found", "", "404".into()),
                    }
                } else {
                    ("404 Not Found", "", "404".into())
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(body.as_bytes()).await;
                let _ = s.shutdown().await;
            });
        }
    });
    (base, log)
}

fn config(base: &str, extra: &str) -> GhConfig {
    GhConfig::from_json(&format!(
        r#"{{"query": "language:Lean", "createdFrom": "2020-01-01", "createdTo": "2021-12-31",
            "apiBase": "{base}", "rawBase": "{base}/raw", "perPage": 3, "maxPerQuery": 5,
            "searchDelayMs": 0, "rawDelayMs": 0, "detectLean": true, "concurrency": 3 {extra}}}"#
    ))
    .unwrap()
}

async fn run(cfg: &GhConfig, st: GhState) -> (Vec<Doc>, Vec<String>, GhState, usize) {
    let mut docs = Vec::new();
    let mut logs = Vec::new();
    let mut saves = 0;
    let mut emit = |d: &Doc| {
        docs.push(d.clone());
        Ok(())
    };
    let accept = |_: &Doc| None;
    let mut log = |m: &str| logs.push(m.to_string());
    let mut cp = |_: &GhState| {
        saves += 1;
        Ok(())
    };
    let env = GhEnv {
        emit: &mut emit,
        accept: &accept,
        log: &mut log,
        checkpoint: &mut cp,
        api_headers: api_headers(Some("t0ken")).0,
    };
    let st = run_github(cfg, env, st).await.unwrap();
    (docs, logs, st, saves)
}

fn ids(docs: &[Doc]) -> Vec<String> {
    let mut v: Vec<String> = docs.iter().map(|d| d.id.clone()).collect();
    v.sort();
    v
}

fn expected() -> Vec<String> {
    (0..25)
        .filter(|i| *i != 3)
        .map(|i| format!("github:o/r{i:02}"))
        .collect()
}

#[tokio::test]
async fn splits_ranges_and_collects_everything() {
    let (base, log) = serve().await;
    let cfg = config(&base, "");
    let (lo, hi) = cfg.range();
    let (docs, logs, st, saves) = run(&cfg, GhState::init(lo, hi)).await;
    assert_eq!(ids(&docs), expected(), "{logs:#?}");
    assert!(st.done());
    assert_eq!(st.emitted, 24);
    assert_eq!(st.skipped, 1);
    assert!(saves > 3);
    assert!(logs.iter().any(|l| l.contains("切成兩段")));
    assert!(logs.iter().any(|l| l.starts_with("等 ")), "限速後重試");

    let d = |id: &str| docs.iter().find(|d| d.id == id).unwrap();
    let r1 = d("github:o/r01");
    assert_eq!(r1.body, "# r1\n搜尋引擎的說明");
    assert_eq!(r1.meta["lean"], "4");
    assert_eq!(r1.meta["readme"], "README.md");
    assert_eq!(d("github:o/r00").body, "第 0 個專案\n\nplain readme 0");
    assert_eq!(d("github:o/r21").meta["lean"], "3");
    assert_eq!(d("github:o/r21").meta["toolchain"], "3.4.2");
    assert_eq!(d("github:o/r15").meta["lean"], "");
    assert_eq!(r1.tags, ["lean4", "lean"]);

    // token 只送給 API
    for (p, auth) in &log.lock().unwrap().reqs {
        assert_eq!(*auth, p.starts_with("/search/"), "{p}");
    }
}

#[tokio::test]
async fn max_repos_then_resume() {
    let (base, _) = serve().await;
    let mut cfg = config(&base, "");
    cfg.max_repos = 7;
    let (lo, hi) = cfg.range();
    let (first, _, st, _) = run(&cfg, GhState::init(lo, hi)).await;
    assert_eq!(first.len(), 7);
    assert!(!st.done());
    let st: GhState = serde_json::from_str(&serde_json::to_string(&st).unwrap()).unwrap();
    cfg.max_repos = 1000;
    let (second, _, st2, _) = run(&cfg, st).await;
    let mut all = first;
    all.extend(second);
    assert_eq!(ids(&all), expected());
    assert!(st2.done());
}
