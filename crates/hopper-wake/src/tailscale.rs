//! The little of Tailscale the relay needs, through the `tailscale` CLI:
//! `tailscale status --json` to find our own address and user, and
//! `tailscale whois --json` to identify each caller.
//!
//! The CLI is used instead of the LocalAPI socket so the same code works on Linux, macOS
//! and Windows without per-OS socket or token handling. Wake requests are rare, so one
//! process spawn per request costs nothing that matters.

use std::net::{IpAddr, SocketAddr};
use std::process::Command;

use serde::Deserialize;

/// Identifies who is on the other end of a tailnet connection.
pub trait Identify: Send + Sync {
    /// Returns the caller's Tailscale login name (e.g. `you@gmail.com`), or
    /// `tagged-devices` for a tagged node.
    fn whois(&self, peer: SocketAddr) -> Result<Caller, String>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    pub login: String,
    /// MagicDNS name of the calling machine, for logs.
    pub node: String,
}

/// True for addresses Tailscale hands out: 100.64.0.0/10 (CGNAT range) and
/// fd7a:115c:a1e0::/48.
pub fn is_tailscale_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            o[0] == 100 && (o[1] & 0xC0) == 64
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            s[0] == 0xfd7a && s[1] == 0x115c && s[2] == 0xa1e0
        }
    }
}

pub struct TailscaleCli {
    pub path: String,
}

/// What the relay needs to know about its own device.
#[derive(Debug, Clone)]
pub struct SelfInfo {
    pub ips: Vec<IpAddr>,
    pub login: Option<String>,
}

/// Where the `tailscale` CLI usually lives on macOS. launchd jobs get a bare PATH
/// (`/usr/bin:/bin:/usr/sbin:/sbin`), so a plain `tailscale` is rarely found there.
const MACOS_CLI_PATHS: &[&str] = &[
    "/usr/local/bin/tailscale",    // "Install CLI" from the Tailscale app
    "/opt/homebrew/bin/tailscale", // Homebrew on Apple silicon
    "/Applications/Tailscale.app/Contents/MacOS/Tailscale", // inside the app itself
];

impl TailscaleCli {
    /// Uses `path` as given, except that the default `tailscale` is looked up in the usual
    /// macOS install locations first.
    pub fn new(path: &str) -> Self {
        if path == "tailscale"
            && cfg!(target_os = "macos")
            && let Some(found) = MACOS_CLI_PATHS
                .iter()
                .find(|p| std::path::Path::new(p).exists())
        {
            return TailscaleCli {
                path: found.to_string(),
            };
        }
        TailscaleCli {
            path: path.to_string(),
        }
    }

    fn run(&self, args: &[&str]) -> Result<Vec<u8>, String> {
        let mut cmd = Command::new(&self.path);
        cmd.args(args);
        // The CLI inside Tailscale.app decides it was opened from Finder, and tries to start the
        // GUI instead of answering, when SHLVL is unset (as under launchd). Say we're a shell.
        if std::env::var_os("SHLVL").is_none() {
            cmd.env("SHLVL", "1");
        }
        let out = cmd
            .output()
            .map_err(|e| format!("running `{} {}`: {e}", self.path, args.join(" ")))?;
        if !out.status.success() {
            return Err(format!(
                "`{} {}` failed: {}",
                self.path,
                args.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(out.stdout)
    }

    pub fn self_info(&self) -> Result<SelfInfo, String> {
        let out = self.run(&["status", "--json"])?;
        parse_status(&out)
    }
}

impl Identify for TailscaleCli {
    fn whois(&self, peer: SocketAddr) -> Result<Caller, String> {
        // `peer` comes from accept(), so its Display form is a plain IP:port.
        let out = self.run(&["whois", "--json", &peer.to_string()])?;
        parse_whois(&out)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    #[serde(rename = "Self")]
    self_: Option<StatusSelf>,
    #[serde(default)]
    user: std::collections::HashMap<String, UserProfile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct StatusSelf {
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Vec<IpAddr>,
    #[serde(rename = "UserID", default)]
    user_id: Option<u64>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct UserProfile {
    #[serde(default)]
    login_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WhoIs {
    node: Option<WhoIsNode>,
    user_profile: Option<UserProfile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct WhoIsNode {
    #[serde(default)]
    name: String,
}

pub fn parse_status(json: &[u8]) -> Result<SelfInfo, String> {
    let st: Status = serde_json::from_slice(json).map_err(|e| format!("tailscale status: {e}"))?;
    let me = st
        .self_
        .ok_or("tailscale status has no Self; is Tailscale logged in?")?;
    let login = me
        .user_id
        .and_then(|id| st.user.get(&id.to_string()))
        .map(|u| u.login_name.clone())
        .filter(|l| !l.is_empty());
    Ok(SelfInfo {
        ips: me.tailscale_ips,
        login,
    })
}

pub fn parse_whois(json: &[u8]) -> Result<Caller, String> {
    let w: WhoIs = serde_json::from_slice(json).map_err(|e| format!("tailscale whois: {e}"))?;
    let login = w
        .user_profile
        .map(|u| u.login_name)
        .filter(|l| !l.is_empty())
        .ok_or("whois returned no user")?;
    let node = w
        .node
        .map(|n| n.name.trim_end_matches('.').to_string())
        .unwrap_or_default();
    Ok(Caller { login, node })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tailscale_ranges() {
        for ip in [
            "100.64.0.1",
            "100.101.102.103",
            "100.127.255.254",
            "fd7a:115c:a1e0::1",
        ] {
            assert!(is_tailscale_ip(ip.parse().unwrap()), "{ip}");
        }
        for ip in [
            "100.63.255.255",
            "100.128.0.1",
            "192.168.1.5",
            "0.0.0.0",
            "::",
            "fd7a:115c:a1e1::1",
        ] {
            assert!(!is_tailscale_ip(ip.parse().unwrap()), "{ip}");
        }
    }

    #[test]
    fn parses_status() {
        let json = br#"{
            "Version": "1.90.0",
            "Self": {"ID": "n1", "TailscaleIPs": ["100.101.102.103", "fd7a:115c:a1e0::abcd"], "UserID": 42},
            "User": {"42": {"ID": 42, "LoginName": "me@example.com", "DisplayName": "Me"}}
        }"#;
        let s = parse_status(json).unwrap();
        assert_eq!(s.ips[0], "100.101.102.103".parse::<IpAddr>().unwrap());
        assert_eq!(s.login.as_deref(), Some("me@example.com"));
    }

    #[test]
    fn parses_whois() {
        let json = br#"{
            "Node": {"ID": 7, "Name": "macbook-air.tail1234.ts.net.", "Addresses": ["100.70.1.2/32"]},
            "UserProfile": {"ID": 42, "LoginName": "me@example.com", "DisplayName": "Me"},
            "CapMap": {}
        }"#;
        let c = parse_whois(json).unwrap();
        assert_eq!(c.login, "me@example.com");
        assert_eq!(c.node, "macbook-air.tail1234.ts.net");
        assert!(parse_whois(b"{}").is_err());
    }
}
