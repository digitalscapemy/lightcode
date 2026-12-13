//! Quoting text for PowerShell, where getting it wrong runs code.

/// Every character PowerShell accepts as a single quote. Its tokenizer treats
/// the curly ones (‘ ’ ‚ ‛) exactly like ', so a string escaped for ' alone is
/// closed early by a "don’t", and whatever follows runs as code. AI-written
/// prompts are full of ’, which made this both a breakage and an injection.
fn is_ps_single_quote(c: char) -> bool {
    matches!(c, '\'' | '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}')
}

/// Quote a value as a PowerShell single-quoted string literal. Doubling any of
/// the quote characters yields that exact character, so the value round-trips
/// unchanged, which matters for paths as much as for prompts.
pub fn ps_single_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for c in value.chars() {
        out.push(c);
        if is_ps_single_quote(c) {
            out.push(c);
        }
    }
    out.push('\'');
    out
}

/// Make free text safe to hand to a native program (claude.exe, codex.exe) as
/// ONE argument from Windows PowerShell 5.1.
///
/// Quoting the PowerShell literal correctly is not enough. When 5.1 builds the
/// child's command line it wraps an argument in "..." without escaping the `"`
/// inside it, so the program's own parser splits it: measured,
/// `a b" --dangerously-skip-permissions "c d` arrived as three arguments, the
/// middle one a real flag. A trailing backslash escapes the closing quote the
/// same way. PowerShell 7.3+ gets this right for .exe files but not for .cmd
/// shims (npm installs), so it is fixed here, for every version.
///
/// `"` becomes “ / ” in turn (to an agent reading a prompt they mean the same)
/// and a trailing run of backslashes gets a space so it cannot reach the quote.
///
/// And it always contains whitespace. PowerShell only wraps an argument in "..."
/// when it has some, and an npm-installed agent is a .cmd shim that cmd.exe
/// parses: measured, a bare `a&whoami` ran whoami. Inside the quotes, which no
/// `"` of ours can now close, cmd treats & | < > as text. So text with no
/// whitespace gets a trailing space, which no agent reads as anything.
pub fn ps_native_arg_safe(text: &str) -> String {
    let mut open = true;
    let mut out: String = text
        .chars()
        .map(|c| {
            if c == '"' {
                let q = if open { '\u{201C}' } else { '\u{201D}' };
                open = !open;
                q
            } else {
                c
            }
        })
        .collect();
    // Space and tab only: Unicode spaces (U+FEFF, U+00A0, ...) are not
    // whitespace to PowerShell, so `a&calc&` + U+FEFF must still get its space.
    if out.ends_with('\\') || !out.contains([' ', '\t']) {
        out.push(' ');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_quote_doubles_the_ascii_quote() {
        assert_eq!(ps_single_quote("it's"), "'it''s'");
    }

    #[test]
    fn single_quote_doubles_every_curly_quote_powershell_also_accepts() {
        assert_eq!(ps_single_quote("don\u{2019}t"), "'don\u{2019}\u{2019}t'");
        assert_eq!(
            ps_single_quote("\u{2018}a\u{2019} \u{201A}b\u{201B}"),
            "'\u{2018}\u{2018}a\u{2019}\u{2019} \u{201A}\u{201A}b\u{201B}\u{201B}'"
        );
    }

    #[test]
    fn single_quote_leaves_no_lone_quote_that_could_close_the_literal() {
        let quoted = ps_single_quote("x\u{2019}; Remove-Item C:\\ -Recurse; '");
        let inner: Vec<char> = quoted.chars().skip(1).collect();
        let inner = &inner[..inner.len() - 1];
        let mut i = 0;
        while i < inner.len() {
            if is_ps_single_quote(inner[i]) {
                assert_eq!(inner.get(i + 1), Some(&inner[i]), "lone quote at {i}");
                i += 2;
            } else {
                i += 1;
            }
        }
    }

    #[test]
    fn single_quote_leaves_double_quotes_and_dollar_alone() {
        assert_eq!(ps_single_quote("say \"hi\" $env:X"), "'say \"hi\" $env:X'");
    }

    #[test]
    fn native_arg_turns_double_quotes_curly_alternating() {
        assert_eq!(ps_native_arg_safe("say \"hi\" and \"bye\""), "say \u{201C}hi\u{201D} and \u{201C}bye\u{201D}");
    }

    #[test]
    fn native_arg_leaves_no_ascii_double_quote_to_split_on() {
        let out = ps_native_arg_safe("a b\" --dangerously-skip-permissions \"c d");
        assert!(!out.contains('"'));
        assert!(out.contains("--dangerously-skip-permissions"));
    }

    #[test]
    fn native_arg_keeps_a_trailing_backslash_away_from_the_closing_quote() {
        assert_eq!(ps_native_arg_safe(r"look in C:\dir\"), r"look in C:\dir\ ");
        assert_eq!(ps_native_arg_safe(r"see a\b now"), r"see a\b now");
    }

    #[test]
    fn native_arg_always_contains_whitespace() {
        assert_eq!(ps_native_arg_safe("a&whoami"), "a&whoami ");
        assert!(ps_native_arg_safe("a|b>c").contains(' '));
        assert_eq!(ps_native_arg_safe(""), " ");
    }

    #[test]
    fn native_arg_does_not_count_unicode_only_spaces() {
        for ch in ['\u{FEFF}', '\u{00A0}', '\u{2003}', '\u{3000}', '\u{200B}', '\u{000B}'] {
            assert_eq!(ps_native_arg_safe(&format!("a&calc&{ch}")), format!("a&calc&{ch} "));
        }
    }

    #[test]
    fn native_arg_leaves_ordinary_text_alone() {
        assert_eq!(ps_native_arg_safe("don't & go | now 50%"), "don't & go | now 50%");
    }
}
