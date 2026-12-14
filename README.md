<div align="center">

<img src="build/icons/256x256.png" alt="Light Code" width="96" />

# Light Code

### The calm cockpit for running many AI coding agents at once

Claude Code, Codex and plain shells side by side, in tabs and split panes.<br/>
See which agent needs you, give each its own git worktree, and keep your machine fast while they work.

[![Latest release](https://img.shields.io/github/v/release/digitalscapemy/lightcode?label=release&color=4c9aff)](https://github.com/digitalscapemy/lightcode/releases/latest)
[![Downloads](https://img.shields.io/github/downloads/digitalscapemy/lightcode/total?label=downloads&color=3fb950)](https://github.com/digitalscapemy/lightcode/releases)
[![Build](https://img.shields.io/github/actions/workflow/status/digitalscapemy/lightcode/rust.yml?branch=main&label=build)](https://github.com/digitalscapemy/lightcode/actions/workflows/rust.yml)
[![License: MIT + Commons Clause](https://img.shields.io/badge/license-MIT%20%2B%20Commons%20Clause-blue.svg)](LICENSE)
![Platforms](https://img.shields.io/badge/platform-Windows%20%7C%20macOS%20%7C%20Linux-lightgrey)
![Built with Rust](https://img.shields.io/badge/built%20with-Rust-dea584?logo=rust&logoColor=white)
[![PRs welcome](https://img.shields.io/badge/PRs-welcome-brightgreen.svg)](CONTRIBUTING.md)

**[⬇️ Download](#-install)** · **[✨ Features](#-features)** · **[⌨️ Shortcuts](#%EF%B8%8F-keyboard-shortcuts)** · **[🗺️ Roadmap](#%EF%B8%8F-roadmap)** · **[🤝 Contributing](#-contributing)** · **[💬 Discussions](https://github.com/digitalscapemy/lightcode/discussions)**

</div>

---

<table>
<tr>
<td align="center" width="25%">⚡<br/><b>Native</b><br/><sub>Rust and the GPU, no browser inside</sub></td>
<td align="center" width="25%">🪶<br/><b>~65 MB</b><br/><sub>of memory with four panes open</sub></td>
<td align="center" width="25%">📦<br/><b>~8 MB</b><br/><sub>installer, about a tenth of an Electron app</sub></td>
<td align="center" width="25%">🔓<br/><b>Free</b><br/><sub>source open to the community</sub></td>
</tr>
</table>

## 🧭 Why Light Code

One agent in one terminal is easy. Six agents across four projects and two accounts is not.
You lose track of which pane is which, which one is stuck on a permission prompt, and which two
are quietly editing the same files.

Light Code is a terminal built for exactly that. Every pane knows its **project**, its
**branch**, its **agent** and its **status**. It never takes over: every pane is a real shell,
and everything Light Code adds is optional. Close the extras and it is simply a very fast
terminal.

> **2.0 is a ground-up rewrite.** Light Code is now a native app written in Rust. It starts
> faster, uses a fraction of the memory, and the installer is a tenth of the size. Your tabs,
> layouts, shortcuts and settings come with you on first launch.

## ✨ Features

### 🪟 A workspace that scales

| | |
| --- | --- |
| **Tabs and split panes** | Layout presets from 1 to 16 panes. Drag tabs to reorder them, rename panes, maximize one with a keystroke. |
| **Command palette** | `Ctrl+Shift+P` (`⌘K` on macOS) finds any command, tab or saved project in a few letters. |
| **Remembers everything** | Tabs, splits, folders, pane names and window size are back exactly as you left them. |
| **Real shells** | PowerShell, cmd, bash or zsh, with full colour, mouse, links and scrollback. |

### 🤖 Built for agents

| | |
| --- | --- |
| **Live status everywhere** | Every pane and tab shows working, waiting for you, or waiting on a permission prompt. `Ctrl+Shift+J` jumps straight to the one that needs you. |
| **`lc`, the agent CLI** | Lets an agent read, message and wait on other panes, with guards so it never answers a permission prompt by accident. |
| **Any agent** | Claude Code and Codex in any pane, plus plain shells. Gemini support is experimental. |
| **Paste and drop** | Paste a screenshot straight into Claude, drag files in to type their paths safely quoted. |

### 💬 Chat mode <sup>new, in development</sup>

Switch any pane from terminal to a **chat with Claude or Codex**, on your own subscription,
no API key needed.

- **Streaming replies** with formatted text, lists and code.
- **A card for every tool call**: commands with their output, file edits as red and green diffs.
- **Approve before anything changes**: Allow, Allow for this session, or Deny, right in the chat.
- **Modes**: Ask, Accept edits, Plan (read only) and Full access, switchable mid-conversation.
- **Continue in terminal** carries the same conversation over to the pane's shell, and chats
  come back after a restart.

### 📊 Know what is happening

| | |
| --- | --- |
| **Usage and plan limits** | Token usage per pane, and live plan limits per Claude account: how much of the session and the week is used, and when each resets. |
| **Worktrees panel** | Every branch and worktree, how far it is from main, and which pane is working in it. |
| **Shared-folder warning** | Tells you when two agents run unattended in the same working tree. |

### 🗂️ Projects and accounts, one click away

- **Projects** as cards, grouped by category. Click one to open it in a new tab, or type its name
  in any pane to jump there.
- **Accounts for Claude, Codex and Antigravity**, each in its own folder. Click one to start it,
  or type its name in any pane. Claude and Codex keep each login fully apart.
- Both are written to your shell profile, so they work in any terminal, not only Light Code.

### 🛠️ Settings and setup that help instead of failing

- **One Settings page** for text size, git auto-fetch, the `lc` CLI, projects, accounts, updates
  and what is installed.
- **Installation check** for Claude Code, Codex, the Antigravity CLI, Docker and WSL, with
  versions. All optional; a missing one installs with one click, in a tab you can watch.
- **Permission checks** with step-by-step guides for the fixes only you can make, such as the
  PowerShell execution policy or Controlled folder access.

## 🏗️ How it is built

```mermaid
flowchart LR
    subgraph App["Light Code (one native process)"]
        UI["UI<br/>gpui, GPU drawn"]
        Term["Terminals<br/>alacritty_terminal"]
        Core["Core<br/>ptys, git, usage, hooks"]
        Chat["Chat engine<br/>stream-json / app-server"]
    end
    UI --- Term
    UI --- Core
    UI --- Chat
    Core --> Shells["Your shells<br/>PowerShell, bash, zsh"]
    Chat --> Agents["Claude Code / Codex<br/>on your own login"]
    LC["lc CLI"] <-->|local socket| Core
```

Everything runs on your machine. Agents use your own Claude and Codex logins; Light Code never
sees or stores an API key.

## 📥 Install

Each link always serves the newest release.

| Your machine | Download |
| --- | --- |
| 🪟 Windows 10 or 11 | [**LightCode-Setup.exe**](https://github.com/digitalscapemy/lightcode/releases/latest/download/LightCode-Setup.exe) |
| 🍎 Mac with Apple Silicon (M1 or newer) | [**LightCode-arm64.dmg**](https://github.com/digitalscapemy/lightcode/releases/latest/download/LightCode-arm64.dmg) |
| 🍏 Mac with Intel | [**LightCode-x64.dmg**](https://github.com/digitalscapemy/lightcode/releases/latest/download/LightCode-x64.dmg) |
| 🐧 Linux | [Build from source](#-build-from-source) for now |

Not sure which Mac you have? Apple menu, **About This Mac**: "Chip: Apple M..." means Apple
Silicon, "Processor: Intel" means Intel. macOS 12 Monterey or newer is required.

<details>
<summary><b>First launch: the security warning</b></summary>

Light Code is not code-signed yet, so both systems warn you the first time.

- **Windows**: on the blue "Windows protected your PC" screen, click **More info**, then
  **Run anyway**.
- **macOS**: drag Light Code to Applications, then **right-click** it and choose **Open**. If
  macOS says the app is damaged or still refuses, run this once in Terminal:

  ```sh
  xattr -cr "/Applications/Light Code.app"
  ```

</details>

Light Code tells you when a new version is out. It works as a plain terminal on its own; agent
features need an agent CLI, which **Settings, Installation** checks and installs for you.

## ⌨️ Keyboard shortcuts

`Mod` is `Ctrl` on Windows and Linux, `⌘` on macOS. Press `Mod+Shift+/` in the app for the full list.

| Action | Shortcut |
| --- | --- |
| Command palette | `Mod+Shift+P` (also `⌘K` on macOS) |
| New tab | `Mod+Shift+T` |
| Split right / split down | `Mod+Shift+E` / `Mod+Shift+D` |
| Maximize or restore pane | `Mod+Shift+Enter` |
| Close pane | `Mod+Shift+W` |
| Next / previous pane | `Ctrl+Tab` / `Ctrl+Shift+Tab` |
| Move focus between panes | `Mod+Alt+Arrow` |
| Jump to the pane that needs you | `Mod+Shift+J` |
| Choose a layout | `Mod+Shift+L` |
| Worktrees panel | `Mod+Shift+G` |
| Text size | `Mod+=` / `Mod+-` / `Mod+0` |

Every shortcut uses `Mod+Shift` or `Mod+Alt`, so the keys your shell and agent rely on, such as
`Ctrl+C`, `Ctrl+K` and `Ctrl+R`, always reach the terminal.

## 🗺️ Roadmap

- [x] Native rewrite in Rust (2.0)
- [x] Live agent status, `lc` CLI, usage and plan limits, worktrees
- [x] Chat mode for Claude Code and Codex, with approvals and diffs
- [ ] Chat: queued follow-ups, images, conversation history
- [ ] Remote control from your phone: pair with a QR code, end-to-end encrypted relay
- [ ] Light Code for iOS and Android
- [ ] Linux installers

Ideas and votes are welcome in [Discussions](https://github.com/digitalscapemy/lightcode/discussions).

## 🧑‍💻 Build from source

You need [Rust](https://rustup.rs) (stable) and Git. On Windows, the MSVC build tools
(Visual Studio Build Tools, "Desktop development with C++").

```sh
git clone https://github.com/digitalscapemy/lightcode.git
cd lightcode
cargo run -p lightcode-app
```

| Command | What it does |
| --- | --- |
| `cargo run -p lightcode-app` | Run the app |
| `cargo test --workspace` | Unit tests |
| `cargo clippy --workspace --tests` | Lints |
| `cargo packager --release -p lightcode-app` | Build an installer for the platform you are on |

| Crate | Role |
| --- | --- |
| `crates/app` | The `lightcode` binary: start-up, wiring, updates |
| `crates/ui` | Every view: workspace, panes, chat, palette, settings |
| `crates/term` | The terminal widget on alacritty_terminal |
| `crates/core` | Ptys, shells, git, usage, hooks, the chat engine, the `lc` server |
| `crates/model` | Pure app logic, fully unit tested |
| `crates/lc` | The `lc` agent CLI |

Built on [gpui](https://www.gpui.rs), [alacritty_terminal](https://github.com/alacritty/alacritty)
and [portable-pty](https://github.com/wezterm/wezterm). See [CONTRIBUTING.md](CONTRIBUTING.md) for
the house rules and the release process.

## 🤝 Contributing

Light Code is built in the open and contributions are very welcome, from a typo fix to a new feature.

- 🐛 **Found a bug?** [Open an issue](https://github.com/digitalscapemy/lightcode/issues/new/choose)
  with what you did, what you expected and what happened.
- 💡 **Have an idea or a question?** Start a thread in
  [Discussions](https://github.com/digitalscapemy/lightcode/discussions).
- 🧑‍💻 **Want to code?** Read [CONTRIBUTING.md](CONTRIBUTING.md), then look for
  [`good first issue`](https://github.com/digitalscapemy/lightcode/labels/good%20first%20issue)
  or [`help wanted`](https://github.com/digitalscapemy/lightcode/labels/help%20wanted).
- 🏢 **Using Light Code at work?** Tell us in Discussions; it helps decide what to build next.

Please follow our [Code of Conduct](CODE_OF_CONDUCT.md). To report a security problem, see
[SECURITY.md](SECURITY.md) instead of opening a public issue.

<div align="center">

**If Light Code saves you time, a ⭐ on GitHub helps other people find it.**

</div>

## 📄 License

[MIT with the Commons Clause](LICENSE) © 2026 Digital Scape MY

Light Code is free for everyone to use, including at work, and you may read, change and share
the code. The Commons Clause adds one limit: you may not sell it. That means no selling Light
Code or a modified copy, and no paid product or service whose value comes entirely or
substantially from it. It is made for the community, not to be resold.

Versions up to and including 1.0.1 were released under the plain MIT licence, and those copies
keep it.
