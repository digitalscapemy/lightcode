//! The tools Light Code can check for and install: the agent CLIs, and the
//! system tools agents lean on (WSL, Docker).
//!
//! Install commands are the vendors' own, copied from their official pages
//! (checked 2026-11-17). Light Code never invents one:
//!   Claude Code      https://code.claude.com/docs/en/setup
//!   Codex CLI        https://github.com/openai/codex (README)
//!   Antigravity CLI  https://antigravity.google/download
//!   WSL              https://learn.microsoft.com/windows/wsl/install
//!   Docker           https://docs.docker.com/get-started/get-docker/
//!
//! Every one of them is optional. Light Code runs without any; a missing tool
//! is shown as "Not installed" with one Install button, never as an error.
//!
//! Installing means typing that command into a new terminal pane, in view: the
//! user sees every line, can stop it, and reads the real error if it fails.

use serde::Serialize;

use crate::agent_bins::Platform;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolGroup {
    Agent,
    System,
}

#[derive(Debug)]
pub struct ToolDef {
    pub id: &'static str,
    pub label: &'static str,
    /// The command it puts on PATH.
    pub bin: &'static str,
    /// One line on what it is.
    pub blurb: &'static str,
    pub install_powershell: &'static str,
    pub install_posix: &'static str,
    /// Where to read more, and what to do if the install fails.
    pub docs: &'static str,
    /// Folders its official installer uses, relative to the home directory.
    pub install_dirs_win: &'static [&'static str],
    pub install_dirs_posix: &'static [&'static str],
    pub group: ToolGroup,
    /// Only offered on these platforms. Empty: all.
    pub platforms: &'static [Platform],
    /// What the install asks of the person beyond a click (admin, restart).
    pub install_note: Option<&'static str>,
}

pub static TOOLS: &[ToolDef] = &[
    ToolDef {
        id: "claude",
        label: "Claude Code",
        bin: "claude",
        blurb: "Anthropic's coding agent. The one Light Code is built around.",
        install_powershell: "irm https://claude.ai/install.ps1 | iex",
        install_posix: "curl -fsSL https://claude.ai/install.sh | bash",
        docs: "https://code.claude.com/docs/en/setup",
        install_dirs_win: &[".local\\bin"],
        install_dirs_posix: &[".local/bin"],
        group: ToolGroup::Agent,
        platforms: &[],
        install_note: None,
    },
    ToolDef {
        id: "codex",
        label: "Codex CLI",
        bin: "codex",
        blurb: "OpenAI's coding agent for the terminal.",
        install_powershell: "powershell -ExecutionPolicy ByPass -c \"irm https://chatgpt.com/codex/install.ps1 | iex\"",
        install_posix: "curl -fsSL https://chatgpt.com/codex/install.sh | sh",
        docs: "https://github.com/openai/codex",
        install_dirs_win: &[".local\\bin", "AppData\\Roaming\\npm"],
        install_dirs_posix: &[".local/bin"],
        group: ToolGroup::Agent,
        platforms: &[],
        install_note: None,
    },
    ToolDef {
        id: "antigravity",
        label: "Antigravity CLI",
        bin: "agy",
        blurb: "Google's agent CLI (agy).",
        install_powershell: "irm https://antigravity.google/cli/install.ps1 | iex",
        install_posix: "curl -fsSL https://antigravity.google/cli/install.sh | bash",
        docs: "https://antigravity.google/download",
        install_dirs_win: &["AppData\\Local\\agy\\bin"],
        install_dirs_posix: &[".local/bin"],
        group: ToolGroup::Agent,
        platforms: &[],
        install_note: None,
    },
    ToolDef {
        id: "wsl",
        label: "WSL",
        bin: "wsl",
        blurb: "Windows Subsystem for Linux. Lets agents run Linux tools and scripts.",
        // `wsl --install` needs administrator rights; RunAs shows the Windows prompt.
        install_powershell: "Start-Process wsl.exe -ArgumentList '--install' -Verb RunAs -Wait",
        install_posix: "",
        docs: "https://learn.microsoft.com/windows/wsl/install",
        install_dirs_win: &[],
        install_dirs_posix: &[],
        group: ToolGroup::System,
        platforms: &[Platform::Windows],
        install_note: Some("Asks for administrator approval, then a restart of Windows."),
    },
    ToolDef {
        id: "docker",
        label: "Docker",
        bin: "docker",
        blurb: "Containers, for agents that build and run services.",
        install_powershell: "winget install -e --id Docker.DockerDesktop",
        install_posix: "if command -v brew >/dev/null; then brew install --cask docker; else curl -fsSL https://get.docker.com | sudo sh; fi",
        docs: "https://docs.docker.com/get-started/get-docker/",
        install_dirs_win: &[],
        install_dirs_posix: &[],
        group: ToolGroup::System,
        platforms: &[],
        install_note: Some("On Windows, Docker Desktop runs on WSL and may ask for a restart."),
    },
];

/// The tools offered on this platform, in table order, optionally one group only.
pub fn tools_for(platform: Platform, group: Option<ToolGroup>) -> impl Iterator<Item = &'static ToolDef> {
    TOOLS.iter().filter(move |t| {
        (t.platforms.is_empty() || t.platforms.contains(&platform)) && group.is_none_or(|g| t.group == g)
    })
}

pub fn tool_by_id(id: &str) -> Option<&'static ToolDef> {
    TOOLS.iter().find(|t| t.id == id)
}

/// The install command for the shell a pane runs on this platform.
pub fn install_command(tool: &ToolDef, platform: Platform) -> &'static str {
    if platform == Platform::Windows { tool.install_powershell } else { tool.install_posix }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ToolStatus {
    pub id: &'static str,
    pub installed: bool,
    /// Where it was found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// First line of `<bin> --version`, when it answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_is_offered_on_windows_only() {
        assert!(tools_for(Platform::Windows, None).any(|t| t.id == "wsl"));
        assert!(!tools_for(Platform::Mac, None).any(|t| t.id == "wsl"));
        assert_eq!(tools_for(Platform::Linux, Some(ToolGroup::Agent)).count(), 3);
    }

    #[test]
    fn install_commands_follow_the_pane_shell() {
        let claude = tool_by_id("claude").unwrap();
        assert!(install_command(claude, Platform::Windows).contains("install.ps1"));
        assert!(install_command(claude, Platform::Mac).contains("install.sh"));
        assert!(tool_by_id("nope").is_none());
    }
}
