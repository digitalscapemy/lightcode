//! Turning an OS path into shell input, for the two routes that type one at a
//! live prompt: clipboard pastes and files dragged in from Finder/Explorer.
//! Quoted wrong, a path runs as a command, so the rule is the one every native
//! terminal follows: leave a plain path alone, quote the moment it isn't
//! plain. Ported from `paths.ts`; the platform is a parameter here
//! (`windows: true` for win32) instead of being read from `window`.

/// Characters a POSIX shell reads literally (the set Python's shlex uses):
/// ASCII word characters and `@%+=:,./-`. ASCII only, as JavaScript's `\w`
/// was: a non-ASCII path gets quoted.
fn posix_plain(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-')
}

/// Windows is a shorter list on purpose: PowerShell gives `,` `@` `%` `$` `&`
/// meanings that cmd doesn't, and a path is never worth the argument.
fn win_plain(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | ':' | '\\' | '/' | '-')
}

/// One path as one shell argument: returned bare when the shell would read it
/// literally anyway, quoted when it wouldn't, and None when it can't be made
/// safe at all.
///
/// Control chars are rejected as defence in depth (main already filters them
/// off the clipboard) since a CR/LF would submit the command line. Windows:
/// `"` is illegal in a real path, so a path carrying one is spoofed: reject.
/// POSIX: single-quote and escape any embedded `'`.
///
/// Every control character is refused, not only CR/LF/NUL: ESC or a C1 byte
/// typed at a prompt is a key, not text.
///
/// Windows: `$` and the backtick are legal in a file name, and PowerShell
/// expands both inside double quotes, so a dropped `C:\x\$(calc).txt` would
/// run calc the moment Enter was pressed (v1.0.3 had this). Such a path goes
/// in PowerShell's single quotes, where nothing expands and `'` is doubled.
/// Everything else keeps the double quotes cmd also understands.
pub fn shell_arg(p: &str, windows: bool) -> Option<String> {
    if p.chars().any(char::is_control) {
        return None;
    }
    if windows {
        if !p.is_empty() && p.chars().all(win_plain) {
            return Some(p.to_string());
        }
        if p.contains('"') {
            return None;
        }
        // PowerShell also reads the curly quotes as quotes: \u{2018}-\u{201B}
        // close a single-quoted string, \u{201C}-\u{201E} a double-quoted one.
        // A path with any of them goes in single quotes with every
        // single-quote-like character doubled, so none can end the string.
        const PS_SINGLE: [char; 5] = ['\'', '\u{2018}', '\u{2019}', '\u{201A}', '\u{201B}'];
        const PS_DOUBLE: [char; 3] = ['\u{201C}', '\u{201D}', '\u{201E}'];
        if p.contains(['$', '`']) || p.contains(PS_SINGLE) || p.contains(PS_DOUBLE) {
            let mut out = String::from("'");
            for c in p.chars() {
                if PS_SINGLE.contains(&c) {
                    out.push(c);
                }
                out.push(c);
            }
            out.push('\'');
            return Some(out);
        }
        return Some(format!("\"{p}\""));
    }
    if !p.is_empty() && p.chars().all(posix_plain) {
        return Some(p.to_string());
    }
    Some(format!("'{}'", p.replace('\'', "'\\''")))
}

/// Several paths as separate arguments on one command line. Paths that can't
/// be made safe are dropped; "" when none survive.
pub fn shell_args<S: AsRef<str>>(paths: &[S], windows: bool) -> String {
    paths
        .iter()
        .filter_map(|p| shell_arg(p.as_ref(), windows))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn powershell_expansion_in_a_windows_path_is_never_live() {
        assert_eq!(shell_arg(r"C:\x\$(calc).txt", true).as_deref(), Some(r"'C:\x\$(calc).txt'"));
        assert_eq!(shell_arg(r"C:\it's\a`b", true).as_deref(), Some(r"'C:\it''s\a`b'"));
        assert_eq!(shell_arg(r"C:\My Notes", true).as_deref(), Some(r#""C:\My Notes""#));
    }

    #[test]
    fn curly_quotes_cannot_close_a_powershell_string() {
        assert_eq!(shell_arg("C:\\a\u{2019}b", true).as_deref(), Some("'C:\\a\u{2019}\u{2019}b'"));
        assert_eq!(shell_arg("C:\\a\u{201C}$(x)\u{201D}", true).as_deref(), Some("'C:\\a\u{201C}$(x)\u{201D}'"));
    }

    #[test]
    fn any_control_character_is_refused() {
        assert_eq!(shell_arg("/tmp/a\x1bb", false), None);
        assert_eq!(shell_arg("C:\\a\u{9b}b", true), None);
        assert_eq!(shell_arg("/tmp/a\tb", false), None);
    }

    const MAC: bool = false;
    const WIN: bool = true;

    // shellArg, POSIX
    #[test]
    fn leaves_a_plain_path_bare() {
        assert_eq!(shell_arg("/Users/me/Desktop/lightcode", MAC).as_deref(), Some("/Users/me/Desktop/lightcode"));
    }

    #[test]
    fn quotes_a_path_with_spaces() {
        assert_eq!(shell_arg("/Users/me/My Notes", MAC).as_deref(), Some("'/Users/me/My Notes'"));
    }

    #[test]
    fn quotes_shell_metacharacters_rather_than_letting_the_shell_act_on_them() {
        for (name, path) in [
            ("$ (expansion)", "/tmp/$HOME"),
            ("& (background)", "/tmp/a&b"),
            ("; (separator)", "/tmp/a;b"),
            ("` (substitution)", "/tmp/a`id`"),
            ("* (glob)", "/tmp/a*"),
            ("~ (home expansion)", "~/notes"),
            ("( (subshell)", "/tmp/a(1)"),
        ] {
            assert_eq!(shell_arg(path, MAC), Some(format!("'{path}'")), "{name}");
        }
    }

    #[test]
    fn escapes_an_embedded_quote_so_the_quoting_cannot_be_broken_out_of() {
        // rm -rf ~ stays inside the quotes, as an argument, not as a command.
        assert_eq!(shell_arg("/tmp/it's; rm -rf ~", MAC).as_deref(), Some("'/tmp/it'\\''s; rm -rf ~'"));
    }

    #[test]
    fn quotes_non_ascii_as_javascript_did() {
        assert_eq!(shell_arg("/tmp/café", MAC).as_deref(), Some("'/tmp/café'"));
        assert_eq!(shell_arg("C:\\café", WIN).as_deref(), Some("\"C:\\café\""));
    }

    // shellArg, Windows
    #[test]
    fn windows_leaves_a_plain_path_bare() {
        assert_eq!(shell_arg("C:\\Users\\me\\lightcode", WIN).as_deref(), Some("C:\\Users\\me\\lightcode"));
    }

    #[test]
    fn windows_quotes_a_path_with_spaces() {
        assert_eq!(shell_arg("C:\\Users\\me\\My Project", WIN).as_deref(), Some("\"C:\\Users\\me\\My Project\""));
    }

    #[test]
    fn windows_quotes_powershell_metacharacters_posix_reads_literally() {
        assert_eq!(shell_arg("C:\\a,b", WIN).as_deref(), Some("\"C:\\a,b\""));
        assert_eq!(shell_arg("C:\\a@b", WIN).as_deref(), Some("\"C:\\a@b\""));
    }

    #[test]
    fn windows_rejects_a_path_containing_a_quote() {
        assert_eq!(shell_arg("C:\\a\" & calc.exe & \"", WIN), None);
    }

    // shellArg, control chars, on both platforms
    #[test]
    fn rejects_control_chars_which_would_submit_the_line() {
        for windows in [MAC, WIN] {
            for (name, path) in [("CR", "/tmp/a\rwhoami"), ("LF", "/tmp/a\nwhoami"), ("NUL", "/tmp/a\0b")] {
                assert_eq!(shell_arg(path, windows), None, "{name} windows={windows}");
            }
        }
    }

    // shellArgs
    #[test]
    fn joins_a_multi_file_drop_into_separate_arguments() {
        assert_eq!(shell_args(&["/tmp/a.txt", "/tmp/b c.txt"], MAC), "/tmp/a.txt '/tmp/b c.txt'");
    }

    #[test]
    fn drops_the_unusable_ones_and_keeps_the_rest() {
        assert_eq!(shell_args(&["/tmp/a\nb", "/tmp/ok"], MAC), "/tmp/ok");
    }

    #[test]
    fn is_empty_when_nothing_survives() {
        assert_eq!(shell_args(&["/tmp/a\nb"], MAC), "");
        assert_eq!(shell_args::<&str>(&[], MAC), "");
    }
}
