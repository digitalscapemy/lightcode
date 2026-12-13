//! Which agent an account shortcut logs in to, and how one login is kept apart
//! from another.
//!
//!   Claude Code   CLAUDE_CONFIG_DIR   login, settings and history in that folder
//!   Codex CLI     CODEX_HOME          auth.json, config and history in that folder
//!   Antigravity   USERPROFILE / HOME  settings and conversations in that folder.
//!                 The Google login itself lives in the system credential store
//!                 (checked with agy 1.5.2: a fresh home still signed in), so
//!                 every Antigravity entry shares one login. Said in the UI.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AccountProvider {
    #[default]
    Claude,
    Codex,
    Antigravity,
}

pub struct ProviderDef {
    pub id: AccountProvider,
    pub label: &'static str,
    /// The command the shortcut runs.
    pub bin: &'static str,
    /// Folder name prefix for a new account under the home directory.
    pub dir_prefix: &'static str,
    /// The folder the CLI uses when nothing is set.
    pub default_dir: &'static str,
    /// One line shown in the editor about what a separate folder buys.
    pub note: &'static str,
}

pub static PROVIDERS: [ProviderDef; 3] = [
    ProviderDef {
        id: AccountProvider::Claude,
        label: "Claude",
        bin: "claude",
        dir_prefix: ".claude-",
        default_dir: ".claude",
        note: "Each folder is its own Claude login, with its own settings and history.",
    },
    ProviderDef {
        id: AccountProvider::Codex,
        label: "Codex",
        bin: "codex",
        dir_prefix: ".codex-",
        default_dir: ".codex",
        note: "Each folder is its own Codex login (CODEX_HOME), with its own config and history.",
    },
    ProviderDef {
        id: AccountProvider::Antigravity,
        label: "Antigravity",
        bin: "agy",
        dir_prefix: ".agy-",
        default_dir: ".gemini",
        note: "Keeps settings and conversations apart. The Google login is shared: Antigravity keeps it in the system credential store.",
    },
];

impl AccountProvider {
    pub fn def(self) -> &'static ProviderDef {
        PROVIDERS.iter().find(|p| p.id == self).unwrap()
    }

    /// A provider by its saved name. Entries saved before providers existed,
    /// and names from a later version, read as Claude.
    pub fn parse(name: Option<&str>) -> Self {
        match name {
            Some("codex") => Self::Codex,
            Some("antigravity") => Self::Antigravity,
            _ => Self::Claude,
        }
    }
}

/// The PowerShell function body that runs the provider's CLI with this
/// account's folder. The folder is already quoted by the caller.
///
/// Claude keeps its old one-liner byte for byte (an existing profile block must
/// not churn). Codex and Antigravity restore what they change, so the shell the
/// shortcut ran in is left exactly as it was.
pub fn ps_account_body(provider: AccountProvider, quoted_dir: &str) -> String {
    match provider {
        AccountProvider::Codex => format!(
            "$o = $env:CODEX_HOME; $env:CODEX_HOME = {quoted_dir}; try {{ & codex @args }} finally {{ $env:CODEX_HOME = $o }}"
        ),
        AccountProvider::Antigravity => format!(
            "$o = $env:USERPROFILE; $h = $env:HOME; $env:USERPROFILE = {quoted_dir}; $env:HOME = {quoted_dir}; \
             try {{ & agy @args }} finally {{ $env:USERPROFILE = $o; $env:HOME = $h }}"
        ),
        AccountProvider::Claude => format!("$env:CLAUDE_CONFIG_DIR = {quoted_dir}; & claude @args"),
    }
}

/// POSIX variant: the variable is set for the one command only.
pub fn sh_account_body(provider: AccountProvider, quoted_dir: &str) -> String {
    match provider {
        AccountProvider::Codex => format!("CODEX_HOME={quoted_dir} codex \"$@\";"),
        AccountProvider::Antigravity => format!("HOME={quoted_dir} agy \"$@\";"),
        AccountProvider::Claude => format!("CLAUDE_CONFIG_DIR={quoted_dir} claude \"$@\";"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_entries_saved_before_providers_existed_as_claude() {
        assert_eq!(AccountProvider::parse(None), AccountProvider::Claude);
        assert_eq!(AccountProvider::parse(Some("codex")), AccountProvider::Codex);
        assert_eq!(AccountProvider::parse(Some("nope")), AccountProvider::Claude);
    }

    #[test]
    fn keeps_the_claude_line_exactly_as_before() {
        assert_eq!(ps_account_body(AccountProvider::Claude, r"'C:\a'"), r"$env:CLAUDE_CONFIG_DIR = 'C:\a'; & claude @args");
        assert_eq!(sh_account_body(AccountProvider::Claude, "'/a'"), "CLAUDE_CONFIG_DIR='/a' claude \"$@\";");
    }

    #[test]
    fn restores_what_codex_and_antigravity_change_in_powershell() {
        let codex = ps_account_body(AccountProvider::Codex, r"'C:\c'");
        assert!(codex.contains(r"$env:CODEX_HOME = 'C:\c'"));
        assert!(codex.contains("finally { $env:CODEX_HOME = $o }"));
        let agy = ps_account_body(AccountProvider::Antigravity, r"'C:\g'");
        assert!(agy.contains("& agy @args"));
        assert!(agy.contains("finally { $env:USERPROFILE = $o; $env:HOME = $h }"));
    }

    #[test]
    fn sets_the_variable_for_one_command_only_in_posix_shells() {
        assert_eq!(sh_account_body(AccountProvider::Codex, "'/c'"), "CODEX_HOME='/c' codex \"$@\";");
        assert_eq!(sh_account_body(AccountProvider::Antigravity, "'/g'"), "HOME='/g' agy \"$@\";");
    }
}
