//! Hopper host library. Platform capture and encode live behind
//! `cfg(target_os)` modules; `stats`, `annexb` and `session` are shared and
//! tested on every OS.

/// Moved to `hopper-proto` so the client can use it too.
pub use hopper_proto::annexb;
pub mod clipboard;
pub mod convert;
pub mod input;
pub mod service;
pub mod session;
pub mod stats;

#[cfg(feature = "software")]
pub mod testpattern;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(windows)]
pub mod win;
