//! Hopper wake relay.
//!
//! A tiny service for an always-on device on the home LAN (a Raspberry Pi, a NAS, a router
//! running Tailscale). It listens only on the device's Tailscale address, checks every
//! connection with Tailscale `WhoIs`, and broadcasts a Wake-on-LAN magic packet for the
//! configured host that was asked for.
//!
//! The wire protocol is one JSON line each way over TCP, see [`protocol`].

pub mod config;
pub mod protocol;
pub mod relay;
pub mod tailscale;
pub mod wol;

/// Default TCP port the relay listens on (on its tailnet address only).
pub const DEFAULT_PORT: u16 = 9009;
