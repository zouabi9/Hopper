//! Sample tailnet for `hopper --demo`, so the UI can be tried and
//! screenshotted without Tailscale or a wake relay.

use hopper_tailscale::Status;
use hopper_wake::protocol::HostInfo;

const STATUS: &str = r#"{
  "Version": "1.92.0", "BackendState": "Running",
  "TailscaleIPs": ["100.101.0.2"],
  "MagicDNSSuffix": "tail1234.ts.net",
  "CurrentTailnet": {"Name": "you@example.com", "MagicDNSSuffix": "tail1234.ts.net", "MagicDNSEnabled": true},
  "Self": {"ID": "nAIR", "HostName": "MacBook-Air", "DNSName": "macbook-air.tail1234.ts.net.", "OS": "macOS",
           "UserID": 1, "TailscaleIPs": ["100.101.0.2"], "Online": true},
  "Peer": {
    "k1": {"ID": "nPC", "HostName": "DESKTOP-PC", "DNSName": "gaming-pc.tail1234.ts.net.", "OS": "windows",
           "UserID": 1, "TailscaleIPs": ["100.101.0.3"], "Online": false, "LastSeen": "2026-12-08T09:12:00Z"},
    "k2": {"ID": "nMINI", "HostName": "Mac-mini", "DNSName": "mac-mini.tail1234.ts.net.", "OS": "macOS",
           "UserID": 1, "TailscaleIPs": ["100.101.0.4"], "Online": true, "Active": true,
           "CurAddr": "192.168.1.20:41641"},
    "k3": {"ID": "nPHONE", "HostName": "iPhone", "DNSName": "iphone-17.tail1234.ts.net.", "OS": "iOS",
           "UserID": 1, "TailscaleIPs": ["100.101.0.5"], "Online": true, "Active": true, "Relay": "fra"}
  },
  "User": {"1": {"ID": 1, "LoginName": "you@example.com", "DisplayName": "You"}}
}"#;

/// The sample tailnet. Once `pc_awake`, the gaming PC shows up online, as if
/// the wake packet worked.
pub fn status(pc_awake: bool) -> Status {
    let mut status: Status = serde_json::from_str(STATUS).expect("demo status is valid");
    if pc_awake && let Some(pc) = status.peer.as_mut().and_then(|p| p.get_mut("k1")) {
        pc.online = true;
        pc.active = true;
        pc.cur_addr = "192.168.1.10:41641".into();
    }
    status
}

pub fn relay_hosts() -> Vec<HostInfo> {
    vec![HostInfo {
        name: "gaming-pc".into(),
        mac: "a8:a1:59:00:00:01".into(),
        note: Some("sleep and shutdown".into()),
    }]
}
