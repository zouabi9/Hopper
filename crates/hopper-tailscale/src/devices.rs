//! The tailnet device list the Hopper client shows.

use std::net::{IpAddr, Ipv4Addr};

use crate::types::{PeerStatus, Status, UserId};

/// How traffic to a device currently flows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Path {
    /// Direct WireGuard path to this UDP endpoint (`ip:port`).
    Direct(String),
    /// Through a Tailscale peer relay.
    PeerRelay(String),
    /// Through a DERP relay in this region (e.g. `fra`). Adds latency.
    Derp(String),
    /// No recent traffic, so Tailscale hasn't picked a path yet.
    Idle,
}

/// Coarse OS family, for icons and for which hosts Hopper supports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OsKind {
    Windows,
    MacOs,
    Ios,
    Linux,
    Android,
    Other,
}

impl OsKind {
    pub fn from_tailscale(os: &str) -> OsKind {
        match os.to_ascii_lowercase().as_str() {
            "windows" => OsKind::Windows,
            "macos" | "darwin" => OsKind::MacOs,
            "ios" | "tvos" => OsKind::Ios,
            "linux" => OsKind::Linux,
            "android" => OsKind::Android,
            _ => OsKind::Other,
        }
    }

    /// Whether Hopper ships a host for this OS (Windows and macOS in the MVP).
    pub fn can_host(self) -> bool {
        matches!(self, OsKind::Windows | OsKind::MacOs)
    }
}

/// One machine on the tailnet, as Hopper presents it.
#[derive(Debug, Clone)]
pub struct Device {
    /// Stable node ID; use this as the key when storing per-device settings.
    pub stable_id: String,
    /// Short name, e.g. `gaming-pc`.
    pub name: String,
    /// MagicDNS name without the trailing dot, e.g. `gaming-pc.tail1234.ts.net`.
    pub dns_name: String,
    pub os: OsKind,
    /// The OS string Tailscale reports.
    pub os_raw: String,
    pub ips: Vec<IpAddr>,
    pub online: bool,
    pub path: Path,
    /// This is the machine we're running on.
    pub is_self: bool,
    /// Owned by the same Tailscale user as this machine (not tagged, not shared in).
    pub owned_by_me: bool,
    pub owner_login: Option<String>,
    pub last_seen: Option<String>,
}

impl Device {
    /// The address to connect to: the first IPv4 address, else the first IP.
    pub fn connect_ip(&self) -> Option<IpAddr> {
        self.ips
            .iter()
            .find(|ip| ip.is_ipv4())
            .or(self.ips.first())
            .copied()
    }
}

/// Builds the device list from a status response, sorted with this machine
/// first, then online devices, then by name.
pub fn devices(status: &Status) -> Vec<Device> {
    let me = status.self_.as_ref().map(|s| s.user_id);
    let mut out: Vec<Device> = status
        .self_
        .iter()
        .map(|s| device(status, s, me, true))
        .chain(
            status
                .peer
                .iter()
                .flatten()
                .map(|(_, p)| device(status, p, me, false)),
        )
        .collect();
    out.sort_by(|a, b| {
        b.is_self
            .cmp(&a.is_self)
            .then(b.online.cmp(&a.online))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    out
}

/// Devices a Hopper client can offer to connect to: the user's own machines
/// that can run a host, excluding this machine.
pub fn host_candidates(status: &Status) -> Vec<Device> {
    devices(status)
        .into_iter()
        .filter(|d| !d.is_self && d.owned_by_me && d.os.can_host())
        .collect()
}

/// This machine's Tailscale IPv4 address: the only address a Hopper host
/// should listen on.
pub fn self_ipv4(status: &Status) -> Option<Ipv4Addr> {
    let ips = status
        .self_
        .as_ref()
        .and_then(|s| s.tailscale_ips.as_ref())
        .or(status.tailscale_ips.as_ref())?;
    ips.iter().find_map(|ip| match ip {
        IpAddr::V4(v4) => Some(*v4),
        IpAddr::V6(_) => None,
    })
}

fn device(status: &Status, p: &PeerStatus, me: Option<UserId>, is_self: bool) -> Device {
    let dns_name = p.dns_name.trim_end_matches('.').to_string();
    let name = dns_name
        .split('.')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(&p.host_name)
        .to_string();
    let tagged = p.tags.as_ref().is_some_and(|t| !t.is_empty());
    let owned_by_me = !tagged && !p.sharee_node && me == Some(p.user_id);
    Device {
        stable_id: p.id.clone(),
        name,
        dns_name,
        os: OsKind::from_tailscale(&p.os),
        os_raw: p.os.clone(),
        ips: p.tailscale_ips.clone().unwrap_or_default(),
        online: is_self || p.online,
        path: path(p),
        is_self,
        owned_by_me,
        owner_login: status.user_profile(p.user_id).map(|u| u.login_name.clone()),
        last_seen: (!p.last_seen.is_empty() && !p.last_seen.starts_with("0001-"))
            .then(|| p.last_seen.clone()),
    }
}

fn path(p: &PeerStatus) -> Path {
    if !p.cur_addr.is_empty() {
        Path::Direct(p.cur_addr.clone())
    } else if !p.peer_relay.is_empty() {
        Path::PeerRelay(p.peer_relay.clone())
    } else if p.active && !p.relay.is_empty() {
        Path::Derp(p.relay.clone())
    } else {
        Path::Idle
    }
}
