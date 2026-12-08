//! Hopper host library. Platform capture and encode live behind
//! `cfg(target_os)` modules as they are written; for now this holds the
//! measurement helpers used by the M0 spike.

pub mod stats;
