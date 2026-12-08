//! Block YouTube through system browser policies.
//!
//! Which browsers and where their policies live comes from
//! [`crate::browsers::KNOWN`]: Firefox's `policies.json`, and the managed
//! policy directories of Chromium, Google Chrome and Brave.
//!
//! Policies live under `/etc`, which a child's non-root terminal cannot
//! change. Writing them needs root unless an admin made the directories
//! writable; [`writable`] tells which, and callers elevate through
//! [`crate::elevate`] only when it is false. Existing policy files are merged
//! into, never overwritten, and unblocking removes only the entries listed
//! here.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde_json::{Map, Value};

use crate::browsers::{self, Policy, KNOWN};
use crate::fsutil::write_atomic;

/// Firefox WebsiteFilter match patterns.
pub const FIREFOX_PATTERNS: [&str; 7] = [
    "*://youtube.com/*",
    "*://*.youtube.com/*",
    "*://m.youtube.com/*",
    "*://music.youtube.com/*",
    "*://youtu.be/*",
    "*://youtube-nocookie.com/*",
    "*://*.youtube-nocookie.com/*",
];

/// Chromium/Chrome/Brave URLBlocklist filters. A bare host also blocks its subdomains.
pub const CHROMIUM_FILTERS: [&str; 6] = [
    "youtube.com",
    "www.youtube.com",
    "m.youtube.com",
    "music.youtube.com",
    "youtu.be",
    "youtube-nocookie.com",
];

/// File created in a Chromium-style managed policy directory when no existing
/// file there already has a `URLBlocklist`.
pub const CHROMIUM_FILE: &str = "lct-youtube.json";

/// Environment variable that moves the policy root away from `/`, so the
/// commands can be tried out without root. Tests and demos only.
pub const POLICY_ROOT_ENV: &str = "LCT_POLICY_ROOT";

#[derive(Debug, Clone)]
pub struct PolicyPaths {
    /// `/`, or the test root. Browsers count as installed when they are
    /// installed under this root (see [`status`]).
    pub root: PathBuf,
    pub firefox: PathBuf,
    /// Chromium-style managed policy directories, in [`KNOWN`] order.
    pub chromium_dirs: Vec<PathBuf>,
}

impl PolicyPaths {
    /// Standard locations under `root` (normally `/`), from the known-browser
    /// table.
    pub fn under(root: &Path) -> Self {
        let mut firefox = None;
        let mut chromium_dirs = Vec::new();
        for browser in KNOWN {
            match browser.policy {
                Policy::Firefox(path) => {
                    firefox.get_or_insert_with(|| root.join(path));
                }
                Policy::Managed(path) => chromium_dirs.push(root.join(path)),
            }
        }
        Self {
            root: root.to_path_buf(),
            firefox: firefox.expect("the known-browser table has a Firefox policy"),
            chromium_dirs,
        }
    }

    /// `/`, or `$LCT_POLICY_ROOT` when set.
    pub fn system() -> Self {
        Self::under(&test_root().unwrap_or_else(|| PathBuf::from("/")))
    }

    /// The directories a block or unblock writes into (files are replaced by
    /// rename, so it is the directories that must be writable).
    fn dirs(&self) -> impl Iterator<Item = &Path> {
        self.firefox
            .parent()
            .into_iter()
            .chain(self.chromium_dirs.iter().map(PathBuf::as_path))
    }
}

/// `$LCT_POLICY_ROOT`, when set: a test location instead of `/`.
pub fn test_root() -> Option<PathBuf> {
    std::env::var_os(POLICY_ROOT_ENV)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// True when this process can block and unblock without root: every policy
/// directory, or the nearest part of it that exists, is writable. False
/// means root is needed (normally: `/etc`, not running as root).
pub fn writable(paths: &PolicyPaths) -> bool {
    paths.dirs().all(|dir| {
        dir.ancestors()
            .find(|p| p.exists())
            .is_some_and(crate::elevate::can_write)
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockState {
    Blocked,
    Unblocked,
    Partial,
    /// A policy file or directory could not be read (for example a
    /// root-only `policies.json`), so the state is not known.
    Unknown,
}

impl BlockState {
    pub fn as_str(self) -> &'static str {
        match self {
            BlockState::Blocked => "blocked",
            BlockState::Unblocked => "not blocked",
            BlockState::Partial => "partly blocked (run block again)",
            BlockState::Unknown => "unknown (a policy file is not readable by this account)",
        }
    }
}

/// Add the YouTube entries to every browser policy.
pub fn block(paths: &PolicyPaths) -> Result<()> {
    edit_json(&paths.firefox, true, |root| {
        let policies = object_at(root, "policies")?;
        let filter = object_at(policies, "WebsiteFilter")?;
        add_strings(list_at(filter, "Block")?, &FIREFOX_PATTERNS);
        Ok(())
    })?;

    for dir in &paths.chromium_dirs {
        let mut targets = files_with_key(dir, "URLBlocklist")?;
        if targets.is_empty() {
            targets.push(dir.join(CHROMIUM_FILE));
        }
        for file in targets {
            edit_json(&file, true, |root| {
                add_strings(list_at(root, "URLBlocklist")?, &CHROMIUM_FILTERS);
                Ok(())
            })?;
        }
    }
    Ok(())
}

/// Remove the YouTube entries from every browser policy, leaving everything
/// else in those files untouched. Containers left empty are removed, and a
/// policy file left empty is deleted.
pub fn unblock(paths: &PolicyPaths) -> Result<()> {
    edit_json(&paths.firefox, false, |root| {
        let Some(policies) = root.get_mut("policies").and_then(Value::as_object_mut) else {
            return Ok(());
        };
        if let Some(filter) = policies.get_mut("WebsiteFilter").and_then(Value::as_object_mut) {
            remove_strings(filter, "Block", &FIREFOX_PATTERNS);
            if filter.is_empty() {
                policies.remove("WebsiteFilter");
            }
        }
        if policies.is_empty() {
            root.remove("policies");
        }
        Ok(())
    })?;

    for dir in &paths.chromium_dirs {
        for file in files_with_key(dir, "URLBlocklist")? {
            edit_json(&file, false, |root| {
                remove_strings(root, "URLBlocklist", &CHROMIUM_FILTERS);
                Ok(())
            })?;
        }
    }
    Ok(())
}

/// Whether YouTube is blocked.
///
/// Block and unblock always write every known policy location, installed
/// browser or not, so a browser installed later starts out blocked. Status
/// only asks the browsers that are installed (under [`PolicyPaths::root`]),
/// so a browser that is not there, or a location added in a newer release,
/// never leaves it "partly blocked":
///
/// - blocked: every installed browser's policy has the block (when no known
///   browser is found installed, every location is asked instead);
/// - not blocked: no location has it, installed or not, so "already not
///   blocked" never leaves entries behind;
/// - partly blocked: anything in between (run block again);
/// - unknown: a policy file or directory could not be read.
pub fn status(paths: &PolicyPaths) -> BlockState {
    let mut checks = Vec::new();
    for browser in KNOWN {
        match blocked_at(&paths.root.join(browser.policy.path()), browser.policy) {
            Ok(blocked) => checks.push((browsers::is_installed(browser, &paths.root), blocked)),
            Err(e) if is_permission_error(&e) => return BlockState::Unknown,
            Err(_) => checks.push((browsers::is_installed(browser, &paths.root), false)),
        }
    }
    let any_installed = checks.iter().any(|(installed, _)| *installed);
    let counted = checks
        .iter()
        .filter(|(installed, _)| *installed || !any_installed)
        .all(|(_, blocked)| *blocked);
    if counted {
        BlockState::Blocked
    } else if checks.iter().any(|(_, blocked)| *blocked) {
        BlockState::Partial
    } else {
        BlockState::Unblocked
    }
}

/// True when the policy at `path` holds every YouTube entry.
fn blocked_at(path: &Path, kind: Policy) -> Result<bool> {
    Ok(match kind {
        Policy::Firefox(_) => read_json(path)?
            .and_then(|v| v.pointer("/policies/WebsiteFilter/Block").cloned())
            .is_some_and(|list| contains_all(&list, &FIREFOX_PATTERNS)),
        Policy::Managed(_) => files_with_key(path, "URLBlocklist")?
            .iter()
            .filter_map(|f| read_json(f).ok().flatten())
            .any(|v| v.get("URLBlocklist").is_some_and(|l| contains_all(l, &CHROMIUM_FILTERS))),
    })
}

/// True for a permission error anywhere in the chain, so callers can say
/// what to run instead.
pub fn is_permission_error(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|e| e.kind() == io::ErrorKind::PermissionDenied)
    })
}

fn read_json(path: &Path) -> Result<Option<Value>> {
    match fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => Ok(Some(Value::Object(Map::new()))),
        Ok(text) => serde_json::from_str(&text)
            .map(Some)
            .with_context(|| format!("{} is not valid JSON; fix or remove it first", path.display())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
}

/// Load `path` (or `{}` when missing and `create` is set), apply `edit`, and
/// write it back only if it changed. An empty result deletes the file.
fn edit_json(
    path: &Path,
    create: bool,
    edit: impl FnOnce(&mut Map<String, Value>) -> Result<()>,
) -> Result<()> {
    let original = match read_json(path)? {
        Some(value) => value,
        None if create => Value::Object(Map::new()),
        None => return Ok(()),
    };
    let Value::Object(mut root) = original.clone() else {
        bail!("{} does not hold a JSON object", path.display());
    };
    edit(&mut root)?;
    let updated = Value::Object(root);
    if updated == original && path.exists() {
        return Ok(());
    }
    if updated.as_object().is_some_and(Map::is_empty) {
        return match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).with_context(|| format!("failed to remove {}", path.display())),
        };
    }
    let mut text = serde_json::to_string_pretty(&updated)?;
    text.push('\n');
    write_atomic(path, text.as_bytes(), 0o644)
}

fn object_at<'a>(map: &'a mut Map<String, Value>, key: &str) -> Result<&'a mut Map<String, Value>> {
    map.entry(key)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .with_context(|| format!("policy key {key} is not an object"))
}

fn list_at<'a>(map: &'a mut Map<String, Value>, key: &str) -> Result<&'a mut Vec<Value>> {
    map.entry(key)
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .with_context(|| format!("policy key {key} is not a list"))
}

fn add_strings(list: &mut Vec<Value>, items: &[&str]) {
    for item in items {
        if !list.iter().any(|v| v.as_str() == Some(item)) {
            list.push(Value::String(item.to_string()));
        }
    }
}

/// Remove `items` from the list at `key`, and the key itself if that leaves
/// the list empty.
fn remove_strings(map: &mut Map<String, Value>, key: &str, items: &[&str]) {
    let Some(list) = map.get_mut(key).and_then(Value::as_array_mut) else {
        return;
    };
    list.retain(|v| !v.as_str().is_some_and(|s| items.contains(&s)));
    if list.is_empty() {
        map.remove(key);
    }
}

fn contains_all(list: &Value, items: &[&str]) -> bool {
    list.as_array().is_some_and(|list| {
        items
            .iter()
            .all(|item| list.iter().any(|v| v.as_str() == Some(item)))
    })
}

/// `*.json` files in `dir` whose top level has `key`, sorted by name.
fn files_with_key(dir: &Path, key: &str) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("failed to read {}", dir.display())),
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == "json") && p.is_file())
        .filter(|p| {
            read_json(p)
                .ok()
                .flatten()
                .is_some_and(|v| v.get(key).is_some())
        })
        .collect();
    files.sort();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;
    use serde_json::json;

    fn setup(label: &str) -> (TempDir, PolicyPaths) {
        let dir = TempDir::new(label);
        let paths = PolicyPaths::under(dir.path());
        (dir, paths)
    }

    fn read(path: &Path) -> Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    fn write(path: &Path, value: Value) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    }

    #[test]
    fn block_creates_files_and_unblock_removes_them() {
        let (_dir, paths) = setup("yt-fresh");
        assert_eq!(status(&paths), BlockState::Unblocked);

        block(&paths).unwrap();
        assert_eq!(status(&paths), BlockState::Blocked);
        let firefox = read(&paths.firefox);
        assert_eq!(
            firefox["policies"]["WebsiteFilter"]["Block"]
                .as_array()
                .unwrap()
                .len(),
            FIREFOX_PATTERNS.len()
        );
        for dir in &paths.chromium_dirs {
            let file = read(&dir.join(CHROMIUM_FILE));
            assert_eq!(file["URLBlocklist"].as_array().unwrap().len(), CHROMIUM_FILTERS.len());
        }

        // Blocking twice adds nothing.
        block(&paths).unwrap();
        assert_eq!(
            read(&paths.firefox)["policies"]["WebsiteFilter"]["Block"]
                .as_array()
                .unwrap()
                .len(),
            FIREFOX_PATTERNS.len()
        );

        unblock(&paths).unwrap();
        assert_eq!(status(&paths), BlockState::Unblocked);
        assert!(!paths.firefox.exists());
        for dir in &paths.chromium_dirs {
            assert!(!dir.join(CHROMIUM_FILE).exists());
        }
    }

    #[test]
    fn firefox_policies_are_merged_not_overwritten() {
        let (_dir, paths) = setup("yt-ff-merge");
        let existing = json!({
            "policies": {
                "DisableTelemetry": true,
                "WebsiteFilter": {
                    "Block": ["*://example.com/*"],
                    "Exceptions": ["*://example.com/ok/*"]
                }
            }
        });
        write(&paths.firefox, existing.clone());

        block(&paths).unwrap();
        let merged = read(&paths.firefox);
        assert_eq!(merged["policies"]["DisableTelemetry"], json!(true));
        let list = merged["policies"]["WebsiteFilter"]["Block"].as_array().unwrap();
        assert_eq!(list[0], json!("*://example.com/*"));
        assert_eq!(list.len(), 1 + FIREFOX_PATTERNS.len());

        unblock(&paths).unwrap();
        assert_eq!(read(&paths.firefox), existing);
    }

    #[test]
    fn firefox_unblock_drops_only_our_empty_containers() {
        let (_dir, paths) = setup("yt-ff-empty");
        write(&paths.firefox, json!({"policies": {"DisableTelemetry": true}}));
        block(&paths).unwrap();
        unblock(&paths).unwrap();
        assert_eq!(read(&paths.firefox), json!({"policies": {"DisableTelemetry": true}}));
    }

    #[test]
    fn chromium_merges_into_an_existing_blocklist_file() {
        let (_dir, paths) = setup("yt-chromium-merge");
        let dir = &paths.chromium_dirs[0];
        let existing = dir.join("site-policy.json");
        write(
            &existing,
            json!({"URLBlocklist": ["example.com"], "HomepageLocation": "https://example.org"}),
        );
        let unrelated = dir.join("other.json");
        write(&unrelated, json!({"BookmarkBarEnabled": true}));

        block(&paths).unwrap();
        let merged = read(&existing);
        assert_eq!(merged["HomepageLocation"], json!("https://example.org"));
        let list = merged["URLBlocklist"].as_array().unwrap();
        assert_eq!(list[0], json!("example.com"));
        assert_eq!(list.len(), 1 + CHROMIUM_FILTERS.len());
        // No second file competing for URLBlocklist, unrelated file untouched.
        assert!(!dir.join(CHROMIUM_FILE).exists());
        assert_eq!(read(&unrelated), json!({"BookmarkBarEnabled": true}));

        unblock(&paths).unwrap();
        assert_eq!(
            read(&existing),
            json!({"URLBlocklist": ["example.com"], "HomepageLocation": "https://example.org"})
        );
    }

    #[test]
    fn partial_block_is_reported() {
        let (_dir, paths) = setup("yt-partial");
        write(&paths.firefox, json!({"policies": {"WebsiteFilter": {"Block": FIREFOX_PATTERNS}}}));
        assert_eq!(status(&paths), BlockState::Partial);
    }

    fn brave_dir(paths: &PolicyPaths) -> PathBuf {
        paths.root.join("etc/brave/policies/managed")
    }

    /// Make `desktop_id` look installed under the test root.
    fn install(paths: &PolicyPaths, desktop_id: &str) {
        let apps = paths.root.join("usr/share/applications");
        fs::create_dir_all(&apps).unwrap();
        fs::write(apps.join(format!("{desktop_id}.desktop")), "[Desktop Entry]\n").unwrap();
    }

    /// Every location blocked except Brave's (its file removed by hand).
    fn blocked_except_brave(paths: &PolicyPaths) {
        write(&paths.firefox, json!({"policies": {"WebsiteFilter": {"Block": FIREFOX_PATTERNS}}}));
        for dir in paths.chromium_dirs.iter().filter(|d| **d != brave_dir(paths)) {
            write(&dir.join(CHROMIUM_FILE), json!({"URLBlocklist": CHROMIUM_FILTERS}));
        }
    }

    #[test]
    fn brave_policy_dir_is_one_of_the_managed_dirs() {
        let (_dir, paths) = setup("yt-brave-dirs");
        assert!(paths.chromium_dirs.contains(&brave_dir(&paths)));
        assert!(paths.chromium_dirs.contains(&paths.root.join("etc/chromium/policies/managed")));
        assert!(paths.chromium_dirs.contains(&paths.root.join("etc/opt/chrome/policies/managed")));
        assert!(paths.dirs().any(|d| d == brave_dir(&paths)));
    }

    #[test]
    fn brave_gets_the_block_and_loses_it_on_unblock() {
        let (_dir, paths) = setup("yt-brave");
        block(&paths).unwrap();
        let file = read(&brave_dir(&paths).join(CHROMIUM_FILE));
        assert_eq!(file, json!({"URLBlocklist": CHROMIUM_FILTERS}));
        unblock(&paths).unwrap();
        assert!(!brave_dir(&paths).join(CHROMIUM_FILE).exists());
        assert_eq!(status(&paths), BlockState::Unblocked);
    }

    #[test]
    fn brave_policies_are_merged_not_overwritten() {
        let (_dir, paths) = setup("yt-brave-merge");
        let existing = brave_dir(&paths).join("brave-settings.json");
        let mine = json!({
            "BraveRewardsDisabled": true,
            "URLBlocklist": ["example.com"]
        });
        write(&existing, mine.clone());
        let other = brave_dir(&paths).join("other.json");
        write(&other, json!({"TorDisabled": true}));

        block(&paths).unwrap();
        let merged = read(&existing);
        assert_eq!(merged["BraveRewardsDisabled"], json!(true));
        let list = merged["URLBlocklist"].as_array().unwrap();
        assert_eq!(list[0], json!("example.com"));
        assert_eq!(list.len(), 1 + CHROMIUM_FILTERS.len());
        assert!(!brave_dir(&paths).join(CHROMIUM_FILE).exists());
        assert_eq!(read(&other), json!({"TorDisabled": true}));

        // Blocking twice adds nothing.
        block(&paths).unwrap();
        assert_eq!(read(&existing)["URLBlocklist"].as_array().unwrap().len(), 1 + CHROMIUM_FILTERS.len());

        unblock(&paths).unwrap();
        assert_eq!(read(&existing), mine);
    }

    #[test]
    fn status_counts_brave_only_when_brave_is_installed() {
        let (_dir, paths) = setup("yt-brave-status");
        install(&paths, "firefox");
        blocked_except_brave(&paths);
        // Brave not installed: its missing entry does not matter.
        assert_eq!(status(&paths), BlockState::Blocked);

        // Brave installed: it is not blocked, so the block is partial.
        install(&paths, "brave-browser");
        assert_eq!(status(&paths), BlockState::Partial);
        block(&paths).unwrap();
        assert_eq!(status(&paths), BlockState::Blocked);
        unblock(&paths).unwrap();
        assert_eq!(status(&paths), BlockState::Unblocked);
    }

    #[test]
    fn brave_installed_by_its_launcher_alone_counts() {
        let (_dir, paths) = setup("yt-brave-bin");
        install(&paths, "firefox");
        blocked_except_brave(&paths);
        let bin = paths.root.join("usr/bin");
        fs::create_dir_all(&bin).unwrap();
        fs::write(bin.join("brave"), "").unwrap();
        assert_eq!(status(&paths), BlockState::Partial);
    }

    #[test]
    fn only_brave_installed_and_blocked_is_blocked() {
        let (_dir, paths) = setup("yt-brave-only");
        install(&paths, "brave-browser");
        write(&brave_dir(&paths).join(CHROMIUM_FILE), json!({"URLBlocklist": CHROMIUM_FILTERS}));
        assert_eq!(status(&paths), BlockState::Blocked);
    }

    #[test]
    fn leftover_entries_of_a_browser_not_installed_are_not_unblocked() {
        // "Not blocked" means no entry anywhere, so an unblock is never
        // skipped while one is left behind.
        let (_dir, paths) = setup("yt-leftover");
        install(&paths, "firefox");
        write(&brave_dir(&paths).join(CHROMIUM_FILE), json!({"URLBlocklist": CHROMIUM_FILTERS}));
        assert_eq!(status(&paths), BlockState::Partial);
        unblock(&paths).unwrap();
        assert_eq!(status(&paths), BlockState::Unblocked);
        assert!(!brave_dir(&paths).join(CHROMIUM_FILE).exists());
    }

    #[test]
    fn nothing_installed_asks_every_location() {
        let (_dir, paths) = setup("yt-none-installed");
        blocked_except_brave(&paths);
        assert_eq!(status(&paths), BlockState::Partial);
    }

    #[test]
    fn unreadable_brave_dir_reports_unknown() {
        use std::os::unix::fs::PermissionsExt;
        if crate::password::running_as_root() {
            return;
        }
        let (_dir, paths) = setup("yt-brave-unreadable");
        fs::create_dir_all(brave_dir(&paths)).unwrap();
        fs::set_permissions(brave_dir(&paths), fs::Permissions::from_mode(0o000)).unwrap();
        let state = status(&paths);
        fs::set_permissions(brave_dir(&paths), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(state, BlockState::Unknown);
    }

    #[test]
    fn unreadable_policy_file_reports_unknown() {
        use std::os::unix::fs::PermissionsExt;
        if crate::password::running_as_root() {
            return; // root reads everything
        }
        let (_dir, paths) = setup("yt-unreadable");
        write(&paths.firefox, json!({}));
        fs::set_permissions(&paths.firefox, fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(status(&paths), BlockState::Unknown);
        fs::set_permissions(&paths.firefox, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(status(&paths), BlockState::Unblocked);
    }

    #[test]
    fn invalid_json_is_left_alone_with_a_clear_error() {
        let (_dir, paths) = setup("yt-invalid");
        fs::create_dir_all(paths.firefox.parent().unwrap()).unwrap();
        fs::write(&paths.firefox, "{ not json").unwrap();
        let err = block(&paths).unwrap_err();
        assert!(format!("{err:#}").contains("not valid JSON"));
        assert_eq!(fs::read_to_string(&paths.firefox).unwrap(), "{ not json");
    }

    #[test]
    fn writable_probe_sees_the_nearest_existing_directory() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, paths) = setup("yt-writable");
        // Nothing exists yet below the root: the root decides.
        assert!(writable(&paths));
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
        let locked = writable(&paths);
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(locked, crate::password::running_as_root());

        // One existing policy directory that is read-only is enough to need root.
        let chrome = &paths.chromium_dirs[1];
        fs::create_dir_all(chrome).unwrap();
        fs::set_permissions(chrome, fs::Permissions::from_mode(0o555)).unwrap();
        let one_locked = writable(&paths);
        fs::set_permissions(chrome, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(one_locked, crate::password::running_as_root());
        assert!(writable(&paths));
    }

    #[test]
    fn permission_errors_are_recognised() {
        let err = anyhow::Error::new(io::Error::from(io::ErrorKind::PermissionDenied))
            .context("failed to write /etc/x");
        assert!(is_permission_error(&err));
        assert!(!is_permission_error(&anyhow::anyhow!("other")));
    }
}
