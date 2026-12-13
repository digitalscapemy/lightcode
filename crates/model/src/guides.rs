//! Step-by-step guides for the things Light Code cannot do for the user.
//!
//! Some fixes belong to the user, not the app: Windows decides whether
//! PowerShell loads a profile, and whether an app may write to Documents. Light
//! Code will not change those settings behind anyone's back (warn, never
//! block), but it should never leave the user with only an error either. Each
//! guide says what happened, why, and exactly what to do, with the command to
//! copy or the settings page to open.
//!
//! Guides are named by id string, the way core's permission checks and
//! shortcut saving name them (`PermissionCheck::guide`).

/// OS settings pages a guide may open. Fixed list: the UI names a key, never a
/// URI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemPage {
    WindowsRansomwareProtection,
}

impl SystemPage {
    /// The key the UI sends to ask for this page.
    pub fn key(self) -> &'static str {
        match self {
            SystemPage::WindowsRansomwareProtection => "windows-ransomware-protection",
        }
    }

    pub fn from_key(key: &str) -> Option<SystemPage> {
        match key {
            "windows-ransomware-protection" => Some(SystemPage::WindowsRansomwareProtection),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct GuideStep {
    pub text: &'static str,
    /// A command to copy and run.
    pub command: Option<&'static str>,
    /// A settings page to open from the guide.
    pub page: Option<SystemPage>,
    pub page_label: Option<&'static str>,
    /// A web page to open (http/https only).
    pub url: Option<&'static str>,
    pub url_label: Option<&'static str>,
}

const fn step(text: &'static str) -> GuideStep {
    GuideStep { text, command: None, page: None, page_label: None, url: None, url_label: None }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guide {
    pub id: &'static str,
    pub title: &'static str,
    /// One or two sentences: what happened and why.
    pub why: &'static str,
    pub steps: &'static [GuideStep],
    /// True when no admin rights are needed, which is worth saying.
    pub no_admin: bool,
}

/// Every guide, by id.
pub static GUIDES: &[Guide] = &[
    Guide {
        id: "execution-policy",
        title: "Let PowerShell load your shortcuts",
        why: "Windows is set to block PowerShell scripts, so $PROFILE (where your shortcuts are saved) does not load in \
              other terminals. Light Code panes already have your shortcuts; this is only for terminals outside Light Code.",
        no_admin: true,
        steps: &[
            step("Open PowerShell (a Light Code pane is fine)."),
            GuideStep {
                command: Some("Set-ExecutionPolicy -Scope CurrentUser RemoteSigned"),
                ..step("Run this, then answer Y if it asks:")
            },
            step("Open a new terminal. Your shortcuts are there."),
        ],
    },
    Guide {
        id: "controlled-folder-access",
        title: "Allow Light Code to save to Documents",
        why: "Windows Security (Controlled folder access) blocked Light Code from writing to your Documents folder, \
              where $PROFILE lives. Your shortcuts are saved and work in Light Code panes; this lets other terminals see them.",
        no_admin: true,
        steps: &[
            GuideStep {
                page: Some(SystemPage::WindowsRansomwareProtection),
                page_label: Some("Open Ransomware protection"),
                ..step("Open Windows Security, Ransomware protection.")
            },
            step("Choose \"Allow an app through Controlled folder access\", then \"Add an allowed app\"."),
            step("Pick \"Recently blocked apps\" and add Light Code."),
            step("Come back and press Save again."),
        ],
    },
    Guide {
        id: "path-after-install",
        title: "Installed, but the command is not found",
        why: "The installer added its folder to your PATH, but terminals that were already open still use the old one.",
        no_admin: false,
        steps: &[
            step("Open a new pane. Light Code gives new panes the updated PATH."),
            step("Still not found? Close and reopen Light Code, or sign out of Windows and back in."),
        ],
    },
    Guide {
        id: "git-missing",
        title: "Install Git",
        why: "Worktrees, Fan-out and the Worktrees panel use git. Everything else in Light Code works without it.",
        no_admin: false,
        steps: &[
            GuideStep {
                url: Some("https://git-scm.com/downloads"),
                url_label: Some("Open git-scm.com"),
                ..step("Download Git from the official site and run the installer. The default options are fine.")
            },
            step("Open a new pane. Light Code picks up the updated PATH, and \"git --version\" answers."),
        ],
    },
    Guide {
        id: "install-failed",
        title: "If the install did not work",
        why: "The install ran in a terminal pane, so the real error is right there.",
        no_admin: false,
        steps: &[
            step("Read the last lines in the install pane. A 403 or a timeout usually means a network, proxy or VPN problem."),
            step("\"running scripts is disabled\": use the guide \"Let PowerShell load your shortcuts\" first, then try again."),
            step("Antivirus or Controlled folder access can block installers. Allow the installer, then run it again."),
            step("The vendor page has every other way to install. Open it from the tool\u{2019}s row."),
        ],
    },
];

/// The guide with this id, or None.
pub fn guide(id: &str) -> Option<&'static Guide> {
    GUIDES.iter().find(|g| g.id == id)
}

/// The URI behind a settings-page key, for this platform, or None. The key
/// comes from the UI, so anything unknown is simply None.
pub fn system_page_uri(page: &str, platform: &str) -> Option<&'static str> {
    match (SystemPage::from_key(page)?, platform) {
        (SystemPage::WindowsRansomwareProtection, "win32") => Some("windowsdefender://ransomwareprotection"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::external_url::is_safe_external_url;

    #[test]
    fn every_guide_the_backend_names_exists() {
        // core's permission checks and shortcut saving point at these.
        for id in ["execution-policy", "controlled-folder-access", "git-missing", "path-after-install", "install-failed"] {
            assert_eq!(guide(id).map(|g| g.id), Some(id));
        }
        assert!(guide("nope").is_none());
    }

    #[test]
    fn ids_are_unique_and_every_guide_has_steps() {
        for (i, g) in GUIDES.iter().enumerate() {
            assert!(GUIDES[i + 1..].iter().all(|o| o.id != g.id), "{} twice", g.id);
            assert!(!g.title.is_empty() && !g.why.is_empty() && !g.steps.is_empty(), "{}", g.id);
        }
    }

    // A page button needs a label to show, and so does a link; a link is opened
    // through the same allow-list as terminal links.
    #[test]
    fn every_page_and_link_has_a_label_and_links_are_web_only() {
        for g in GUIDES {
            for s in g.steps {
                assert_eq!(s.page.is_some(), s.page_label.is_some(), "{}: {}", g.id, s.text);
                assert_eq!(s.url.is_some(), s.url_label.is_some(), "{}: {}", g.id, s.text);
                if let Some(u) = s.url {
                    assert!(u.starts_with("https://") && is_safe_external_url(u), "{u}");
                }
            }
        }
    }

    #[test]
    fn no_text_uses_an_em_dash() {
        for g in GUIDES {
            let texts = [g.title, g.why].into_iter().chain(g.steps.iter().flat_map(|s| [Some(s.text), s.command, s.page_label, s.url_label]).flatten());
            for t in texts {
                assert!(!t.contains('\u{2014}'), "{}: {t}", g.id);
            }
        }
    }

    #[test]
    fn the_why_reads_as_one_sentence_run_not_a_wrapped_mess() {
        // The multi-line string literals must not leave double spaces behind.
        for g in GUIDES {
            assert!(!g.why.contains("  "), "{}: {:?}", g.id, g.why);
        }
    }

    #[test]
    fn opens_the_ransomware_page_only_on_windows() {
        assert_eq!(system_page_uri("windows-ransomware-protection", "win32"), Some("windowsdefender://ransomwareprotection"));
        assert_eq!(system_page_uri("windows-ransomware-protection", "darwin"), None);
        assert_eq!(system_page_uri("windowsdefender://ransomwareprotection", "win32"), None);
        assert_eq!(system_page_uri("", "win32"), None);
    }

    #[test]
    fn page_keys_round_trip() {
        let p = SystemPage::WindowsRansomwareProtection;
        assert_eq!(SystemPage::from_key(p.key()), Some(p));
        // Every page a guide offers opens somewhere.
        for g in GUIDES {
            for s in g.steps {
                if let Some(page) = s.page {
                    assert!(system_page_uri(page.key(), "win32").is_some(), "{}", g.id);
                }
            }
        }
    }
}
