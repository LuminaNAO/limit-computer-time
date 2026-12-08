//! The browsers LCT supports, and the one place their names live.
//!
//! A browser has three names that matter here, and they are not always the
//! same: the `.desktop` id of its menu entry (the name used in the config,
//! on the command line and for browser-gate's override), the process name
//! `pkill -x` sees while it runs (the real binary, not the wrapper script
//! that started it), and the system policy location that blocks YouTube in
//! it. Brave on Arch is `brave-browser.desktop`, runs as `brave` and reads
//! `/etc/brave/policies/managed/`; Google Chrome is `google-chrome.desktop`
//! and runs as `chrome`.
//!
//! A name that is not in [`KNOWN`] is not a browser LCT handles: it is
//! skipped wherever a list of names is read.

use std::path::Path;

/// Where a browser reads the policy that blocks YouTube, relative to the
/// policy root (normally `/`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Firefox `policies.json` (`WebsiteFilter`).
    Firefox(&'static str),
    /// A Chromium-style managed policy directory (`URLBlocklist`).
    Managed(&'static str),
}

impl Policy {
    pub fn path(self) -> &'static str {
        match self {
            Policy::Firefox(p) | Policy::Managed(p) => p,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct KnownBrowser {
    /// Shown in the TUI picker.
    pub label: &'static str,
    /// `<desktop_id>.desktop` in `/usr/share/applications`. Config lists and
    /// `--browser` use this name.
    pub desktop_id: &'static str,
    /// Process names of the running browser, as `pkill -x` matches them.
    pub processes: &'static [&'static str],
    /// Programs in `/usr/bin` that start it; the first that exists is used.
    pub launchers: &'static [&'static str],
    pub policy: Policy,
}

pub const KNOWN: &[KnownBrowser] = &[
    KnownBrowser {
        label: "Firefox",
        desktop_id: "firefox",
        processes: &["firefox"],
        launchers: &["firefox"],
        policy: Policy::Firefox("etc/firefox/policies/policies.json"),
    },
    KnownBrowser {
        label: "Chromium",
        desktop_id: "chromium",
        processes: &["chromium"],
        launchers: &["chromium"],
        policy: Policy::Managed("etc/chromium/policies/managed"),
    },
    KnownBrowser {
        label: "Google Chrome",
        desktop_id: "google-chrome",
        processes: &["chrome"],
        launchers: &["google-chrome-stable", "google-chrome"],
        policy: Policy::Managed("etc/opt/chrome/policies/managed"),
    },
    KnownBrowser {
        label: "Brave",
        desktop_id: "brave-browser",
        processes: &["brave"],
        launchers: &["brave", "brave-browser"],
        policy: Policy::Managed("etc/brave/policies/managed"),
    },
];

/// The browser list when the config has none: every known browser.
pub fn default_names() -> Vec<String> {
    KNOWN.iter().map(|b| b.desktop_id.to_string()).collect()
}

/// Every known `.desktop` id, for messages.
pub fn known_names() -> String {
    KNOWN
        .iter()
        .map(|b| b.desktop_id)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The known browser with this `.desktop` id.
pub fn find(desktop_id: &str) -> Option<&'static KnownBrowser> {
    KNOWN.iter().find(|b| b.desktop_id == desktop_id)
}

/// The known browsers among `names`, in order, each once. Other names are
/// skipped.
pub fn resolve(names: &[String]) -> Vec<&'static KnownBrowser> {
    let mut out: Vec<&'static KnownBrowser> = Vec::new();
    for browser in names.iter().filter_map(|n| find(n)) {
        if !out.contains(&browser) {
            out.push(browser);
        }
    }
    out
}

/// True when `browser` is installed under `root` (normally `/`): its menu
/// entry is in `usr/share/applications` or one of its launchers is in
/// `usr/bin`.
pub fn is_installed(browser: &KnownBrowser, root: &Path) -> bool {
    root.join("usr/share/applications")
        .join(format!("{}.desktop", browser.desktop_id))
        .exists()
        || browser
            .launchers
            .iter()
            .any(|l| root.join("usr/bin").join(l).exists())
}

/// The known browsers installed under `root`, in table order.
pub fn installed(root: &Path) -> Vec<&'static KnownBrowser> {
    KNOWN.iter().filter(|b| is_installed(b, root)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use std::fs;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn brave_browser_maps_to_the_brave_process_and_its_policy_dir() {
        let brave = find("brave-browser").unwrap();
        assert_eq!(brave.processes, ["brave"]);
        assert_eq!(brave.launchers[0], "brave");
        assert_eq!(brave.policy, Policy::Managed("etc/brave/policies/managed"));
    }

    #[test]
    fn google_chrome_maps_to_the_chrome_process() {
        let chrome = find("google-chrome").unwrap();
        assert_eq!(chrome.processes, ["chrome"]);
        assert_eq!(chrome.policy.path(), "etc/opt/chrome/policies/managed");
    }

    #[test]
    fn firefox_and_chromium_use_one_name_for_everything() {
        for name in ["firefox", "chromium"] {
            let browser = find(name).unwrap();
            assert_eq!(browser.processes, [name]);
            assert_eq!(browser.launchers, [name]);
        }
    }

    #[test]
    fn only_desktop_ids_name_a_browser() {
        for name in ["brave", "chrome", "librewolf", "", "../firefox"] {
            assert!(find(name).is_none(), "{name}");
        }
    }

    #[test]
    fn resolve_keeps_known_browsers_once_in_order() {
        let found: Vec<_> = resolve(&names(&[
            "brave-browser",
            "librewolf",
            "firefox",
            "brave-browser",
        ]))
        .iter()
        .map(|b| b.desktop_id)
        .collect();
        assert_eq!(found, ["brave-browser", "firefox"]);
    }

    #[test]
    fn default_list_is_every_known_browser() {
        assert_eq!(
            default_names(),
            names(&["firefox", "chromium", "google-chrome", "brave-browser"])
        );
    }

    #[test]
    fn installed_looks_for_the_menu_entry_or_a_launcher() {
        let dir = TempDir::new("browsers-installed");
        assert!(installed(dir.path()).is_empty());
        let apps = dir.path().join("usr/share/applications");
        fs::create_dir_all(&apps).unwrap();
        fs::write(apps.join("brave-browser.desktop"), "").unwrap();
        let bin = dir.path().join("usr/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("google-chrome-stable"), "").unwrap();
        let found: Vec<_> = installed(dir.path()).iter().map(|b| b.desktop_id).collect();
        assert_eq!(found, ["google-chrome", "brave-browser"]);
    }
}
