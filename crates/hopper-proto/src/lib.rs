//! Messages exchanged between the Hopper host and client.
//!
//! Media (video, audio) travels on unreliable QUIC datagrams; everything here
//! that must arrive (input, clipboard, control) travels on reliable streams.
//! Control messages are postcard-encoded with a 4-byte length prefix (see
//! `hopper-stream`); video datagrams carry a fixed [`VideoFragmentHeader`].

use serde::{Deserialize, Serialize};

pub mod annexb;
pub mod hid;

/// Bumped whenever a message changes shape.
pub const PROTOCOL_VERSION: u16 = 3;

/// QUIC ALPN identifier; changes with [`PROTOCOL_VERSION`].
pub const ALPN: &[u8] = b"hopper/3";

/// UDP port the host listens on (on its Tailscale address).
pub const DEFAULT_PORT: u16 = 9010;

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
    /// Send the host's sound (Opus, see [`AudioPacketHeader`]).
    pub audio: bool,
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
    /// Human-readable encoder, e.g. "NVIDIA H.264 Encoder MFT (hardware)".
    pub encoder: String,
    /// Audio is coming: Opus, 48 kHz stereo, 10 ms packets. `None` if the
    /// client didn't ask or the host can't capture sound.
    pub audio: Option<String>,
}

/// First byte of every datagram: what it carries.
pub mod datagram {
    pub const VIDEO: u8 = 0;
    pub const AUDIO: u8 = 1;
}

/// Header of an audio datagram; one Opus packet follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioPacketHeader {
    /// Counts up by one per packet, so the client can tell loss from silence.
    pub seq: u32,
    /// Host clock (microseconds) when the sound was captured.
    pub capture_time_us: u64,
}

impl AudioPacketHeader {
    /// Including the [`datagram::AUDIO`] kind byte.
    pub const LEN: usize = 13;

    pub fn write(&self, out: &mut [u8; Self::LEN]) {
        out[0] = datagram::AUDIO;
        out[1..5].copy_from_slice(&self.seq.to_le_bytes());
        out[5..13].copy_from_slice(&self.capture_time_us.to_le_bytes());
    }

    pub fn read(datagram: &[u8]) -> Option<(Self, &[u8])> {
        let (h, payload) = datagram.split_at_checked(Self::LEN)?;
        (h[0] == datagram::AUDIO).then_some(())?;
        Some((
            Self {
                seq: u32::from_le_bytes(h[1..5].try_into().ok()?),
                capture_time_us: u64::from_le_bytes(h[5..13].try_into().ok()?),
            },
            payload,
        ))
    }
}

/// Once-a-second numbers from the host, for the stats overlay.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct HostStats {
    /// Frames sent in the last second.
    pub fps: f32,
    /// Video bits sent in the last second.
    pub bitrate_bps: u32,
    /// Average time from capture to encoded frame, in milliseconds.
    pub encode_ms: f32,
    /// Keyframes sent in the last second.
    pub keyframes: u32,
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
    /// Clock sync: the host answers with [`HostMessage::Pong`].
    Ping {
        client_time_us: u64,
    },
}

/// Control messages on the reliable stream, host -> client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum HostMessage {
    Welcome(Welcome),
    Clipboard(String),
    Bye {
        reason: String,
    },
    Pong {
        client_time_us: u64,
        host_time_us: u64,
    },
    Stats(HostStats),
}

/// Keyboard and mouse events. Keys are sent as USB HID usage codes so they
/// are layout independent; the host maps them to its OS's scancodes.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum InputEvent {
    Key {
        hid_usage: u16,
        down: bool,
    },
    /// Absolute position, normalized to 0.0..=1.0 of the streamed display.
    MouseMove {
        x: f32,
        y: f32,
    },
    /// Relative motion, used when the cursor is locked.
    MouseDelta {
        dx: i32,
        dy: i32,
    },
    MouseButton {
        button: MouseButton,
        down: bool,
    },
    /// Scroll in lines (positive = up / right).
    Scroll {
        dx: f32,
        dy: f32,
    },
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
/// (Tailscale MTU is 1280) is split into `fragment_count` pieces, all the
/// same size except the last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoFragmentHeader {
    pub frame_id: u32,
    pub fragment_index: u16,
    pub fragment_count: u16,
    pub keyframe: bool,
    /// Host clock (microseconds) when the frame was captured, for latency.
    pub capture_time_us: u64,
}

impl VideoFragmentHeader {
    /// Encoded size, including the [`datagram::VIDEO`] kind byte: fixed, so
    /// the payload per datagram is easy to compute.
    pub const LEN: usize = 18;

    pub fn write(&self, out: &mut [u8; Self::LEN]) {
        out[0] = datagram::VIDEO;
        out[1..5].copy_from_slice(&self.frame_id.to_le_bytes());
        out[5..7].copy_from_slice(&self.fragment_index.to_le_bytes());
        out[7..9].copy_from_slice(&self.fragment_count.to_le_bytes());
        out[9] = self.keyframe as u8;
        out[10..18].copy_from_slice(&self.capture_time_us.to_le_bytes());
    }

    /// Splits a datagram into its header and payload. `None` if it is too
    /// short or malformed.
    pub fn read(datagram: &[u8]) -> Option<(Self, &[u8])> {
        let (h, payload) = datagram.split_at_checked(Self::LEN)?;
        if h[0] != datagram::VIDEO {
            return None;
        }
        let header = Self {
            frame_id: u32::from_le_bytes(h[1..5].try_into().ok()?),
            fragment_index: u16::from_le_bytes(h[5..7].try_into().ok()?),
            fragment_count: u16::from_le_bytes(h[7..9].try_into().ok()?),
            keyframe: match h[9] {
                0 => false,
                1 => true,
                _ => return None,
            },
            capture_time_us: u64::from_le_bytes(h[10..18].try_into().ok()?),
        };
        (header.fragment_count > 0 && header.fragment_index < header.fragment_count)
            .then_some((header, payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragment_header_round_trips() {
        let h = VideoFragmentHeader {
            frame_id: 0xdead_beef,
            fragment_index: 3,
            fragment_count: 9,
            keyframe: true,
            capture_time_us: 123_456_789_012,
        };
        let mut buf = [0u8; VideoFragmentHeader::LEN];
        h.write(&mut buf);
        let mut dgram = buf.to_vec();
        dgram.extend_from_slice(b"payload");
        let (back, payload) = VideoFragmentHeader::read(&dgram).unwrap();
        assert_eq!(back, h);
        assert_eq!(payload, b"payload");
    }

    #[test]
    fn fragment_header_rejects_garbage() {
        assert!(VideoFragmentHeader::read(&[0; 5]).is_none());
        let mut buf = [0u8; VideoFragmentHeader::LEN];
        VideoFragmentHeader {
            frame_id: 1,
            fragment_index: 2,
            fragment_count: 2,
            keyframe: false,
            capture_time_us: 0,
        }
        .write(&mut buf);
        assert!(
            VideoFragmentHeader::read(&buf).is_none(),
            "index must be below count"
        );
    }

    #[test]
    fn datagram_kinds_dont_mix() {
        let mut a = [0u8; AudioPacketHeader::LEN];
        let h = AudioPacketHeader {
            seq: 7,
            capture_time_us: 99,
        };
        h.write(&mut a);
        let mut d = a.to_vec();
        d.extend_from_slice(&[1; 20]);
        assert_eq!(AudioPacketHeader::read(&d), Some((h, &[1u8; 20][..])));
        assert!(VideoFragmentHeader::read(&d).is_none());
        let mut v = [0u8; VideoFragmentHeader::LEN];
        VideoFragmentHeader {
            frame_id: 1,
            fragment_index: 0,
            fragment_count: 1,
            keyframe: false,
            capture_time_us: 0,
        }
        .write(&mut v);
        assert!(AudioPacketHeader::read(&v).is_none());
    }
}
