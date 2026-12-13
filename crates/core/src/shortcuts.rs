//! Path and account shortcuts: shortcuts.json, the managed block in each shell
//! profile, the same functions defined at every pane's start, and the import
//! of shortcuts a person already had in their profile.
//!
//! Functions that depend on the platform take a `Style` so both flavours are
//! tested on any machine; `Style::host()` is what the app uses.

use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};

use crate::account_providers::{AccountProvider, ps_account_body, sh_account_body};
use crate::proc::{first_line, hidden, run};
use crate::ps_quote::ps_single_quote;
use crate::shortcut_paths::{is_inside, is_valid_category};

const START_MARKER: &str = "# >>> LightClaude shortcuts >>>";
const END_MARKER: &str = "# <<< LightClaude shortcuts <<<";

/// Which shell family the shortcuts are written for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    PowerShell,
    Posix,
}

impl Style {
    pub fn host() -> Self {
        if cfg!(windows) { Style::PowerShell } else { Style::Posix }
    }
    fn eol(self) -> &'static str {
        if self == Style::PowerShell { "\r\n" } else { "\n" }
    }
    fn windows(self) -> bool {
        self == Style::PowerShell
    }
}

/// `function <name> { Set-Location -LiteralPath '<path>' }`
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathShortcut {
    pub name: String,
    pub path: String,
    /// Grouping label; also the sub-folder under `projectRoot` for new projects.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

/// `function <name> { $env:CLAUDE_CONFIG_DIR = '<dir>'; & claude @args }`, or
/// the Codex / Antigravity equivalent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountShortcut {
    pub name: String,
    pub config_dir: String,
    /// Absent: Claude, as every entry before 1.1 was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<AccountProvider>,
}

impl AccountShortcut {
    pub fn provider(&self) -> AccountProvider {
        self.provider.unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShortcutsConfig {
    pub version: u32,
    pub paths: Vec<PathShortcut>,
    pub accounts: Vec<AccountShortcut>,
    /// Main projects folder. Optional: without it every path is typed by hand.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_root: Option<String>,
    /// Project categories, each a sub-folder of `projectRoot`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub categories: Option<Vec<String>>,
}

impl Default for ShortcutsConfig {
    fn default() -> Self {
        Self { version: 1, paths: Vec::new(), accounts: Vec::new(), project_root: None, categories: None }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveResult {
    pub ok: bool,
    pub profiles_written: Vec<String>,
    pub errors: Vec<String>,
    /// Folders that did not exist and were created on save.
    pub created: Vec<String>,
    /// Non-blocking problems (a folder that could not be created, ...).
    pub warnings: Vec<String>,
    /// Guides for the warnings the user can fix themselves.
    pub guides: Vec<&'static str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportResult {
    pub paths: Vec<PathShortcut>,
    pub accounts: Vec<AccountShortcut>,
    /// Entries recognised but not importable (unresolvable variables etc.).
    pub skipped: usize,
    /// Profile files that exist on this machine (0 on a fresh install).
    pub found: usize,
    /// Profile files that exist but could not be read, with the reason.
    pub unreadable: Vec<String>,
}

// ---------- JSON store ----------

pub fn shortcuts_file(data_dir: &Path) -> PathBuf {
    data_dir.join("shortcuts.json")
}

/// Read shortcuts.json leniently: a missing or corrupt file is an empty
/// config, entries of the wrong shape are dropped, an unknown provider reads
/// as Claude, and invalid categories are left out.
pub fn load_shortcuts(data_dir: &Path) -> ShortcutsConfig {
    let Ok(raw) = fs::read_to_string(shortcuts_file(data_dir)) else { return ShortcutsConfig::default() };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else { return ShortcutsConfig::default() };
    if v.get("version").and_then(|x| x.as_u64()) != Some(1) {
        return ShortcutsConfig::default();
    }
    let list = |key: &str| v.get(key).and_then(|x| x.as_array()).cloned().unwrap_or_default();
    let paths = list("paths").into_iter().filter_map(|p| serde_json::from_value(p).ok()).collect();
    let accounts = list("accounts")
        .into_iter()
        .filter_map(|a| {
            let name = a.get("name")?.as_str()?.to_string();
            let config_dir = a.get("configDir")?.as_str()?.to_string();
            let provider = match a.get("provider").and_then(|p| p.as_str()) {
                Some("codex") => Some(AccountProvider::Codex),
                Some("antigravity") => Some(AccountProvider::Antigravity),
                Some("claude") => Some(AccountProvider::Claude),
                _ => None, // absent, or a later version's: Claude
            };
            Some(AccountShortcut { name, config_dir, provider })
        })
        .collect();
    let project_root =
        v.get("projectRoot").and_then(|x| x.as_str()).filter(|s| !s.trim().is_empty()).map(String::from);
    let categories = v.get("categories").and_then(|x| x.as_array()).map(|cs| {
        cs.iter().filter_map(|c| c.as_str()).filter(|c| is_valid_category(c)).map(String::from).collect()
    });
    ShortcutsConfig { version: 1, paths, accounts, project_root, categories }
}

fn save_shortcuts_json(data_dir: &Path, cfg: &ShortcutsConfig) -> std::io::Result<()> {
    let file = shortcuts_file(data_dir);
    let tmp = file.with_extension("json.tmp");
    fs::create_dir_all(data_dir)?;
    fs::write(&tmp, serde_json::to_string_pretty(cfg).expect("config serialises"))?;
    fs::rename(&tmp, &file)
}

// ---------- Profile targets ----------

/// Windows: CurrentUserCurrentHost for both PowerShell editions. Deliberately
/// NOT the AllHosts profile.ps1: that loads BEFORE the CurrentHost file, so the
/// user's pre-existing duplicate functions would shadow ours. A block at the
/// END of the CurrentHost file wins in every load order. `docs` must come from
/// the known-folder API (OneDrive-redirect safe), not `~/Documents`.
///
/// macOS/Linux: ~/.zshrc and ~/.bashrc (whichever shell the user runs, the
/// managed block is present).
pub fn profile_targets(style: Style, docs: &Path, home: &Path) -> Vec<PathBuf> {
    match style {
        Style::PowerShell => vec![
            docs.join("WindowsPowerShell").join("Microsoft.PowerShell_profile.ps1"),
            docs.join("PowerShell").join("Microsoft.PowerShell_profile.ps1"),
        ],
        Style::Posix => vec![home.join(".zshrc"), home.join(".bashrc")],
    }
}

/// Profile candidates in shell load order (later definitions win).
pub fn import_candidates(style: Style, docs: &Path, home: &Path) -> Vec<PathBuf> {
    match style {
        Style::PowerShell => vec![
            docs.join("WindowsPowerShell").join("profile.ps1"),
            docs.join("WindowsPowerShell").join("Microsoft.PowerShell_profile.ps1"),
            docs.join("PowerShell").join("profile.ps1"),
            docs.join("PowerShell").join("Microsoft.PowerShell_profile.ps1"),
        ],
        Style::Posix => [".profile", ".bash_profile", ".bashrc", ".zprofile", ".zshrc"].iter().map(|f| home.join(f)).collect(),
    }
}

// ---------- Encoding-preserving file IO ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Enc {
    Utf8,
    Utf8Bom,
    Utf16Le,
    Utf16Be,
}

fn sniff_encoding(buf: &[u8]) -> Enc {
    match buf {
        [0xff, 0xfe, ..] => Enc::Utf16Le,
        [0xfe, 0xff, ..] => Enc::Utf16Be,
        [0xef, 0xbb, 0xbf, ..] => Enc::Utf8Bom,
        _ => Enc::Utf8,
    }
}

fn decode(buf: &[u8], enc: Enc) -> String {
    let utf16 = |bytes: &[u8], le: bool| {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| if le { u16::from_le_bytes(c) } else { u16::from_be_bytes(c) })
            .collect();
        String::from_utf16_lossy(&units)
    };
    match enc {
        Enc::Utf16Le => utf16(&buf[2..], true),
        Enc::Utf16Be => utf16(&buf[2..], false),
        Enc::Utf8Bom => String::from_utf8_lossy(&buf[3..]).into_owned(),
        Enc::Utf8 => String::from_utf8_lossy(buf).into_owned(),
    }
}

fn encode(text: &str, enc: Enc) -> Vec<u8> {
    match enc {
        Enc::Utf16Le => [0xff, 0xfe].into_iter().chain(text.encode_utf16().flat_map(u16::to_le_bytes)).collect(),
        Enc::Utf16Be => [0xfe, 0xff].into_iter().chain(text.encode_utf16().flat_map(u16::to_be_bytes)).collect(),
        Enc::Utf8Bom => [0xef, 0xbb, 0xbf].into_iter().chain(text.bytes()).collect(),
        Enc::Utf8 => text.as_bytes().to_vec(),
    }
}

// ---------- Managed block ----------

fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub fn render_block(cfg: &ShortcutsConfig, style: Style) -> String {
    if cfg.paths.is_empty() && cfg.accounts.is_empty() {
        return String::new();
    }
    let mut lines = vec![format!("{START_MARKER}  (managed by LightClaude - do not edit between markers)")];
    match style {
        Style::PowerShell => {
            for p in &cfg.paths {
                lines.push(format!("function {} {{ Set-Location -LiteralPath {} }}", p.name, ps_single_quote(&p.path)));
            }
            for a in &cfg.accounts {
                // `claude` rather than `claude.exe`: inside Light Code that
                // resolves to the wrapper carrying the hook settings, outside it
                // PowerShell finds claude.exe through PATHEXT as before.
                lines.push(format!("function {} {{ {} }}", a.name, ps_account_body(a.provider(), &ps_single_quote(&a.config_dir))));
            }
        }
        Style::Posix => {
            for p in &cfg.paths {
                lines.push(format!("{}() {{ cd {}; }}", p.name, sh_quote(&p.path)));
            }
            for a in &cfg.accounts {
                lines.push(format!("{}() {{ {} }}", a.name, sh_account_body(a.provider(), &sh_quote(&a.config_dir))));
            }
        }
    }
    lines.push(END_MARKER.into());
    lines.join(style.eol())
}

static MANAGED_REGION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"[ \t]*{}[\s\S]*?{}[ \t]*\r?\n?", regex::escape(START_MARKER), regex::escape(END_MARKER))).unwrap()
});

/// Strip every balanced managed region (self-heals duplicated blocks). None
/// when the markers do not pair up: then nothing is touched.
fn strip_managed_regions(text: &str) -> Option<String> {
    let starts = text.split('\n').filter(|l| l.contains(START_MARKER)).count();
    let ends = text.split('\n').filter(|l| l.contains(END_MARKER)).count();
    (starts == ends).then(|| MANAGED_REGION.replace_all(text, "").into_owned())
}

/// A write failure in words a person can act on. On Windows a permission error
/// in Documents is nearly always Controlled folder access (ransomware
/// protection), which blocks apps it does not know. It reads like missing admin
/// rights, and running as admin is not the fix.
pub fn describe_write_error(file: &Path, err: &std::io::Error, style: Style) -> String {
    if style.windows() && err.kind() == ErrorKind::PermissionDenied {
        return format!(
            "Windows blocked writing {}. This is usually Controlled folder access: open \
             Windows Security → Virus & threat protection → Ransomware protection → \
             \"Allow an app through Controlled folder access\" and add Light Code. No admin rights needed.",
            file.display()
        );
    }
    format!("{}: {err}", file.display())
}

/// Rewrite one profile's managed block. None on success (or no-op), an error
/// message otherwise. Never touches a byte outside marker regions.
pub fn write_managed_block(file: &Path, block: &str, style: Style) -> Option<String> {
    // New files: BOM on Windows so PowerShell 5.1 reads UTF-8; a BOM would
    // break POSIX shells, so plain UTF-8 elsewhere.
    let mut enc = if style.windows() { Enc::Utf8Bom } else { Enc::Utf8 };
    let mut original: Option<Vec<u8>> = None;
    let mut text = String::new();
    if file.exists() {
        match fs::read(file) {
            Ok(buf) => {
                enc = sniff_encoding(&buf);
                text = decode(&buf, enc);
                original = Some(buf);
            }
            Err(e) => return Some(describe_write_error(file, &e, style)),
        }
    }
    let Some(stripped) = strip_managed_regions(&text) else {
        return Some(format!("managed markers look corrupted in {}. Fix the file manually.", file.display()));
    };
    let eol = style.eol();
    let mut next = stripped.trim_end().to_string();
    if !block.is_empty() {
        next = if next.is_empty() { format!("{block}{eol}") } else { format!("{next}{eol}{eol}{block}{eol}") };
    } else if !next.is_empty() {
        next.push_str(eol);
    }
    // 5.1 reads BOM-less files as ANSI: add a BOM when the block needs UTF-8.
    let out_enc = if style.windows() && enc == Enc::Utf8 && !next.is_ascii() { Enc::Utf8Bom } else { enc };
    let out = encode(&next, out_enc);
    if original.as_deref() == Some(out.as_slice()) {
        return None; // no-op: avoid mtime churn
    }
    let write = || -> std::io::Result<()> {
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut tmp = file.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        fs::write(&tmp, &out)?;
        fs::rename(&tmp, file).inspect_err(|_| {
            let _ = fs::remove_file(&tmp);
        })
    };
    write().err().map(|e| describe_write_error(file, &e, style))
}

// ---------- Validation ----------

/// PowerShell resolves aliases before functions: these names would never run.
const RESERVED: &[&str] = &[
    "if", "else", "elseif", "for", "foreach", "while", "do", "switch", "function", "return", "try", "catch",
    "finally", "param", "begin", "process", "end", "break", "continue", "in", "exit", "throw", "trap", "class",
    "enum", "filter", "workflow", "cd", "chdir", "sl", "dir", "ls", "gci", "cat", "gc", "type", "cp", "copy", "cpi",
    "mv", "move", "mi", "rm", "del", "ri", "erase", "echo", "write", "pwd", "gl", "cls", "clear", "set", "sv",
    "start", "saps", "kill", "spps", "sleep", "sort", "where", "ft", "fl", "fw", "gm", "gp", "h", "history", "icm",
    "iex", "man", "md", "mkdir", "ni", "popd", "pushd", "ps", "r", "rd", "rmdir", "select", "tee", "help",
    "measure", "group", "compare", "diff", "fc", "gi", "gv", "nv", "ii", "ipmo", "gal", "gcm", "ghy", "pd", "curl",
    "wget", "claude", "codex", "agy",
];

fn is_reserved(name: &str) -> bool {
    RESERVED.contains(&name.to_ascii_lowercase().as_str())
}

fn is_safe_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn validate_config(cfg: &ShortcutsConfig) -> Vec<String> {
    let mut errors = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let all = cfg
        .paths
        .iter()
        .map(|p| (&p.name, &p.path, "folder"))
        .chain(cfg.accounts.iter().map(|a| (&a.name, &a.config_dir, "config dir")));
    for (name, target, what) in all {
        if !is_safe_name(name) {
            errors.push(format!("\"{name}\": invalid name (letters, digits, - and _ only)"));
            continue;
        }
        if is_reserved(name) {
            errors.push(format!("\"{name}\": reserved PowerShell command/alias, pick another name"));
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            errors.push(format!("\"{name}\": duplicate name"));
        }
        if target.trim().is_empty() {
            errors.push(format!("\"{name}\": {what} is empty"));
        }
    }
    for c in cfg.categories.iter().flatten() {
        if !is_valid_category(c) {
            errors.push(format!("category \"{c}\": not a valid folder name"));
        }
    }
    for p in &cfg.paths {
        if let Some(c) = p.category.as_deref().filter(|c| !c.is_empty())
            && !is_valid_category(c)
        {
            errors.push(format!("\"{}\": category \"{c}\" is not a valid folder name", p.name));
        }
    }
    errors
}

// ---------- Pane startup (Windows) ----------

/// The shortcuts as one line of PowerShell for a pane's `-Command` startup.
///
/// A fresh Windows install has the execution policy `Restricted`, which stops
/// `$PROFILE` from loading at all, so the functions saved there never exist and
/// to the user it looks as if the save did nothing. `-Command` text is not a
/// script file and no policy applies to it, so defining them here makes them
/// work in every Light Code pane whatever the policy is.
///
/// Read from shortcuts.json at each spawn. Entries that would not pass
/// validation are skipped, never quoted into a command: a hand-edited file
/// must not be able to inject code.
pub fn ps_startup_shortcuts(cfg: &ShortcutsConfig) -> String {
    let ok = |name: &str| is_safe_name(name) && !is_reserved(name);
    let mut defs = Vec::new();
    for p in &cfg.paths {
        if ok(&p.name) && !p.path.trim().is_empty() {
            defs.push(format!("function global:{} {{ Set-Location -LiteralPath {} }}", p.name, ps_single_quote(&p.path)));
        }
    }
    for a in &cfg.accounts {
        if ok(&a.name) && !a.config_dir.trim().is_empty() {
            defs.push(format!("function global:{} {{ {} }}", a.name, ps_account_body(a.provider(), &ps_single_quote(&a.config_dir))));
        }
    }
    defs.join("; ")
}

/// Append the saved shortcuts to a PowerShell pane's `-Command` startup. Any
/// other shape of args, or a line that would near the 32K command-line cap, is
/// left exactly as it was.
pub fn with_startup_shortcuts(args: &[String], cfg: &ShortcutsConfig) -> Vec<String> {
    let n = args.len();
    if n < 2 || args[n - 2] != "-Command" {
        return args.to_vec();
    }
    let extra = ps_startup_shortcuts(cfg);
    if extra.is_empty() || args[n - 1].len() + extra.len() > 24_000 {
        return args.to_vec();
    }
    let mut out = args.to_vec();
    out[n - 1] = format!("{}; {extra}", args[n - 1]);
    out
}

/// The effective PowerShell execution policy, or None when it cannot be read.
/// Only asked on save (it starts a PowerShell, ~0.3 s), never on the hot path.
pub fn effective_execution_policy() -> Option<String> {
    if !cfg!(windows) {
        return None;
    }
    let mut cmd = hidden("powershell.exe");
    cmd.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", "Get-ExecutionPolicy"]);
    run(cmd, Duration::from_secs(5)).and_then(|o| first_line(&o.stdout))
}

/// Whether a policy keeps $PROFILE from loading.
pub fn policy_blocks_profile(policy: &str) -> bool {
    matches!(policy.to_ascii_lowercase().as_str(), "restricted" | "allsigned" | "undefined")
}

/// A warning when the policy keeps $PROFILE from loading, else None.
pub fn profile_policy_warning(policy: Option<&str>) -> Option<String> {
    let policy = policy?;
    if !policy_blocks_profile(policy) {
        return None;
    }
    let shown = if policy.eq_ignore_ascii_case("undefined") { "Restricted" } else { policy };
    Some(format!(
        "PowerShell's execution policy is {shown}, so other terminals will not load $PROFILE and \
         will not see these shortcuts (Light Code panes get them anyway). To use them everywhere, \
         run once: Set-ExecutionPolicy -Scope CurrentUser RemoteSigned"
    ))
}

/// Create the folders a save points at but which do not exist yet, only the
/// ones this feature owns: projects under the main projects folder and account
/// dirs under home. A hand-typed path elsewhere is never created, so a typo
/// cannot scatter empty folders around the disk.
pub fn create_missing_folders(cfg: &ShortcutsConfig, home: &Path, style: Style) -> (Vec<String>, Vec<String>) {
    let ci = style.windows();
    let home = home.to_string_lossy();
    let mut wanted: Vec<&str> = Vec::new();
    if let Some(root) = &cfg.project_root {
        wanted.extend(cfg.paths.iter().filter(|p| is_inside(root, &p.path, ci)).map(|p| p.path.as_str()));
    }
    for a in &cfg.accounts {
        let base = a.config_dir.trim_end_matches(['\\', '/']).rsplit(['\\', '/']).next().unwrap_or("");
        if base.starts_with(a.provider().def().dir_prefix) && is_inside(&home, &a.config_dir, ci) {
            wanted.push(&a.config_dir);
        }
    }
    let (mut created, mut warnings) = (Vec::new(), Vec::new());
    for dir in wanted {
        if Path::new(dir).exists() {
            continue;
        }
        match fs::create_dir_all(dir) {
            Ok(()) => created.push(dir.to_string()),
            Err(e) => warnings.push(format!("could not create {dir}: {e}")),
        }
    }
    (created, warnings)
}

/// Where the shortcuts live on this machine.
pub struct ShortcutPlaces {
    pub data_dir: PathBuf,
    pub docs: PathBuf,
    pub home: PathBuf,
    pub style: Style,
}

/// Save the shortcuts. Only two things fail a save: an invalid entry, or
/// shortcuts.json itself not being written. That file is what Light Code panes
/// read, so once it is on disk the shortcuts work there. Writing $PROFILE is
/// for other terminals; when the OS refuses it, the save still succeeds and
/// says so as a warning, rather than reporting a save that did happen as one
/// that did not.
pub fn save_shortcuts(cfg: &ShortcutsConfig, at: &ShortcutPlaces, policy: Option<&str>) -> SaveResult {
    let errors = validate_config(cfg);
    if !errors.is_empty() {
        return SaveResult { ok: false, errors, ..Default::default() };
    }
    if let Err(e) = save_shortcuts_json(&at.data_dir, cfg) {
        return SaveResult {
            ok: false,
            errors: vec![describe_write_error(&shortcuts_file(&at.data_dir), &e, at.style)],
            ..Default::default()
        };
    }
    let (created, mut warnings) = create_missing_folders(cfg, &at.home, at.style);
    let mut guides = Vec::new();
    if let Some(w) = profile_policy_warning(policy) {
        warnings.push(w);
        guides.push("execution-policy");
    }
    let block = render_block(cfg, at.style);
    let mut written = Vec::new();
    for file in profile_targets(at.style, &at.docs, &at.home) {
        match write_managed_block(&file, &block, at.style) {
            None => written.push(file.to_string_lossy().into_owned()),
            Some(err) => {
                if err.contains("Controlled folder access") && !guides.contains(&"controlled-folder-access") {
                    guides.push("controlled-folder-access");
                }
                warnings.push(format!("{err}. Light Code panes still have these shortcuts."));
            }
        }
    }
    SaveResult { ok: true, profiles_written: written, errors: Vec::new(), created, warnings, guides }
}

// ---------- Import parser ----------

/// Expand the variable forms people's profiles actually use. None when
/// something is left that cannot be resolved: that entry is skipped.
fn expand_vars(value: &str, home: &str, style: Style) -> Option<String> {
    static USERPROFILE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\$\{env:USERPROFILE\}|\$env:USERPROFILE").unwrap());
    static HOME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\$\{HOME\}|\$HOME\b").unwrap());
    let mut expanded = USERPROFILE.replace_all(value, regex::NoExpand(home)).into_owned();
    expanded = HOME.replace_all(&expanded, regex::NoExpand(home)).into_owned();
    if style == Style::Posix && expanded.starts_with("~/") {
        expanded = format!("{home}{}", &expanded[1..]);
    }
    (!expanded.contains('$')).then(|| expanded.trim().to_string())
}

struct ImportRes {
    func: Regex,
    path_body: Regex,
    claude_dir: Regex,
    claude_exec: Regex,
    codex_dir: Regex,
    codex_exec: Regex,
}

fn import_res(style: Style) -> &'static ImportRes {
    static PS: LazyLock<ImportRes> = LazyLock::new(|| ImportRes {
        func: Regex::new(r"function\s+([A-Za-z_][\w-]*)\s*\{([^{}]*)\}").unwrap(),
        path_body: Regex::new(r#"(?i)^\s*(?:cd|chdir|sl|Set-Location)(?:\s+-(?:LiteralPath|Path))?\s+(?:'(.*?)'|"(.*?)")\s*;?\s*$"#).unwrap(),
        claude_dir: Regex::new(r#"(?i)\$env:CLAUDE_CONFIG_DIR\s*=\s*(?:'(.*?)'|"(.*?)")"#).unwrap(),
        claude_exec: Regex::new(r#"(?i)&\s*(?:claude(?:\.exe)?|'claude(?:\.exe)?'|"claude(?:\.exe)?")\s*(?:\$args|@args)"#).unwrap(),
        // The TS version had no closing quote here and always read "" as the folder.
        codex_dir: Regex::new(r#"(?i)\$env:CODEX_HOME\s*=\s*(?:'(.*?)'|"(.*?)")"#).unwrap(),
        codex_exec: Regex::new(r#"(?i)&\s*['"]?codex(?:\.exe)?\s*(?:\$args|@args)"#).unwrap(),
    });
    static SH: LazyLock<ImportRes> = LazyLock::new(|| ImportRes {
        func: Regex::new(r"(?:function\s+)?([A-Za-z_][\w-]*)\s*(?:\(\)\s*)?\{([^{}]*)\}").unwrap(),
        path_body: Regex::new(r#"^\s*(?:cd|builtin\s+cd)\s+(?:--\s+)?(?:'(.*?)'|"(.*?)")\s*;?\s*$"#).unwrap(),
        claude_dir: Regex::new(r#"(?:export\s+)?CLAUDE_CONFIG_DIR=(?:'(.*?)'|"(.*?)"|([^\s;'"]*))(?:\s|;|$)"#).unwrap(),
        claude_exec: Regex::new(r"\bclaude\b").unwrap(),
        // The TS version kept the closing quote as part of the folder.
        codex_dir: Regex::new(r#"(?:export\s+)?CODEX_HOME=(?:'(.*?)'|"(.*?)"|([^\s;'"]*))(?:\s|;|$)"#).unwrap(),
        codex_exec: Regex::new(r"codex").unwrap(),
    });
    if style == Style::PowerShell { &PS } else { &SH }
}

/// The value of whichever alternative of a quoted-value regex matched.
fn quoted_value<'a>(c: &regex::Captures<'a>) -> &'a str {
    (1..c.len()).find_map(|i| c.get(i)).map_or("", |m| m.as_str())
}

/// Shortcuts a person already defined in their profiles, ours excluded.
pub fn parse_profiles(files: &[PathBuf], home: &Path, style: Style) -> ImportResult {
    let res = import_res(style);
    let home = home.to_string_lossy();
    // Keyed by lowercase name; later definitions win, matching shell shadowing.
    let mut order: Vec<String> = Vec::new();
    let mut paths: HashMap<String, PathShortcut> = HashMap::new();
    let mut accounts: HashMap<String, AccountShortcut> = HashMap::new();
    let mut out = ImportResult::default();

    for file in files {
        if !file.exists() {
            continue;
        }
        out.found += 1;
        let text = match fs::read(file) {
            Ok(buf) => decode(&buf, sniff_encoding(&buf)),
            Err(e) => {
                out.unreadable.push(format!("{}: {e}", file.display()));
                continue;
            }
        };
        // Never re-import our own block.
        let stripped = strip_managed_regions(&text).unwrap_or(text);
        for m in res.func.captures_iter(&stripped) {
            let name = m[1].to_string();
            let body = &m[2];
            let key = name.to_lowercase();
            if !order.contains(&key) {
                order.push(key.clone());
            }
            if let Some(p) = res.path_body.captures(body) {
                match expand_vars(quoted_value(&p), &home, style) {
                    None => out.skipped += 1,
                    Some(path) => {
                        accounts.remove(&key);
                        paths.insert(key, PathShortcut { name, path, category: None });
                    }
                }
                continue;
            }
            let claude = res.claude_dir.captures(body).filter(|_| res.claude_exec.is_match(body));
            let codex = res.codex_dir.captures(body).filter(|_| res.codex_exec.is_match(body));
            let (dir, provider) = match (claude, codex) {
                (Some(c), _) => (quoted_value(&c).to_string(), None),
                (None, Some(c)) => (quoted_value(&c).to_string(), Some(AccountProvider::Codex)),
                _ => continue,
            };
            match expand_vars(&dir, &home, style) {
                None => out.skipped += 1,
                Some(config_dir) => {
                    paths.remove(&key);
                    accounts.insert(key, AccountShortcut { name, config_dir, provider });
                }
            }
        }
    }
    out.paths = order.iter().filter_map(|k| paths.remove(k)).collect();
    out.accounts = order.iter().filter_map(|k| accounts.remove(k)).collect();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(paths: &[(&str, &str)], accounts: &[(&str, &str)]) -> ShortcutsConfig {
        ShortcutsConfig {
            paths: paths.iter().map(|(n, p)| PathShortcut { name: (*n).into(), path: (*p).into(), category: None }).collect(),
            accounts: accounts
                .iter()
                .map(|(n, d)| AccountShortcut { name: (*n).into(), config_dir: (*d).into(), provider: None })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn startup_defines_path_and_account_shortcuts_as_global_functions_on_one_line() {
        let line = ps_startup_shortcuts(&cfg(&[("proj", r"C:\Work\Bob's app")], &[("cwork", r"C:\Users\me\.claude-work")]));
        assert_eq!(
            line,
            r"function global:proj { Set-Location -LiteralPath 'C:\Work\Bob''s app' }; function global:cwork { $env:CLAUDE_CONFIG_DIR = 'C:\Users\me\.claude-work'; & claude @args }"
        );
        assert!(!line.contains('\n') && !line.contains('#'));
    }

    #[test]
    fn startup_skips_names_that_could_inject_code_or_would_never_run() {
        let line = ps_startup_shortcuts(&cfg(
            &[("x; Remove-Item C:\\ -Recurse", r"C:\a"), ("cd", r"C:\b"), ("ok", ""), ("good", r"C:\c")],
            &[("$(evil)", r"C:\d")],
        ));
        assert_eq!(line, r"function global:good { Set-Location -LiteralPath 'C:\c' }");
        assert_eq!(ps_startup_shortcuts(&ShortcutsConfig::default()), "");
    }

    #[test]
    fn startup_is_appended_to_the_command_and_nothing_else() {
        let c = cfg(&[("good", r"C:\c")], &[]);
        let args: Vec<String> = ["-NoLogo", "-NoExit", "-Command", "hook"].map(String::from).to_vec();
        assert_eq!(with_startup_shortcuts(&args, &c)[3], r"hook; function global:good { Set-Location -LiteralPath 'C:\c' }");
        let bash: Vec<String> = ["--rcfile", "x", "-i"].map(String::from).to_vec();
        assert_eq!(with_startup_shortcuts(&bash, &c), bash);
        let huge = cfg(&[("good", &"x".repeat(25_000))], &[]);
        assert_eq!(with_startup_shortcuts(&args, &huge), args);
    }

    #[test]
    fn warns_only_when_the_policy_stops_profile_from_loading() {
        for p in ["Restricted", "AllSigned", "Undefined"] {
            assert!(profile_policy_warning(Some(p)).unwrap().contains("Set-ExecutionPolicy -Scope CurrentUser RemoteSigned"));
        }
        assert!(profile_policy_warning(Some("Undefined")).unwrap().contains("is Restricted"));
        for p in [Some("RemoteSigned"), Some("Unrestricted"), Some("Bypass"), None] {
            assert_eq!(profile_policy_warning(p), None);
        }
    }

    #[test]
    fn keeps_other_write_errors_as_they_are() {
        let e = std::io::Error::other("disk full");
        assert_eq!(describe_write_error(Path::new("p.ps1"), &e, Style::PowerShell), "p.ps1: disk full");
    }

    #[cfg(windows)]
    #[test]
    fn explains_a_blocked_profile_write_instead_of_a_raw_error() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("Microsoft.PowerShell_profile.ps1");
        fs::write(&file, "# mine\r\n").unwrap();
        let mut perms = fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&file, perms.clone()).unwrap();
        let err = write_managed_block(&file, "function p { Set-Location -LiteralPath 'C:/x' }", Style::PowerShell);
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        fs::set_permissions(&file, perms).unwrap();
        let err = err.unwrap();
        assert!(err.contains("Controlled folder access"), "{err}");
        assert!(err.contains("No admin rights needed"));
    }

    #[test]
    fn managed_block_keeps_everything_outside_the_markers_and_heals_duplicates() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join(".zshrc");
        let block = render_block(&cfg(&[("proj", "/w/p")], &[]), Style::Posix);
        fs::write(&file, format!("# mine\nalias x=y\n{block}\n{block}\n")).unwrap();
        assert_eq!(write_managed_block(&file, &block, Style::Posix), None);
        let text = fs::read_to_string(&file).unwrap();
        assert_eq!(text, format!("# mine\nalias x=y\n\n{block}\n"));
        assert_eq!(text.matches(START_MARKER).count(), 1);
        // Removing every shortcut removes the block and nothing else.
        assert_eq!(write_managed_block(&file, "", Style::Posix), None);
        assert_eq!(fs::read_to_string(&file).unwrap(), "# mine\nalias x=y\n");
    }

    #[test]
    fn refuses_to_touch_a_profile_with_unpaired_markers() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join(".bashrc");
        fs::write(&file, format!("{START_MARKER}\nstuff\n")).unwrap();
        assert!(write_managed_block(&file, "x", Style::Posix).unwrap().contains("corrupted"));
        assert_eq!(fs::read_to_string(&file).unwrap(), format!("{START_MARKER}\nstuff\n"));
    }

    #[test]
    fn keeps_a_utf16_profile_utf16_and_adds_a_bom_for_non_ascii_on_windows() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("p.ps1");
        fs::write(&file, encode("# mine\r\n", Enc::Utf16Le)).unwrap();
        let block = render_block(&cfg(&[("proj", r"C:\Wörk")], &[]), Style::PowerShell);
        assert_eq!(write_managed_block(&file, &block, Style::PowerShell), None);
        let bytes = fs::read(&file).unwrap();
        assert_eq!(sniff_encoding(&bytes), Enc::Utf16Le);
        assert!(decode(&bytes, Enc::Utf16Le).contains("Wörk"));

        let plain = d.path().join("q.ps1");
        fs::write(&plain, "# mine\r\n").unwrap();
        write_managed_block(&plain, &block, Style::PowerShell);
        assert_eq!(sniff_encoding(&fs::read(&plain).unwrap()), Enc::Utf8Bom);
    }

    #[test]
    fn an_unchanged_profile_is_not_rewritten() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join(".zshrc");
        let block = render_block(&cfg(&[("proj", "/w/p")], &[]), Style::Posix);
        write_managed_block(&file, &block, Style::Posix);
        let before = fs::metadata(&file).unwrap().modified().unwrap();
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(write_managed_block(&file, &block, Style::Posix), None);
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), before);
    }

    #[test]
    fn validates_names_targets_and_categories() {
        let mut c = cfg(&[("ok", "/a"), ("OK", "/b"), ("cd", "/c"), ("bad name", "/d"), ("empty", " ")], &[]);
        c.categories = Some(vec!["CON".into()]);
        let errors = validate_config(&c);
        assert!(errors.iter().any(|e| e.contains("\"OK\": duplicate name")));
        assert!(errors.iter().any(|e| e.contains("\"cd\": reserved")));
        assert!(errors.iter().any(|e| e.contains("\"bad name\": invalid name")));
        assert!(errors.iter().any(|e| e.contains("\"empty\": folder is empty")));
        assert!(errors.iter().any(|e| e.contains("category \"CON\"")));
        assert!(validate_config(&cfg(&[("proj", "/a")], &[("cwork", "/h/.claude-w")])).is_empty());
    }

    #[test]
    fn creates_only_the_folders_this_feature_owns() {
        let d = tempfile::tempdir().unwrap();
        let home = d.path().join("home");
        let root = d.path().join("projects");
        let mut c = cfg(
            &[("inside", &root.join("Web").join("shop").to_string_lossy()), ("elsewhere", &d.path().join("typo").to_string_lossy())],
            &[("cwork", &home.join(".claude-work").to_string_lossy()), ("odd", &home.join("not-ours").to_string_lossy())],
        );
        c.project_root = Some(root.to_string_lossy().into());
        let (created, warnings) = create_missing_folders(&c, &home, Style::host());
        assert!(warnings.is_empty());
        assert_eq!(created.len(), 2);
        assert!(root.join("Web").join("shop").is_dir());
        assert!(home.join(".claude-work").is_dir());
        assert!(!d.path().join("typo").exists());
        assert!(!home.join("not-ours").exists());
    }

    #[test]
    fn save_writes_json_and_profiles_and_load_reads_it_back() {
        let d = tempfile::tempdir().unwrap();
        let at = ShortcutPlaces {
            data_dir: d.path().join("data"),
            docs: d.path().join("docs"),
            home: d.path().join("home"),
            style: Style::PowerShell,
        };
        let c = cfg(&[("proj", r"C:\w")], &[]);
        let r = save_shortcuts(&c, &at, Some("Restricted"));
        assert!(r.ok, "{r:?}");
        assert_eq!(r.profiles_written.len(), 2);
        assert_eq!(r.guides, ["execution-policy"]);
        assert_eq!(load_shortcuts(&at.data_dir), c);
        let bad = save_shortcuts(&cfg(&[("cd", "x")], &[]), &at, None);
        assert!(!bad.ok);
    }

    #[test]
    fn load_is_lenient_about_shape_and_unknown_providers() {
        let d = tempfile::tempdir().unwrap();
        fs::write(
            shortcuts_file(d.path()),
            r#"{"version":1,"paths":[{"name":"a","path":"/a"},{"oops":1}],"accounts":[{"name":"c","configDir":"/c","provider":"future"}],"projectRoot":"  ","categories":["Web","a/b"]}"#,
        )
        .unwrap();
        let c = load_shortcuts(d.path());
        assert_eq!(c.paths.len(), 1);
        assert_eq!(c.accounts[0].provider, None);
        assert_eq!(c.project_root, None);
        assert_eq!(c.categories, Some(vec!["Web".to_string()]));
        fs::write(shortcuts_file(d.path()), "not json").unwrap();
        assert_eq!(load_shortcuts(d.path()), ShortcutsConfig::default());
    }

    #[test]
    fn imports_powershell_shortcuts_but_never_our_own_block() {
        let d = tempfile::tempdir().unwrap();
        let file = d.path().join("profile.ps1");
        let ours = render_block(&cfg(&[("ours", r"C:\ours")], &[]), Style::PowerShell);
        fs::write(
            &file,
            format!(
                "function proj {{ Set-Location -LiteralPath 'C:\\Work' }}\r\n\
                 function home2 {{ cd \"$env:USERPROFILE\\x\" }}\r\n\
                 function cw {{ $env:CLAUDE_CONFIG_DIR = 'C:\\h\\.claude-w'; & claude @args }}\r\n\
                 function cx {{ $o = $env:CODEX_HOME; $env:CODEX_HOME = 'C:\\h\\.codex-x'; try {{ & codex @args }} finally {{ }} }}\r\n\
                 function unknown {{ cd \"$env:SOMETHING\" }}\r\n{ours}\r\n"
            ),
        )
        .unwrap();
        let r = parse_profiles(&[file, d.path().join("missing.ps1")], Path::new(r"C:\Users\me"), Style::PowerShell);
        assert_eq!(r.found, 1);
        assert_eq!(r.skipped, 1);
        let names: Vec<_> = r.paths.iter().map(|p| (p.name.as_str(), p.path.as_str())).collect();
        assert_eq!(names, [("proj", r"C:\Work"), ("home2", r"C:\Users\me\x")]);
        assert_eq!(r.accounts[0].config_dir, r"C:\h\.claude-w");
        assert_eq!(r.accounts[0].provider, None);
        assert_eq!(r.accounts.len(), 1, "the codex body has a nested brace pair and is not a one-line function");
    }

    #[test]
    fn imports_a_codex_account_with_its_folder_and_no_stray_quote() {
        let d = tempfile::tempdir().unwrap();
        let ps = d.path().join("p.ps1");
        fs::write(&ps, "function cx { $env:CODEX_HOME = 'C:\\h\\.codex-x'; & codex @args }\r\n").unwrap();
        let r = parse_profiles(&[ps], Path::new(r"C:\Users\me"), Style::PowerShell);
        assert_eq!(r.accounts[0].config_dir, r"C:\h\.codex-x");
        assert_eq!(r.accounts[0].provider, Some(AccountProvider::Codex));

        let sh = d.path().join(".zshrc");
        fs::write(&sh, "cx() { CODEX_HOME='/h/.codex-x' codex \"$@\"; }\ncw() { CLAUDE_CONFIG_DIR=~/.claude-w claude \"$@\"; }\n").unwrap();
        let r = parse_profiles(&[sh], Path::new("/home/me"), Style::Posix);
        let dirs: Vec<_> = r.accounts.iter().map(|a| (a.name.as_str(), a.config_dir.as_str())).collect();
        assert_eq!(dirs, [("cx", "/h/.codex-x"), ("cw", "/home/me/.claude-w")]);
    }

    #[test]
    fn a_later_definition_wins_like_shell_shadowing() {
        let d = tempfile::tempdir().unwrap();
        let a = d.path().join(".bashrc");
        let b = d.path().join(".zshrc");
        fs::write(&a, "p() { cd '/first'; }\n").unwrap();
        fs::write(&b, "p() { CLAUDE_CONFIG_DIR='/h/.claude-p' claude \"$@\"; }\n").unwrap();
        let r = parse_profiles(&[a, b], Path::new("/home/me"), Style::Posix);
        assert!(r.paths.is_empty());
        assert_eq!(r.accounts[0].name, "p");
    }
}
