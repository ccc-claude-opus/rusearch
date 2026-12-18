//! 萬用字元比對：`*` 比對任意長度（含 0）的字元，`?` 比對一個字元，其他照字面。
//! 用在爬蟲與過濾條件的網址樣式，例如 `https://github.com/*/*`、`*.pdf`。

/// 整個字串要符合樣式。貪婪比對加回溯，最壞 O(|樣式|×|字串|)，不配置記憶體。
pub fn glob_match(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    let (mut i, mut j) = (0, 0);
    // 上一個 * 的位置，和它目前吃到字串的哪裡
    let mut star: Option<(usize, usize)> = None;
    while j < t.len() {
        if i < p.len() && (p[i] == '?' || p[i] == t[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some((i, j));
            i += 1;
        } else if let Some((si, sj)) = star {
            i = si + 1;
            j = sj + 1;
            star = Some((si, sj + 1));
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

/// 符合任一樣式。
pub fn glob_any<S: AsRef<str>>(pats: &[S], s: &str) -> bool {
    pats.iter().any(|p| glob_match(p.as_ref(), s))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob_match("*.pdf", "https://a.org/x.pdf"));
        assert!(!glob_match("*.pdf", "https://a.org/x.pdf?y"));
        assert!(glob_match(
            "https://github.com/*/*",
            "https://github.com/a/b"
        ));
        assert!(glob_match("*.lean-lang.org", "www.lean-lang.org"));
        assert!(!glob_match("*.lean-lang.org", "lean-lang.org"));
        assert!(glob_match("a?c", "abc"));
        assert!(glob_match("*", ""));
        assert!(glob_match("中*文", "中英文"));
        assert!(glob_match("*a*b*c*", "xxaxxbxxcxx"));
        assert!(!glob_match("*a*b*c", "xxaxxbxxcxx"));
        assert!(glob_any(&["x", "*/search?*"], "https://a.org/search?q=1"));
    }
}
