//! A synthetic source: moving bars and a bouncing box, software-encoded with
//! OpenH264. Needs no capture permission or GPU, so it tests the network
//! path and the client on any machine (`hopper-host --test-pattern`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hopper_proto::{Codec, Hello};
use hopper_stream::clock;
use hopper_stream::host::{FrameSink, Source, Started, VideoFrame};
use openh264::OpenH264API;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, RateControlMode, UsageType};
use openh264::formats::YUVBuffer;

use crate::session::HostPrefs;

pub struct TestPattern {
    pub prefs: HostPrefs,
}

/// Software encoding is slow, so the pattern is never bigger than this.
const MAX: (u32, u32) = (1280, 720);

struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Source for TestPattern {
    fn start(&self, hello: &Hello, sink: FrameSink) -> Result<Started, String> {
        let mut prefs = self.prefs;
        prefs.codec = Codec::H264;
        let mut p = prefs.params(MAX.0, MAX.1, hello);
        if prefs.bitrate_bps.is_none() {
            p.bitrate_bps = p.bitrate_bps.min(8_000_000);
        }
        let config = EncoderConfig::new()
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(p.bitrate_bps))
            .max_frame_rate(FrameRate::from_hz(p.fps as f32))
            .adaptive_quantization(false)
            .background_detection(false)
            // Lets OpenH264 hold the bitrate; a skipped frame just isn't sent.
            .skip_frames(true);
        let mut encoder = Encoder::with_api_config(OpenH264API::from_source(), config)
            .map_err(|e| format!("OpenH264 encoder: {e}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let sink_audio = sink.clone();
        let (w, h) = (p.width as usize, p.height as usize);
        let interval = Duration::from_secs_f64(1.0 / p.fps as f64);
        std::thread::Builder::new()
            .name("test-pattern".into())
            .spawn(move || {
                let mut yuv = vec![0u8; w * h * 3 / 2];
                let mut next = Instant::now();
                let mut n = 0u64;
                while !stopped.load(Ordering::Acquire) {
                    let captured = Instant::now();
                    draw(&mut yuv, w, h, n);
                    if sink.take_keyframe_request() {
                        encoder.force_intra_frame();
                    }
                    let frame = YUVBuffer::from_vec(yuv.clone(), w, h);
                    let data = match encoder.encode(&frame) {
                        Ok(bits) => bits.to_vec(),
                        Err(e) => {
                            log::error!("OpenH264 encode failed: {e}");
                            break;
                        }
                    };
                    if !data.is_empty() {
                        let keyframe = crate::annexb::annexb_has_keyframe(
                            crate::annexb::NalCodec::H264,
                            &data,
                        );
                        let sent = sink.send(VideoFrame {
                            data: &data,
                            keyframe,
                            capture_time_us: clock::instant_us(captured),
                            encode_time: captured.elapsed(),
                        });
                        if !sent {
                            break;
                        }
                    }
                    n += 1;
                    next += interval;
                    let now = Instant::now();
                    if next > now {
                        std::thread::sleep(next - now);
                    } else {
                        next = now; // fell behind; don't try to catch up
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let audio = if hello.audio {
            spawn_beeps(sink_audio, stop.clone())?;
            Some("test beep (440 Hz, once a second)".into())
        } else {
            None
        };

        Ok(Started {
            codec: Codec::H264,
            width: p.width,
            height: p.height,
            fps: p.fps,
            encoder: "OpenH264 test pattern (software)".into(),
            guard: Box::new(Stop(stop)),
            // A test pattern has no desktop to control.
            input: None,
            clipboard: None,
            audio,
        })
    }
}

/// A short 440 Hz beep at the start of every second, so audio playback and
/// its delay can be checked against the pattern (which flashes on the
/// second, too).
fn spawn_beeps(sink: FrameSink, stop: Arc<AtomicBool>) -> Result<(), String> {
    let mut encoder = hopper_audio::Encoder::new(hopper_audio::SAMPLE_RATE, 2)?;
    std::thread::Builder::new()
        .name("test-beep".into())
        .spawn(move || {
            let chunk = hopper_audio::FRAME;
            let rate = hopper_audio::SAMPLE_RATE as usize;
            let start = Instant::now();
            let mut sample = 0usize;
            let mut pcm = Vec::with_capacity(chunk * 2);
            while !stop.load(Ordering::Acquire) {
                pcm.clear();
                for i in sample..sample + chunk {
                    let in_second = i % rate;
                    let v = if in_second < rate * 15 / 100 {
                        let t = i as f32 / rate as f32;
                        0.25 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
                    } else {
                        0.0
                    };
                    pcm.extend([v, v]);
                }
                let captured = clock::now_us();
                let mut open = true;
                encoder.push(&pcm, |p| open &= sink.send_audio(p, captured));
                if !open {
                    break;
                }
                sample += chunk;
                let due = start + Duration::from_secs_f64(sample as f64 / rate as f64);
                if let Some(wait) = due.checked_duration_since(Instant::now()) {
                    std::thread::sleep(wait);
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// Draws frame `n` into an I420 buffer: eight sliding colour bars, a white
/// box bouncing around, and a strip of blocks counting frames in binary so
/// dropped or repeated frames are visible.
pub fn draw(yuv: &mut [u8], w: usize, h: usize, n: u64) {
    const BARS: [(u8, u8, u8); 8] = [
        (235, 128, 128),
        (210, 16, 146),
        (170, 166, 16),
        (145, 54, 34),
        (106, 202, 222),
        (81, 90, 240),
        (41, 240, 110),
        (16, 128, 128),
    ];
    let (y_plane, uv) = yuv.split_at_mut(w * h);
    let (u_plane, v_plane) = uv.split_at_mut(w * h / 4);
    let shift = (n as usize * 4) % w;
    let bar = |x: usize| BARS[((x + shift) * 8 / w) % 8];
    for row in 0..h {
        for x in 0..w {
            y_plane[row * w + x] = bar(x).0;
        }
    }
    for row in 0..h / 2 {
        for x in 0..w / 2 {
            let (_, u, v) = bar(x * 2);
            u_plane[row * (w / 2) + x] = u;
            v_plane[row * (w / 2) + x] = v;
        }
    }
    // Bouncing box.
    let size = (h / 6).max(8);
    let bounce = |t: usize, span: usize| {
        let period = 2 * span.max(1);
        let p = t % period;
        if p < span { p } else { period - p }
    };
    let bx = bounce(n as usize * 7, w - size);
    let by = bounce(n as usize * 5, h - size);
    for row in by..by + size {
        y_plane[row * w + bx..row * w + bx + size].fill(235);
    }
    for row in by / 2..(by + size) / 2 {
        u_plane[row * (w / 2) + bx / 2..row * (w / 2) + (bx + size) / 2].fill(128);
        v_plane[row * (w / 2) + bx / 2..row * (w / 2) + (bx + size) / 2].fill(128);
    }
    // Frame counter: 16 blocks along the bottom, white = 1.
    let block = (w / 32).max(4);
    let top = h - block * 2;
    for bit in 0..16 {
        let luma = if n >> bit & 1 == 1 { 235 } else { 16 };
        let x0 = block + bit * block * 3 / 2;
        if x0 + block > w {
            break;
        }
        for row in top..top + block {
            y_plane[row * w + x0..row * w + x0 + block].fill(luma);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openh264::decoder::Decoder;

    #[test]
    fn pattern_encodes_and_decodes() {
        let (w, h) = (320usize, 180usize);
        let mut enc = Encoder::with_api_config(
            OpenH264API::from_source(),
            EncoderConfig::new()
                .usage_type(UsageType::ScreenContentRealTime)
                .adaptive_quantization(false),
        )
        .unwrap();
        let mut dec = Decoder::new().unwrap();
        let mut yuv = vec![0u8; w * h * 3 / 2];
        let mut decoded = 0;
        for n in 0..5 {
            draw(&mut yuv, w, h, n);
            let bits = enc
                .encode(&YUVBuffer::from_vec(yuv.clone(), w, h))
                .unwrap()
                .to_vec();
            if n == 0 {
                assert!(crate::annexb::annexb_has_keyframe(
                    crate::annexb::NalCodec::H264,
                    &bits
                ));
            }
            if dec.decode(&bits).unwrap().is_some() {
                decoded += 1;
            }
        }
        assert!(decoded >= 4, "decoded {decoded} of 5");
    }
}
