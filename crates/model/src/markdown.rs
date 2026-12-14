//! Just enough Markdown for an agent's replies: headings, paragraphs, bullet
//! and numbered lists, fenced code, quotes, rules, and inline code and bold.
//! Anything else is shown as the text it is.

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Block {
    Heading { level: u8, text: String },
    Paragraph(String),
    /// One list item; `marker` is "•" or "3." as written.
    Item { marker: String, indent: u8, text: String },
    Code { lang: String, text: String },
    Quote(String),
    Rule,
}

/// A run of inline text and how it is styled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Span {
    Text(String),
    Code(String),
    Bold(String),
}

pub fn blocks(src: &str) -> Vec<Block> {
    let mut out = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut lines = src.lines().peekable();
    let flush = |para: &mut Vec<String>, out: &mut Vec<Block>| {
        if !para.is_empty() {
            out.push(Block::Paragraph(para.join(" ")));
            para.clear();
        }
    };
    while let Some(raw) = lines.next() {
        let line = raw.trim_end();
        let t = line.trim_start();
        if let Some(fence) = t.strip_prefix("```").or_else(|| t.strip_prefix("~~~")) {
            flush(&mut para, &mut out);
            let close = if t.starts_with("```") { "```" } else { "~~~" };
            let mut body = Vec::new();
            for l in lines.by_ref() {
                if l.trim_start().starts_with(close) {
                    break;
                }
                body.push(l);
            }
            out.push(Block::Code { lang: fence.trim().to_string(), text: body.join("\n") });
            continue;
        }
        if t.is_empty() {
            flush(&mut para, &mut out);
            continue;
        }
        if t.starts_with('#') {
            let level = t.chars().take_while(|c| *c == '#').count();
            if level <= 6 && t[level..].starts_with(' ') {
                flush(&mut para, &mut out);
                out.push(Block::Heading { level: level as u8, text: t[level..].trim().to_string() });
                continue;
            }
        }
        if t.len() >= 3 && (t.chars().all(|c| c == '-') || t.chars().all(|c| c == '*') || t.chars().all(|c| c == '_')) {
            flush(&mut para, &mut out);
            out.push(Block::Rule);
            continue;
        }
        let indent = ((line.len() - t.len()) / 2).min(4) as u8;
        if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")).or_else(|| t.strip_prefix("+ ")) {
            flush(&mut para, &mut out);
            out.push(Block::Item { marker: "\u{2022}".into(), indent, text: rest.trim().to_string() });
            continue;
        }
        let digits = t.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && digits < 4 && (t[digits..].starts_with(". ") || t[digits..].starts_with(") ")) {
            flush(&mut para, &mut out);
            out.push(Block::Item { marker: format!("{}.", &t[..digits]), indent, text: t[digits + 2..].trim().to_string() });
            continue;
        }
        if let Some(rest) = t.strip_prefix('>') {
            flush(&mut para, &mut out);
            out.push(Block::Quote(rest.trim().to_string()));
            continue;
        }
        // A list item's wrapped continuation line joins the item.
        if para.is_empty()
            && indent > 0
            && let Some(Block::Item { text, .. }) = out.last_mut()
        {
            text.push(' ');
            text.push_str(t);
            continue;
        }
        para.push(t.to_string());
    }
    flush(&mut para, &mut out);
    out
}

/// Inline `code` and **bold**; unmatched markers stay as text.
pub fn spans(text: &str) -> Vec<Span> {
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('`')
            && let Some(end) = after.find('`')
        {
            if !plain.is_empty() {
                out.push(Span::Text(std::mem::take(&mut plain)));
            }
            out.push(Span::Code(after[..end].to_string()));
            rest = &after[end + 1..];
            continue;
        }
        if let Some(after) = rest.strip_prefix("**")
            && let Some(end) = after.find("**").filter(|e| *e > 0)
        {
            if !plain.is_empty() {
                out.push(Span::Text(std::mem::take(&mut plain)));
            }
            out.push(Span::Bold(after[..end].to_string()));
            rest = &after[end + 2..];
            continue;
        }
        let ch = rest.chars().next().unwrap();
        plain.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    if !plain.is_empty() {
        out.push(Span::Text(plain));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paragraphs_lists_and_code() {
        let b = blocks("# Plan\n\nFirst line\nsame para.\n\n- one\n  wrapped\n2. two\n\n```rust\nfn x() {}\n```\n---\n> note");
        assert_eq!(b, vec![
            Block::Heading { level: 1, text: "Plan".into() },
            Block::Paragraph("First line same para.".into()),
            Block::Item { marker: "\u{2022}".into(), indent: 0, text: "one wrapped".into() },
            Block::Item { marker: "2.".into(), indent: 0, text: "two".into() },
            Block::Code { lang: "rust".into(), text: "fn x() {}".into() },
            Block::Rule,
            Block::Quote("note".into()),
        ]);
    }

    #[test]
    fn an_unclosed_fence_keeps_the_rest_as_code() {
        assert_eq!(blocks("```\na\nb"), vec![Block::Code { lang: String::new(), text: "a\nb".into() }]);
    }

    #[test]
    fn inline_code_and_bold() {
        assert_eq!(spans("Run `cargo test` **now**, ok"), vec![
            Span::Text("Run ".into()),
            Span::Code("cargo test".into()),
            Span::Text(" ".into()),
            Span::Bold("now".into()),
            Span::Text(", ok".into()),
        ]);
        assert_eq!(spans("a ` b ** c"), vec![Span::Text("a ` b ** c".into())]);
        assert_eq!(spans("caf\u{e9} `x`"), vec![Span::Text("caf\u{e9} ".into()), Span::Code("x".into())]);
    }

    #[test]
    fn a_hash_without_a_space_is_text() {
        assert_eq!(blocks("#1 issue"), vec![Block::Paragraph("#1 issue".into())]);
    }
}
