//! Serde mirrors of the parts of the Tailscale LocalAPI JSON that Hopper uses.
//!
//! Field names follow Go's `ipnstate.Status`, `ipnstate.PeerStatus`,
//! `apitype.WhoIsResponse` and `tailcfg.Node`. Every field is defaulted so that
//! fields Tailscale adds or drops between versions never break parsing.

use std::collections::HashMap;
use std::net::IpAddr;

use serde::Deserialize;

/// Tailscale's numeric user ID (`tailcfg.UserID`).
pub type UserId = i64;

/// Response of `GET /localapi/v0/status`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Status {
    /// Tailscale daemon version, e.g. `1.90.6-t...`.
    pub version: String,
    /// `Running`, `Stopped`, `NeedsLogin`, `NeedsMachineAuth`, `Starting`, `NoState`.
    pub backend_state: String,
    /// This machine's Tailscale addresses.
    #[serde(rename = "TailscaleIPs")]
    pub tailscale_ips: Option<Vec<IpAddr>>,
    /// This machine.
    #[serde(rename = "Self")]
    pub self_: Option<PeerStatus>,
    /// Other nodes, keyed by node public key.
    pub peer: Option<HashMap<String, PeerStatus>>,
    /// User profiles, keyed by the decimal user ID.
    pub user: Option<HashMap<String, UserProfile>>,
    pub magic_dns_suffix: String,
    pub current_tailnet: Option<TailnetStatus>,
    /// Health warnings from the daemon.
    pub health: Option<Vec<String>>,
}

impl Status {
    /// The profile for `id`, if the status carries one.
    pub fn user_profile(&self, id: UserId) -> Option<&UserProfile> {
        self.user.as_ref()?.get(&id.to_string())
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct TailnetStatus {
    pub name: String,
    #[serde(rename = "MagicDNSSuffix")]
    pub magic_dns_suffix: String,
    #[serde(rename = "MagicDNSEnabled")]
    pub magic_dns_enabled: bool,
}

/// One node in `Status` (`ipnstate.PeerStatus`).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct PeerStatus {
    /// Stable node ID, e.g. `nXXXXXCNTRL`.
    #[serde(rename = "ID")]
    pub id: String,
    pub public_key: String,
    /// The OS hostname the node reports.
    pub host_name: String,
    /// MagicDNS name with a trailing dot, e.g. `gaming-pc.tail1234.ts.net.`.
    #[serde(rename = "DNSName")]
    pub dns_name: String,
    /// `windows`, `macOS`, `iOS`, `linux`, `android`, ...
    #[serde(rename = "OS")]
    pub os: String,
    #[serde(rename = "UserID")]
    pub user_id: UserId,
    #[serde(rename = "TailscaleIPs")]
    pub tailscale_ips: Option<Vec<IpAddr>>,
    /// ACL tags. A tagged node is owned by the tailnet, not by a user.
    pub tags: Option<Vec<String>>,
    /// Current direct UDP endpoint (`ip:port`). Empty when not direct.
    pub cur_addr: String,
    /// Home DERP region code, e.g. `fra`. Used when there is no direct path.
    pub relay: String,
    /// Peer relay in use, if any (newer Tailscale versions).
    pub peer_relay: String,
    pub online: bool,
    /// Whether there has been recent traffic with this peer.
    pub active: bool,
    pub exit_node: bool,
    /// RFC 3339 time the control plane last saw the node.
    pub last_seen: String,
    /// The node is shared into this tailnet from another tailnet.
    pub sharee_node: bool,
    pub expired: bool,
}

/// `tailcfg.UserProfile`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct UserProfile {
    #[serde(rename = "ID")]
    pub id: UserId,
    /// e.g. `you@gmail.com`, or `tagged-devices` for tagged nodes.
    pub login_name: String,
    pub display_name: String,
}

/// Response of `GET /localapi/v0/whois?addr=ip:port`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct WhoIs {
    pub node: Option<Node>,
    pub user_profile: Option<UserProfile>,
}

/// The parts of `tailcfg.Node` Hopper reads.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Node {
    #[serde(rename = "ID")]
    pub id: i64,
    #[serde(rename = "StableID")]
    pub stable_id: String,
    /// FQDN with a trailing dot.
    pub name: String,
    /// Owner of the node.
    pub user: UserId,
    /// Set when the node was shared in by another user.
    pub sharer: UserId,
    /// CIDR prefixes, e.g. `100.101.102.103/32`.
    pub addresses: Option<Vec<String>>,
    pub tags: Option<Vec<String>>,
    pub hostinfo: Option<Hostinfo>,
    pub computed_name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Hostinfo {
    #[serde(rename = "OS")]
    pub os: String,
    pub hostname: String,
}
