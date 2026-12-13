//! Reducing an update's release notes to plain lines the update toast can show
//! as text.
//!
//! Two shapes arrive: the markdown bullets embedded in the update feed at build
//! time (the good path, already exactly what the changelog said), and HTML for
//! the whole GitHub release body, the fallback when a feed carries no notes.
//!
//! Text only, never markup: this comes off the network.

use std::sync::LazyLock;

use regex::Regex;

/// A toast is not a changelog viewer.
const MAX_NOTES: usize = 8;

/// Notes for one version: a string, or one note per entry.
pub enum RawNotes<'a> {
    Text(&'a str),
    List(&'a [Option<&'a str>]),
}

pub fn parse_notes(raw: Option<RawNotes>) -> Vec<String> {
    let text = match raw {
        None => return Vec::new(),
        Some(RawNotes::Text(t)) => t.to_string(),
        Some(RawNotes::List(l)) => l.iter().map(|n| n.unwrap_or("")).collect::<Vec<_>>().join("\n"),
    };
    if text.is_empty() {
        return Vec::new();
    }
    static HTML: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</?[a-z][^>]*>").unwrap());
    let body = if HTML.is_match(&text) { news_from_html(&text) } else { text };
    to_lines(&body)
}

/// The news out of a rendered release body: the bullet list when there is one.
///
/// Found by running a real update against the real GitHub release: flattening
/// the whole body had the toast listing "Your machine", "File", "Windows 10/11",
/// the cells of the download table.
fn news_from_html(html: &str) -> String {
    static LI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<li\b[^>]*>(.*?)</li>").unwrap());
    static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
    // Each <li> collapses to exactly one line, so a wrapped bullet stays one note.
    let items: Vec<String> = LI.captures_iter(html).map(|c| WS.replace_all(&c[1], " ").trim().to_string()).collect();
    if !items.is_empty() {
        return items.join("\n");
    }
    // No list at all: drop the furniture wholesale, contents included.
    static FURNITURE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?is)<table.*?</table>|<h\d.*?</h\d>|<pre.*?</pre>").unwrap());
    FURNITURE.replace_all(html, "").into_owned()
}

fn to_lines(text: &str) -> Vec<String> {
    static BLOCK_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)</(p|li|ul|ol|div|tr|h\d)>|<br\s*/?>").unwrap());
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]*>").unwrap());
    static BULLET: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[-*]\s+").unwrap());
    let t = BLOCK_END.replace_all(text, "\n");
    let t = TAG.replace_all(&t, "");
    let t = t
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#039;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&"); // last, so the others can't be double-decoded
    t.split('\n')
        .map(|l| BULLET.replace(l.trim(), "").into_owned())
        // Raw markdown furniture, for the same reason the HTML kind is dropped.
        .filter(|l| !l.is_empty() && !l.starts_with('|') && !l.starts_with('#'))
        .take(MAX_NOTES)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> Vec<String> {
        parse_notes(Some(RawNotes::Text(s)))
    }

    #[test]
    fn markdown_bullets_become_one_plain_line_each() {
        assert_eq!(text("- Drag files in\n- Mac picks its own installer\n"), ["Drag files in", "Mac picks its own installer"]);
        assert_eq!(text("* One\n* Two"), ["One", "Two"]);
        assert_eq!(text("- Quoted, only when the shell needs it"), ["Quoted, only when the shell needs it"]);
    }

    #[test]
    fn html_bodies_give_their_list_and_never_their_furniture() {
        assert_eq!(text("<ul><li>Drag files in</li><li>Faster startup</li></ul>"), ["Drag files in", "Faster startup"]);
        let md = "### Download\n| Your machine | File |\n| --- | --- |\n| Windows 10/11 | LightCode-Setup.exe |\n\n### What's new in 0.4.1\n- The update notification says what changed";
        assert_eq!(text(md), ["The update notification says what changed"]);
        let body = "<h3>Download</h3>\n<table><thead><tr><th>Your machine</th><th>File</th></tr></thead>\n\
<tbody><tr><td>Windows 10/11</td><td><a href=\"…\"><code>LightCode-Setup.exe</code></a></td></tr>\n\
<tr><td>Mac, Intel</td><td><a href=\"…\"><code>LightCode-x64.dmg</code></a></td></tr></tbody></table>\n\
<p>Not sure which Mac you have? <strong>Apple menu → About This Mac</strong></p>\n<h3>What's new in 0.4.0</h3>\n\
<ul>\n<li>Drag a file or folder onto a pane and its path is typed at the prompt.</li>\n\
<li>Updating on macOS goes straight to the installer your Mac can run.</li>\n</ul>";
        assert_eq!(
            text(body),
            ["Drag a file or folder onto a pane and its path is typed at the prompt.", "Updating on macOS goes straight to the installer your Mac can run."]
        );
        assert_eq!(text("<ul><li>Drag a file onto a pane\n   and its path is typed\n   at the prompt.</li></ul>"), ["Drag a file onto a pane and its path is typed at the prompt."]);
        let prose = "<h3>Download</h3><table><tr><td>Windows 10/11</td></tr></table><p>Security fix for the terminal.</p><pre><code>xattr -cr app</code></pre>";
        assert_eq!(text(prose), ["Security fix for the terminal."]);
    }

    #[test]
    fn entities_decode_once() {
        assert_eq!(text("<p>Drag &amp; drop &quot;My File&quot; &#39;now&#39;</p>"), ["Drag & drop \"My File\" 'now'"]);
        assert_eq!(text("&amp;lt;script&amp;gt;"), ["&lt;script&gt;"]);
    }

    #[test]
    fn the_list_shape_and_nothing_to_show() {
        assert_eq!(parse_notes(Some(RawNotes::List(&[Some("<p>First</p>"), Some("Second")]))), ["First", "Second"]);
        assert_eq!(parse_notes(Some(RawNotes::List(&[None, Some("Kept")]))), ["Kept"]);
        assert!(parse_notes(None).is_empty());
        for empty in ["", "\n  \n", "<p></p><ul></ul>"] {
            assert!(text(empty).is_empty(), "{empty:?}");
        }
    }

    #[test]
    fn caps_at_eight() {
        let many: Vec<String> = (0..20).map(|i| format!("- note {i}")).collect();
        let notes = text(&many.join("\n"));
        assert_eq!((notes.len(), notes[0].as_str()), (8, "note 0"));
    }
}
