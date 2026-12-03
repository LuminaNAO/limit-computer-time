//! `~/.config/lct/state.json` (written by the daemon every second) and
//! `break-request.json` (written by the TUI, consumed by the daemon).

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::fsutil::write_atomic;

/// The daemon rewrites state.json every second; a file older than this means
/// the daemon is not running and its countdown is stale.
pub const STATE_STALE_SECONDS: u64 = 10;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub date: NaiveDate,
    #[serde(default)]
    pub daily_budget_seconds: u64,
    #[serde(default)]
    pub remaining_seconds: u64,
    #[serde(default)]
    pub expired: bool,
    #[serde(default)]
    pub locked: bool,
    #[serde(default)]
    pub grace_remaining_seconds: u64,
    #[serde(default)]
    pub grace_level: u32,
    #[serde(default)]
    pub stint_enabled: bool,
    #[serde(default)]
    pub stint_budget_seconds: u64,
    #[serde(default)]
    pub stint_remaining_seconds: u64,
    #[serde(default)]
    pub on_break: bool,
    #[serde(default)]
    pub break_remaining_seconds: u64,
    /// Seconds until the earliest-start gate opens; 0 when open or unset.
    #[serde(default)]
    pub start_remaining_seconds: u64,
    /// Unix time of the last write, so readers can tell a live countdown from
    /// a file left behind by a stopped daemon.
    #[serde(default)]
    pub updated_at: u64,
    #[serde(default)]
    pub message: String,
}

impl State {
    /// A new day: full budget, full stint, no break.
    pub fn fresh(config: &Config, date: NaiveDate) -> Self {
        let max_stint = config.max_stint_seconds();
        Self {
            date,
            daily_budget_seconds: config.daily_seconds(),
            remaining_seconds: config.daily_seconds(),
            expired: false,
            locked: false,
            grace_remaining_seconds: 0,
            grace_level: 0,
            stint_enabled: config.stint.enabled,
            stint_budget_seconds: max_stint,
            stint_remaining_seconds: max_stint,
            on_break: false,
            break_remaining_seconds: 0,
            start_remaining_seconds: config.earliest_start_remaining(date).unwrap_or(0),
            updated_at: 0,
            message: "running".to_string(),
        }
    }

    pub fn load(path: &Path) -> Option<Self> {
        serde_json::from_str(&fs::read_to_string(path).ok()?).ok()
    }

    /// Stamp `updated_at` and write atomically.
    pub fn save(&mut self, path: &Path) -> Result<()> {
        self.updated_at = unix_now();
        write_atomic(path, serde_json::to_string_pretty(self)?.as_bytes(), 0o644)
    }
}

/// True when the state file is missing or has not been written recently.
pub fn state_is_stale(path: &Path) -> bool {
    match fs::metadata(path).and_then(|meta| meta.modified()) {
        Ok(modified) => modified
            .elapsed()
            .map(|age| age.as_secs() > STATE_STALE_SECONDS)
            .unwrap_or(false),
        Err(_) => true,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakRequest {
    pub break_seconds: u64,
}

impl BreakRequest {
    pub fn write(&self, path: &Path) -> Result<()> {
        write_atomic(path, serde_json::to_string_pretty(self)?.as_bytes(), 0o644)
    }

    /// Read and delete a pending request. A broken or zero-length request is
    /// deleted and ignored.
    pub fn consume(path: &Path) -> Option<Self> {
        let contents = fs::read_to_string(path).ok()?;
        let parsed = serde_json::from_str::<Self>(&contents);
        if let Err(e) = fs::remove_file(path) {
            eprintln!("lct: failed to remove consumed break request: {e}");
        }
        match parsed {
            Ok(request) if request.break_seconds > 0 => Some(request),
            Ok(_) => None,
            Err(e) => {
                eprintln!("lct: failed to parse break request: {e}");
                None
            }
        }
    }
}

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// `HH:MM:SS`
pub fn format_hms(total_seconds: u64) -> String {
    let h = total_seconds / 3600;
    let m = (total_seconds % 3600) / 60;
    let s = total_seconds % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn format_hms_pads() {
        assert_eq!(format_hms(0), "00:00:00");
        assert_eq!(format_hms(3_661), "01:01:01");
    }

    #[test]
    fn break_request_roundtrip_and_consume() {
        let dir = TempDir::new("break-request");
        let path = dir.path().join("break-request.json");
        BreakRequest { break_seconds: 900 }.write(&path).unwrap();
        assert_eq!(BreakRequest::consume(&path).unwrap().break_seconds, 900);
        assert!(!path.exists());
        assert!(BreakRequest::consume(&path).is_none());

        fs::write(&path, "{\"break_seconds\":0}").unwrap();
        assert!(BreakRequest::consume(&path).is_none());
        assert!(!path.exists());

        fs::write(&path, "nope").unwrap();
        assert!(BreakRequest::consume(&path).is_none());
        assert!(!path.exists());
    }

    #[test]
    fn missing_state_is_stale_and_fresh_state_is_not() {
        let dir = TempDir::new("state-stale");
        let path = dir.path().join("state.json");
        assert!(state_is_stale(&path));
        let mut state: State =
            serde_json::from_str(r#"{"date":"2026-12-03","remaining_seconds":5}"#).unwrap();
        state.save(&path).unwrap();
        assert!(!state_is_stale(&path));
        assert!(State::load(&path).unwrap().updated_at > 0);
    }
}
