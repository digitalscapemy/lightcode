# Contributing to Light Code

Thank you for helping. Light Code is a small project and every contribution counts: bug
reports, ideas, documentation, translations of the docs, and code.

## Ways to help

- **Report a bug**: [open an issue](https://github.com/digitalscapemy/lightcode/issues/new/choose).
  Say what you did, what you expected, what happened, and your OS and Light Code version
  (shown in the toolbar).
- **Suggest a feature**: start a thread in
  [Discussions, Ideas](https://github.com/digitalscapemy/lightcode/discussions) so others can
  weigh in before anyone writes code.
- **Ask a question**: Discussions, Q&A.
- **Write code**: pick an issue labelled `good first issue` or `help wanted`, comment that you
  are taking it, and open a pull request. For anything large, discuss the approach in the
  issue first; it saves you rework.

## Development setup

You need **Rust** (stable, via [rustup](https://rustup.rs)) and **Git**. Windows 10/11 or macOS 12+.
On Windows, install Visual Studio Build Tools with "Desktop development with C++".

```sh
git clone https://github.com/digitalscapemy/lightcode.git
cd lightcode
cargo run -p lightcode-app
```

| Command | What it does |
| --- | --- |
| `cargo run -p lightcode-app` | Run the app |
| `cargo test --workspace` | Unit tests |
| `cargo clippy --workspace --tests` | Lints (CI runs them with `-D warnings`) |
| `cargo build --release -p lightcode-app -p lc` | Release binaries |
| `cargo packager --release -p lightcode-app` | Installer for the platform you are on |

`LIGHTCODE_DATA_DIR=<folder>` runs the app on a separate data folder, which keeps experiments
away from your real tabs.

## Project layout

```
crates/core    backend, no UI: ptys, shells, git, agent hooks, usage, the lc server
crates/model   app logic without UI: layouts, crews, policies, shortcuts, the changelog
crates/term    the terminal widget: alacritty_terminal plus a gpui element
crates/ui      every view: workspace, panes, palette, dialogs, panels
crates/app     the binary: window, wiring, data migration, update notice
crates/lc      the `lc` command agents use to drive panes
docs/images    screenshots used by the README
```

Most logic lives in small pure modules with `#[cfg(test)]` tests beside it. A few starting points:

| File | What it is |
| --- | --- |
| `crates/ui/src/workspace.rs` | tabs, panes, layouts and focus |
| `crates/ui/src/pane.rs` | one pane's chrome |
| `crates/term/src/view.rs` | the terminal itself |
| `crates/ui/src/palette.rs` | the command palette |
| `crates/model/src/keys.rs` | keyboard shortcuts and their labels |
| `crates/ui/src/theme.rs`, `components.rs` | design tokens and shared building blocks |
| `crates/core/src/agents.rs` | agent adapters (Claude Code, Codex, Gemini, shell) |
| `crates/core/src/usage.rs` | token usage from transcripts |
| `crates/model/src/lc_policy.rs` | what the `lc` CLI may do |

## House rules

These keep Light Code the tool it is. Pull requests are reviewed against them.

1. **Warn, never block.** A plain terminal must keep working exactly as before. New features are
   optional, and when something is risky Light Code warns rather than refuses. The exceptions
   protect the user from an agent (for example, not letting an agent answer a permission prompt).
2. **Never steal a terminal key.** App shortcuts use `Mod+Shift` or `Mod+Alt`. `Ctrl+C`, `Ctrl+K`,
   `Ctrl+R` and friends belong to the shell. Add new shortcuts to `SHORTCUT_KEYS` in `crates/model/src/keys.rs`;
   a test checks every label really triggers its action.
3. **Flat and simple UI.** Use the design tokens in `crates/ui/src/theme.rs`. No gradients, glows, blur or
   coloured border stripes. One accent colour; other colours only carry meaning (status).
4. **No em dashes in anything a user reads**: UI text, toasts, dialogs, `lc` output, the
   changelog and the docs. Use a comma, colon, full stop or parentheses.
5. **Terminal output is untrusted.** Never put text from a terminal, a transcript or a repository
   file into a shell command, a URL or `innerHTML` without the existing guards
   (`ps_single_quote`, `ps_native_arg_safe`, `is_safe_external_url`, `model::paths::shell_arg`).
6. **Measure performance changes.** If a change could cost frames with many panes open, say how
   you measured it in the pull request.

## Pull requests

- Keep each pull request to one change, with a clear title (`fix: ...`, `feat: ...`, `perf: ...`,
  `docs: ...`).
- Run `cargo test --workspace` and `cargo clippy --workspace --tests` before pushing. Add or update tests for logic you change.
- For UI changes, include a screenshot.
- User-visible changes get a line in `crates/model/src/changelog.rs` under the next version.

## Releases (maintainers)

The `Rust` workflow builds and tests every push on Windows, macOS (Apple Silicon and Intel) and
Linux. Run it by hand with "Build installers too" to get installers as artifacts.

1. Describe the release in `crates/model/src/changelog.rs`, newest entry first. The same notes
   appear in the About dialog and the update notice.
2. Bump `version` in the root `Cargo.toml` (`[workspace.package]`), commit, then tag `vX.Y.Z`
   with the same number.

The app announces a newer release with a toast that opens the right installer. Installing
silently in place needs a signed update feed, which is not set up yet.

## Code of Conduct

By taking part you agree to follow the [Code of Conduct](CODE_OF_CONDUCT.md).
