//! Browsers LCT knows by name.
//!
//! A browser has three different names that matter here, and they are not
//! always the same: the `.desktop` id its menu entry uses (browser-gate
//! writes its override under that name), the process name `pkill -x` sees
//! when it runs (the real binary, not the wrapper script that started it),
//! and the system policy location that blocks YouTube in it. Brave on Arch is
//! `brave-browser.desktop`, runs as `brave` and reads
//! `/etc/brave/policies/managed/`; Google Chrome is `google-chrome.desktop`
//! and runs as `chrome`.
//!
//! Names that are not in [`KNOWN`] keep the plain behaviour: the name is the
//! `.desktop` id, the process name and the program in `/usr/bin`, and there
//! is no YouTube policy for it.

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownBrowser {
    /// Shown in the TUI picker.
    pub label: &'static str,
    /// `<desktop_id>.desktop` in `/usr/share/applications`. Config lists and
    /// `--browser` use this name.
    pub desktop_id: &'static str,
    /// Other names a user may write for it; they mean `desktop_id`.
    pub aliases: &'static [&'static str],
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
        aliases: &[],
        processes: &["firefox"],
        launchers: &["firefox"],
        policy: Policy::Firefox("etc/firefox/policies/policies.json"),
    },
    KnownBrowser {
        label: "Chromium",
        desktop_id: "chromium",
        aliases: &["chromium-browser"],
        processes: &["chromium"],
        launchers: &["chromium", "chromium-browser"],
        policy: Policy::Managed("etc/chromium/policies/managed"),
    },
    KnownBrowser {
        label: "Google Chrome",
        desktop_id: "google-chrome",
        aliases: &["chrome", "google-chrome-stable"],
        processes: &["chrome"],
        launchers: &["google-chrome-stable", "google-chrome"],
        policy: Policy::Managed("etc/opt/chrome/policies/managed"),
    },
    KnownBrowser {
        label: "Brave",
        desktop_id: "brave-browser",
        aliases: &["brave", "brave-browser-stable"],
        processes: &["brave"],
        launchers: &["brave", "brave-browser", "brave-browser-stable"],
        policy: Policy::Managed("etc/brave/policies/managed"),
    },
];

/// The browser list used when the config has none.
pub const DEFAULT_NAMES: [&str; 4] = ["firefox", "chromium", "google-chrome", "brave-browser"];

/// The known browser `name` refers to, by `.desktop` id or alias.
pub fn find(name: &str) -> Option<&'static KnownBrowser> {
    KNOWN
        .iter()
        .find(|b| b.desktop_id == name || b.aliases.contains(&name))
}

/// The `.desktop` id for `name`: the known browser's id, else `name` itself.
pub fn desktop_id(name: &str) -> &str {
    find(name).map_or(name, |b| b.desktop_id)
}

/// Process names to close for `name`: the known browser's, else `name`.
pub fn processes(name: &str) -> Vec<&str> {
    find(name).map_or_else(|| vec![name], |b| b.processes.to_vec())
}

/// Programs (names in `/usr/bin`) that start `name`, in order of preference.
pub fn launchers(name: &str) -> Vec<&str> {
    find(name).map_or_else(|| vec![name], |b| b.launchers.to_vec())
}

/// `names` as `.desktop` ids, in order, each once.
pub fn canonical(names: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for name in names {
        let id = desktop_id(name);
        if !out.iter().any(|n| n == id) {
            out.push(id.to_string());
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
    fn brave_desktop_id_maps_to_the_brave_process_and_its_policy_dir() {
        let brave = find("brave-browser").unwrap();
        assert_eq!(brave.processes, ["brave"]);
        assert_eq!(processes("brave-browser"), ["brave"]);
        assert_eq!(launchers("brave-browser")[0], "brave");
        assert_eq!(brave.policy, Policy::Managed("etc/brave/policies/managed"));
        // The alias a user may type means the same browser.
        assert_eq!(desktop_id("brave"), "brave-browser");
        assert_eq!(processes("brave"), ["brave"]);
    }

    #[test]
    fn chrome_desktop_id_maps_to_the_chrome_process() {
        assert_eq!(processes("google-chrome"), ["chrome"]);
        assert_eq!(desktop_id("chrome"), "google-chrome");
        assert_eq!(
            find("google-chrome").unwrap().policy.path(),
            "etc/opt/chrome/policies/managed"
        );
    }

    #[test]
    fn firefox_and_chromium_keep_one_name_for_everything() {
        for name in ["firefox", "chromium"] {
            assert_eq!(desktop_id(name), name);
            assert_eq!(processes(name), [name]);
            assert_eq!(launchers(name)[0], name);
        }
    }

    #[test]
    fn unknown_names_keep_the_plain_behaviour() {
        assert!(find("librewolf").is_none());
        assert_eq!(desktop_id("librewolf"), "librewolf");
        assert_eq!(processes("librewolf"), ["librewolf"]);
        assert_eq!(launchers("librewolf"), ["librewolf"]);
    }

    #[test]
    fn canonical_lists_use_desktop_ids_once() {
        assert_eq!(
            canonical(&names(&[
                "firefox",
                "brave",
                "brave-browser",
                "chrome",
                "librewolf"
            ])),
            names(&["firefox", "brave-browser", "google-chrome", "librewolf"])
        );
    }

    #[test]
    fn every_default_is_a_known_desktop_id() {
        for name in DEFAULT_NAMES {
            assert_eq!(find(name).map(|b| b.desktop_id), Some(name));
        }
        assert!(DEFAULT_NAMES.contains(&"brave-browser"));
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
