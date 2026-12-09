//! The macOS streaming source: ScreenCaptureKit frames, scaled on the GPU to
//! the client's size, hardware-encoded with VideoToolbox, sent as they come
//! out of the encoder.

use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hopper_proto::Hello;
use hopper_stream::clock;
use hopper_stream::host::{FrameSink, Source, Started, VideoFrame};
use objc2_core_foundation::CFRetained;
use objc2_core_media::CMTime;
use objc2_core_video::CVImageBuffer;

use super::capture::{self, Capture, Display};
use super::encode::{Codec, EncoderConfig, EncoderEvent, VtEncoder};
use crate::session::HostPrefs;

pub struct MacSource {
    /// Which display (0 = main).
    pub display: usize,
    pub prefs: HostPrefs,
}

/// Holds Core Foundation / Objective-C objects that are safe to use from
/// any thread but aren't marked `Send`.
struct SendBox<T>(T);
// SAFETY: CVPixelBuffers, VTCompressionSessions and SCStreams are
// thread-safe; Apple's own samples hand them between queues.
unsafe impl<T> Send for SendBox<T> {}

struct Encoding {
    encoder: VtEncoder,
    /// Last captured frame and when it came, for re-encoding as a keyframe
    /// while nothing on screen changes (capture only delivers on change).
    last: Option<(SendBox<CFRetained<CVImageBuffer>>, Instant)>,
    last_pts_us: i64,
}

impl Encoding {
    fn submit(&mut self, image: &CVImageBuffer, sink: &FrameSink) {
        let force = sink.take_keyframe_request();
        // Our own clock, strictly increasing: the repeater and capture both
        // submit, and VideoToolbox wants monotonic timestamps.
        let pts_us = (clock::now_us() as i64).max(self.last_pts_us + 1);
        self.last_pts_us = pts_us;
        let pts = unsafe { CMTime::new(pts_us, 1_000_000) };
        if let Err(e) = self.encoder.encode_with(image, pts, force) {
            log::warn!("{e}");
            if force {
                sink.request_keyframe();
            }
        }
    }
}

struct Session {
    capture: Option<SendBox<Capture>>,
    stop: Arc<AtomicBool>,
    repeater: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(mut c) = self.capture.take()
            && let Err(e) = c.0.stop()
        {
            log::warn!("{e}");
        }
        if let Some(t) = self.repeater.take() {
            let _ = t.join();
        }
    }
}

impl Source for MacSource {
    fn start(&self, hello: &Hello, sink: FrameSink) -> Result<Started, String> {
        if !capture::ensure_permission() {
            return Err("this Mac hasn't allowed Hopper to record the screen. On the host, open System Settings > \
                 Privacy & Security > Screen & System Audio Recording, allow the app that runs hopper-host \
                 (e.g. Terminal), then quit and restart hopper-host."
                .into());
        }
        let display = Display::get(self.display).map_err(|e| e.to_string())?;
        let p = self.prefs.params(display.width, display.height, hello);
        let display_id = display.display_id;
        let codec = match p.codec {
            hopper_proto::Codec::H264 => Codec::H264,
            hopper_proto::Codec::Hevc => Codec::Hevc,
        };

        let encoder = {
            let sink = sink.clone();
            VtEncoder::new(
                &EncoderConfig {
                    width: p.width,
                    height: p.height,
                    fps: p.fps,
                    bitrate_bps: p.bitrate_bps,
                    codec,
                    // Keyframes come on request; this is only a safety net.
                    keyframe_interval_secs: 60,
                },
                move |event| match event {
                    EncoderEvent::Frame(f) => {
                        sink.send(VideoFrame {
                            data: &f.annexb,
                            keyframe: f.keyframe,
                            capture_time_us: f
                                .submitted
                                .map(clock::instant_us)
                                .unwrap_or_else(clock::now_us),
                            encode_time: f.latency,
                        });
                    }
                    EncoderEvent::Dropped => {}
                    EncoderEvent::Error(e) => {
                        log::warn!("encoder: {e}");
                        sink.request_keyframe();
                    }
                },
            )
            .map_err(|e| e.to_string())?
        };
        let name = format!(
            "VideoToolbox {:?} (hardware{})",
            p.codec,
            if encoder.low_latency() {
                ", low-latency"
            } else {
                ""
            }
        );
        for w in encoder.warnings() {
            log::warn!("{w}");
        }

        let encoding = Arc::new(Mutex::new(Encoding {
            encoder,
            last: None,
            last_pts_us: 0,
        }));
        // System sound rides along in the same ScreenCaptureKit stream.
        let on_audio: Option<capture::AudioHandler> = if hello.audio {
            let encoder = Mutex::new(hopper_audio::Encoder::new(
                capture::AUDIO_RATE,
                capture::AUDIO_CHANNELS,
            )?);
            let sink = sink.clone();
            Some(Box::new(move |pcm: &[f32], _rate, channels| {
                if channels != capture::AUDIO_CHANNELS {
                    return;
                }
                let now = clock::now_us();
                encoder.lock().expect("audio encoder").push(pcm, |p| {
                    sink.send_audio(p, now);
                });
            }))
        } else {
            None
        };
        let audio = hello.audio.then(|| "system sound (ScreenCaptureKit, 48 kHz)".to_string());
        let capture = {
            let (encoding, sink) = (encoding.clone(), sink.clone());
            display
                .start_scaled(
                    p.width,
                    p.height,
                    p.fps,
                    true,
                    Box::new(move |image, _pts| {
                        if sink.is_closed() {
                            return;
                        }
                        let mut e = encoding.lock().expect("encoder lock");
                        e.submit(image, &sink);
                        // SAFETY: `image` is a valid CVImageBuffer for the
                        // duration of the callback; retaining keeps it alive.
                        let retained = unsafe { CFRetained::retain(NonNull::from(image)) };
                        e.last = Some((SendBox(retained), Instant::now()));
                    }),
                    on_audio,
                )
                .map_err(|e| e.to_string())?
        };

        let stop = Arc::new(AtomicBool::new(false));
        let repeater = {
            let (stop, encoding, sink) = (stop.clone(), encoding.clone(), sink.clone());
            std::thread::Builder::new()
                .name("keyframe-repeat".into())
                .spawn(move || {
                    while !stop.load(Ordering::Acquire) && !sink.is_closed() {
                        std::thread::sleep(Duration::from_millis(50));
                        if !sink.keyframe_pending() {
                            continue;
                        }
                        let mut e = encoding.lock().expect("encoder lock");
                        let idle = e
                            .last
                            .as_ref()
                            .map(|(img, at)| (img.0.clone(), at.elapsed()));
                        if let Some((image, age)) = idle
                            && age >= Duration::from_millis(100)
                        {
                            e.submit(&image, &sink);
                        }
                    }
                })
                .map_err(|e| e.to_string())?
        };

        Ok(Started {
            codec: p.codec,
            width: p.width,
            height: p.height,
            fps: p.fps,
            encoder: name,
            guard: Box::new(Session {
                capture: Some(SendBox(capture)),
                stop,
                repeater: Some(repeater),
            }),
            input: super::input::ensure_permission()
                .then(|| Box::new(super::input::injector(display_id)) as _),
            clipboard: crate::clipboard::system(),
            audio,
        })
    }
}
