//! refresh：條件請求、內容比較、不見、搬家、robots.txt、錯誤不動。

use rusearch::doc::Doc;
use rusearch::fetch::{FetchOptions, Fetcher, response_to_page};
use rusearch::refresh::{Outcome, RefreshOptions, refresh};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn reply(status: &str, headers: &[(&str, &str)], body: &str) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n", body.len());
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("connection: close\r\n\r\n");
    out.push_str(body);
    out.into_bytes()
}

fn html(title: &str, body: &str) -> String {
    format!("<html><head><title>{title}</title></head><body><p>{body}</p></body></html>")
}

/// 請求的路徑和 If-None-Match
type ReqLog = Arc<Mutex<Vec<(String, Option<String>)>>>;

struct Server {
    base: String,
    log: ReqLog,
    /// 0：第一次抓（建立舊文件）；1：之後（refresh）
    phase: Arc<AtomicUsize>,
}

async fn serve(robots_500: bool) -> Server {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", l.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let phase = Arc::new(AtomicUsize::new(0));
    let (lg, ph) = (log.clone(), phase.clone());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
            let (log, phase) = (lg.clone(), ph.clone());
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
                let inm = req.lines().find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("if-none-match: ")
                        .map(String::from)
                });
                log.lock().unwrap().push((path.clone(), inm.clone()));
                let later = phase.load(Ordering::SeqCst) > 0;
                let h = [("content-type", "text/html; charset=utf-8")];
                let out = match path.as_str() {
                    "/robots.txt" if robots_500 => reply("500 Oops", &[], ""),
                    "/robots.txt" if later => {
                        reply("200 OK", &[], "User-agent: *\nDisallow: /private/\n")
                    }
                    "/robots.txt" => reply("404 Not Found", &[], ""),
                    "/etag" if inm.as_deref() == Some("\"v1\"") => {
                        reply("304 Not Modified", &[], "")
                    }
                    "/etag" => reply(
                        "200 OK",
                        &[h[0], ("etag", "\"v1\"")],
                        &html("有 ETag", "內容一"),
                    ),
                    "/same" => reply("200 OK", &h, &html("不變", "一樣的內容")),
                    "/changed" if later => reply("200 OK", &h, &html("會變", "新的內容")),
                    "/changed" => reply("200 OK", &h, &html("會變", "舊的內容")),
                    "/gone" if later => reply("404 Not Found", &h, "no"),
                    "/gone410" if later => reply("410 Gone", &h, "no"),
                    "/noindex" if later => reply(
                        "200 OK",
                        &h,
                        "<html><head><meta name=robots content=noindex><title>x</title></head></html>",
                    ),
                    "/moved" if later => reply("301 Moved", &[("location", "/new-home")], ""),
                    "/new-home" => reply("200 OK", &h, &html("新家", "搬過來了")),
                    "/err" if later => reply("500 Oops", &h, "oops"),
                    "/gone" | "/gone410" | "/noindex" | "/moved" | "/err" | "/private/x" => {
                        reply("200 OK", &h, &html(&path, "原本的頁"))
                    }
                    _ => reply("404 Not Found", &h, "no"),
                };
                let _ = s.write_all(&out).await;
                let _ = s.shutdown().await;
            });
        }
    });
    Server { base, log, phase }
}

/// 第一次抓：跟爬蟲一樣把回應轉成文件。
async fn crawl_once(base: &str, paths: &[&str]) -> Vec<Doc> {
    let f = Fetcher::new(FetchOptions::default()).unwrap();
    let mut out = Vec::new();
    for p in paths {
        let r = f.fetch(&format!("{base}{p}"), &[]).await;
        out.push(response_to_page(&r).unwrap().doc);
    }
    out
}

fn opts() -> RefreshOptions {
    RefreshOptions {
        delay: Duration::from_millis(20),
        ..Default::default()
    }
}

async fn run(docs: Vec<Doc>) -> BTreeMap<String, Outcome> {
    let mut got = BTreeMap::new();
    let counts = refresh(docs, &opts(), &mut |d, o| {
        got.insert(d.id.clone(), o.clone());
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(counts.0.values().sum::<usize>(), got.len());
    got
}

#[tokio::test]
async fn refresh_outcomes() {
    let s = serve(false).await;
    let paths = [
        "/etag",
        "/same",
        "/changed",
        "/gone",
        "/gone410",
        "/noindex",
        "/moved",
        "/err",
        "/private/x",
    ];
    let mut docs = crawl_once(&s.base, &paths).await;
    assert_eq!(docs[0].meta["etag"], "\"v1\"");
    docs.push(Doc::new(
        "github:o/r",
        "https://github.com/o/r",
        "repo",
        "readme",
    ));
    s.phase.store(1, Ordering::SeqCst);
    s.log.lock().unwrap().clear();

    let got = run(docs).await;
    let at = |p: &str| got[&format!("{}{p}", s.base)].clone();
    assert_eq!(at("/etag"), Outcome::Unchanged);
    assert_eq!(at("/same"), Outcome::Unchanged);
    match at("/changed") {
        Outcome::Changed(d) => assert!(d.body.contains("新的內容")),
        o => panic!("{o:?}"),
    }
    assert_eq!(at("/gone"), Outcome::Gone("HTTP 404".into()));
    assert_eq!(at("/gone410"), Outcome::Gone("HTTP 410".into()));
    assert_eq!(at("/noindex"), Outcome::Gone("noindex".into()));
    match at("/moved") {
        Outcome::Moved(d) => assert_eq!(d.id, format!("{}/new-home", s.base)),
        o => panic!("{o:?}"),
    }
    assert_eq!(at("/err"), Outcome::Error("HTTP 500".into()));
    assert_eq!(at("/private/x"), Outcome::Gone("robots.txt 不允許".into()));
    assert_eq!(got["github:o/r"], Outcome::Skipped);

    let log = s.log.lock().unwrap();
    // 條件請求帶了 ETag；robots.txt 只抓一次；不准的頁面沒去抓
    assert!(log.contains(&("/etag".into(), Some("\"v1\"".into()))));
    assert_eq!(log.iter().filter(|(p, _)| p == "/robots.txt").count(), 1);
    assert!(!log.iter().any(|(p, _)| p == "/private/x"));
}

#[tokio::test]
async fn robots_error_leaves_host_alone() {
    let s = serve(true).await;
    let mut docs = Vec::new();
    for p in ["/gone", "/same"] {
        docs.push(Doc::new(&format!("{}{p}", s.base), "", "t", "b"));
    }
    s.phase.store(1, Ordering::SeqCst);
    let got = run(docs).await;
    assert!(
        got.values()
            .all(|o| matches!(o, Outcome::Error(e) if e.contains("robots.txt")))
    );
    assert_eq!(s.log.lock().unwrap().len(), 1);
}
