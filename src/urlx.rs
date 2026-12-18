//! URL 正規化與相對網址。用 `url` crate（WHATWG 標準）解析，再做搜尋引擎需要的整理。

use url::Url;

/// 正規化：只收 http/https；主機轉小寫、去掉預設埠和 `#` 片段（`url` 會處理 `.`、`..`、百分比編碼的大小寫）。
/// 不合法時回傳 `None`。
pub fn normalize(s: &str) -> Option<String> {
    let mut u = Url::parse(s.trim()).ok()?;
    clean(&mut u)?;
    Some(u.into())
}

fn clean(u: &mut Url) -> Option<()> {
    if u.scheme() != "http" && u.scheme() != "https" {
        return None;
    }
    u.host_str()?;
    u.set_fragment(None);
    if u.query() == Some("") {
        u.set_query(None);
    }
    // 主機尾端的點
    if let Some(h) = u.host_str()
        && h.ends_with('.')
    {
        let h = h.trim_end_matches('.').to_string();
        u.set_host(Some(&h)).ok()?;
    }
    Some(())
}

/// 把頁面上的連結解成絕對網址並正規化。`javascript:`、`mailto:` 等回傳 `None`。
pub fn resolve(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() || href.starts_with('#') {
        return None;
    }
    let lower = href.get(..11).unwrap_or(href).to_ascii_lowercase();
    if ["javascript:", "mailto:", "tel:", "data:", "ftp:", "file:"]
        .iter()
        .any(|p| lower.starts_with(p))
    {
        return None;
    }
    let b = Url::parse(base).ok()?;
    let mut u = b.join(href).ok()?;
    clean(&mut u)?;
    Some(u.into())
}

/// 主機（小寫，不含埠）。
pub fn host(s: &str) -> Option<String> {
    Url::parse(s)
        .ok()?
        .host_str()
        .map(|h| h.to_ascii_lowercase())
}

/// 主機加埠（有非預設埠時），禮貌延遲以它為單位。
pub fn host_port(s: &str) -> Option<String> {
    let u = Url::parse(s).ok()?;
    let h = u.host_str()?.to_ascii_lowercase();
    Some(match u.port() {
        Some(p) => format!("{h}:{p}"),
        None => h,
    })
}

/// 網站根目錄（`scheme://host[:port]`），找 robots.txt 用。
pub fn origin(s: &str) -> Option<String> {
    let u = Url::parse(s).ok()?;
    Some(u.origin().ascii_serialization())
}

/// 路徑加查詢字串（robots.txt 比對用）。
pub fn path_and_query(s: &str) -> String {
    match Url::parse(s) {
        Ok(u) => match u.query() {
            Some(q) => format!("{}?{}", u.path(), q),
            None => u.path().to_string(),
        },
        Err(_) => "/".into(),
    }
}

/// `host` 是不是 `domain` 或它的子網域。
pub fn host_matches(host: &str, domain: &str) -> bool {
    let h = host.to_ascii_lowercase();
    let d = domain.trim_start_matches('.').to_ascii_lowercase();
    h == d || h.ends_with(&format!(".{d}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm() {
        assert_eq!(
            normalize("HTTP://Example.ORG:80/a/./b/../c#frag").unwrap(),
            "http://example.org/a/c"
        );
        assert_eq!(
            normalize("https://example.org").unwrap(),
            "https://example.org/"
        );
        assert_eq!(
            normalize("https://example.org:8443/x?").unwrap(),
            "https://example.org:8443/x"
        );
        assert_eq!(
            normalize("https://example.org./x?b=2&a=1").unwrap(),
            "https://example.org/x?b=2&a=1"
        );
        assert!(normalize("ftp://example.org/").is_none());
        assert!(normalize("not a url").is_none());
    }

    #[test]
    fn rel() {
        let b = "https://example.org/dir/page.html";
        assert_eq!(
            resolve(b, "other.html").unwrap(),
            "https://example.org/dir/other.html"
        );
        assert_eq!(resolve(b, "../up").unwrap(), "https://example.org/up");
        assert_eq!(resolve(b, "/root#x").unwrap(), "https://example.org/root");
        assert_eq!(
            resolve(b, "//cdn.example.org/a").unwrap(),
            "https://cdn.example.org/a"
        );
        assert_eq!(
            resolve(b, "?q=1").unwrap(),
            "https://example.org/dir/page.html?q=1"
        );
        assert!(resolve(b, "#top").is_none());
        assert!(resolve(b, "javascript:void(0)").is_none());
        assert!(resolve(b, "MAILTO:a@b").is_none());
    }

    #[test]
    fn hosts() {
        assert_eq!(
            host("https://Docs.Example.org:8080/x").unwrap(),
            "docs.example.org"
        );
        assert_eq!(
            host_port("http://127.0.0.1:8080/x").unwrap(),
            "127.0.0.1:8080"
        );
        assert_eq!(
            origin("https://example.org/a/b").unwrap(),
            "https://example.org"
        );
        assert_eq!(path_and_query("https://e.org/a/b?x=1"), "/a/b?x=1");
        assert!(host_matches("docs.github.com", "github.com"));
        assert!(!host_matches("notgithub.com", "github.com"));
    }
}
