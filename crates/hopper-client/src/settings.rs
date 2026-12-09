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

/// Largest stream the client asks hosts for. Hosts scale down to fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamSize {
    #[default]
    #[serde(rename = "1080p")]
    P1080,
    #[serde(rename = "1440p")]
    P1440,
    /// The host's full resolution.
    Native,
}

impl StreamSize {
    /// (max width, max height); 0 = no limit.
    pub fn limits(self) -> (u32, u32) {
        match self {
            StreamSize::P1080 => (1920, 1080),
            StreamSize::P1440 => (2560, 1440),
            StreamSize::Native => (0, 0),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            StreamSize::P1080 => "1080p",
            StreamSize::P1440 => "1440p",
            StreamSize::Native => "Native",
        }
    }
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
    /// Largest stream to ask for.
    pub stream_size: StreamSize,
    /// Highest frame rate to ask for.
    pub max_fps: u32,
    /// Show the stats overlay when a session starts.
    pub show_stats: bool,
    /// Host this machine in the background so your other machines can
    /// connect to it.
    pub host_enabled: bool,
    /// While hosting, closing the window minimizes it instead of quitting.
    pub keep_hosting_when_closed: bool,
    /// Command on a Mac acts as Ctrl on a PC host, and the reverse.
    pub swap_cmd_ctrl: bool,
    /// Sync copied text with the host during a session.
    pub share_clipboard: bool,
    /// Play the host's sound.
    pub audio: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            wake_relay: String::new(),
            refresh_secs: 5,
            show_all_devices: false,
            wake_names: BTreeMap::new(),
            theme: Theme::System,
            stream_size: StreamSize::P1080,
            max_fps: 60,
            show_stats: true,
            host_enabled: false,
            keep_hosting_when_closed: true,
            swap_cmd_ctrl: true,
            share_clipboard: true,
            audio: true,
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
