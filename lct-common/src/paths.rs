use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// Files LCT keeps under `~/.config/lct/`.
#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
    pub config_dir: PathBuf,
    pub config: PathBuf,
    pub state: PathBuf,
    /// Requests to the daemon, one JSON file each (see `request`).
    pub requests: PathBuf,
    pub instance_lock: PathBuf,
    pub overlay_pid: PathBuf,
    pub password: PathBuf,
}

impl Paths {
    /// Paths under `$HOME`. Errors when `HOME` is unset or empty rather than
    /// writing config into whatever the current directory happens to be.
    pub fn new() -> Result<Self> {
        Ok(Self::under(&home_dir()?))
    }

    pub fn under(home: &Path) -> Self {
        let config_dir = home.join(".config").join("lct");
        Self {
            home: home.to_path_buf(),
            config: config_dir.join("config.toml"),
            state: config_dir.join("state.json"),
            requests: config_dir.join("requests"),
            instance_lock: config_dir.join("lct.lock"),
            overlay_pid: config_dir.join("overlay.pid"),
            password: config_dir.join("password"),
            config_dir,
        }
    }
}

pub fn home_dir() -> Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty())
        .context("HOME is not set")
}
