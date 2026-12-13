//! Which links from a terminal may be handed to the operating system, and
//! finding the plain-text ones in a line of output.
//!
//! Terminal output is untrusted: an agent prints whatever it reads, and an
//! OSC 8 hyperlink can carry any URI at all. Opening `file:` would launch local
//! files, custom protocols launch arbitrary registered apps, and `javascript:`
//! has no business anywhere. So only the web and mail are allowed out.
//!
//! Ported from src/shared/externalUrl.ts plus the parts of the renderer's
//! terminalLinks.ts that are not xterm glue (the modifier rule and the link
//! ranges).

use std::sync::LazyLock;

use regex::Regex;

/// Longer than this is refused outright (counted in UTF-16 units, like the
/// JavaScript original).
const MAX_LEN: usize = 8192;

/// True for a URL that may be opened in the default browser or mail client:
/// http, https or mailto, and for the web ones, a host.
///
/// Parsed the way a browser's URL parser would for these three schemes (no URL
/// crate here): leading and trailing spaces and control characters are
/// ignored, tabs and newlines inside are dropped, the scheme is
/// case-insensitive. A host with a character no host may contain is refused.
pub fn is_safe_external_url(url: &str) -> bool {
    if url.encode_utf16().count() > MAX_LEN {
        return false;
    }
    let cleaned: String =
        url.trim_matches(|c: char| c <= ' ').chars().filter(|c| !matches!(c, '\t' | '\n' | '\r')).collect();
    let Some((scheme, rest)) = split_scheme(&cleaned) else { return false };
    match scheme.as_str() {
        "mailto" => true,
        // A web link must name a host; `https:` parses as nothing at all.
        "http" | "https" => has_valid_host(rest),
        _ => false,
    }
}

/// The lowercased scheme and what follows its colon, or None when the text
/// does not start with a scheme (so it is not an absolute URL).
fn split_scheme(s: &str) -> Option<(String, &str)> {
    let colon = s.find(':')?;
    let scheme = &s[..colon];
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    Some((scheme.to_ascii_lowercase(), &s[colon + 1..]))
}

/// The authority of a web URL has a non-empty, well-formed host and port.
fn has_valid_host(rest: &str) -> bool {
    // A special scheme ignores any number of slashes (either way round) here.
    let rest = rest.trim_start_matches(['/', '\\']);
    let end = rest.find(['/', '\\', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host_port = match authority.rfind('@') {
        Some(at) => &authority[at + 1..],
        None => authority,
    };
    let ipv6 = host_port.starts_with('[');
    let (host, port) = if let Some(inner) = host_port.strip_prefix('[') {
        // IPv6 literal.
        let Some(close) = inner.find(']') else { return false };
        let addr = &inner[..close];
        if addr.is_empty() || !addr.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.') {
            return false;
        }
        let after = &inner[close + 1..];
        match after.strip_prefix(':') {
            Some(p) => (addr, Some(p)),
            None if after.is_empty() => (addr, None),
            None => return false,
        }
    } else {
        match host_port.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_port, None),
        }
    };
    if host.is_empty() {
        return false;
    }
    // An empty port is allowed (`https://x.io:/`); otherwise digits up to 65535.
    let bad_port = port.is_some_and(|p| {
        !p.is_empty() && (!p.chars().all(|c| c.is_ascii_digit()) || p.parse::<u32>().map_or(true, |n| n > 65535))
    });
    if bad_port {
        return false;
    }
    // Forbidden domain code points (an IPv6 literal was checked above). `%` is
    // refused rather than decoded: a percent-encoded host in terminal output is
    // never something to trust.
    ipv6 || !host.chars().any(|c| {
        c <= ' '
            || c == '\u{7f}'
            || matches!(c, '#' | '%' | '/' | ':' | '<' | '>' | '?' | '@' | '[' | '\\' | ']' | '^' | '|')
    })
}

/// A URL found in a line of text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundUrl {
    pub url: String,
    /// Byte offset of the URL in the line.
    pub start: usize,
}

/// Plain-text URLs in a line of terminal output, for making them clickable.
/// Trailing punctuation that usually ends a sentence rather than a URL is left
/// off, and an unbalanced closing bracket too ("(see https://x.y/z)").
pub fn find_urls(line: &str) -> Vec<FoundUrl> {
    // `\b` is ASCII here, as in JavaScript: "éhttps://x" still finds the URL.
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?-u:\b)https?://[^\s"'<>`]+"#).unwrap());
    let mut out = Vec::new();
    for m in RE.find_iter(line) {
        let mut url = m.as_str().trim_end_matches(['.', ',', ';', ':', '!', '?']);
        for (open, close) in [('(', ')'), ('[', ']'), ('{', '}')] {
            while url.ends_with(close) && count(url, open) < count(url, close) {
                url = &url[..url.len() - close.len_utf8()];
            }
        }
        if is_safe_external_url(url) {
            out.push(FoundUrl { url: url.to_string(), start: m.start() });
        }
    }
    out
}

fn count(s: &str, ch: char) -> usize {
    s.chars().filter(|&c| c == ch).count()
}

// ---------- terminal links (the pure part of terminalLinks.ts) ----------

/// Ctrl+click elsewhere, Cmd+click on macOS: what every terminal does.
pub fn has_link_modifier(is_mac: bool, ctrl: bool, meta: bool) -> bool {
    if is_mac { meta } else { ctrl }
}

/// Whether a click on a link from terminal output should open it in the
/// default browser. The backend checks the scheme again; this check just
/// avoids a pointless round trip.
pub fn should_open_link(is_mac: bool, ctrl: bool, meta: bool, uri: &str) -> bool {
    has_link_modifier(is_mac, ctrl, meta) && is_safe_external_url(uri)
}

/// A clickable plain-text URL on one terminal row. Columns and the row are
/// 1-based and the range is inclusive, as xterm's link ranges are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WebLink {
    pub url: String,
    pub row: usize,
    pub start_col: usize,
    pub end_col: usize,
}

/// The plain-text http(s) URLs on one buffer row, made clickable
/// (Ctrl/Cmd+click). Shares one scheme allow-list with OSC 8 links.
///
/// Works one buffer row at a time, so a URL that wraps onto a second row is
/// only clickable on its first part: the same limit most terminals have.
/// Columns count characters (one cell each; wide glyphs are the renderer's
/// business).
pub fn web_links(text: &str, row: usize) -> Vec<WebLink> {
    find_urls(text)
        .into_iter()
        .map(|f| {
            let start_col = text[..f.start].chars().count() + 1;
            let end_col = start_col + f.url.chars().count() - 1;
            WebLink { url: f.url, row, start_col, end_col }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn urls(line: &str) -> Vec<String> {
        find_urls(line).into_iter().map(|f| f.url).collect()
    }

    // ---- is_safe_external_url ----

    #[test]
    fn lets_the_web_and_mail_out() {
        for u in ["https://github.com/x", "http://localhost:3000/a?b=1", "mailto:a@b.co"] {
            assert!(is_safe_external_url(u), "{u}");
        }
    }

    #[test]
    fn refuses_anything_that_would_launch_something_local() {
        // The TypeScript case also passed 42; a &str rules that out.
        for u in [
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "ms-settings:privacy",
            "vscode://file/c:/x",
            "smb://host/share",
            "not a url",
            "",
        ] {
            assert!(!is_safe_external_url(u), "{u}");
        }
    }

    #[test]
    fn a_web_link_must_name_a_host() {
        for u in ["https:", "https://", "https://user@/x", "https://a b.com", "https://x.io:99999", "https://x.io:8a"] {
            assert!(!is_safe_external_url(u), "{u}");
        }
        for u in ["HTTPS://Example.com", "  https://x.io  ", "https://[::1]:8080/", "https://u:p@host.io/", "https://x.io:/"] {
            assert!(is_safe_external_url(u), "{u}");
        }
    }

    #[test]
    fn refuses_a_url_past_the_length_limit() {
        let long = format!("https://x.io/{}", "a".repeat(MAX_LEN));
        assert!(!is_safe_external_url(&long));
    }

    // ---- find_urls ----

    #[test]
    fn finds_a_plain_url_and_where_it_starts() {
        assert_eq!(
            find_urls("see https://example.com/a for more"),
            [FoundUrl { url: "https://example.com/a".into(), start: 4 }]
        );
    }

    #[test]
    fn leaves_sentence_punctuation_and_unbalanced_brackets_off() {
        assert_eq!(urls("Done: https://x.y/z."), ["https://x.y/z"]);
        assert_eq!(urls("(see https://x.y/z)"), ["https://x.y/z"]);
        assert_eq!(urls("https://en.wikipedia.org/wiki/A_(b)"), ["https://en.wikipedia.org/wiki/A_(b)"]);
    }

    #[test]
    fn finds_several_on_one_line() {
        assert_eq!(urls("a http://a.io b https://b.io/c"), ["http://a.io", "https://b.io/c"]);
    }

    #[test]
    fn ignores_other_schemes() {
        assert!(find_urls("file:///etc/passwd ftp://x.y").is_empty());
    }

    #[test]
    fn word_boundary_is_ascii_as_in_javascript() {
        assert!(find_urls("xhttps://a.io").is_empty());
        assert_eq!(urls("éhttps://a.io"), ["https://a.io"]);
    }

    // ---- terminal links ----

    #[test]
    fn ctrl_click_elsewhere_cmd_click_on_mac() {
        assert!(has_link_modifier(false, true, false));
        assert!(!has_link_modifier(false, false, true));
        assert!(has_link_modifier(true, false, true));
        assert!(!has_link_modifier(true, true, false));
    }

    #[test]
    fn opens_only_a_safe_link_with_the_modifier_held() {
        assert!(should_open_link(false, true, false, "https://x.io"));
        assert!(!should_open_link(false, false, false, "https://x.io"));
        assert!(!should_open_link(false, true, false, "file:///etc/passwd"));
    }

    // xterm ranges are 1-based and inclusive.
    #[test]
    fn link_ranges_are_one_based_and_inclusive() {
        assert_eq!(
            web_links("see https://a.io now", 3),
            [WebLink { url: "https://a.io".into(), row: 3, start_col: 5, end_col: 16 }]
        );
        // Columns count characters, not bytes.
        assert_eq!(web_links("é https://a.io", 1)[0].start_col, 3);
        assert!(web_links("nothing here", 1).is_empty());
    }
}
