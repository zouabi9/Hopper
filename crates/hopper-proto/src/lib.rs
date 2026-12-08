//! Messages exchanged between the Hopper host and client.
//!
//! Media (video, audio) travels on unreliable QUIC datagrams; everything here
//! that must arrive (input, clipboard, control) travels on reliable streams.
//! The encoding (e.g. postcard) is chosen in M1; these types are the contract.

use serde::{Deserialize, Serialize};

/// Bumped whenever a message changes shape.
pub const PROTOCOL_VERSION: u16 = 1;

/// Video codecs Hopper can negotiate. Every machine in the current setup
/// (RTX 3080, M2, Mac mini) encodes or decodes both in hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    H264,
    Hevc,
}

/// First message on the control stream, sent by the client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol_version: u16,
    pub client_name: String,
    pub codecs: Vec<Codec>,
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
}

/// Host's answer to [`Hello`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Welcome {
    pub protocol_version: u16,
    pub host_name: String,
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

/// Control messages on the reliable stream, client -> host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum ClientMessage {
    Hello(Hello),
    /// Ask for a keyframe after packet loss.
    RequestKeyframe,
    /// Target bitrate in bits per second, from the client's loss/RTT estimate.
    SetBitrate(u32),
    Input(InputEvent),
    Clipboard(String),
}

/// Control messages on the reliable stream, host -> client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum HostMessage {
    Welcome(Welcome),
    Clipboard(String),
    Bye { reason: String },
}

/// Keyboard and mouse events. Keys are sent as USB HID usage codes so they
/// are layout independent; the host maps them to its OS's scancodes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    Key { hid_usage: u16, down: bool },
    /// Absolute position, normalized to 0.0..=1.0 of the streamed display.
    MouseMove { x: f32, y: f32 },
    /// Relative motion, used when the cursor is locked.
    MouseDelta { dx: i32, dy: i32 },
    MouseButton { button: MouseButton, down: bool },
    /// Scroll in lines (positive = up / right).
    Scroll { dx: f32, dy: f32 },
    /// Release every key and button the host thinks is held.
    ReleaseAll,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// Header in front of each video datagram. A frame larger than one datagram
/// (Tailscale MTU is 1280) is split into `fragment_count` pieces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct VideoFragmentHeader {
    pub frame_id: u32,
    pub fragment_index: u16,
    pub fragment_count: u16,
    pub keyframe: bool,
    /// Host capture time in microseconds, for latency measurement.
    pub capture_time_us: u64,
}
