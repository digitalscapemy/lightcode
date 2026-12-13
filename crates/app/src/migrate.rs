//! Where the app keeps its data, and the one-time copy from the Electron app.
//!
//! The native app has a folder of its own ("LightCode"), next to v1.0.3's
//! ("Light Code"). On the first launch the person's tabs, layouts, shortcuts
//! and switches are copied over. Copied, never moved or deleted: the Electron
//! app keeps working untouched, and either can be run while the other is
//! being tried out.

use std::path::{Path, PathBuf};

/// The files that carry the person's setup. Everything else in the old folder
/// (hook spools, sockets, generated scripts) is per-run and rebuilt.
const CARRIED: &[&str] = &["state.json", "shortcuts.json", "approved-roles.json", "lc/enabled.json"];

fn config_root() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else if cfg!(target_os = "macos") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join("Library").join("Application Support"))
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    }
}

/// `LIGHTCODE_DATA_DIR` overrides it (tests, a second profile); no
/// migration happens then.
pub fn data_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("LIGHTCODE_DATA_DIR") {
        return PathBuf::from(d);
    }
    config_root().unwrap_or_else(std::env::temp_dir).join("LightCode")
}

pub fn electron_dir() -> Option<PathBuf> {
    config_root().map(|r| r.join("Light Code"))
}

/// Copy the Electron app's setup into `to`, once: only when `to` has no
/// state yet. Returns the files copied.
pub fn migrate_from(from: &Path, to: &Path) -> Vec<&'static str> {
    if to.join("state.json").exists() || !from.join("state.json").exists() {
        return Vec::new();
    }
    let mut copied = Vec::new();
    for name in CARRIED {
        let src = from.join(name);
        let dst = to.join(name);
        if !src.is_file() || dst.exists() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::copy(&src, &dst).is_ok() {
            copied.push(*name);
        }
    }
    copied
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lc-migrate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copies_once_and_never_touches_the_source() {
        let (from, to) = (tmp("from"), tmp("to"));
        std::fs::write(from.join("state.json"), "{}").unwrap();
        std::fs::write(from.join("shortcuts.json"), "[]").unwrap();
        std::fs::create_dir_all(from.join("lc")).unwrap();
        std::fs::write(from.join("lc").join("enabled.json"), "true").unwrap();
        std::fs::write(from.join("state.owner"), "123").unwrap();
        let copied = migrate_from(&from, &to);
        assert_eq!(copied, vec!["state.json", "shortcuts.json", "lc/enabled.json"]);
        assert!(!to.join("state.owner").exists());
        assert!(from.join("state.json").exists());
        // A second launch has state of its own: nothing is copied again.
        std::fs::write(from.join("state.json"), "{\"changed\":1}").unwrap();
        assert!(migrate_from(&from, &to).is_empty());
        assert_eq!(std::fs::read_to_string(to.join("state.json")).unwrap(), "{}");
    }

    #[test]
    fn nothing_to_copy_without_old_state() {
        let (from, to) = (tmp("from2"), tmp("to2"));
        assert!(migrate_from(&from, &to).is_empty());
    }
}
