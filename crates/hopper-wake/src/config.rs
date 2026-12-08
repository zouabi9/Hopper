//! Relay configuration file (TOML).

use std::collections::HashSet;
use std::net::Ipv4Addr;
use std::path::Path;

use serde::Deserialize;

use crate::wol::{MacAddr, WakeTarget};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Address to listen on. Leave unset to use this device's own Tailscale IPv4 address.
    /// Must be a Tailscale address (100.64.0.0/10 or fd7a:115c:a1e0::/48).
    #[serde(default)]
    pub listen: Option<std::net::IpAddr>,

    #[serde(default = "default_port")]
    pub port: u16,

    /// Tailscale login names (e.g. `you@gmail.com`) allowed to send wake requests.
    /// Leave empty to allow only the user this relay device is logged in as.
    #[serde(default)]
    pub allowed_users: Vec<String>,

    /// Path to the `tailscale` CLI, used for `status` and `whois`.
    #[serde(default = "default_tailscale")]
    pub tailscale: String,

    /// Defaults for every host; each host can override them.
    #[serde(default = "default_broadcast")]
    pub broadcast: Ipv4Addr,
    #[serde(default = "default_wol_port")]
    pub wol_port: u16,
    /// Local LAN address to send magic packets from, for devices with several interfaces.
    #[serde(default)]
    pub source: Option<Ipv4Addr>,

    #[serde(default, rename = "hosts")]
    pub hosts: Vec<Host>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    /// Name used in wake requests, e.g. `pc` or `mac-mini`. Matched case-insensitively.
    pub name: String,
    pub mac: String,
    #[serde(default)]
    pub broadcast: Option<Ipv4Addr>,
    #[serde(default)]
    pub wol_port: Option<u16>,
    /// Free-form note shown in `hopper-wake list`, e.g. "sleep only".
    #[serde(default)]
    pub note: Option<String>,
}

fn default_port() -> u16 {
    crate::DEFAULT_PORT
}
fn default_tailscale() -> String {
    "tailscale".into()
}
fn default_broadcast() -> Ipv4Addr {
    Ipv4Addr::BROADCAST
}
fn default_wol_port() -> u16 {
    9
}

/// A host resolved from the config, ready to wake.
#[derive(Clone, Debug)]
pub struct ResolvedHost {
    pub name: String,
    pub note: Option<String>,
    pub target: WakeTarget,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("reading {}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        cfg.resolve_hosts()?;
        Ok(cfg)
    }

    /// Validates and resolves every `[[hosts]]` entry.
    pub fn resolve_hosts(&self) -> Result<Vec<ResolvedHost>, String> {
        if self.hosts.is_empty() {
            return Err("no [[hosts]] configured".into());
        }
        let mut seen = HashSet::new();
        self.hosts
            .iter()
            .map(|h| {
                let name = h.name.trim().to_ascii_lowercase();
                if name.is_empty()
                    || !name
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
                {
                    return Err(format!(
                        "host name {:?} must be letters, digits, '-', '_' or '.'",
                        h.name
                    ));
                }
                if !seen.insert(name.clone()) {
                    return Err(format!("host {name:?} is listed twice"));
                }
                let mac: MacAddr = h.mac.parse().map_err(|e| format!("host {name:?}: {e}"))?;
                Ok(ResolvedHost {
                    name,
                    note: h.note.clone(),
                    target: WakeTarget {
                        mac,
                        broadcast: h.broadcast.unwrap_or(self.broadcast),
                        port: h.wol_port.unwrap_or(self.wol_port),
                        source: self.source,
                    },
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../contrib/relay.example.toml");

    #[test]
    fn example_config_parses() {
        let cfg = Config::parse(EXAMPLE).unwrap();
        let hosts = cfg.resolve_hosts().unwrap();
        assert_eq!(hosts[0].name, "pc");
        assert_eq!(cfg.port, crate::DEFAULT_PORT);
    }

    #[test]
    fn host_overrides_and_defaults() {
        let cfg = Config::parse(
            r#"
            broadcast = "192.168.1.255"
            [[hosts]]
            name = "PC"
            mac = "aa-bb-cc-dd-ee-ff"
            [[hosts]]
            name = "mac-mini"
            mac = "11:22:33:44:55:66"
            broadcast = "10.0.0.255"
            wol_port = 7
            "#,
        )
        .unwrap();
        let h = cfg.resolve_hosts().unwrap();
        assert_eq!(h[0].name, "pc");
        assert_eq!(h[0].target.broadcast, Ipv4Addr::new(192, 168, 1, 255));
        assert_eq!(h[0].target.port, 9);
        assert_eq!(h[1].target.broadcast, Ipv4Addr::new(10, 0, 0, 255));
        assert_eq!(h[1].target.port, 7);
    }

    #[test]
    fn rejects_bad_configs() {
        assert!(Config::parse("").is_err(), "no hosts");
        assert!(Config::parse("[[hosts]]\nname = \"pc\"\nmac = \"nope\"").is_err());
        assert!(Config::parse("[[hosts]]\nname = \"pc\"\nmac = \"aabbccddeeff\"\n[[hosts]]\nname = \"PC\"\nmac = \"aabbccddeeff\"").is_err());
        assert!(Config::parse("[[hosts]]\nname = \"p c\"\nmac = \"aabbccddeeff\"").is_err());
        assert!(
            Config::parse("typo = 1\n[[hosts]]\nname = \"pc\"\nmac = \"aabbccddeeff\"").is_err()
        );
    }
}
