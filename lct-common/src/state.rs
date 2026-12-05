//! `~/.config/lct/state.json`, written only by the daemon, once a second.
//! Other programs read it; they ask the daemon for changes through
//! [`crate::request`].

use std::fs;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::fsutil::write_atomic;
use crate::request::RequestOutcome;

/// The daemon rewrites state.json every second; a file older than this means
/// the daemon is not running and its countdown is stale.
pub const STATE_STALE_SECONDS: u64 = 10;
/// Request outcomes kept in the state file for clients waiting on them.
pub const KEPT_OUTCOMES: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub date: NaiveDate,
    #[serde(default)]
    pub daily_budget_seconds: u64,
    #[serde(default)]
    pub remaining_seconds: u64,
    /// Extra time a parent added for today only; cleared at midnight and by
    /// "reset today's usage". Today's allowance is budget + extra.
    #[serde(default)]
    pub extra_seconds: u64,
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
    /// What the daemon did with the most recent requests, newest last.
    #[serde(default)]
    pub requests_done: Vec<RequestOutcome>,
}

impl State {
    /// A new day: full budget, full stint, no break.
    pub fn fresh(config: &Config, date: NaiveDate) -> Self {
        let max_stint = config.max_stint_seconds();
        Self {
            date,
            daily_budget_seconds: config.daily_seconds(),
            remaining_seconds: config.daily_seconds(),
            extra_seconds: 0,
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
            requests_done: Vec::new(),
        }
    }

    /// Time used today: today's allowance (budget + extra) minus what is left.
    pub fn used_seconds(&self) -> u64 {
        self.daily_budget_seconds
            .saturating_add(self.extra_seconds)
            .saturating_sub(self.remaining_seconds)
    }

    /// Remember a request outcome, keeping only the latest few.
    pub fn record(&mut self, outcome: RequestOutcome) {
        self.requests_done.push(outcome);
        let excess = self.requests_done.len().saturating_sub(KEPT_OUTCOMES);
        self.requests_done.drain(..excess);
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
    fn used_time_counts_extra_and_outcomes_are_capped() {
        let date = NaiveDate::from_ymd_opt(2026, 12, 5).unwrap();
        let mut state = State::fresh(&Config::default(), date);
        assert_eq!(state.used_seconds(), 0);
        state.extra_seconds = 1800;
        state.remaining_seconds = 3600;
        assert_eq!(state.used_seconds(), 5 * 3600 + 1800 - 3600);

        for n in 0..KEPT_OUTCOMES + 3 {
            state.record(RequestOutcome {
                id: n.to_string(),
                applied: true,
                message: String::new(),
            });
        }
        assert_eq!(state.requests_done.len(), KEPT_OUTCOMES);
        assert_eq!(state.requests_done.last().unwrap().id, (KEPT_OUTCOMES + 2).to_string());
        assert_eq!(state.requests_done[0].id, "3");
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
