//! Audio for Hopper sessions: the host's sound, Opus-encoded in 10 ms
//! packets, played on the client through a small adaptive buffer.
//!
//! Everything on the wire is 48 kHz stereo. Capture and playback devices
//! run at whatever rate they like; [`Encoder`] and [`Playout`] convert.

mod playout;
mod resample;

pub use playout::{Playout, PlayoutStats};
pub use resample::Resampler;

/// Wire format: 48 kHz, stereo, interleaved f32 before encoding.
pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// Samples per channel in one packet (10 ms).
pub const FRAME: usize = 480;
/// Default Opus bitrate: transparent for desktop sound and music.
pub const BITRATE_BPS: i32 = 128_000;
/// Largest packet the encoder may produce.
pub const MAX_PACKET: usize = 1000;

/// Turns captured PCM (any rate, any channel count) into Opus packets.
pub struct Encoder {
    opus: opus_rs::OpusEncoder,
    resampler: Resampler,
    in_channels: usize,
    /// 48 kHz stereo samples waiting to fill a frame.
    pending: Vec<f32>,
    scratch: Vec<f32>,
}

impl Encoder {
    pub fn new(in_rate: u32, in_channels: usize) -> Result<Self, String> {
        if in_channels == 0 || in_rate == 0 {
            return Err(format!(
                "unusable capture format: {in_rate} Hz, {in_channels} channels"
            ));
        }
        let mut opus = opus_rs::OpusEncoder::new(
            SAMPLE_RATE as i32,
            CHANNELS,
            opus_rs::Application::RestrictedLowDelay,
        )
        .map_err(|e| format!("Opus encoder: {e}"))?;
        opus.bitrate_bps = BITRATE_BPS;
        Ok(Self {
            opus,
            resampler: Resampler::new(in_rate, SAMPLE_RATE, CHANNELS),
            in_channels,
            pending: Vec::with_capacity(FRAME * CHANNELS * 4),
            scratch: Vec::new(),
        })
    }

    /// Feeds interleaved samples; calls `out` with each finished packet.
    pub fn push(&mut self, pcm: &[f32], mut out: impl FnMut(&[u8])) {
        // Down/up-mix to stereo first (mono is duplicated, extra channels
        // beyond front left/right are dropped).
        self.scratch.clear();
        for f in pcm.chunks_exact(self.in_channels) {
            let (l, r) = if self.in_channels == 1 {
                (f[0], f[0])
            } else {
                (f[0], f[1])
            };
            self.scratch.push(l);
            self.scratch.push(r);
        }
        self.resampler.process(&self.scratch, &mut self.pending);
        let frame_len = FRAME * CHANNELS;
        let mut packet = [0u8; MAX_PACKET];
        let mut done = 0;
        while self.pending.len() - done >= frame_len {
            let frame = &self.pending[done..done + frame_len];
            done += frame_len;
            match self.opus.encode(frame, FRAME, &mut packet) {
                Ok(n) => out(&packet[..n]),
                Err(e) => log::warn!("Opus encode: {e}"),
            }
        }
        self.pending.drain(..done);
    }
}

/// Opus packets back to 48 kHz stereo PCM, concealing lost packets.
pub struct Decoder {
    opus: opus_rs::OpusDecoder,
}

impl Decoder {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            opus: opus_rs::OpusDecoder::new(SAMPLE_RATE as i32, CHANNELS)
                .map_err(|e| format!("Opus decoder: {e}"))?,
        })
    }

    /// Decodes one packet (or conceals a lost one when `packet` is `None`)
    /// into `out`, which gets [`FRAME`] × [`CHANNELS`] samples.
    pub fn decode(&mut self, packet: Option<&[u8]>, out: &mut Vec<f32>) {
        let mut buf = [0f32; FRAME * CHANNELS];
        let n = match self.opus.decode(packet.unwrap_or(&[]), FRAME, &mut buf) {
            Ok(n) => n.min(FRAME),
            Err(e) => {
                log::debug!("Opus decode: {e}");
                // Keep the timeline: silence for a broken packet.
                buf.fill(0.0);
                FRAME
            }
        };
        out.extend_from_slice(&buf[..n * CHANNELS]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(rate: u32, channels: usize, secs: f32) -> Vec<f32> {
        let n = (rate as f32 * secs) as usize;
        (0..n)
            .flat_map(|i| {
                let v = 0.4 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin();
                std::iter::repeat_n(v, channels)
            })
            .collect()
    }

    /// Strength of 440 Hz in the signal (Goertzel), relative to its energy.
    fn tone_ratio(x: &[f32]) -> f32 {
        let w = 2.0 * std::f32::consts::PI * 440.0 / SAMPLE_RATE as f32;
        let (mut s1, mut s2) = (0.0f32, 0.0f32);
        let mut energy = 0.0;
        for v in x {
            let s = v + 2.0 * w.cos() * s1 - s2;
            s2 = s1;
            s1 = s;
            energy += v * v;
        }
        let power = s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2;
        power / (energy * x.len() as f32 / 2.0)
    }

    #[test]
    fn round_trip_keeps_the_tone_from_any_capture_rate() {
        for (rate, channels) in [(48_000, 2), (44_100, 2), (48_000, 1), (96_000, 8)] {
            let mut enc = Encoder::new(rate, channels).unwrap();
            let mut dec = Decoder::new().unwrap();
            let mut packets = Vec::new();
            for chunk in tone(rate, channels, 1.0).chunks(1234 * channels) {
                enc.push(chunk, |p| packets.push(p.to_vec()));
            }
            assert!(
                (95..=100).contains(&packets.len()),
                "{rate}: {} packets",
                packets.len()
            );
            assert!(packets.iter().all(|p| p.len() < MAX_PACKET));
            let mut pcm = Vec::new();
            for p in &packets {
                dec.decode(Some(p), &mut pcm);
            }
            let left: Vec<f32> = pcm.iter().step_by(2).skip(4800).copied().collect();
            let r = tone_ratio(&left);
            assert!(r > 0.8, "{rate} Hz x{channels}: 440 Hz ratio {r}");
        }
    }

    #[test]
    fn lost_packets_are_concealed_with_a_full_frame() {
        let mut dec = Decoder::new().unwrap();
        let mut out = Vec::new();
        dec.decode(None, &mut out);
        assert_eq!(out.len(), FRAME * CHANNELS);
    }
}
