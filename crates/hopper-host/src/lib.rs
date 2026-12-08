//! Hopper host library. Platform capture and encode live behind
//! `cfg(target_os)` modules; `stats` and `annexb` are shared and tested on
//! every OS.

pub mod annexb;
pub mod stats;

#[cfg(target_os = "macos")]
pub mod macos;
