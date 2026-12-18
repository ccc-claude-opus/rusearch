//! HTML 轉文字：一次掃過位元組，不建 DOM。
//!
//! 取出標題、meta description、`<html lang>`、canonical、robots meta、連結（含 `rel=nofollow`），
//! 略過 script、style 等不會顯示的內容；區塊元素之間換行，連續空白合成一個。

use crate::urlx;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Link {
    pub url: String,
    pub text: String,
    pub nofollow: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Page {
    pub title: String,
    pub description: String,
    pub lang: String,
    pub text: String,
    pub links: Vec<Link>,
    pub canonical: Option<String>,
    pub noindex: bool,
    pub nofollow: bool,
}

/// 不顯示內容的元素。
const SKIP: &[&str] = &[
    "script", "style", "noscript", "template", "svg", "math", "iframe", "object", "canvas",
];
/// 前後要換行的元素。
const BLOCK: &[&str] = &[
    "p",
    "div",
    "br",
    "li",
    "ul",
    "ol",
    "tr",
    "td",
    "th",
    "table",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "section",
    "article",
    "header",
    "footer",
    "nav",
    "aside",
    "main",
    "pre",
    "blockquote",
    "dd",
    "dt",
    "dl",
    "hr",
    "form",
    "figure",
    "figcaption",
    "summary",
    "details",
    "title",
];

struct Tag<'a> {
    name: String,
    closing: bool,
    attrs: Vec<(String, String)>,
    _raw: &'a str,
}

impl Tag<'_> {
    fn attr(&self, k: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(a, _)| a == k)
            .map(|(_, v)| v.as_str())
    }
}

/// 解析從 `<` 開始的標籤，回傳 (標籤, 結束位置)。
fn parse_tag(s: &str, start: usize) -> Option<(Tag<'_>, usize)> {
    let b = s.as_bytes();
    let mut i = start + 1;
    let closing = i < b.len() && b[i] == b'/';
    if closing {
        i += 1;
    }
    let ns = i;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'-' || b[i] == b':') {
        i += 1;
    }
    if i == ns {
        return None;
    }
    let name = s[ns..i].to_ascii_lowercase();
    let mut attrs = Vec::new();
    loop {
        while i < b.len() && (b[i].is_ascii_whitespace() || b[i] == b'/') {
            i += 1;
        }
        if i >= b.len() {
            return Some((
                Tag {
                    name,
                    closing,
                    attrs,
                    _raw: &s[start..],
                },
                b.len(),
            ));
        }
        if b[i] == b'>' {
            return Some((
                Tag {
                    name,
                    closing,
                    attrs,
                    _raw: &s[start..=i],
                },
                i + 1,
            ));
        }
        let ks = i;
        while i < b.len()
            && !b[i].is_ascii_whitespace()
            && b[i] != b'='
            && b[i] != b'>'
            && b[i] != b'/'
        {
            i += 1;
        }
        let key = s[ks..i].to_ascii_lowercase();
        while i < b.len() && b[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut val = String::new();
        if i < b.len() && b[i] == b'=' {
            i += 1;
            while i < b.len() && b[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < b.len() && (b[i] == b'"' || b[i] == b'\'') {
                let q = b[i];
                i += 1;
                let vs = i;
                while i < b.len() && b[i] != q {
                    i += 1;
                }
                val = decode_entities(&s[vs..i]);
                i = (i + 1).min(b.len());
            } else {
                let vs = i;
                while i < b.len() && !b[i].is_ascii_whitespace() && b[i] != b'>' {
                    i += 1;
                }
                val = decode_entities(&s[vs..i]);
            }
        }
        if !key.is_empty() {
            attrs.push((key, val));
        } else if i < b.len() && b[i] != b'>' {
            i += 1;
        }
    }
}

fn find_ci(hay: &str, from: usize, needle: &str) -> Option<usize> {
    let h = hay.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() {
        return Some(from);
    }
    let mut i = from;
    while i + n.len() <= h.len() {
        if h[i..i + n.len()].eq_ignore_ascii_case(n) {
            return Some(i);
        }
        i += 1;
    }
    None
}

/// 解出 HTML 實體。
pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[1..]
            .find(|c: char| c == ';' || c == '&' || c.is_whitespace() || c == '<')
            .map(|e| e + 1);
        match end {
            Some(e) if e <= 12 && rest.as_bytes().get(e) == Some(&b';') => {
                let name = &rest[1..e];
                if let Some(c) = entity(name) {
                    out.push_str(c);
                    rest = &rest[e + 1..];
                    continue;
                }
                if let Some(num) = name.strip_prefix('#') {
                    let v = if let Some(h) = num.strip_prefix(['x', 'X']) {
                        u32::from_str_radix(h, 16).ok()
                    } else {
                        num.parse().ok()
                    };
                    if let Some(c) = v.and_then(char::from_u32) {
                        out.push(c);
                        rest = &rest[e + 1..];
                        continue;
                    }
                }
                out.push('&');
                rest = &rest[1..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<&'static str> {
    Some(match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "mdash" => "—",
        "ndash" => "–",
        "hellip" => "…",
        "lsquo" => "‘",
        "rsquo" => "’",
        "ldquo" => "“",
        "rdquo" => "”",
        "laquo" => "«",
        "raquo" => "»",
        "middot" => "·",
        "bull" => "•",
        "times" => "×",
        "divide" => "÷",
        "deg" => "°",
        "euro" => "€",
        "pound" => "£",
        "yen" => "¥",
        "cent" => "¢",
        "sect" => "§",
        "para" => "¶",
        "larr" => "←",
        "rarr" => "→",
        "uarr" => "↑",
        "darr" => "↓",
        "harr" => "↔",
        "rArr" => "⇒",
        "forall" => "∀",
        "exist" => "∃",
        "lambda" => "λ",
        "alpha" => "α",
        "beta" => "β",
        "gamma" => "γ",
        "le" => "≤",
        "ge" => "≥",
        "ne" => "≠",
        "zwj" | "zwnj" | "shy" | "lrm" | "rlm" => "",
        _ => return None,
    })
}

/// 收集文字：連續空白合成一個，區塊之間換行。
struct TextBuf {
    out: String,
    pending_space: bool,
    pending_newline: bool,
}

impl TextBuf {
    fn new() -> TextBuf {
        TextBuf {
            out: String::new(),
            pending_space: false,
            pending_newline: false,
        }
    }
    fn push(&mut self, s: &str) {
        for c in s.chars() {
            if c.is_whitespace() {
                self.pending_space = true;
            } else {
                if !self.out.is_empty() {
                    if self.pending_newline {
                        self.out.push('\n');
                    } else if self.pending_space {
                        self.out.push(' ');
                    }
                }
                self.pending_space = false;
                self.pending_newline = false;
                self.out.push(c);
            }
        }
    }
    fn newline(&mut self) {
        self.pending_newline = true;
    }
}

/// 解析 HTML。`base` 是頁面網址（解相對連結用）；沒有時連結保留原樣（只收絕對網址）。
pub fn extract(html: &str, base: Option<&str>) -> Page {
    let mut page = Page::default();
    let mut text = TextBuf::new();
    let mut title = String::new();
    let mut in_title = false;
    let mut base_url: Option<String> = base.map(|s| s.to_string());
    // 目前的連結：(在 links 裡的索引, 文字起點)
    let mut cur_link: Option<(usize, String)> = None;
    let b = html.as_bytes();
    let mut i = 0;
    let mut text_start = 0;
    let flush = |from: usize,
                 to: usize,
                 text: &mut TextBuf,
                 title: &mut String,
                 in_title: bool,
                 cur: &mut Option<(usize, String)>| {
        if from < to {
            let raw = &html[from..to];
            let t = decode_entities(raw);
            if in_title {
                title.push_str(&t);
            } else {
                text.push(&t);
                if let Some((_, lt)) = cur.as_mut() {
                    lt.push_str(&t);
                }
            }
        }
    };
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        // 註解、doctype、CDATA
        if html[i..].starts_with("<!--") {
            flush(
                text_start,
                i,
                &mut text,
                &mut title,
                in_title,
                &mut cur_link,
            );
            i = html[i + 4..]
                .find("-->")
                .map(|e| i + 4 + e + 3)
                .unwrap_or(b.len());
            text_start = i;
            continue;
        }
        if html[i..].starts_with("<!") || html[i..].starts_with("<?") {
            flush(
                text_start,
                i,
                &mut text,
                &mut title,
                in_title,
                &mut cur_link,
            );
            i = html[i..].find('>').map(|e| i + e + 1).unwrap_or(b.len());
            text_start = i;
            continue;
        }
        let Some((tag, end)) = parse_tag(html, i) else {
            i += 1;
            continue;
        };
        flush(
            text_start,
            i,
            &mut text,
            &mut title,
            in_title,
            &mut cur_link,
        );
        i = end;
        text_start = end;
        let name = tag.name.as_str();
        if tag.closing {
            match name {
                "title" => in_title = false,
                "a" => {
                    if let Some((k, t)) = cur_link.take() {
                        let mut tb = TextBuf::new();
                        tb.push(&t);
                        page.links[k].text = tb.out;
                    }
                }
                _ => {}
            }
            if BLOCK.contains(&name) {
                text.newline();
            }
            continue;
        }
        if SKIP.contains(&name) {
            // 跳到對應的結束標籤
            let close = format!("</{name}");
            i = find_ci(html, i, &close)
                .map(|e| html[e..].find('>').map(|g| e + g + 1).unwrap_or(b.len()))
                .unwrap_or(b.len());
            text_start = i;
            continue;
        }
        if BLOCK.contains(&name) {
            text.newline();
        }
        match name {
            "html" => {
                if let Some(l) = tag.attr("lang") {
                    page.lang = l.trim().to_ascii_lowercase();
                }
            }
            "title" => {
                if title.is_empty() {
                    in_title = true;
                }
            }
            "base" => {
                if let (Some(h), Some(b0)) = (tag.attr("href"), base_url.as_deref())
                    && let Some(u) = urlx::resolve(b0, h)
                {
                    base_url = Some(u);
                }
            }
            "meta" => {
                let key = tag
                    .attr("name")
                    .or(tag.attr("property"))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let content = tag.attr("content").unwrap_or("");
                match key.as_str() {
                    "description" | "og:description" => {
                        if page.description.is_empty() {
                            let mut tb = TextBuf::new();
                            tb.push(content);
                            page.description = tb.out;
                        }
                    }
                    "robots" => {
                        let c = content.to_ascii_lowercase();
                        if c.contains("noindex") || c.contains("none") {
                            page.noindex = true;
                        }
                        if c.contains("nofollow") || c.contains("none") {
                            page.nofollow = true;
                        }
                    }
                    _ => {}
                }
            }
            "link" => {
                let rel = tag.attr("rel").unwrap_or("").to_ascii_lowercase();
                if rel.split_whitespace().any(|r| r == "canonical")
                    && let Some(h) = tag.attr("href")
                {
                    page.canonical = match base_url.as_deref() {
                        Some(b0) => urlx::resolve(b0, h),
                        None => urlx::normalize(h),
                    };
                }
            }
            "a" | "area" => {
                if let Some(h) = tag.attr("href") {
                    let u = match base_url.as_deref() {
                        Some(b0) => urlx::resolve(b0, h),
                        None => urlx::normalize(h),
                    };
                    if let Some(u) = u {
                        let rel = tag.attr("rel").unwrap_or("").to_ascii_lowercase();
                        let nofollow = rel
                            .split_whitespace()
                            .any(|r| r == "nofollow" || r == "ugc" || r == "sponsored");
                        page.links.push(Link {
                            url: u,
                            text: String::new(),
                            nofollow,
                        });
                        if name == "a" {
                            cur_link = Some((page.links.len() - 1, String::new()));
                        }
                    }
                }
            }
            "img" => {
                if let Some(alt) = tag.attr("alt")
                    && !alt.trim().is_empty()
                {
                    text.push(" ");
                    text.push(alt);
                    text.push(" ");
                }
            }
            _ => {}
        }
    }
    flush(
        text_start,
        b.len(),
        &mut text,
        &mut title,
        in_title,
        &mut cur_link,
    );
    if let Some((k, t)) = cur_link.take() {
        let mut tb = TextBuf::new();
        tb.push(&t);
        page.links[k].text = tb.out;
    }
    let mut tb = TextBuf::new();
    tb.push(&title);
    page.title = tb.out;
    // 標題在文字開頭時去掉，避免內文重複
    let mut body = text.out;
    if !page.title.is_empty() && body.starts_with(&page.title) {
        body = body[page.title.len()..].trim_start().to_string();
    }
    page.text = body;
    page
}

#[cfg(test)]
mod tests {
    use super::*;

    const HTML: &str = r#"<!DOCTYPE html>
<html lang="zh-TW"><head>
<meta charset="utf-8"><title> 搜尋 &amp; 引擎 </title>
<meta name="description" content="一個 &quot;測試&quot; 頁面">
<meta name="robots" content="NOFOLLOW">
<link rel="canonical" href="/canon">
<style>body { color: red }</style>
<script>var x = "<a href='/no'>";</script>
</head><body>
<!-- comment <a href="/hidden"> -->
<h1>Hello&nbsp;World</h1><p>First   para with <a href="other.html" rel="nofollow">a <b>link</b></a>.</p>
<p>Second&#x21; &#169; <a href=/abs>abs</a> <a href="mailto:x@y">mail</a> <a href="https://Other.org/X#y">ext</a></p>
<img src="a.png" alt="picture">
<SCRIPT type="text/javascript">alert(1)</SCRIPT>
<p>end</p>
</body></html>"#;

    #[test]
    fn extract_page() {
        let p = extract(HTML, Some("https://example.org/dir/page.html"));
        assert_eq!(p.title, "搜尋 & 引擎");
        assert_eq!(p.description, "一個 \"測試\" 頁面");
        assert_eq!(p.lang, "zh-tw");
        assert!(p.nofollow && !p.noindex);
        assert_eq!(p.canonical.as_deref(), Some("https://example.org/canon"));
        assert!(
            p.text.starts_with("Hello World\nFirst para with a link."),
            "{}",
            p.text
        );
        assert!(p.text.contains("Second! ©"));
        assert!(p.text.contains("picture"));
        assert!(!p.text.contains("alert"));
        assert!(!p.text.contains("color"));
        assert!(p.text.ends_with("end"));
        let urls: Vec<&str> = p.links.iter().map(|l| l.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://example.org/dir/other.html",
                "https://example.org/abs",
                "https://other.org/X"
            ]
        );
        assert!(p.links[0].nofollow);
        assert_eq!(p.links[0].text, "a link");
        assert!(!p.links[1].nofollow);
    }

    #[test]
    fn entities() {
        assert_eq!(
            decode_entities("a &lt;b&gt; &#65;&#x42; &unknown; & x"),
            "a <b> AB &unknown; & x"
        );
    }

    #[test]
    fn broken_html() {
        let p = extract(
            "<p>unclosed <a href='x'>link <b>bold",
            Some("https://e.org/"),
        );
        assert_eq!(p.text, "unclosed link bold");
        assert_eq!(p.links[0].text, "link bold");
        let p = extract("a < b and c > d", None);
        assert_eq!(p.text, "a < b and c > d");
    }
}
