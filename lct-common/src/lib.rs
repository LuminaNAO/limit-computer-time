//! Code shared by `lct`, `limit-computer-time-tui` and `browser-gate`: the
//! config and state file formats, their paths, the parent password, the
//! known-browser table, the YouTube policy block, running one step through
//! sudo, and the desktop helpers (lock, sound, speech) that more than one
//! binary needs.

pub mod browsers;
pub mod config;
pub mod desktop;
pub mod elevate;
pub mod fsutil;
pub mod password;
pub mod paths;
pub mod request;
pub mod state;
#[doc(hidden)]
pub mod testutil;
pub mod youtube;
