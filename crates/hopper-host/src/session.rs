//! Choices every source makes the same way when a client connects: stream
//! size, frame rate, bitrate and codec.

use hopper_proto::{Codec, Hello};

/// Encoder settings for one session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamParams {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub codec: Codec,
}

/// What the host was told on its command line.
#[derive(Debug, Clone, Copy)]
pub struct HostPrefs {
    pub fps: u32,
    /// `None` = pick from resolution and frame rate.
    pub bitrate_bps: Option<u32>,
    pub codec: Codec,
}

impl Default for HostPrefs {
    fn default() -> Self {
        Self {
            fps: 60,
            bitrate_bps: None,
            codec: Codec::H264,
        }
    }
}

impl HostPrefs {
    /// Settings for a source of `src_w`x`src_h` and the client's limits.
    pub fn params(&self, src_w: u32, src_h: u32, hello: &Hello) -> StreamParams {
        let (width, height) = fit(src_w, src_h, hello.max_width, hello.max_height);
        let fps = match hello.max_fps {
            0 => self.fps,
            max => self.fps.min(max),
        }
        .max(1);
        StreamParams {
            width,
            height,
            fps,
            bitrate_bps: self
                .bitrate_bps
                .unwrap_or_else(|| default_bitrate(width, height, fps)),
            codec: if hello.codecs.contains(&self.codec) {
                self.codec
            } else {
                Codec::H264
            },
        }
    }
}

/// Scales `w`x`h` down (never up) to fit inside `max_w`x`max_h`, keeping the
/// aspect ratio, with even sides as 4:2:0 encoders need. A max of 0 means
/// no limit.
pub fn fit(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    let sx = if max_w == 0 {
        1.0
    } else {
        max_w as f64 / w as f64
    };
    let sy = if max_h == 0 {
        1.0
    } else {
        max_h as f64 / h as f64
    };
    let s = sx.min(sy).min(1.0);
    let even = |v: f64| ((v.floor() as u32) & !1).max(2);
    (even(w as f64 * s), even(h as f64 * s))
}

/// About 0.15 bits per pixel per frame: ~19 Mbps at 1080p60, which keeps
/// desktop text crisp with a low-latency (no B-frame, no lookahead) encoder.
pub fn default_bitrate(width: u32, height: u32, fps: u32) -> u32 {
    let bps = width as u64 * height as u64 * fps as u64 * 15 / 100;
    bps.clamp(5_000_000, 100_000_000) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello(max_w: u32, max_h: u32, codecs: Vec<Codec>) -> Hello {
        Hello {
            protocol_version: hopper_proto::PROTOCOL_VERSION,
            client_name: "t".into(),
            codecs,
            max_width: max_w,
            max_height: max_h,
            audio: false,
            max_fps: 60,
        }
    }

    #[test]
    fn fit_scales_down_keeping_aspect() {
        assert_eq!(fit(2560, 1440, 1920, 1080), (1920, 1080));
        assert_eq!(fit(3840, 2160, 1920, 1200), (1920, 1080));
        assert_eq!(fit(1920, 1080, 3840, 2160), (1920, 1080), "never upscales");
        assert_eq!(fit(3456, 2234, 1920, 1080), (1670, 1080));
        assert_eq!(fit(2559, 1439, 0, 0), (2558, 1438), "even sides");
    }

    #[test]
    fn params_follow_client_limits() {
        let p = HostPrefs::default().params(
            2560,
            1440,
            &hello(1920, 1080, vec![Codec::H264, Codec::Hevc]),
        );
        assert_eq!(
            (p.width, p.height, p.fps, p.codec),
            (1920, 1080, 60, Codec::H264)
        );
        assert_eq!(p.bitrate_bps, 18_662_400);

        let prefs = HostPrefs {
            codec: Codec::Hevc,
            fps: 120,
            bitrate_bps: Some(30_000_000),
        };
        let p = prefs.params(1920, 1080, &hello(0, 0, vec![Codec::H264]));
        assert_eq!(
            p.codec,
            Codec::H264,
            "falls back when the client can't decode HEVC"
        );
        assert_eq!(p.fps, 60, "client caps the frame rate");
        assert_eq!(p.bitrate_bps, 30_000_000);
    }
}
