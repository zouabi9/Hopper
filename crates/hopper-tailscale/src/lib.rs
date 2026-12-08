//! Tailscale integration for Hopper.
//!
//! Hopper uses the local Tailscale daemon as its network and identity layer:
//!
//! - **Device list.** [`LocalClient::status`] + [`devices`] list the machines
//!   on the tailnet with their OS, online state and direct/relayed path.
//! - **Auth.** A host calls [`Authorizer::authorize`] with the peer address of
//!   each incoming connection; only nodes owned by this machine's Tailscale
//!   user get through.
//! - **Listen address.** [`self_ipv4`] gives the 100.x address the host should
//!   bind to, so nothing listens on the LAN or the internet.
//!
//! Requires the normal Tailscale app to be installed, running and signed in.
//!
//! ```no_run
//! # async fn demo() -> Result<(), hopper_tailscale::Error> {
//! use hopper_tailscale::{Authorizer, LocalClient, Policy, devices};
//!
//! let ts = LocalClient::discover()?;
//! for d in devices(&ts.status().await?) {
//!     println!("{} {:?} online={}", d.name, d.os, d.online);
//! }
//!
//! let auth = Authorizer::new(ts, Policy::default());
//! let remote = "100.101.102.103:51000".parse().unwrap();
//! match auth.authorize(remote).await? {
//!     Ok(peer) => println!("accept {} from {}", peer.login_name, peer.node_name),
//!     Err(denied) => println!("reject: {denied}"),
//! }
//! # Ok(()) }
//! ```

mod auth;
mod client;
mod devices;
pub mod endpoint;
pub mod types;

use std::net::SocketAddr;
use std::time::Duration;

pub use auth::{Authorizer, Denied, Owner, Peer, Policy, decide};
pub use client::LocalClient;
pub use devices::{Device, OsKind, Path, devices, host_candidates, self_ipv4};
pub use endpoint::Endpoint;
pub use types::{Status, WhoIs};

/// Errors talking to the LocalAPI.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Tailscale isn't installed or running, or its LocalAPI can't be found.
    #[error("Tailscale is not reachable: {0}")]
    NotRunning(String),
    /// tailscaled refused us (wrong user, missing token, not an admin).
    #[error("Tailscale LocalAPI denied access: {0}")]
    AccessDenied(String),
    /// `WhoIs` found no tailnet node for this address.
    #[error("{0} is not a tailnet address")]
    UnknownPeer(SocketAddr),
    #[error("Tailscale LocalAPI returned HTTP {status}: {message}")]
    Http { status: u16, message: String },
    #[error("Tailscale LocalAPI did not answer within {0:?}")]
    Timeout(Duration),
    #[error("Tailscale LocalAPI HTTP error: {0}")]
    Protocol(#[source] hyper::Error),
    #[error("unexpected Tailscale LocalAPI response: {0}")]
    Decode(#[source] serde_json::Error),
}
