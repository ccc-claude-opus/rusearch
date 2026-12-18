//! 抓網頁：用 reqwest 抓一個網址，處理逾時、大小上限、轉址、gzip 和文字編碼，
//! 再把回應轉成 [`FetchedPage`]（一份文件加上連結和 robots 標記）。
//!
//! `file://` 網址直接讀本機檔案，內容型別看副檔名，方便測試和離線建索引。

use crate::doc::Doc;
use crate::html::{self, Link};
use crate::urlx;
use anyhow::Result;
use serde_json::{Map, Value};
use std::time::Duration;

/// 預設 User-Agent。
pub fn default_user_agent() -> String {
    format!(
        "rusearch/{} (+https://github.com/ccc-claude-opus/rusearch)",
        crate::VERSION
    )
}

#[derive(Debug, Clone)]
pub struct FetchOptions {
    pub user_agent: String,
    pub timeout: Duration,
    /// 內文最多讀幾個位元組（解壓後），超過就算失敗。
    pub max_bytes: usize,
    pub max_redirects: usize,
    /// 額外的請求標頭。
    pub headers: Vec<(String, String)>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        FetchOptions {
            user_agent: default_user_agent(),
            timeout: Duration::from_secs(20),
            max_bytes: 5 << 20,
            max_redirects: 5,
            headers: Vec::new(),
        }
    }
}

/// 一次抓取的結果。連線失敗、逾時、檔案太大時 `error` 有值；HTTP 錯誤碼不算 `error`。
#[derive(Debug, Clone, Default)]
pub struct Response {
    pub url: String,
    pub final_url: String,
    pub status: u16,
    pub content_type: String,
    /// 標頭名稱都是小寫。
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub error: Option<String>,
}

impl Response {
    pub fn ok(&self) -> bool {
        self.error.is_none() && (200..300).contains(&self.status)
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let n = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| *k == n)
            .map(|(_, v)| v.as_str())
    }

    /// 內文解碼成文字：Content-Type 的 charset、BOM、HTML 的 `<meta charset>`，都沒有就當 UTF-8。
    pub fn text(&self) -> String {
        decode_body(&self.body, &self.content_type)
    }
}

/// 可以重複使用的抓取器（連線池共用）。
#[derive(Clone)]
pub struct Fetcher {
    client: reqwest::Client,
    opts: FetchOptions,
}

impl Fetcher {
    pub fn new(opts: FetchOptions) -> Result<Fetcher> {
        let client = reqwest::Client::builder()
            .user_agent(opts.user_agent.clone())
            .timeout(opts.timeout)
            .connect_timeout(opts.timeout.min(Duration::from_secs(10)))
            .redirect(reqwest::redirect::Policy::limited(opts.max_redirects))
            .build()?;
        Ok(Fetcher { client, opts })
    }

    pub fn options(&self) -> &FetchOptions {
        &self.opts
    }

    /// 抓一個網址，`extra` 是這次多加的標頭（例如條件請求的 If-None-Match）。
    pub async fn fetch(&self, url: &str, extra: &[(String, String)]) -> Response {
        let mut r = Response {
            url: url.to_string(),
            final_url: url.to_string(),
            ..Default::default()
        };
        if let Some(path) = url.strip_prefix("file://") {
            return self.fetch_file(r, path);
        }
        let mut req = self.client.get(url);
        for (k, v) in self.opts.headers.iter().chain(extra) {
            req = req.header(k.as_str(), v.as_str());
        }
        let mut resp = match req.send().await {
            Ok(x) => x,
            Err(e) => {
                r.error = Some(describe(&e));
                return r;
            }
        };
        r.status = resp.status().as_u16();
        r.final_url = resp.url().to_string();
        r.headers = resp
            .headers()
            .iter()
            .map(|(k, v)| {
                (
                    k.as_str().to_ascii_lowercase(),
                    String::from_utf8_lossy(v.as_bytes()).into_owned(),
                )
            })
            .collect();
        r.content_type = r.header("content-type").unwrap_or("").to_string();
        if let Some(n) = resp.content_length()
            && n as usize > self.opts.max_bytes
        {
            r.error = Some(format!(
                "檔案太大：{n} 位元組，上限 {}",
                self.opts.max_bytes
            ));
            return r;
        }
        loop {
            match resp.chunk().await {
                Ok(Some(c)) => {
                    if r.body.len() + c.len() > self.opts.max_bytes {
                        r.error =
                            Some(format!("檔案太大：超過上限 {} 位元組", self.opts.max_bytes));
                        r.body.clear();
                        return r;
                    }
                    r.body.extend_from_slice(&c);
                }
                Ok(None) => break,
                Err(e) => {
                    r.error = Some(describe(&e));
                    return r;
                }
            }
        }
        r
    }

    fn fetch_file(&self, mut r: Response, path: &str) -> Response {
        let path = percent_decode(path);
        match std::fs::metadata(&path) {
            Ok(m) if m.len() as usize > self.opts.max_bytes => {
                r.error = Some(format!("檔案太大：{} 位元組", m.len()));
            }
            Ok(_) => match std::fs::read(&path) {
                Ok(b) => {
                    r.status = 200;
                    r.content_type = guess_content_type(&r.url).to_string();
                    r.body = b;
                }
                Err(e) => r.error = Some(format!("讀不到 {path}：{e}")),
            },
            Err(e) => r.error = Some(format!("讀不到 {path}：{e}")),
        }
        r
    }
}

fn describe(e: &reqwest::Error) -> String {
    let kind = if e.is_timeout() {
        "逾時"
    } else if e.is_redirect() {
        "轉址太多次"
    } else if e.is_connect() {
        "連不上"
    } else if e.is_decode() || e.is_body() {
        "讀取內文失敗"
    } else {
        "抓取失敗"
    };
    // 把底層原因串起來，方便看是 DNS、TLS 還是其他問題
    let mut msg = format!("{kind}：{e}");
    let mut src = std::error::Error::source(e);
    while let Some(s) = src {
        msg.push_str(&format!("：{s}"));
        src = s.source();
    }
    msg
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 依副檔名猜內容型別（給 file:// 用）。
pub fn guess_content_type(url: &str) -> &'static str {
    let path = url
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if path.ends_with(".html") || path.ends_with(".htm") || path.ends_with('/') {
        "text/html"
    } else if path.ends_with(".md") || path.ends_with(".markdown") {
        "text/markdown"
    } else if path.ends_with(".txt") {
        "text/plain"
    } else {
        "application/octet-stream"
    }
}

pub fn is_html_type(ct: &str) -> bool {
    let ct = ct.trim_start().to_ascii_lowercase();
    ct.starts_with("text/html") || ct.starts_with("application/xhtml")
}

pub fn is_text_type(ct: &str) -> bool {
    let ct = ct.trim_start().to_ascii_lowercase();
    ct.starts_with("text/plain")
        || ct.starts_with("text/markdown")
        || ct.starts_with("text/x-markdown")
}

/// 從 Content-Type 取 charset。
pub fn charset_of(ct: &str) -> Option<&str> {
    ct.split(';').skip(1).find_map(|p| {
        let (k, v) = p.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case("charset")
            .then(|| v.trim().trim_matches(['"', '\'']))
    })
}

/// 在 HTML 開頭 1024 位元組找 `<meta charset=…>` 或 `<meta http-equiv=content-type content="…charset=…">`。
pub fn sniff_meta_charset(body: &[u8]) -> Option<String> {
    let head = &body[..body.len().min(1024)];
    let s = String::from_utf8_lossy(head).to_ascii_lowercase();
    let mut rest = s.as_str();
    while let Some(i) = rest.find("<meta") {
        rest = &rest[i + 5..];
        let end = rest.find('>').unwrap_or(rest.len());
        let tag = &rest[..end];
        if let Some(j) = tag.find("charset") {
            let v = tag[j + 7..].trim_start();
            if let Some(v) = v.strip_prefix('=') {
                let v = v.trim_start().trim_start_matches(['"', '\'']);
                let name: String = v
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
                    .collect();
                if !name.is_empty() {
                    return Some(name);
                }
            }
        }
    }
    None
}

/// 內文解碼。順序：BOM、Content-Type 的 charset、HTML meta、UTF-8。不認得的編碼當 UTF-8；
/// 不合法的位元組換成 U+FFFD，不會失敗。
pub fn decode_body(body: &[u8], content_type: &str) -> String {
    if let Some((enc, bom)) = encoding_rs::Encoding::for_bom(body) {
        return enc.decode_without_bom_handling(&body[bom..]).0.into_owned();
    }
    let label = charset_of(content_type).map(|s| s.to_string()).or_else(|| {
        (is_html_type(content_type) || content_type.is_empty())
            .then(|| sniff_meta_charset(body))
            .flatten()
    });
    let enc = label
        .and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes()))
        .unwrap_or(encoding_rs::UTF_8);
    // HTML 規格：宣告 UTF-16 的 meta 其實是 UTF-8（沒有 BOM 就不是真的 UTF-16）
    let enc = if enc == encoding_rs::UTF_16LE || enc == encoding_rs::UTF_16BE {
        encoding_rs::UTF_8
    } else {
        enc
    };
    enc.decode_without_bom_handling(body).0.into_owned()
}

/// 從 Markdown 或純文字抓連結：`[文字](網址)`、`<網址>` 和裸露的 http(s) 網址。
pub fn text_links(body: &str, base: Option<&str>) -> Vec<Link> {
    let mut out: Vec<Link> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let stop = |c: char| c.is_whitespace() || matches!(c, ')' | '>' | '"' | '\'' | ']' | '<');
    let mut push = |raw: &str, text: &str, out: &mut Vec<Link>| {
        let r = raw.trim_end_matches(['.', ',', ';', ':', '!', '?', '。', '，']);
        let abs = match base {
            Some(b) => urlx::resolve(b, r),
            None => urlx::normalize(r),
        };
        if let Some(u) = abs
            && (u.starts_with("http://") || u.starts_with("https://"))
            && seen.insert(u.clone())
        {
            out.push(Link {
                url: u,
                text: text.to_string(),
                nofollow: false,
            });
        }
    };
    let b = body.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let rest = &body[i..];
        // [文字](網址)
        if b[i] == b'['
            && let Some(close) = rest.find("](")
            && !rest[1..close].contains('\n')
        {
            let target = &rest[close + 2..];
            let end = target.find(stop).unwrap_or(target.len());
            push(&target[..end], rest[1..close].trim(), &mut out);
            i += close + 2 + end;
            continue;
        }
        if b[i] == b'<' && (rest[1..].starts_with("http://") || rest[1..].starts_with("https://")) {
            let t = &rest[1..];
            let end = t.find(stop).unwrap_or(t.len());
            push(&t[..end], "", &mut out);
            i += 1 + end;
            continue;
        }
        if (rest.starts_with("http://") || rest.starts_with("https://"))
            && (i == 0 || {
                let prev = body[..i].chars().next_back().unwrap();
                !(prev.is_alphanumeric() || prev == '(' || prev == '/')
            })
        {
            let end = rest.find(stop).unwrap_or(rest.len());
            push(&rest[..end], "", &mut out);
            i += end;
            continue;
        }
        i += rest.chars().next().map(|c| c.len_utf8()).unwrap_or(1);
    }
    out
}

/// 抓下來的頁面：轉好的文件，加上連結和 robots 標記。
#[derive(Debug, Clone, Default)]
pub struct FetchedPage {
    pub doc: Doc,
    pub links: Vec<Link>,
    pub noindex: bool,
    pub nofollow: bool,
}

/// 把回應轉成頁面；不支援的內容型別回傳 `None`。
///
/// HTML：標題、description（放在內文最前面，也記在 meta）、lang、canonical；
/// 純文字與 Markdown：第一個非空行當標題（去掉 `#`）。
/// 有 ETag、Last-Modified 時記在 meta，之後更新可以用條件請求。
pub fn response_to_page(r: &Response) -> Option<FetchedPage> {
    let url = urlx::normalize(&r.final_url).unwrap_or_else(|| r.final_url.clone());
    let text = r.text();
    let looks_html = r.content_type.is_empty() && {
        let head = &text[..text.len().min(2048)].to_ascii_lowercase();
        head.contains("<html") || head.contains("<!doctype html")
    };
    let mut meta = Map::new();
    let page = if is_html_type(&r.content_type) || looks_html {
        let p = html::extract(&text, Some(&url));
        let body = if p.description.is_empty() {
            p.text
        } else {
            format!("{}\n\n{}", p.description, p.text)
        };
        if !p.description.is_empty() {
            meta.insert("description".into(), Value::String(p.description));
        }
        if !p.lang.is_empty() {
            meta.insert("lang".into(), Value::String(p.lang));
        }
        if let Some(c) = p.canonical {
            meta.insert("canonical".into(), Value::String(c));
        }
        FetchedPage {
            doc: Doc::new(&url, &url, p.title.trim(), &body),
            links: p.links,
            noindex: p.noindex,
            nofollow: p.nofollow,
        }
    } else if is_text_type(&r.content_type) {
        let title = text
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("")
            .trim()
            .trim_start_matches('#')
            .trim();
        FetchedPage {
            doc: Doc::new(&url, &url, title, &text),
            links: text_links(&text, Some(&url)),
            ..Default::default()
        }
    } else {
        return None;
    };
    let mut page = page;
    for (h, k) in [("etag", "etag"), ("last-modified", "lastModified")] {
        if let Some(v) = r.header(h) {
            meta.insert(k.into(), Value::String(v.to_string()));
        }
    }
    page.doc.meta = meta;
    Some(page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charset_from_header_and_meta() {
        assert_eq!(charset_of("text/html; charset=Big5"), Some("Big5"));
        assert_eq!(charset_of("text/html;charset=\"utf-8\""), Some("utf-8"));
        assert_eq!(charset_of("text/html"), None);
        assert_eq!(
            sniff_meta_charset(b"<html><head><meta charset=\"shift_jis\">").as_deref(),
            Some("shift_jis")
        );
        assert_eq!(
            sniff_meta_charset(
                b"<meta http-equiv=\"Content-Type\" content=\"text/html; charset=gb2312\">"
            )
            .as_deref(),
            Some("gb2312")
        );
    }

    #[test]
    fn decodes_legacy_encodings() {
        let (big5, _, _) = encoding_rs::BIG5.encode("搜尋引擎");
        assert_eq!(decode_body(&big5, "text/html; charset=big5"), "搜尋引擎");
        let mut sj = b"<meta charset=shift_jis>".to_vec();
        sj.extend_from_slice(&encoding_rs::SHIFT_JIS.encode("検索エンジン").0);
        assert!(decode_body(&sj, "text/html").ends_with("検索エンジン"));
        let gbk = encoding_rs::GBK.encode("搜索引擎").0;
        assert_eq!(decode_body(&gbk, "text/plain; charset=gbk"), "搜索引擎");
        // BOM 優先
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("中文".as_bytes());
        assert_eq!(decode_body(&bom, "text/html; charset=big5"), "中文");
        // 壞掉的 UTF-8 不會失敗
        assert_eq!(decode_body(b"a\xffb", ""), "a\u{FFFD}b");
    }

    #[test]
    fn markdown_links() {
        let t = "看 [說明](doc/a.md) 和 <https://x.org/b> 還有 https://y.org/c。";
        let ls = text_links(t, Some("https://h.org/dir/readme.md"));
        let urls: Vec<_> = ls.iter().map(|l| l.url.as_str()).collect();
        assert_eq!(
            urls,
            [
                "https://h.org/dir/doc/a.md",
                "https://x.org/b",
                "https://y.org/c"
            ]
        );
        assert_eq!(ls[0].text, "說明");
    }

    #[test]
    fn page_from_html_response() {
        let r = Response {
            url: "https://ex.org/a".into(),
            final_url: "https://ex.org/a".into(),
            status: 200,
            content_type: "text/html; charset=utf-8".into(),
            headers: vec![("etag".into(), "\"v1\"".into())],
            body: r#"<html lang="zh-TW"><head><title> 首頁 </title>
<meta name="description" content="一個測試頁">
<meta name="robots" content="nofollow"></head>
<body><p>內文</p><a href="/b">下一頁</a></body></html>"#
                .as_bytes()
                .to_vec(),
            error: None,
        };
        let p = response_to_page(&r).unwrap();
        assert_eq!(p.doc.title, "首頁");
        assert!(p.doc.body.starts_with("一個測試頁\n\n"));
        assert!(p.doc.body.contains("內文"));
        assert_eq!(p.doc.meta["lang"], "zh-tw");
        assert_eq!(p.doc.meta["etag"], "\"v1\"");
        assert!(p.nofollow && !p.noindex);
        assert_eq!(p.links[0].url, "https://ex.org/b");
        // 不支援的型別
        let img = Response {
            content_type: "image/png".into(),
            ..r
        };
        assert!(response_to_page(&img).is_none());
    }

    #[test]
    fn markdown_title() {
        let r = Response {
            final_url: "https://ex.org/README.md".into(),
            status: 200,
            content_type: "text/markdown".into(),
            body: "\n# 標題\n\n內容".as_bytes().to_vec(),
            ..Default::default()
        };
        let p = response_to_page(&r).unwrap();
        assert_eq!(p.doc.title, "標題");
    }
}
