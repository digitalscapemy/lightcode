//! Path building for the shortcuts editor. Pure, so the editor and the save
//! agree on exactly the same folder for a project or account.

fn is_sep(c: char) -> bool {
    c == '\\' || c == '/'
}

/// A bare drive or root: `C:\`, `C:/`, `/`, `\`.
fn is_bare_root(s: &str) -> bool {
    let b = s.as_bytes();
    match b.len() {
        1 => is_sep(b[0] as char),
        3 => b[0].is_ascii_alphabetic() && b[1] == b':' && is_sep(b[2] as char),
        _ => false,
    }
}

/// Join path parts with `sep`, dropping stray separators at the seams.
pub fn join_path(sep: char, parts: &[&str]) -> String {
    let cleaned: Vec<String> = parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let mut s = p.trim();
            if i > 0 {
                s = s.trim_start_matches(is_sep);
            }
            // Keep a bare drive/root ("C:\", "/") intact; trim the rest.
            if !is_bare_root(s) {
                s = s.trim_end_matches(is_sep);
            }
            s.to_string()
        })
        .filter(|s| !s.is_empty())
        .collect();
    let mut out = String::new();
    for (i, part) in cleaned.iter().enumerate() {
        if i > 0 && !out.ends_with(is_sep) {
            out.push(sep);
        }
        out.push_str(part);
    }
    out
}

/// `<root>\<category>\<name>`, or `<root>\<name>` without a category.
pub fn project_target(root: &str, category: Option<&str>, name: &str, sep: char) -> String {
    match category.filter(|c| !c.is_empty()) {
        Some(c) => join_path(sep, &[root, c, name]),
        None => join_path(sep, &[root, name]),
    }
}

/// `<home>\.claude-<name>`: one config dir per account. Codex and Antigravity
/// accounts pass their own prefix (`.codex-`, `.agy-`).
pub fn account_target(home: &str, name: &str, sep: char, prefix: &str) -> String {
    join_path(sep, &[home, &format!("{prefix}{name}")])
}

/// A category becomes a folder name, so it must be one on every OS.
pub fn is_valid_category(category: &str) -> bool {
    let c = category.trim();
    if c.is_empty() || c == "." || c == ".." || c != category {
        return false;
    }
    if c.chars().any(|ch| matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || (ch as u32) < 0x20) {
        return false;
    }
    if c.ends_with(['.', ' ']) {
        return false; // Windows strips these silently
    }
    let lower = c.to_ascii_lowercase();
    let reserved = matches!(lower.as_str(), "con" | "prn" | "aux" | "nul")
        || ((lower.starts_with("com") || lower.starts_with("lpt"))
            && lower.len() == 4
            && lower.as_bytes()[3].is_ascii_digit());
    !reserved
}

/// True when `child` sits inside `root` (case-insensitive on Windows).
pub fn is_inside(root: &str, child: &str, case_insensitive: bool) -> bool {
    let norm = |p: &str| -> String {
        let mut s = String::with_capacity(p.len());
        let mut last_sep = false;
        for ch in p.chars() {
            if is_sep(ch) {
                if !last_sep {
                    s.push('/');
                }
                last_sep = true;
            } else {
                s.push(ch);
                last_sep = false;
            }
        }
        if s.ends_with('/') {
            s.pop();
        }
        if case_insensitive { s.to_lowercase() } else { s }
    };
    let r = norm(root);
    let c = norm(child);
    !r.is_empty() && c.starts_with(&format!("{r}/")) && !c.split('/').any(|part| part == "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joins_without_doubling_separators() {
        assert_eq!(join_path('\\', &[r"C:\Projects\", r"\Web", "shop"]), r"C:\Projects\Web\shop");
        assert_eq!(join_path('/', &["/home/me/", "work"]), "/home/me/work");
    }

    #[test]
    fn keeps_a_bare_drive_root() {
        assert_eq!(join_path('\\', &[r"C:\", "shop"]), r"C:\shop");
        assert_eq!(join_path('/', &["/", "shop"]), "/shop");
    }

    #[test]
    fn puts_the_project_under_its_category_or_straight_under_the_root() {
        assert_eq!(project_target(r"C:\Projects", Some("Software"), "lightcode", '\\'), r"C:\Projects\Software\lightcode");
        assert_eq!(project_target(r"C:\Projects", None, "lightcode", '\\'), r"C:\Projects\lightcode");
        assert_eq!(project_target(r"C:\Projects", Some(""), "lightcode", '\\'), r"C:\Projects\lightcode");
    }

    #[test]
    fn names_the_account_dir_with_its_prefix() {
        assert_eq!(account_target(r"C:\Users\me", "work", '\\', ".claude-"), r"C:\Users\me\.claude-work");
        assert_eq!(account_target("/Users/me", "work", '/', ".claude-"), "/Users/me/.claude-work");
    }

    #[test]
    fn validates_categories() {
        for c in ["Software", "Client Work", "web-2026", "Ä"] {
            assert!(is_valid_category(c), "{c}");
        }
        for c in ["", " ", " Web", "a/b", r"a\b", "a:b", "what?", "end.", "end ", "..", "CON", "lpt1", "tab\there"] {
            assert!(!is_valid_category(c), "{c:?}");
        }
    }

    #[test]
    fn is_inside_matches_children_not_the_root_or_siblings() {
        assert!(is_inside(r"C:\Projects", r"C:\Projects\Web\shop", true));
        assert!(is_inside(r"C:\Projects", "c:/projects/web", true));
        assert!(!is_inside(r"C:\Projects", r"C:\Projects", true));
        assert!(!is_inside(r"C:\Projects", r"C:\ProjectsOld\x", true));
        assert!(!is_inside(r"C:\Projects", r"C:\Projects\..\Windows", true));
        assert!(!is_inside("/home/me", "/home/Me/x", false));
    }
}
