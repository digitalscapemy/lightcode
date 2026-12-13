//! state.json: every tab, the split tree, the window bounds.
//!
//! Kept as JSON here: its shape belongs to the UI model, and the store only
//! has to keep it whole, versioned, and owned by one window.
//!
//! Whether this instance is the one that saves it: state.json is a whole-window
//! document rewritten in full on a debounce. Two windows both saving it means
//! the last one to quit wins and the other's tabs are simply gone, with nothing
//! said. Merging two windows' tab lists is not a coherent operation, so the
//! first instance to claim it saves, and later ones read it and leave it alone.
//! The UI says so out loud: a window that silently stopped remembering its tabs
//! is worse than one that says it is not remembering them.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::instance::{atomic_write, claim_ownership, release_ownership};

pub struct StateStore {
    file: PathBuf,
    owner_file: PathBuf,
    /// None until claimed: saving is the old behaviour, so an unasked question
    /// defaults to it.
    owner: Option<bool>,
}

impl StateStore {
    pub fn new(data_dir: &Path) -> Self {
        Self { file: data_dir.join("state.json"), owner_file: data_dir.join("state.owner"), owner: None }
    }

    pub fn claim(&mut self) -> bool {
        let got = claim_ownership(&self.owner_file);
        self.owner = Some(got);
        got
    }

    pub fn owns(&self) -> bool {
        self.owner.unwrap_or(true)
    }

    pub fn release(&mut self) {
        if self.owner == Some(true) {
            release_ownership(&self.owner_file);
        }
        self.owner = None;
    }

    /// The saved state, or None when there is none or it is not one we can read.
    pub fn load(&self) -> Option<Value> {
        let raw = std::fs::read_to_string(&self.file).ok()?;
        let v: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
        (v.get("version").and_then(Value::as_u64) == Some(1) && v.get("tabs").is_some_and(Value::is_array)).then_some(v)
    }

    /// Save, unless another window owns the file: overwriting would throw its
    /// tabs away. The UI keeps working; only the remembering stops.
    pub fn save(&self, state: &Value) -> bool {
        self.owns() && atomic_write(&self.file, &serde_json::to_string_pretty(state).unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn saves_and_loads_a_versioned_state() {
        let d = tempfile::tempdir().unwrap();
        let mut s = StateStore::new(d.path());
        assert_eq!(s.load(), None);
        assert!(s.claim());
        let state = json!({"version":1,"activeTabId":null,"tabs":[{"id":"t1"}]});
        assert!(s.save(&state));
        assert_eq!(s.load(), Some(state));
        std::fs::write(d.path().join("state.json"), "\u{feff}{\"version\":2,\"tabs\":[]}").unwrap();
        assert_eq!(s.load(), None, "a later version's file is not misread");
        std::fs::write(d.path().join("state.json"), "not json").unwrap();
        assert_eq!(s.load(), None);
        s.release();
        assert!(!d.path().join("state.owner").exists());
    }

    #[test]
    fn a_second_window_reads_but_never_overwrites() {
        let d = tempfile::tempdir().unwrap();
        // Another live process holds the claim.
        let mut other = std::process::Command::new(if cfg!(windows) { "cmd" } else { "sleep" })
            .args(if cfg!(windows) { &["/c", "ping -n 5 127.0.0.1 >nul"][..] } else { &["5"][..] })
            .spawn()
            .unwrap();
        std::fs::write(d.path().join("state.owner"), other.id().to_string()).unwrap();
        let mut s = StateStore::new(d.path());
        assert!(!s.claim());
        assert!(!s.save(&json!({"version":1,"tabs":[]})));
        assert!(!d.path().join("state.json").exists());
        let _ = other.kill();
        let _ = other.wait();
    }
}
