//! robots.txt，照 RFC 9309：
//! - 依 `User-agent` 分組，挑名稱是我們 user-agent 一部分的組，沒有就用 `*` 組；
//! - `Allow` / `Disallow` 是路徑前綴，支援 `*` 和結尾 `$`；最長的規則優先，一樣長時 `Allow` 優先；
//! - 另外讀 `Crawl-delay`（非標準但常見）。

use crate::glob::glob_match;

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub allow: bool,
    pub pattern: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Robots {
    pub rules: Vec<Rule>,
    pub crawl_delay_secs: Option<f64>,
    /// 整個網站不准爬（例如 robots.txt 回 5xx 或連不上）。
    pub disallow_all: bool,
}

#[derive(Default)]
struct Group {
    agents: Vec<String>,
    rules: Vec<Rule>,
    delay: Option<f64>,
}

impl Robots {
    pub fn allow_all() -> Robots {
        Robots::default()
    }

    pub fn deny_all() -> Robots {
        Robots {
            disallow_all: true,
            ..Default::default()
        }
    }

    /// 依抓 robots.txt 的結果決定：2xx 解析、4xx 全部允許、其他（5xx、連不上）全部不准。
    pub fn from_response(status: u16, error: bool, body: &str, agent: &str) -> Robots {
        if error {
            Robots::deny_all()
        } else if (200..300).contains(&status) {
            Robots::parse(body, agent)
        } else if (400..500).contains(&status) {
            Robots::allow_all()
        } else {
            Robots::deny_all()
        }
    }

    /// 解析 robots.txt；`agent` 是我們的 user-agent 名稱（例如 `rusearch`）。
    pub fn parse(content: &str, agent: &str) -> Robots {
        let agent = agent.to_lowercase();
        let mut groups: Vec<Group> = Vec::new();
        let mut cur = Group::default();
        let mut last_was_agent = false;
        for raw in content.lines() {
            let line = raw.split('#').next().unwrap_or("").trim();
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let value = v.trim();
            if key == "user-agent" {
                if !last_was_agent && !cur.agents.is_empty() {
                    groups.push(std::mem::take(&mut cur));
                }
                cur.agents.push(value.to_lowercase());
                last_was_agent = true;
                continue;
            }
            last_was_agent = false;
            match key.as_str() {
                // 空的 Disallow 等於全部允許，不加規則
                "allow" | "disallow" if !value.is_empty() => cur.rules.push(Rule {
                    allow: key == "allow",
                    pattern: value.to_string(),
                }),
                "crawl-delay" => cur.delay = value.parse().ok().filter(|d: &f64| d.is_finite()),
                _ => {}
            }
        }
        if !cur.agents.is_empty() {
            groups.push(cur);
        }
        let specific: Vec<&Group> = groups
            .iter()
            .filter(|g| {
                g.agents
                    .iter()
                    .any(|a| a != "*" && !a.is_empty() && agent.contains(a.as_str()))
            })
            .collect();
        let chosen: Vec<&Group> = if specific.is_empty() {
            groups
                .iter()
                .filter(|g| g.agents.iter().any(|a| a == "*"))
                .collect()
        } else {
            specific
        };
        Robots {
            rules: chosen
                .iter()
                .flat_map(|g| g.rules.iter().cloned())
                .collect(),
            crawl_delay_secs: chosen.iter().rev().find_map(|g| g.delay),
            disallow_all: false,
        }
    }

    /// 路徑（含查詢字串）是否允許抓取。
    pub fn allowed(&self, path_and_query: &str) -> bool {
        if self.disallow_all {
            return false;
        }
        let mut best: Option<&Rule> = None;
        for r in &self.rules {
            if rule_matches(&r.pattern, path_and_query) {
                best = match best {
                    Some(b)
                        if r.pattern.len() < b.pattern.len()
                            || (r.pattern.len() == b.pattern.len() && !r.allow) =>
                    {
                        Some(b)
                    }
                    _ => Some(r),
                };
            }
        }
        best.is_none_or(|r| r.allow)
    }
}

/// 結尾 `$` 表示要比對到路徑結尾，否則是前綴比對。
fn rule_matches(pattern: &str, path: &str) -> bool {
    match pattern.strip_suffix('$') {
        Some(p) => glob_match(p, path),
        None => {
            if !pattern.contains('*') && !pattern.contains('?') {
                path.starts_with(pattern)
            } else {
                glob_match(&format!("{pattern}*"), path)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TXT: &str = "
User-agent: *
Disallow: /private/
Allow: /private/ok.html
Disallow: /*.pdf$
Crawl-delay: 2

User-agent: badbot
User-agent: otherbot
Disallow: /

User-agent: rusearch
Disallow: /no-rusearch
";

    #[test]
    fn generic_group() {
        let r = Robots::parse(TXT, "somebot");
        assert!(!r.allowed("/private/x.html"));
        assert!(r.allowed("/private/ok.html"));
        assert!(!r.allowed("/a/b.pdf"));
        assert!(r.allowed("/a/b.pdf?x"));
        assert!(r.allowed("/"));
        assert_eq!(r.crawl_delay_secs, Some(2.0));
    }

    #[test]
    fn specific_groups() {
        assert!(!Robots::parse(TXT, "otherbot").allowed("/"));
        let r = Robots::parse(TXT, "rusearch");
        assert!(!r.allowed("/no-rusearch/x"));
        assert!(r.allowed("/private/x.html"));
        assert_eq!(r.crawl_delay_secs, None);
    }

    #[test]
    fn status_codes() {
        assert!(Robots::from_response(404, false, "", "x").allowed("/a"));
        assert!(!Robots::from_response(503, false, "", "x").allowed("/a"));
        assert!(!Robots::from_response(0, true, "", "x").allowed("/a"));
        assert!(Robots::parse("User-agent: *\nDisallow:\n", "x").allowed("/a"));
    }
}
