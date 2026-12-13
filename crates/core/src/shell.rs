//! Which shell a pane runs, and the integration that makes it talk back:
//! cwd reports (OSC 9;9), the `claude` wrapper that carries the app's hook
//! settings, and `lc` on PATH.
//!
//! The TS version kept the hook and lc paths in module globals that other
//! modules flipped. Here they are fields of `ShellIntegration`, handed in by
//! whoever owns them, so a shell line can be built (and tested) on its own.

use std::path::{Path, PathBuf};

use crate::agent_bins::Platform;
use crate::instance::atomic_write;
use crate::ps_quote::ps_native_arg_safe;
use crate::tool_check::{current_path, which_in};

/// The text the claude wrapper appends to the system prompt when `lc` is on.
pub const LC_SYSTEM_HINT: &str = "You are running inside a Light Code pane. The `lc` command lists and drives \
the other panes in this window, run `lc --help` to see what it does. \
Never send commands to your own pane; `lc ls` marks it with an asterisk.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellInfo {
    pub file: String,
    pub args: Vec<String>,
    /// Extra environment merged into the pty's env at spawn.
    pub env: Vec<(String, String)>,
}

/// Everything the shell line depends on.
#[derive(Clone, Debug, Default)]
pub struct ShellIntegration {
    /// The app's data folder; integration files go under `shell-integration/`.
    pub data_dir: PathBuf,
    /// The generated hook settings handed to `claude --settings`, once installed.
    ///
    /// This is how Claude Code learns about our hooks, and the reason nothing
    /// here ever edits ~/.claude/settings.json: the wrapper adds `--settings
    /// <this file>`, which Claude Code merges on top of the user's own
    /// settings. The hooks exist only inside Light Code's panes, a plain
    /// terminal is untouched, and there is nothing to uninstall.
    pub hook_settings: Option<PathBuf>,
    /// The spool the hook reporter writes into.
    pub hook_spool: Option<PathBuf>,
    /// The folder holding the `lc` launcher, once written.
    ///
    /// PATH carries it even while the switch is off: the command then explains
    /// that it is off, which is a better answer than "command not found" to an
    /// agent trying to work out what it has.
    pub lc_bin_dir: Option<PathBuf>,
}

/// The key PATH goes by in this process's environment.
///
/// Windows names are case-insensitive and usually inherited as `Path`. Adding
/// our own `PATH` beside it gives the child two, and which one wins is anybody's
/// guess. So the existing spelling is found and overwritten.
pub fn path_key() -> String {
    if !cfg!(windows) {
        return "PATH".into();
    }
    std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .find(|k| k.eq_ignore_ascii_case("path"))
        .unwrap_or_else(|| "Path".into())
}

impl ShellIntegration {
    /// Per-pty environment the hook reporter needs. Empty when hooks are off.
    pub fn hook_env(&self) -> Vec<(String, String)> {
        match (&self.hook_settings, &self.hook_spool) {
            (Some(settings), Some(spool)) => vec![
                ("LIGHTCODE_HOOK_SETTINGS".into(), settings.to_string_lossy().into_owned()),
                ("LIGHTCODE_HOOK_DIR".into(), spool.to_string_lossy().into_owned()),
            ],
            _ => Vec::new(),
        }
    }

    /// `lc` on PATH, and what the claude wrapper needs to mention it to an agent.
    ///
    /// PATH is prepended: this is the `lc` that belongs to the window the pane
    /// is in, and if the user has another one anywhere, ours is the one that
    /// can answer. The socket path is passed so the wrapper can check whether
    /// the switch is on when claude launches, not when the shell started.
    pub fn lc_env(&self, socket: Option<&str>) -> Vec<(String, String)> {
        let Some(bin) = &self.lc_bin_dir else { return Vec::new() };
        let sep = if cfg!(windows) { ';' } else { ':' };
        let mut env = vec![(path_key(), format!("{}{sep}{}", bin.to_string_lossy(), current_path()))];
        if let Some(socket) = socket {
            env.push(("LIGHTCODE_LC_SOCKET".into(), socket.into()));
            // Passed to claude.exe as an argument by the Windows wrapper.
            let hint = if cfg!(windows) { ps_native_arg_safe(LC_SYSTEM_HINT) } else { LC_SYSTEM_HINT.into() };
            env.push(("LIGHTCODE_LC_HINT".into(), hint));
        }
        env
    }

    /// The shell for a new pane, writing integration files as needed.
    pub fn detect(&self) -> ShellInfo {
        match Platform::current() {
            Platform::Windows => self.windows_shell(),
            _ => self.posix_shell(std::env::var("SHELL").ok()),
        }
    }

    // ---------- Windows ----------

    fn windows_shell(&self) -> ShellInfo {
        let program_files = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
        let well_known = Path::new(&program_files).join("PowerShell").join("7").join("pwsh.exe");
        let file = if well_known.is_file() {
            well_known.to_string_lossy().into_owned()
        } else if let Some(found) = which_in("pwsh", &current_path(), Platform::Windows) {
            found.to_string_lossy().into_owned()
        } else {
            "powershell.exe".into()
        };
        ShellInfo { file, args: ps_args(self.hook_settings.is_some()), env: Vec::new() }
    }

    // ---------- macOS / Linux ----------

    fn posix_shell(&self, shell_env: Option<String>) -> ShellInfo {
        let file = shell_env.unwrap_or_else(|| if cfg!(target_os = "macos") { "/bin/zsh" } else { "/bin/bash" }.into());
        let name = Path::new(&file).file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
        let integrated = match name.as_str() {
            "zsh" => self.zsh_shell(&file),
            "bash" => self.bash_shell(&file),
            _ => None,
        };
        // Unknown shell (fish, nu, ...) or files that could not be written:
        // no cwd hook; the badge falls back to the spawn cwd.
        integrated.unwrap_or(ShellInfo { file, args: vec!["-l".into()], env: Vec::new() })
    }

    fn integration_dir(&self, shell: &str) -> Option<PathBuf> {
        let dir = self.data_dir.join("shell-integration").join(shell);
        std::fs::create_dir_all(&dir).ok()?;
        Some(dir)
    }

    /// zsh: point ZDOTDIR at our stub directory. Each stub sources the user's
    /// real startup file, and .zshrc also installs a precmd hook that reports
    /// the cwd. Login shell (-l) so PATH from .zprofile (Homebrew etc.) loads.
    fn zsh_shell(&self, file: &str) -> Option<ShellInfo> {
        let dir = self.integration_dir("zsh")?;
        let source_user = |rc: &str| {
            format!("ZDOTDIR=\"$LC_USER_ZDOTDIR\"\n[[ -f \"$ZDOTDIR/{rc}\" ]] && . \"$ZDOTDIR/{rc}\"\nZDOTDIR=\"$LC_APP_ZDOTDIR\"")
        };
        // Atomic: a pane spawning while these are rewritten would otherwise
        // source a half-written rc, with no sign that anything went wrong.
        let ok = atomic_write(&dir.join(".zshenv"), &(source_user(".zshenv") + "\n"))
            && atomic_write(&dir.join(".zprofile"), &(source_user(".zprofile") + "\n"))
            && atomic_write(&dir.join(".zlogin"), &(source_user(".zlogin") + "\n"))
            && atomic_write(
                &dir.join(".zshrc"),
                &format!(
                    "{}\n__lc_report_cwd() {{ printf '\\033]9;9;%s\\007' \"$PWD\"; }}\n\
                     typeset -ga precmd_functions\nprecmd_functions+=(__lc_report_cwd)\n{}\n\
                     ZDOTDIR=\"$LC_USER_ZDOTDIR\"\n",
                    source_user(".zshrc"),
                    posix_claude_wrapper(self.hook_settings.is_some()),
                ),
            );
        if !ok {
            return None;
        }
        let user_zdotdir = std::env::var("ZDOTDIR")
            .ok()
            .or_else(|| std::env::home_dir().map(|h| h.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let dir = dir.to_string_lossy().into_owned();
        Some(ShellInfo {
            file: file.into(),
            args: vec!["-l".into()],
            env: vec![
                ("ZDOTDIR".into(), dir.clone()),
                ("LC_APP_ZDOTDIR".into(), dir),
                ("LC_USER_ZDOTDIR".into(), user_zdotdir),
            ],
        })
    }

    /// bash: a custom rcfile that loads the user's startup files, then hooks.
    fn bash_shell(&self, file: &str) -> Option<ShellInfo> {
        let dir = self.integration_dir("bash")?;
        let rc = dir.join("lc-bashrc.sh");
        let body = [
            "[ -f /etc/profile ] && . /etc/profile",
            "[ -f \"$HOME/.bash_profile\" ] && . \"$HOME/.bash_profile\" || {",
            "  [ -f \"$HOME/.bash_login\" ] && . \"$HOME/.bash_login\" || {",
            "    [ -f \"$HOME/.profile\" ] && . \"$HOME/.profile\"; }; }",
            "[ -f \"$HOME/.bashrc\" ] && . \"$HOME/.bashrc\"",
            "__lc_report_cwd() { printf '\\033]9;9;%s\\007' \"$PWD\"; }",
            "PROMPT_COMMAND=\"__lc_report_cwd${PROMPT_COMMAND:+;$PROMPT_COMMAND}\"",
            &posix_claude_wrapper(self.hook_settings.is_some()),
            "",
        ]
        .join("\n");
        if !atomic_write(&rc, &body) {
            return None;
        }
        Some(ShellInfo {
            file: file.into(),
            args: vec!["--rcfile".into(), rc.to_string_lossy().into_owned(), "-i".into()],
            env: Vec::new(),
        })
    }
}

/// Every prompt render emits OSC 9;9 with the current directory, the same
/// sequence Windows Terminal uses. The pty layer parses it to track each
/// pane's live cwd for the usage badge and cwd restore.
const PS_PROMPT_HOOK: &str = "$global:__lcPrompt = $function:prompt; \
function global:prompt { \
\"$([char]27)]9;9;$($executionContext.SessionState.Path.CurrentLocation.ProviderPath)$([char]7)\" + (& $global:__lcPrompt) \
}";

/// The PowerShell wrapper for `claude`, appended to the startup -Command.
/// Skipped when the user already has a `claude` function of their own.
fn ps_claude_wrapper(hooks: bool) -> &'static str {
    if !hooks {
        return "";
    }
    concat!(
        "$global:__lcClaudeExe = (Get-Command claude -CommandType Application ",
        "-ErrorAction SilentlyContinue | Select-Object -First 1).Source; ",
        "if ($global:__lcClaudeExe -and -not (Get-Command claude -CommandType Function ",
        "-ErrorAction SilentlyContinue)) { ",
        "function global:claude { $a = @(); ",
        "if ($env:LIGHTCODE_HOOK_SETTINGS) { $a += '--settings'; $a += $env:LIGHTCODE_HOOK_SETTINGS }; ",
        // No socket test here: a named pipe is not a file Test-Path can see the
        // way a unix socket is, so Windows mentions lc whenever it is installed.
        "if ($env:LIGHTCODE_LC_HINT) { $a += '--append-system-prompt'; $a += $env:LIGHTCODE_LC_HINT }; ",
        // The squad role, re-applied at every launch.
        "if ($env:LIGHTCODE_ROLE_PROMPT) { $a += '--append-system-prompt'; ",
        "$a += $env:LIGHTCODE_ROLE_PROMPT }; ",
        "& $global:__lcClaudeExe @a @args } }"
    )
}

/// PowerShell's arguments: no logo, stay open, prompt hook and wrapper.
/// `lc` needs nothing here: it is a real program on PATH.
pub fn ps_args(hooks: bool) -> Vec<String> {
    let startup = [PS_PROMPT_HOOK, ps_claude_wrapper(hooks)].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("; ");
    vec!["-NoLogo".into(), "-NoExit".into(), "-Command".into(), startup]
}

/// A `claude` that carries the app's hook settings, for zsh and bash.
///
/// Skipped when the user already defines their own `claude` function: theirs is
/// a customisation we have no business replacing. An alias needs no such care:
/// it expands before function lookup, so its arguments arrive in "$@".
fn posix_claude_wrapper(hooks: bool) -> String {
    if !hooks {
        return String::new();
    }
    [
        "",
        "# Light Code: merge the app hook settings into Claude Code, so a pane can",
        "# tell a permission prompt from a slow tool. The user's own claude",
        "# function, if they have one, is left alone.",
        "if ! typeset -f claude >/dev/null 2>&1; then",
        "  claude() {",
        "    # Checked here, not when this file was read: the agent CLI switch can be",
        "    # flipped while a pane sits at its prompt, and the socket only exists",
        "    # while it is on, so its presence IS the switch, read at launch time.",
        "    if [ -S \"$LIGHTCODE_LC_SOCKET\" ] && [ -n \"$LIGHTCODE_LC_HINT\" ]; then",
        "      set -- --append-system-prompt \"$LIGHTCODE_LC_HINT\" \"$@\"",
        "    fi",
        "    # The squad role, re-applied at every launch. Read from the environment",
        "    # rather than baked in here, so restarting claude, /clear or --resume",
        "    # cannot quietly leave a role pane with no role.",
        "    if [ -n \"$LIGHTCODE_ROLE_PROMPT\" ]; then",
        "      set -- --append-system-prompt \"$LIGHTCODE_ROLE_PROMPT\" \"$@\"",
        "    fi",
        "    if [ -n \"$LIGHTCODE_HOOK_SETTINGS\" ]; then",
        "      set -- --settings \"$LIGHTCODE_HOOK_SETTINGS\" \"$@\"",
        "    fi",
        "    command claude \"$@\"",
        "  }",
        "fi",
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn integration(dir: &Path, hooks: bool) -> ShellIntegration {
        ShellIntegration {
            data_dir: dir.into(),
            hook_settings: hooks.then(|| dir.join("hooks").join("settings.json")),
            hook_spool: hooks.then(|| dir.join("hooks").join("spool")),
            lc_bin_dir: None,
        }
    }

    #[test]
    fn powershell_startup_reports_the_cwd_and_wraps_claude_only_with_hooks() {
        let with = ps_args(true);
        assert_eq!(&with[..3], ["-NoLogo", "-NoExit", "-Command"]);
        assert!(with[3].contains("]9;9;"));
        assert!(with[3].contains("function global:claude"));
        // The user's own claude function is never replaced.
        assert!(with[3].contains("-not (Get-Command claude -CommandType Function"));
        let without = ps_args(false);
        assert!(!without[3].contains("function global:claude"));
        assert!(!without[3].ends_with("; "));
    }

    #[test]
    fn hook_env_is_empty_without_hooks() {
        let d = tempfile::tempdir().unwrap();
        assert!(integration(d.path(), false).hook_env().is_empty());
        let env = integration(d.path(), true).hook_env();
        assert_eq!(env.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(), ["LIGHTCODE_HOOK_SETTINGS", "LIGHTCODE_HOOK_DIR"]);
    }

    #[test]
    fn lc_env_prepends_the_launcher_and_passes_the_socket_and_hint() {
        let d = tempfile::tempdir().unwrap();
        let mut s = integration(d.path(), true);
        assert!(s.lc_env(Some("sock")).is_empty(), "nothing before the launcher exists");
        s.lc_bin_dir = Some(d.path().join("bin"));
        let env = s.lc_env(Some("sock"));
        assert!(env[0].0.eq_ignore_ascii_case("path"));
        assert!(env[0].1.starts_with(&*d.path().join("bin").to_string_lossy()));
        assert!(env.contains(&("LIGHTCODE_LC_SOCKET".into(), "sock".into())));
        let hint = &env.iter().find(|(k, _)| k == "LIGHTCODE_LC_HINT").unwrap().1;
        assert!(hint.contains("lc --help"));
        assert!(!hint.contains('"'));
        // Switch off: PATH still carries lc, so it can say it is off.
        assert_eq!(s.lc_env(None).len(), 1);
    }

    #[test]
    fn zsh_integration_sources_the_users_files_and_leaves_their_zdotdir_for_children() {
        let d = tempfile::tempdir().unwrap();
        let info = integration(d.path(), true).posix_shell(Some("/bin/zsh".into()));
        assert_eq!(info.args, ["-l"]);
        let dir = d.path().join("shell-integration").join("zsh");
        let rc = std::fs::read_to_string(dir.join(".zshrc")).unwrap();
        assert!(rc.starts_with("ZDOTDIR=\"$LC_USER_ZDOTDIR\""));
        assert!(rc.contains("precmd_functions+=(__lc_report_cwd)"));
        assert!(rc.contains("command claude \"$@\""));
        assert!(rc.trim_end().ends_with("ZDOTDIR=\"$LC_USER_ZDOTDIR\""));
        for f in [".zshenv", ".zprofile", ".zlogin"] {
            assert!(dir.join(f).is_file(), "{f}");
        }
        assert!(info.env.iter().any(|(k, v)| k == "ZDOTDIR" && Path::new(v) == dir));
    }

    #[test]
    fn bash_integration_uses_its_own_rcfile() {
        let d = tempfile::tempdir().unwrap();
        let info = integration(d.path(), false).posix_shell(Some("/usr/bin/bash".into()));
        assert_eq!(info.args[0], "--rcfile");
        assert_eq!(info.args[2], "-i");
        let rc = std::fs::read_to_string(&info.args[1]).unwrap();
        assert!(rc.contains("PROMPT_COMMAND=\"__lc_report_cwd"));
        assert!(!rc.contains("claude()"), "no wrapper without hooks");
    }

    #[test]
    fn an_unknown_shell_runs_bare() {
        let d = tempfile::tempdir().unwrap();
        let info = integration(d.path(), true).posix_shell(Some("/usr/bin/fish".into()));
        assert_eq!(info, ShellInfo { file: "/usr/bin/fish".into(), args: vec!["-l".into()], env: vec![] });
    }
}
