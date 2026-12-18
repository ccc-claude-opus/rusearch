//! 爬蟲測試：用本機伺服器提供 tests/fixtures/site。

use rusearch::crawl::{CrawlConfig, CrawlEnv, CrawlState, crawl};
use rusearch::doc::Doc;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

type Hits = Arc<Mutex<Vec<(String, Instant)>>>;

/// 靜態檔案伺服器，`/old` 轉址到 `/a.html`。回傳網址和請求紀錄。
async fn serve(root: PathBuf) -> (String, Hits) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let hits: Hits = Arc::default();
    let h2 = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let root = root.clone();
            let hits = h2.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let mut n = 0;
                while !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
                    match s.read(&mut buf[n..]).await {
                        Ok(0) | Err(_) => return,
                        Ok(k) => n += k,
                    }
                }
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                hits.lock().unwrap().push((path.clone(), Instant::now()));
                let (status, ct, body, extra) = if path == "/old" {
                    (
                        "301 Moved",
                        "text/plain",
                        Vec::new(),
                        "location: /a.html\r\n",
                    )
                } else {
                    let rel = if path == "/" {
                        "index.html"
                    } else {
                        &path[1..]
                    };
                    match std::fs::read(root.join(rel)) {
                        Ok(b) => {
                            let ct = if rel.ends_with(".txt") {
                                "text/plain; charset=utf-8"
                            } else {
                                "text/html; charset=utf-8"
                            };
                            ("200 OK", ct, b, "")
                        }
                        Err(_) => ("404 Not Found", "text/plain", b"nope".to_vec(), ""),
                    }
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: {ct}\r\ncontent-length: {}\r\n{extra}connection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(&body).await;
                let _ = s.shutdown().await;
            });
        }
    });
    (base, hits)
}

fn site() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/site")
}

fn config(seed: &str, extra: &str) -> CrawlConfig {
    CrawlConfig::from_json(&format!(
        r#"{{"seeds": ["{seed}/"], "maxDepth": 2, "delayMs": 0 {extra}}}"#
    ))
    .unwrap()
}

/// 跑一次爬蟲，回傳收到的文件、訊息、最後狀態。
async fn run(
    cfg: &CrawlConfig,
    st: CrawlState,
    every: usize,
) -> (Vec<Doc>, Vec<String>, CrawlState, Vec<CrawlState>) {
    run_with(cfg, st, every, &|_| None).await
}

async fn run_with(
    cfg: &CrawlConfig,
    st: CrawlState,
    every: usize,
    accept: &dyn Fn(&Doc) -> Option<String>,
) -> (Vec<Doc>, Vec<String>, CrawlState, Vec<CrawlState>) {
    let mut docs = Vec::new();
    let mut logs = Vec::new();
    let mut cps = Vec::new();
    let mut emit = |d: &Doc| {
        docs.push(d.clone());
        Ok(())
    };
    let mut log = |m: &str| logs.push(m.to_string());
    let mut checkpoint = |s: &CrawlState| {
        cps.push(s.clone());
        Ok(())
    };
    let env = CrawlEnv {
        emit: &mut emit,
        accept,
        log: &mut log,
        checkpoint_every: every,
        checkpoint: &mut checkpoint,
    };
    let st = crawl(cfg, env, st).await.unwrap();
    (docs, logs, st, cps)
}

fn paths(base: &str, docs: &[Doc]) -> Vec<String> {
    let mut v: Vec<String> = docs
        .iter()
        .map(|d| d.id.strip_prefix(base).unwrap().to_string())
        .collect();
    v.sort();
    v
}

#[tokio::test]
async fn crawls_fixture_site() {
    let (base, hits) = serve(site()).await;
    let cfg = config(&base, "");
    let (docs, logs, st, _) = run(&cfg, CrawlState::init(&cfg), 0).await;
    assert_eq!(
        paths(&base, &docs),
        ["/", "/a.html", "/b.html", "/c.html", "/notes.txt"],
        "{logs:#?}"
    );
    let all = logs.join("\n");
    assert!(all.contains("robots.txt 不允許"), "{all}");
    assert!(all.contains("noindex"));
    assert!(all.contains("轉址到看過的網址"));
    let b = docs.iter().find(|d| d.id.ends_with("/b.html")).unwrap();
    assert_eq!(b.title, "Page B: 搜尋引擎");
    assert_eq!(b.meta["lang"], "zh-tw");
    // d 太深、ads 是 nofollow、private 被 robots 擋、外站不收：都沒有抓
    let fetched: Vec<String> = hits.lock().unwrap().iter().map(|h| h.0.clone()).collect();
    for p in ["/d.html", "/ads.html", "/private/secret.html"] {
        assert!(!fetched.contains(&p.to_string()), "{p} fetched");
    }
    assert_eq!(fetched.iter().filter(|p| *p == "/robots.txt").count(), 1);
    assert!(st.queue.is_empty());
    assert_eq!(st.emitted, 5);
}

#[tokio::test]
async fn resumes_from_state() {
    let (base, _) = serve(site()).await;
    let mut cfg = config(&base, r#", "concurrency": 1"#);
    cfg.max_pages = 3;
    let (first, _, st, _) = run(&cfg, CrawlState::init(&cfg), 0).await;
    assert_eq!(st.fetched, 3);
    assert!(!st.queue.is_empty());
    // 存成 JSON 再讀回來，接著爬到完
    let st: CrawlState = serde_json::from_str(&serde_json::to_string(&st).unwrap()).unwrap();
    cfg.max_pages = 100;
    let (second, _, st2, _) = run(&cfg, st, 0).await;
    let mut all = first.clone();
    all.extend(second);
    assert_eq!(
        paths(&base, &all),
        ["/", "/a.html", "/b.html", "/c.html", "/notes.txt"]
    );
    assert_eq!(st2.emitted, 5);
}

#[tokio::test]
async fn checkpoints_keep_inflight_pages() {
    let (base, _) = serve(site()).await;
    let cfg = config(&base, r#", "concurrency": 4"#);
    let (_, _, _, cps) = run(&cfg, CrawlState::init(&cfg), 1).await;
    assert!(cps.len() >= 5);
    // 每個存檔點：已抓的加上佇列裡的，涵蓋所有看過、要抓的網址
    for c in &cps {
        assert!(c.seen.len() >= c.queue.len());
    }
}

#[tokio::test]
async fn polite_per_host_and_parallel_across_hosts() {
    let (b1, h1) = serve(site()).await;
    let (b2, h2) = serve(site()).await;
    let cfg = CrawlConfig::from_json(&format!(
        r#"{{"seeds": ["{b1}/", "{b2}/"], "maxDepth": 1, "delayMs": 150, "concurrency": 8,
            "allowHosts": ["127.0.0.1"]}}"#
    ))
    .unwrap();
    let t0 = Instant::now();
    let (docs, _, _, _) = run(&cfg, CrawlState::init(&cfg), 0).await;
    let took = t0.elapsed();
    assert_eq!(docs.len(), 8, "{:?}", paths_any(&docs));
    for h in [h1, h2] {
        let v = h.lock().unwrap();
        for w in v.windows(2) {
            // 轉址是同一個請求的一部分，接著抓不用等
            if w[0].0 == "/old" {
                continue;
            }
            assert!(
                w[1].1 - w[0].1 >= Duration::from_millis(140),
                "{} → {} too close",
                w[0].0,
                w[1].0
            );
        }
    }
    // 每個主機約 robots + 7 頁 × 150 ms；兩個主機同時進行，不會加倍
    assert!(took < Duration::from_millis(2000), "{took:?}");
}

fn paths_any(docs: &[Doc]) -> Vec<String> {
    docs.iter().map(|d| d.id.clone()).collect()
}

#[tokio::test]
async fn filter_drops_pages_but_follows_links() {
    let (base, hits) = serve(site()).await;
    let cfg = config(
        &base,
        r#", "filter": {"mustContainAny": ["搜尋引擎", "depth"]}"#,
    );
    let flt = rusearch::filter::DocFilter::from_value(cfg.filter.as_ref().unwrap()).unwrap();
    let accept = move |d: &Doc| flt.check(d);
    let (docs, logs, _, _) = run_with(&cfg, CrawlState::init(&cfg), 0, &accept).await;
    assert_eq!(paths(&base, &docs), ["/b.html"]);
    assert!(
        logs.iter()
            .any(|l| l.starts_with("過濾掉（沒有出現任何必要的詞）"))
    );
    // 首頁不收，但它連到的 a、a 連到的 c 照樣抓
    let fetched: Vec<String> = hits.lock().unwrap().iter().map(|h| h.0.clone()).collect();
    assert!(fetched.contains(&"/c.html".to_string()));
}
