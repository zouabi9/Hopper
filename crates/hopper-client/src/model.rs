//! Pure presentation logic for the client UI: labels, filtering and wake
//! matching. Kept free of egui so it can be unit tested.

use std::collections::BTreeMap;

use hopper_tailscale::{Device, OsKind, Path};
use hopper_wake::protocol::HostInfo;

/// How good the network path to a device is, for colouring the path badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathQuality {
    /// Direct WireGuard path: best latency.
    Direct,
    /// Through a relay: works, but adds latency.
    Relayed,
    /// No recent traffic, so Tailscale hasn't chosen a path yet.
    Unknown,
}

pub fn os_label(os: OsKind) -> &'static str {
    match os {
        OsKind::Windows => "Windows",
        OsKind::MacOs => "macOS",
        OsKind::Ios => "iOS",
        OsKind::Linux => "Linux",
        OsKind::Android => "Android",
        OsKind::Other => "Other",
    }
}

/// A short label for the path badge plus a longer tooltip.
pub fn path_label(path: &Path) -> (PathQuality, String, String) {
    match path {
        Path::Direct(addr) => (
            PathQuality::Direct,
            "Direct".into(),
            format!("Direct WireGuard path to {addr}"),
        ),
        Path::PeerRelay(relay) => (
            PathQuality::Relayed,
            "Peer relay".into(),
            format!("Through the Tailscale peer relay {relay}; adds some latency"),
        ),
        Path::Derp(region) => (
            PathQuality::Relayed,
            format!("Relay ({region})"),
            format!("Through the Tailscale DERP relay in {region}; adds latency"),
        ),
        Path::Idle => (
            PathQuality::Unknown,
            "Idle".into(),
            "No recent traffic, so Tailscale hasn't picked a path yet. It will on connect.".into(),
        ),
    }
}

/// The devices shown on the dashboard.
///
/// By default that is the user's own machines that can run a Hopper host,
/// excluding this one. With `show_all`, every tailnet device is listed.
pub fn visible_devices(devices: &[Device], show_all: bool) -> Vec<Device> {
    devices
        .iter()
        .filter(|d| show_all || (!d.is_self && d.owned_by_me && d.os.can_host()))
        .cloned()
        .collect()
}

/// The name to send to the wake relay for `device`, if it can be woken.
///
/// An explicit mapping in settings (keyed by stable node ID) wins. Otherwise a
/// relay host whose name matches the device's tailnet name or OS hostname
/// (case-insensitively) is used.
pub fn wake_name(
    device: &Device,
    relay_hosts: &[HostInfo],
    overrides: &BTreeMap<String, String>,
) -> Option<String> {
    if let Some(name) = overrides.get(&device.stable_id).filter(|n| !n.is_empty()) {
        return Some(name.clone());
    }
    relay_hosts
        .iter()
        .find(|h| h.name.eq_ignore_ascii_case(&device.name))
        .map(|h| h.name.clone())
}

/// What the Connect button can do for a device right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Connectable {
    Yes,
    No(&'static str),
}

pub fn connectable(device: &Device) -> Connectable {
    if device.is_self {
        Connectable::No("This is the machine you're on")
    } else if !device.os.can_host() {
        Connectable::No("Hopper has no host for this OS yet")
    } else if !device.owned_by_me {
        Connectable::No("Not one of your machines")
    } else if !device.online {
        Connectable::No("Offline. Wake it first.")
    } else {
        Connectable::Yes
    }
}

/// `host[:port]` with the relay's default port filled in.
pub fn relay_target(relay: &str) -> String {
    let relay = relay.trim();
    let has_port = match relay.rsplit_once(':') {
        // `[v6]:port` or `name:port`; a bare IPv6 address has several colons.
        Some((h, p)) => p.parse::<u16>().is_ok() && (h.ends_with(']') || !h.contains(':')),
        None => false,
    };
    if has_port {
        relay.to_string()
    } else if relay.contains(':') && !relay.starts_with('[') {
        format!("[{relay}]:{}", hopper_wake::DEFAULT_PORT)
    } else {
        format!("{relay}:{}", hopper_wake::DEFAULT_PORT)
    }
}

/// "3 hours ago"-style text for an RFC 3339 timestamp, relative to `now_unix`.
/// Falls back to the raw date if it can't be parsed.
pub fn ago(rfc3339: &str, now_unix: i64) -> String {
    let Some(t) = parse_rfc3339(rfc3339) else {
        return rfc3339.split('T').next().unwrap_or(rfc3339).to_string();
    };
    let secs = (now_unix - t).max(0);
    match secs {
        0..60 => "just now".into(),
        60..3600 => plural(secs / 60, "minute"),
        3600..86_400 => plural(secs / 3600, "hour"),
        _ => plural(secs / 86_400, "day"),
    }
}

fn plural(n: i64, unit: &str) -> String {
    if n == 1 {
        format!("1 {unit} ago")
    } else {
        format!("{n} {unit}s ago")
    }
}

/// Parses `YYYY-MM-DDTHH:MM:SS[.frac](Z|±HH:MM)` to Unix seconds.
fn parse_rfc3339(s: &str) -> Option<i64> {
    let (date, rest) = s.split_once('T')?;
    let mut d = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let time = rest.get(..8)?;
    let mut t = time.splitn(3, ':').map(|p| p.parse::<i64>().ok());
    let (hh, mm, ss) = (t.next()??, t.next()??, t.next()??);
    let tz = rest[8..].trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match tz {
        "Z" | "z" => 0,
        _ => {
            let sign = match tz.get(..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            let (oh, om) = tz.get(1..)?.split_once(':')?;
            sign * (oh.parse::<i64>().ok()? * 3600 + om.parse::<i64>().ok()? * 60)
        }
    };
    Some(days_from_civil(y, m, day) * 86_400 + hh * 3600 + mm * 60 + ss - offset)
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(name: &str, os: OsKind) -> Device {
        Device {
            stable_id: format!("n-{name}"),
            name: name.into(),
            dns_name: format!("{name}.tail1234.ts.net"),
            os,
            os_raw: os_label(os).into(),
            ips: vec!["100.64.0.1".parse().unwrap()],
            online: true,
            path: Path::Idle,
            is_self: false,
            owned_by_me: true,
            owner_login: None,
            last_seen: None,
        }
    }

    fn host(name: &str) -> HostInfo {
        HostInfo {
            name: name.into(),
            mac: "aa:bb:cc:dd:ee:ff".into(),
            note: None,
        }
    }

    #[test]
    fn default_view_shows_only_my_hostable_machines() {
        let mut me = dev("macbook-air", OsKind::MacOs);
        me.is_self = true;
        let mut shared = dev("friend-pc", OsKind::Windows);
        shared.owned_by_me = false;
        let all = vec![
            me,
            dev("gaming-pc", OsKind::Windows),
            dev("iphone", OsKind::Ios),
            shared,
        ];
        let names: Vec<_> = visible_devices(&all, false)
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(names, ["gaming-pc"]);
        assert_eq!(visible_devices(&all, true).len(), 4);
    }

    #[test]
    fn wake_name_prefers_override_then_name_match() {
        let pc = dev("gaming-pc", OsKind::Windows);
        let hosts = [host("Gaming-PC"), host("pc")];
        let mut overrides = BTreeMap::new();
        assert_eq!(wake_name(&pc, &hosts, &overrides).as_deref(), Some("Gaming-PC"));
        overrides.insert(pc.stable_id.clone(), "pc".to_string());
        assert_eq!(wake_name(&pc, &hosts, &overrides).as_deref(), Some("pc"));
        assert_eq!(wake_name(&dev("mini", OsKind::MacOs), &hosts, &BTreeMap::new()), None);
    }

    #[test]
    fn connectable_rules() {
        let mut pc = dev("gaming-pc", OsKind::Windows);
        assert_eq!(connectable(&pc), Connectable::Yes);
        pc.online = false;
        assert!(matches!(connectable(&pc), Connectable::No(_)));
        assert!(matches!(connectable(&dev("phone", OsKind::Ios)), Connectable::No(_)));
    }

    #[test]
    fn relay_target_adds_default_port() {
        assert_eq!(relay_target("mac-mini"), "mac-mini:9009");
        assert_eq!(relay_target(" 100.64.0.5:1234 "), "100.64.0.5:1234");
        assert_eq!(relay_target("fd7a:115c:a1e0::1"), "[fd7a:115c:a1e0::1]:9009");
        assert_eq!(relay_target("[fd7a::1]:80"), "[fd7a::1]:80");
    }

    #[test]
    fn path_labels() {
        assert_eq!(path_label(&Path::Direct("1.2.3.4:41641".into())).0, PathQuality::Direct);
        assert_eq!(path_label(&Path::Derp("fra".into())).1, "Relay (fra)");
    }

    #[test]
    fn ago_formats() {
        let t = parse_rfc3339("2026-12-08T20:00:00Z").unwrap();
        assert_eq!(t, 1_796_760_000);
        assert_eq!(ago("2026-12-08T20:00:00Z", t + 30), "just now");
        assert_eq!(ago("2026-12-08T20:00:00.123456Z", t + 3 * 3600), "3 hours ago");
        assert_eq!(ago("2026-12-08T21:00:00+01:00", t + 86_400), "1 day ago");
        assert_eq!(ago("garbage", t), "garbage");
    }
}
