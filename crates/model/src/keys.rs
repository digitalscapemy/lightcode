//! Keyboard shortcuts: which key does what, and how to write it for people.
//!
//! Ported from `src/renderer/src/keys.ts`. The renderer read the platform once
//! from `window`; here every function takes `mac: bool` so the UI layer passes
//! it (see [`IS_MAC`]) and the tests can run both platforms side by side.
//!
//! A key event is modelled as [`KeyEvent`], a plain struct the UI fills from a
//! gpui keystroke. `code` uses the DOM `KeyboardEvent.code` names ("KeyE",
//! "Tab", "ArrowLeft", "Equal", ...), which are layout independent: the
//! rules below are about physical keys (Shift+Equal is "+").
//!
//! Not ported: `initShortcuts` and its `inTextField` check, which are DOM
//! listeners. The UI layer keeps their rule: a real text field (a rename box,
//! a compose input) gets its keystrokes first, the terminal does not count as
//! one, since treating it as a text field would disable every shortcut in it.

/// Every app shortcut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ShortcutAction {
    SplitRight,
    SplitDown,
    NewTab,
    ClosePane,
    MissionControl,
    GitTree,
    FontLarger,
    FontSmaller,
    FontReset,
    PaneNext,
    PanePrev,
    PaneAttention,
    PaneLeft,
    PaneRight,
    PaneUp,
    PaneDown,
    CrewApprove,
    OrchPanel,
    CommandPalette,
    ShortcutHelp,
    FanOut,
    LayoutPicker,
    PaneMaximize,
}

impl ShortcutAction {
    /// Every action, in declaration order.
    pub const ALL: [ShortcutAction; 23] = [
        Self::SplitRight,
        Self::SplitDown,
        Self::NewTab,
        Self::ClosePane,
        Self::MissionControl,
        Self::GitTree,
        Self::FontLarger,
        Self::FontSmaller,
        Self::FontReset,
        Self::PaneNext,
        Self::PanePrev,
        Self::PaneAttention,
        Self::PaneLeft,
        Self::PaneRight,
        Self::PaneUp,
        Self::PaneDown,
        Self::CrewApprove,
        Self::OrchPanel,
        Self::CommandPalette,
        Self::ShortcutHelp,
        Self::FanOut,
        Self::LayoutPicker,
        Self::PaneMaximize,
    ];

    /// The kebab-case id the TypeScript used ("split-right").
    pub fn id(self) -> &'static str {
        match self {
            Self::SplitRight => "split-right",
            Self::SplitDown => "split-down",
            Self::NewTab => "new-tab",
            Self::ClosePane => "close-pane",
            Self::MissionControl => "mission-control",
            Self::GitTree => "git-tree",
            Self::FontLarger => "font-larger",
            Self::FontSmaller => "font-smaller",
            Self::FontReset => "font-reset",
            Self::PaneNext => "pane-next",
            Self::PanePrev => "pane-prev",
            Self::PaneAttention => "pane-attention",
            Self::PaneLeft => "pane-left",
            Self::PaneRight => "pane-right",
            Self::PaneUp => "pane-up",
            Self::PaneDown => "pane-down",
            Self::CrewApprove => "crew-approve",
            Self::OrchPanel => "orch-panel",
            Self::CommandPalette => "command-palette",
            Self::ShortcutHelp => "shortcut-help",
            Self::FanOut => "fan-out",
            Self::LayoutPicker => "layout-picker",
            Self::PaneMaximize => "pane-maximize",
        }
    }

    /// The action with this id, if any.
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }

    /// The key spec for this action, from [`SHORTCUT_KEYS`] ("Mod+Shift+P").
    pub fn keys(self) -> &'static str {
        SHORTCUT_KEYS
            .iter()
            .find(|(a, _)| *a == self)
            .map(|(_, k)| *k)
            .unwrap_or("")
    }
}

/// True when this build runs on macOS, where the platform modifier is Cmd.
pub const IS_MAC: bool = cfg!(target_os = "macos");

/// One key press, as the shortcut matcher sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeyEvent {
    /// The character the key produced (DOM `KeyboardEvent.key`). Kept for the
    /// UI layer; matching uses `code` only.
    pub key: String,
    /// The physical key (DOM `KeyboardEvent.code`): "KeyE", "Tab", "Equal".
    pub code: String,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    /// Cmd on macOS, the Windows key elsewhere.
    pub meta: bool,
}

impl KeyEvent {
    /// A press of `code` with no modifiers.
    pub fn new(code: impl Into<String>) -> Self {
        Self { code: code.into(), ..Self::default() }
    }
}

/// How the platform modifier is written in UI text.
///
/// One source of truth: tooltips used to hardcode "Ctrl" and so told macOS
/// users the wrong key. Anything user-facing that names a shortcut should
/// build it from this rather than spelling a modifier out.
pub fn mod_label(mac: bool) -> &'static str {
    if mac {
        "⌘"
    } else {
        "Ctrl"
    }
}

/// The app shortcut this key press triggers, or None when it belongs to the
/// terminal.
pub fn match_shortcut(e: &KeyEvent, mac: bool) -> Option<ShortcutAction> {
    use ShortcutAction as A;
    let code = e.code.as_str();

    // Ctrl+Tab is Ctrl on BOTH platforms, so it is matched ahead of the Mod
    // gate below: on macOS that gate wants Cmd, and Cmd+Tab belongs to the OS.
    // Chrome and VS Code use Ctrl+Tab on macOS for exactly the same reason.
    // Bare Tab is deliberately left alone: the shell and Claude Code need it
    // for completion, and a terminal always has focus here, so it is never free.
    if code == "Tab" && e.ctrl && !e.meta && !e.alt {
        return Some(if e.shift { A::PanePrev } else { A::PaneNext });
    }

    // Cmd+<key> on macOS, Ctrl+<key> elsewhere.
    let modifier = if mac { e.meta && !e.ctrl } else { e.ctrl && !e.meta };
    if !modifier {
        return None;
    }

    // Cmd+K opens the command palette on macOS, as it does in most Mac apps.
    // Cmd never reaches the terminal there, so nothing is taken from the
    // shell. Not on Windows/Linux: Ctrl+K is readline's kill-to-end-of-line.
    if mac && code == "KeyK" && !e.shift && !e.alt {
        return Some(A::CommandPalette);
    }

    // Directional pane focus is the only thing allowed to hold Alt. Everything
    // else still bails on it, because Alt-modified keys are real terminal
    // input (Alt+B / Alt+F are word motions) and must keep reaching the shell.
    if e.alt {
        if e.shift {
            return None;
        }
        return match code {
            "ArrowLeft" => Some(A::PaneLeft),
            "ArrowRight" => Some(A::PaneRight),
            "ArrowUp" => Some(A::PaneUp),
            "ArrowDown" => Some(A::PaneDown),
            _ => None,
        };
    }

    // Font zoom, matched before the Shift gate below. The two halves are NOT
    // symmetric, and the asymmetry is load-bearing:
    //
    //   Equal accepts Shift, because "+" IS Shift+Equal on most layouts.
    //   Minus rejects Shift, because "_" is Shift+Minus, and Ctrl+_ is `undo`
    //   in zsh and in bash's readline. On Windows the platform modifier is
    //   Ctrl, so matching it here would take the shell's undo away. macOS never
    //   had the collision (its modifier is Cmd), which is why this is
    //   Windows-only.
    match code {
        "Equal" | "NumpadAdd" => return Some(A::FontLarger),
        "Minus" | "NumpadSubtract" => {
            return if e.shift { None } else { Some(A::FontSmaller) };
        }
        "Digit0" | "Numpad0" => return Some(A::FontReset),
        _ => {}
    }

    if !e.shift {
        return None;
    }
    match code {
        "KeyE" => Some(A::SplitRight),
        "KeyD" | "KeyS" => Some(A::SplitDown),
        "KeyT" => Some(A::NewTab),
        "KeyW" => Some(A::ClosePane),
        "KeyM" => Some(A::MissionControl),
        // G for git. Free, and the only letter anyone guesses for this.
        "KeyG" => Some(A::GitTree),
        // J for "jump". Deliberately not a letter the shell wants: Ctrl+J is a
        // newline in a terminal, but the Shift here keeps it clear of that.
        "KeyJ" => Some(A::PaneAttention),
        // Y for yes: approve the permission prompt the focused orchestra is
        // stuck on. Asks first the first time each session.
        "KeyY" => Some(A::CrewApprove),
        // O for orchestra: the panel of every crew in the window.
        "KeyO" => Some(A::OrchPanel),
        // P for palette, the same key VS Code and Windows Terminal use.
        "KeyP" => Some(A::CommandPalette),
        // "?" is the key everyone tries first for help.
        "Slash" => Some(A::ShortcutHelp),
        "KeyF" => Some(A::FanOut),
        "KeyL" => Some(A::LayoutPicker),
        "Enter" => Some(A::PaneMaximize),
        _ => None,
    }
}

/// How each shortcut is written for people: menus, tooltips, the palette and
/// the cheat-sheet all read it from here. "Mod" is Ctrl, or Cmd on macOS. A
/// test checks every entry against [`match_shortcut`], so the text cannot
/// promise a key that does nothing.
pub const SHORTCUT_KEYS: [(ShortcutAction, &str); 23] = [
    (ShortcutAction::CommandPalette, "Mod+Shift+P"),
    (ShortcutAction::ShortcutHelp, "Mod+Shift+/"),
    (ShortcutAction::NewTab, "Mod+Shift+T"),
    (ShortcutAction::SplitRight, "Mod+Shift+E"),
    (ShortcutAction::SplitDown, "Mod+Shift+D"),
    (ShortcutAction::ClosePane, "Mod+Shift+W"),
    (ShortcutAction::PaneMaximize, "Mod+Shift+Enter"),
    (ShortcutAction::PaneNext, "Ctrl+Tab"),
    (ShortcutAction::PanePrev, "Ctrl+Shift+Tab"),
    (ShortcutAction::PaneLeft, "Mod+Alt+Left"),
    (ShortcutAction::PaneRight, "Mod+Alt+Right"),
    (ShortcutAction::PaneUp, "Mod+Alt+Up"),
    (ShortcutAction::PaneDown, "Mod+Alt+Down"),
    (ShortcutAction::PaneAttention, "Mod+Shift+J"),
    (ShortcutAction::LayoutPicker, "Mod+Shift+L"),
    (ShortcutAction::FanOut, "Mod+Shift+F"),
    (ShortcutAction::OrchPanel, "Mod+Shift+O"),
    (ShortcutAction::CrewApprove, "Mod+Shift+Y"),
    (ShortcutAction::GitTree, "Mod+Shift+G"),
    (ShortcutAction::MissionControl, "Mod+Shift+M"),
    (ShortcutAction::FontLarger, "Mod+="),
    (ShortcutAction::FontSmaller, "Mod+-"),
    (ShortcutAction::FontReset, "Mod+0"),
];

fn mac_symbol(part: &str) -> Option<&'static str> {
    Some(match part {
        "Mod" => "⌘",
        "Ctrl" => "⌃",
        "Shift" => "⇧",
        "Alt" => "⌥",
        "Enter" => "↩",
        "Left" => "←",
        "Right" => "→",
        "Up" => "↑",
        "Down" => "↓",
        "Tab" => "⇥",
        _ => return None,
    })
}

/// "Mod+Shift+P" becomes "Ctrl+Shift+P" (Windows/Linux) or "⌘⇧P" (macOS).
pub fn format_keys(spec: &str, mac: bool) -> String {
    // A literal "+" key would split into an empty part; none of ours use it.
    let parts = spec.split('+').filter(|p| !p.is_empty());
    if mac {
        return parts.map(|p| mac_symbol(p).unwrap_or(p)).collect();
    }
    parts
        .map(|p| if p == "Mod" { "Ctrl" } else { p })
        .collect::<Vec<_>>()
        .join("+")
}

/// The shortcut for an action, written for this platform.
pub fn shortcut_label(action: ShortcutAction, mac: bool) -> String {
    format_keys(action.keys(), mac)
}

/// True when the terminal should let this key bubble out to the app (the
/// port of the xterm custom key handler's check).
pub fn is_app_shortcut(e: &KeyEvent, mac: bool) -> bool {
    match_shortcut(e, mac).is_some()
}

#[cfg(test)]
mod tests {
    use super::ShortcutAction as A;
    use super::*;

    #[derive(Default, Clone, Copy)]
    struct Mods {
        ctrl: bool,
        shift: bool,
        alt: bool,
        meta: bool,
    }

    const NONE: Mods = Mods { ctrl: false, shift: false, alt: false, meta: false };
    const CTRL: Mods = Mods { ctrl: true, ..NONE };
    const CTRL_SHIFT: Mods = Mods { ctrl: true, shift: true, ..NONE };
    const SHIFT: Mods = Mods { shift: true, ..NONE };
    const ALT: Mods = Mods { alt: true, ..NONE };
    const META: Mods = Mods { meta: true, ..NONE };
    const META_SHIFT: Mods = Mods { meta: true, shift: true, ..NONE };
    const CTRL_ALT: Mods = Mods { ctrl: true, alt: true, ..NONE };

    fn key(code: &str, m: Mods) -> KeyEvent {
        KeyEvent {
            key: String::new(),
            code: code.to_string(),
            ctrl: m.ctrl,
            shift: m.shift,
            alt: m.alt,
            meta: m.meta,
        }
    }

    /// Windows (the "win32" stub of the TS tests).
    fn win(code: &str, m: Mods) -> Option<ShortcutAction> {
        match_shortcut(&key(code, m), false)
    }

    fn on_mac(code: &str, m: Mods) -> Option<ShortcutAction> {
        match_shortcut(&key(code, m), true)
    }

    // matchShortcut, existing shortcuts still require Shift.
    // Regression guard: the Shift gate moved below the zoom cases, so these
    // are the ones that would silently break if it ended up in the wrong place.
    #[test]
    fn existing_shortcuts_with_ctrl_shift() {
        for (code, action) in [
            ("KeyE", A::SplitRight),
            ("KeyD", A::SplitDown),
            ("KeyS", A::SplitDown),
            ("KeyT", A::NewTab),
            ("KeyW", A::ClosePane),
            ("KeyM", A::MissionControl),
            ("KeyJ", A::PaneAttention),
        ] {
            assert_eq!(win(code, CTRL_SHIFT), Some(action), "{code}");
        }
    }

    // Ctrl+J is a literal newline in a terminal, so the Shift is what keeps
    // this clear of the shell rather than a stylistic choice.
    #[test]
    fn leaves_bare_ctrl_j_to_the_terminal() {
        assert_eq!(win("KeyJ", CTRL), None);
    }

    #[test]
    fn ctrl_letter_without_shift_is_not_a_shortcut() {
        for code in ["KeyE", "KeyD", "KeyT", "KeyW", "KeyM", "KeyJ"] {
            assert_eq!(win(code, CTRL), None, "{code}");
        }
    }

    // matchShortcut, font zoom
    #[test]
    fn accepts_plus_with_or_without_shift() {
        assert_eq!(win("Equal", CTRL), Some(A::FontLarger));
        assert_eq!(win("Equal", CTRL_SHIFT), Some(A::FontLarger));
    }

    #[test]
    fn shrinks_on_plain_minus() {
        assert_eq!(win("Minus", CTRL), Some(A::FontSmaller));
        assert_eq!(on_mac("Minus", META), Some(A::FontSmaller));
    }

    #[test]
    fn leaves_ctrl_shift_minus_alone_it_is_undo_in_zsh() {
        // Windows-only collision in practice: there the platform modifier IS
        // Ctrl, so matching this would swallow the shell's undo. Asserted on
        // both platforms so the rule cannot drift apart later.
        assert_eq!(win("Minus", CTRL_SHIFT), None);
        assert_eq!(on_mac("Minus", META_SHIFT), None);
        assert_eq!(on_mac("Minus", CTRL_SHIFT), None);
    }

    #[test]
    fn accepts_the_numpad_keys() {
        assert_eq!(win("NumpadAdd", CTRL), Some(A::FontLarger));
        assert_eq!(win("NumpadSubtract", CTRL), Some(A::FontSmaller));
        assert_eq!(win("Numpad0", CTRL), Some(A::FontReset));
    }

    #[test]
    fn resets_on_ctrl_0() {
        assert_eq!(win("Digit0", CTRL), Some(A::FontReset));
    }

    // matchShortcut, rejects everything else
    #[test]
    fn needs_the_platform_modifier() {
        assert_eq!(win("Equal", NONE), None);
        assert_eq!(win("KeyE", SHIFT), None);
    }

    #[test]
    fn ignores_the_wrong_modifier_for_this_platform() {
        // Windows: Cmd must not stand in for Ctrl.
        assert_eq!(win("KeyE", META_SHIFT), None);
        assert_eq!(win("Equal", META), None);
    }

    #[test]
    fn never_fires_with_alt_held() {
        assert_eq!(win("Equal", CTRL_ALT), None);
        assert_eq!(win("KeyE", Mods { ctrl: true, shift: true, alt: true, meta: false }), None);
    }

    #[test]
    fn ignores_unmapped_keys() {
        assert_eq!(win("KeyQ", CTRL_SHIFT), None);
    }

    // pane navigation, Ctrl+Tab is Ctrl on BOTH platforms
    #[test]
    fn cycles_panes_on_windows() {
        assert_eq!(win("Tab", CTRL), Some(A::PaneNext));
        assert_eq!(win("Tab", CTRL_SHIFT), Some(A::PanePrev));
    }

    #[test]
    fn cycles_panes_on_macos_too() {
        assert_eq!(on_mac("Tab", CTRL), Some(A::PaneNext));
        assert_eq!(on_mac("Tab", CTRL_SHIFT), Some(A::PanePrev));
        // Cmd+Tab must never be claimed: macOS owns it for app switching.
        assert_eq!(on_mac("Tab", META), None);
    }

    #[test]
    fn ignores_tab_with_alt_or_both_modifiers() {
        assert_eq!(win("Tab", CTRL_ALT), None);
        assert_eq!(win("Tab", Mods { ctrl: true, meta: true, ..NONE }), None);
    }

    // pane navigation, Mod+Alt+Arrow
    #[test]
    fn ctrl_alt_arrows_move_focus() {
        for (code, action) in [
            ("ArrowLeft", A::PaneLeft),
            ("ArrowRight", A::PaneRight),
            ("ArrowUp", A::PaneUp),
            ("ArrowDown", A::PaneDown),
        ] {
            assert_eq!(win(code, CTRL_ALT), Some(action), "{code}");
        }
    }

    #[test]
    fn arrows_use_cmd_on_macos_not_ctrl() {
        assert_eq!(on_mac("ArrowRight", Mods { meta: true, alt: true, ..NONE }), Some(A::PaneRight));
        assert_eq!(on_mac("ArrowRight", CTRL_ALT), None);
    }

    #[test]
    fn arrows_ignore_shift() {
        assert_eq!(win("ArrowRight", Mods { shift: true, ..CTRL_ALT }), None);
    }

    // keys the shell must keep receiving.
    // The whole feature is wrong if any of these stops reaching the terminal.
    #[test]
    fn leaves_bare_tab_alone() {
        assert_eq!(win("Tab", NONE), None);
        assert_eq!(win("Tab", SHIFT), None);
        assert_eq!(on_mac("Tab", NONE), None);
    }

    #[test]
    fn leaves_bare_arrows_alone() {
        for code in ["ArrowUp", "ArrowDown", "ArrowLeft", "ArrowRight"] {
            assert_eq!(win(code, NONE), None, "{code}");
            assert_eq!(win(code, SHIFT), None, "{code}");
        }
    }

    #[test]
    fn leaves_alt_letter_alone() {
        assert_eq!(win("KeyB", ALT), None);
        assert_eq!(win("KeyF", ALT), None);
        // Still nothing even with the platform modifier: only arrows may use Alt.
        assert_eq!(win("KeyB", CTRL_ALT), None);
    }

    #[test]
    fn leaves_ctrl_letter_alone_on_macos() {
        assert_eq!(on_mac("KeyC", CTRL), None);
        assert_eq!(on_mac("KeyD", CTRL), None);
    }

    // matchShortcut, crew approve.
    // Y for yes. Shift keeps it clear of Ctrl+Y, which is yank in readline.
    #[test]
    fn ctrl_shift_y_approves_on_both_platforms() {
        assert_eq!(win("KeyY", CTRL_SHIFT), Some(A::CrewApprove));
        assert_eq!(on_mac("KeyY", META_SHIFT), Some(A::CrewApprove));
    }

    #[test]
    fn leaves_bare_ctrl_y_to_the_shell() {
        assert_eq!(win("KeyY", CTRL), None);
    }

    // matchShortcut, orchestra panel
    #[test]
    fn ctrl_shift_o_toggles_the_panel_on_both_platforms() {
        assert_eq!(win("KeyO", CTRL_SHIFT), Some(A::OrchPanel));
        assert_eq!(on_mac("KeyO", META_SHIFT), Some(A::OrchPanel));
    }

    #[test]
    fn leaves_bare_ctrl_o_to_the_shell() {
        assert_eq!(win("KeyO", CTRL), None);
    }

    // SHORTCUT_KEYS, every label is a key that works.
    /// Turns "Mod+Shift+P" into the key event that pressing it produces.
    fn press(spec: &str, mac: bool) -> KeyEvent {
        let mut parts: Vec<&str> = spec.split('+').collect();
        let k = parts.pop().unwrap();
        let mut m = NONE;
        for p in parts {
            match p {
                "Mod" if mac => m.meta = true,
                "Mod" => m.ctrl = true,
                "Ctrl" => m.ctrl = true,
                "Shift" => m.shift = true,
                "Alt" => m.alt = true,
                _ => {}
            }
        }
        let code = match k {
            "/" => "Slash".to_string(),
            "=" => "Equal".to_string(),
            "-" => "Minus".to_string(),
            "0" => "Digit0".to_string(),
            "Enter" => "Enter".to_string(),
            "Tab" => "Tab".to_string(),
            "Left" => "ArrowLeft".to_string(),
            "Right" => "ArrowRight".to_string(),
            "Up" => "ArrowUp".to_string(),
            "Down" => "ArrowDown".to_string(),
            other => format!("Key{other}"),
        };
        key(&code, m)
    }

    #[test]
    fn every_label_is_a_key_that_works() {
        for mac in [false, true] {
            for (action, spec) in SHORTCUT_KEYS {
                assert_eq!(match_shortcut(&press(spec, mac), mac), Some(action), "{spec} mac={mac}");
            }
        }
    }

    #[test]
    fn every_action_has_a_label() {
        for a in ShortcutAction::ALL {
            assert!(!a.keys().is_empty(), "{a:?}");
            assert_eq!(ShortcutAction::from_id(a.id()), Some(a));
        }
    }

    #[test]
    fn writes_keys_the_platform_way() {
        assert_eq!(format_keys("Mod+Shift+P", false), "Ctrl+Shift+P");
        assert_eq!(format_keys("Mod+Shift+P", true), "⌘⇧P");
        assert_eq!(format_keys("Mod+Alt+Left", true), "⌘⌥←");
        assert_eq!(shortcut_label(A::PaneNext, true), "⌃⇥");
        assert_eq!(shortcut_label(A::FontReset, false), "Ctrl+0");
        assert_eq!(mod_label(true), "⌘");
        assert_eq!(mod_label(false), "Ctrl");
    }

    // new shortcuts keep clear of terminal keys
    #[test]
    fn needs_shift_for_p_slash_f_l_enter_on_windows() {
        for code in ["KeyP", "Slash", "KeyF", "KeyL", "Enter"] {
            assert_eq!(win(code, CTRL), None, "{code}");
        }
    }

    // Ctrl+K is readline's kill-line; only Cmd+K on macOS opens the palette.
    #[test]
    fn leaves_ctrl_k_to_the_shell_takes_cmd_k_on_macos() {
        assert_eq!(win("KeyK", CTRL), None);
        assert_eq!(on_mac("KeyK", META), Some(A::CommandPalette));
        assert_eq!(on_mac("KeyK", CTRL), None);
    }

    #[test]
    fn is_app_shortcut_follows_match() {
        assert!(is_app_shortcut(&key("KeyP", CTRL_SHIFT), false));
        assert!(!is_app_shortcut(&KeyEvent::new("KeyP"), false));
    }
}
