//! Looking for a newer release, after launch and every few hours while open.
//!
//! The native build only announces an update: a toast with what changed and a
//! button that opens the installer for this machine in the browser. Installing
//! silently in place needs a signed update feed, which waits on a signing key.

use std::time::Duration;

use serde::Deserialize;

pub const RELEASES_API: &str = "https://api.github.com/repos/digitalscapemy/lightcode/releases/latest";
pub const RELEASES_PAGE: &str = "https://github.com/digitalscapemy/lightcode/releases/latest";
/// Never at launch: once the app is up and idle.
pub const FIRST_CHECK: Duration = Duration::from_secs(15);
pub const EVERY: Duration = Duration::from_secs(4 * 60 * 60);

#[derive(Clone, Debug, Deserialize)]
pub struct Release {
    pub tag_name: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub html_url: Option<String>,
    #[serde(default)]
    pub assets: Vec<Asset>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Asset {
    pub name: String,
    pub browser_download_url: String,
}

/// `1.2.3` from `v1.2.3`; pre-release suffixes are ignored for ordering.
pub fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches('v');
    let core = v.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next().flatten().unwrap_or(0), it.next().flatten().unwrap_or(0)))
}

pub fn is_newer(latest: &str, current: &str) -> bool {
    matches!((parse_version(latest), parse_version(current)), (Some(a), Some(b)) if a > b)
}

/// The installer this machine runs: straight to it rather than the releases
/// page, which asks the person to choose between arm64 and x64 when the app
/// already knows the answer.
pub fn installer_for(release: &Release) -> Option<&Asset> {
    let want: &[&str] = if cfg!(windows) {
        &["setup", ".exe"]
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        &["arm64", ".dmg"]
    } else if cfg!(target_os = "macos") {
        &["x64", ".dmg"]
    } else {
        &[".deb"]
    };
    release.assets.iter().find(|a| {
        let n = a.name.to_lowercase();
        want.iter().all(|w| n.contains(w))
    })
}

/// The release notes as bullet lines (the release body is "- note" lines).
pub fn notes(release: &Release) -> Vec<String> {
    release
        .body
        .as_deref()
        .unwrap_or("")
        .lines()
        .filter_map(|l| l.trim().strip_prefix("- ").map(|s| s.trim().to_string()))
        .filter(|s| !s.is_empty())
        .collect()
}

/// Blocking: call off the UI thread.
pub fn fetch_latest() -> Option<Release> {
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(20))).build().into();
    let mut resp = agent
        .get(RELEASES_API)
        .header("User-Agent", "LightCode-updater")
        .header("Accept", "application/vnd.github+json")
        .call()
        .ok()?;
    resp.body_mut().read_json::<Release>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(is_newer("v1.1.0", "1.0.3"));
        assert!(is_newer("2.0", "1.9.9"));
        assert!(!is_newer("v1.0.3", "1.0.3"));
        assert!(!is_newer("v1.0.2", "1.0.3"));
        assert!(!is_newer("garbage", "1.0.3"));
        assert_eq!(parse_version("v1.2.3-beta.1"), Some((1, 2, 3)));
    }

    #[test]
    fn picks_this_machines_installer_and_reads_notes() {
        let r = Release {
            tag_name: "v1.1.0".into(),
            body: Some("- Faster panes\n- Fixed paste\nnot a note".into()),
            html_url: None,
            assets: vec![
                Asset { name: "LightCode-Setup.exe".into(), browser_download_url: "w".into() },
                Asset { name: "LightCode-arm64.dmg".into(), browser_download_url: "a".into() },
                Asset { name: "LightCode-x64.dmg".into(), browser_download_url: "x".into() },
                Asset { name: "lightcode.deb".into(), browser_download_url: "l".into() },
            ],
        };
        assert!(installer_for(&r).is_some());
        assert_eq!(notes(&r), vec!["Faster panes", "Fixed paste"]);
    }
}
