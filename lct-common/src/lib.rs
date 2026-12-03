//! Code shared by `lct`, `limit-computer-time-tui` and `browser-gate`: the
//! config and state file formats, their paths, and the desktop helpers (lock,
//! sound, speech) that more than one binary needs.

pub mod config;
pub mod desktop;
pub mod fsutil;
pub mod paths;
pub mod state;
#[doc(hidden)]
pub mod testutil;
