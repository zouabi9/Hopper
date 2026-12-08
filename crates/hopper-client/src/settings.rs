//! Client settings, stored as JSON in the OS config directory
//! (`~/Library/Application Support/dev.hopper.Hopper/client.json` on macOS,
//! `%APPDATA%\hopper\Hopper\config\client.json` on Windows).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Wake relay: MagicDNS name or Tailscale IP, optional `:port`. Empty = no relay.
    pub wake_relay: String,
    /// How often to refresh the device list, in seconds.
    pub refresh_secs: u64,
    /// List every tailnet device, not just your own machines that can host.
    pub show_all_devices: bool,
    /// Relay host name per device, keyed by Tailscale stable node ID. Devices
    /// not listed are matched to a relay host with the same name.
    pub wake_names: BTreeMap<String, String>,
    pub theme: Theme,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            wake_relay: String::new(),
            refresh_secs: 5,
            show_all_devices: false,
            wake_names: BTreeMap::new(),
            theme: Theme::System,
        }
    }
}

impl Settings {
    pub fn default_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("dev", "hopper", "Hopper")
            .map(|d| d.config_dir().join("client.json"))
    }

    /// Loads settings, falling back to defaults if the file is missing or bad.
    pub fn load(path: &Path) -> Settings {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(tmp, path)
    }

    pub fn refresh_interval(&self) -> std::time::Duration {
        std::time::Duration::from_secs(self.refresh_secs.clamp(2, 300))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tolerant_load() {
        let dir = std::env::temp_dir().join(format!("hopper-settings-{}", std::process::id()));
        let path = dir.join("client.json");
        let mut s = Settings {
            wake_relay: "mac-mini".into(),
            ..Settings::default()
        };
        s.wake_names.insert("nABC".into(), "pc".into());
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), s);

        // Unknown and missing fields don't lose the rest.
        std::fs::write(&path, r#"{"wake_relay":"x","future":1}"#).unwrap();
        let loaded = Settings::load(&path);
        assert_eq!(loaded.wake_relay, "x");
        assert_eq!(loaded.refresh_secs, 5);

        std::fs::write(&path, "not json").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
