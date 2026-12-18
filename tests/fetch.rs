//! 用本機假伺服器測抓網頁：編碼、轉址、大小上限、逾時、條件請求標頭、file://。

use rusearch::fetch::{FetchOptions, Fetcher, response_to_page};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn reply(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = format!("HTTP/1.1 {status}\r\ncontent-length: {}\r\n", body.len());
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("connection: close\r\n\r\n");
    let mut out = out.into_bytes();
    out.extend_from_slice(body);
    out
}

/// 很小的 HTTP/1.1 伺服器，每個連線處理一個請求。
async fn serve() -> String {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = format!("http://{}", l.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                return;
            };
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
                let lower = req.to_ascii_lowercase();
                let big5 = {
                    let mut b = b"<html><head><title>".to_vec();
                    b.extend_from_slice(&encoding_rs::BIG5.encode("繁體標題").0);
                    b.extend_from_slice(b"</title></head><body><p>");
                    b.extend_from_slice(&encoding_rs::BIG5.encode("中文內容，搜尋引擎").0);
                    b.extend_from_slice(b"</p><a href=\"/md\">md</a></body></html>");
                    b
                };
                let out = match path.as_str() {
                    "/big5" => reply(
                        "200 OK",
                        &[
                            ("content-type", "text/html; charset=big5"),
                            ("etag", "\"abc\""),
                            ("last-modified", "Wed, 01 Jan 2025 00:00:00 GMT"),
                        ],
                        &big5,
                    ),
                    "/sjis" => {
                        let mut b = b"<html><head><meta charset=\"Shift_JIS\"><title>".to_vec();
                        b.extend_from_slice(&encoding_rs::SHIFT_JIS.encode("日本語のページ").0);
                        b.extend_from_slice(b"</title></head><body>ok</body></html>");
                        reply("200 OK", &[("content-type", "text/html")], &b)
                    }
                    "/redirect" => reply("301 Moved", &[("location", "/big5")], b""),
                    "/loop" => reply("302 Found", &[("location", "/loop")], b""),
                    "/md" => reply(
                        "200 OK",
                        &[("content-type", "text/markdown; charset=utf-8")],
                        "# 說明\n\n見 [首頁](/big5)。".as_bytes(),
                    ),
                    "/big" => reply(
                        "200 OK",
                        &[("content-type", "text/html")],
                        &vec![b'x'; 5000],
                    ),
                    "/slow" => {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                        reply("200 OK", &[("content-type", "text/html")], b"late")
                    }
                    "/ua" => {
                        let ua = lower
                            .lines()
                            .find_map(|l| l.strip_prefix("user-agent: "))
                            .unwrap_or("")
                            .to_string();
                        let inm = lower
                            .lines()
                            .find_map(|l| l.strip_prefix("if-none-match: "))
                            .unwrap_or("")
                            .to_string();
                        if inm == "\"v1\"" {
                            reply("304 Not Modified", &[], b"")
                        } else {
                            reply("200 OK", &[("content-type", "text/plain")], ua.as_bytes())
                        }
                    }
                    "/img" => reply("200 OK", &[("content-type", "image/png")], b"\x89PNG"),
                    _ => reply("404 Not Found", &[("content-type", "text/plain")], b"nope"),
                };
                let _ = s.write_all(&out).await;
                let _ = s.shutdown().await;
            });
        }
    });
    addr
}

fn fetcher(max_bytes: usize, timeout: u64) -> Fetcher {
    Fetcher::new(FetchOptions {
        max_bytes,
        timeout: Duration::from_secs(timeout),
        max_redirects: 3,
        ..Default::default()
    })
    .unwrap()
}

#[tokio::test]
async fn encodings_redirects_and_validators() {
    let base = serve().await;
    let f = fetcher(1 << 20, 5);

    let r = f.fetch(&format!("{base}/redirect"), &[]).await;
    assert!(r.ok(), "{r:?}");
    assert_eq!(r.final_url, format!("{base}/big5"));
    let p = response_to_page(&r).unwrap();
    assert_eq!(p.doc.title, "繁體標題");
    assert!(p.doc.body.contains("搜尋引擎"));
    assert_eq!(p.doc.id, format!("{base}/big5"));
    assert_eq!(p.doc.meta["etag"], "\"abc\"");
    assert_eq!(p.doc.meta["lastModified"], "Wed, 01 Jan 2025 00:00:00 GMT");
    assert_eq!(p.links[0].url, format!("{base}/md"));

    let p = response_to_page(&f.fetch(&format!("{base}/sjis"), &[]).await).unwrap();
    assert_eq!(p.doc.title, "日本語のページ");

    let p = response_to_page(&f.fetch(&format!("{base}/md"), &[]).await).unwrap();
    assert_eq!(p.doc.title, "說明");
    assert_eq!(p.links[0].url, format!("{base}/big5"));

    let r = f.fetch(&format!("{base}/missing"), &[]).await;
    assert_eq!(r.status, 404);
    assert!(r.error.is_none() && !r.ok());

    let r = f.fetch(&format!("{base}/img"), &[]).await;
    assert!(r.ok() && response_to_page(&r).is_none());
}

#[tokio::test]
async fn limits_and_headers() {
    let base = serve().await;
    let f = fetcher(1000, 1);

    let r = f.fetch(&format!("{base}/big"), &[]).await;
    assert!(r.error.as_deref().unwrap().contains("太大"), "{r:?}");

    let r = f.fetch(&format!("{base}/slow"), &[]).await;
    assert!(r.error.as_deref().unwrap().contains("逾時"), "{r:?}");

    let r = f.fetch(&format!("{base}/loop"), &[]).await;
    assert!(r.error.is_some(), "{r:?}");

    let r = f.fetch(&format!("{base}/ua"), &[]).await;
    assert!(String::from_utf8_lossy(&r.body).starts_with("rusearch/"));

    let r = f
        .fetch(
            &format!("{base}/ua"),
            &[("If-None-Match".into(), "\"v1\"".into())],
        )
        .await;
    assert_eq!(r.status, 304);
}

#[tokio::test]
async fn file_urls() {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("a page.html");
    std::fs::write(&p, "<title>本機</title><p>內容</p>").unwrap();
    let url = format!("file://{}", p.display()).replace(' ', "%20");
    let r = fetcher(1 << 20, 5).fetch(&url, &[]).await;
    assert!(r.ok(), "{r:?}");
    assert_eq!(response_to_page(&r).unwrap().doc.title, "本機");
    let r = fetcher(1 << 20, 5)
        .fetch(
            &format!("file://{}/nothing.html", dir.path().display()),
            &[],
        )
        .await;
    assert!(r.error.is_some());
}
