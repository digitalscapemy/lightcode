//! Puts the native `lc` on every pane's PATH.
//!
//! `lc` ships next to the app's own executable. It is copied into the data
//! folder's `lc/bin` rather than putting the install folder on PATH, which
//! would also put the app binary and every DLL beside it there. Copied only
//! when it differs, so a second window starting while an agent runs `lc` never
//! has to overwrite a file in use.

use std::path::{Path, PathBuf};

pub fn lc_exe_name() -> &'static str {
    if cfg!(windows) { "lc.exe" } else { "lc" }
}

pub fn bin_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("lc").join("bin")
}

/// Copy `src` to `dst` unless `dst` already holds the same bytes.
pub fn copy_if_changed(src: &Path, dst: &Path) -> std::io::Result<bool> {
    let new = std::fs::read(src)?;
    if std::fs::read(dst).is_ok_and(|old| old == new) {
        return Ok(false);
    }
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Written beside the target and renamed over it: a half-written `lc` on
    // PATH would be a command that crashes for whichever agent runs it next.
    let tmp = dst.with_extension("tmp");
    std::fs::write(&tmp, &new)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Executable by all, writable only by the owner: a group- or
        // world-writable file on PATH is one anyone can turn into the command
        // your agent runs.
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    }
    std::fs::rename(&tmp, dst)?;
    Ok(true)
}

/// Install `lc` from beside the running executable. The bin folder to put on
/// PATH, or None when there is no `lc` to install (a dev build that did not
/// build it): panes then simply have no `lc`.
pub fn install(data_dir: &Path) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let src = exe.parent()?.join(lc_exe_name());
    let bin = bin_dir(data_dir);
    let dst = bin.join(lc_exe_name());
    match copy_if_changed(&src, &dst) {
        Ok(_) => Some(bin),
        // In use by a running agent, but already there: still usable.
        Err(_) if dst.is_file() => Some(bin),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_only_when_changed() {
        let d = std::env::temp_dir().join(format!("lc-install-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let src = d.join("src-lc");
        std::fs::write(&src, b"v1").unwrap();
        let dst = d.join("bin").join("lc");
        assert!(copy_if_changed(&src, &dst).unwrap());
        assert!(!copy_if_changed(&src, &dst).unwrap());
        std::fs::write(&src, b"v2").unwrap();
        assert!(copy_if_changed(&src, &dst).unwrap());
        assert_eq!(std::fs::read(&dst).unwrap(), b"v2");
        assert!(!dst.with_extension("tmp").exists());
    }
}
