//! The Windows streaming source: capture the primary monitor with
//! Windows.Graphics.Capture, convert to NV12 (and scale) on the CPU, encode
//! with Media Foundation.
//!
//! The capture texture is read back to system memory for the conversion.
//! That costs a few milliseconds per frame; a zero-copy GPU path (D3D11
//! video processor straight into the encoder) is a later optimisation.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hopper_proto::Hello;
use hopper_stream::clock;
use hopper_stream::host::{FrameSink, Source, Started, VideoFrame};
use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::{GraphicsCaptureApi, InternalCaptureControl};
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};

use super::mf::{self, Encoder, Input};
use crate::convert::{Bgra, bgra_to_nv12, nv12_len};
use crate::session::{HostPrefs, StreamParams};

pub struct WinSource {
    pub prefs: HostPrefs,
}

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Shared between the capture callback and the idle-keyframe repeater.
struct Shared {
    encoder: Encoder,
    sink: FrameSink,
    params: StreamParams,
    /// Last converted frame, re-encoded as a keyframe when a client asks for
    /// one while the screen is idle (capture only delivers on change).
    last: Mutex<Option<(Arc<Vec<u8>>, Instant)>>,
    /// When a frame last went to the encoder. Capture can deliver faster
    /// than the session's frame rate (Windows 10 ignores the minimum update
    /// interval), so frames that come too soon wait for the repeater.
    last_submit: Mutex<Option<Instant>>,
    /// `last` holds a frame that was held back and not encoded yet.
    held: AtomicBool,
}

impl Shared {
    fn interval(&self) -> Duration {
        Duration::from_micros(1_000_000 / self.params.fps.max(1) as u64)
    }

    /// Whether a frame may go to the encoder now; if so, counts it as sent.
    /// Allows a little early so normal timer jitter doesn't drop frames.
    fn take_slot(&self, now: Instant) -> bool {
        let mut last = self.last_submit.lock().expect("lock");
        let early = self.interval().saturating_sub(Duration::from_millis(2));
        if last.is_some_and(|t| now.duration_since(t) < early) {
            return false;
        }
        *last = Some(now);
        true
    }

    fn submit(&self, nv12: Arc<Vec<u8>>, captured: Instant) {
        let force = self.sink.take_keyframe_request();
        let ok = self.encoder.submit(Input {
            nv12,
            capture_time_us: clock::instant_us(captured),
            force_keyframe: force,
        });
        if !ok && force {
            // Encoder busy; ask again on the next frame.
            self.sink.request_keyframe();
        }
    }
}

struct Handler {
    shared: Arc<Shared>,
}

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Arc<Shared>;
    type Error = Error;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self { shared: ctx.flags })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        let s = &self.shared;
        if s.sink.is_closed() {
            control.stop();
            return Ok(());
        }
        let captured = Instant::now();
        let (w, h) = (s.params.width as usize, s.params.height as usize);
        let mut buffer = frame.buffer()?;
        let (fw, fh, stride) = (
            buffer.width() as usize,
            buffer.height() as usize,
            buffer.row_pitch() as usize,
        );
        let raw = buffer.as_raw_buffer();
        let mut nv12 = vec![0u8; nv12_len(w, h)];
        bgra_to_nv12(
            Bgra {
                data: raw,
                width: fw,
                height: fh,
                stride,
            },
            &mut nv12,
            w,
            h,
        );
        let nv12 = Arc::new(nv12);
        *s.last.lock().expect("lock") = Some((nv12.clone(), captured));
        if s.take_slot(Instant::now()) {
            s.held.store(false, Ordering::Release);
            s.submit(nv12, captured);
        } else {
            // Too soon after the last one; the repeater sends it when its
            // slot comes unless a newer frame replaces it first.
            s.held.store(true, Ordering::Release);
        }
        Ok(())
    }
}

struct Session {
    capture: Option<CaptureControl<Handler, Error>>,
    stop: Arc<AtomicBool>,
    repeater: Option<std::thread::JoinHandle<()>>,
    shared: Option<Arc<Shared>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(c) = self.capture.take()
            && let Err(e) = c.stop()
        {
            log::warn!("stopping capture: {e}");
        }
        if let Some(t) = self.repeater.take() {
            let _ = t.join();
        }
        // Last reference: stops the encoder thread.
        self.shared.take();
    }
}

impl Source for WinSource {
    fn start(&self, hello: &Hello, sink: FrameSink) -> Result<Started, String> {
        let monitor = Monitor::primary().map_err(|e| format!("no primary monitor: {e}"))?;
        let (mw, mh) = (
            monitor.width().map_err(|e| e.to_string())?,
            monitor.height().map_err(|e| e.to_string())?,
        );
        let params = self.prefs.params(mw, mh, hello);
        let encoder = {
            let sink = sink.clone();
            Encoder::start(
                mf::Config {
                    width: params.width,
                    height: params.height,
                    fps: params.fps,
                    bitrate_bps: params.bitrate_bps,
                    codec: params.codec,
                },
                move |out| {
                    let now = clock::now_us();
                    sink.send(VideoFrame {
                        data: &out.data,
                        keyframe: out.keyframe,
                        capture_time_us: out.capture_time_us,
                        encode_time: Duration::from_micros(now.saturating_sub(out.capture_time_us)),
                    });
                },
            )?
        };
        let name = encoder.name.clone();
        log::info!("monitor {mw}x{mh}, encoder {name}");
        let shared = Arc::new(Shared {
            encoder,
            sink: sink.clone(),
            params,
            last: Mutex::new(None),
            last_submit: Mutex::new(None),
            held: AtomicBool::new(false),
        });

        // Windows 10 can't turn off the yellow capture border or set a
        // minimum update interval (both need Windows 11); asking for either
        // there makes capture refuse to start, so only ask where supported.
        type Check = fn() -> Result<bool, windows_capture::graphics_capture_api::Error>;
        let supported = |check: Check, what: &str| match check() {
            Ok(true) => true,
            Ok(false) => {
                log::info!("{what} isn't supported on this Windows version");
                false
            }
            Err(e) => {
                log::warn!("checking {what} support: {e}");
                false
            }
        };
        let border = if supported(
            GraphicsCaptureApi::is_border_settings_supported,
            "hiding the capture border",
        ) {
            DrawBorderSettings::WithoutBorder
        } else {
            DrawBorderSettings::Default
        };
        let interval = if supported(
            GraphicsCaptureApi::is_minimum_update_interval_supported,
            "a minimum capture interval",
        ) {
            MinimumUpdateIntervalSettings::Custom(Duration::from_micros(
                1_000_000 / params.fps as u64,
            ))
        } else {
            MinimumUpdateIntervalSettings::Default
        };
        let cursor = if supported(
            GraphicsCaptureApi::is_cursor_settings_supported,
            "cursor capture settings",
        ) {
            CursorCaptureSettings::WithCursor
        } else {
            CursorCaptureSettings::Default
        };
        let settings = Settings::new(
            monitor,
            cursor,
            border,
            SecondaryWindowSettings::Default,
            interval,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            shared.clone(),
        );
        let capture = Handler::start_free_threaded(settings)
            .map_err(|e| format!("starting screen capture: {e}"))?;

        let stop = Arc::new(AtomicBool::new(false));
        let repeater = {
            let (stop, shared) = (stop.clone(), shared.clone());
            std::thread::Builder::new()
                .name("keyframe-repeat".into())
                .spawn(move || {
                    while !stop.load(Ordering::Acquire) && !shared.sink.is_closed() {
                        std::thread::sleep(Duration::from_millis(2));
                        let last = || {
                            shared
                                .last
                                .lock()
                                .expect("lock")
                                .as_ref()
                                .map(|(f, at)| (f.clone(), *at))
                        };
                        // A frame held back by the frame-rate cap: send it once
                        // its slot comes, so the last change on screen always
                        // shows even if nothing changes after it. `held` is
                        // cleared before reading `last`, so a newer frame
                        // captured meanwhile is either the one sent here or
                        // held again for the next slot.
                        if shared.held.load(Ordering::Acquire) {
                            if shared.take_slot(Instant::now()) {
                                shared.held.store(false, Ordering::Release);
                                if let Some((frame, captured)) = last() {
                                    shared.submit(frame, captured);
                                }
                            }
                            continue;
                        }
                        let Some((frame, captured)) = last() else {
                            continue;
                        };
                        // Idle screen and the client wants a keyframe:
                        // re-encode the last frame.
                        if shared.sink.keyframe_pending()
                            && captured.elapsed() >= Duration::from_millis(100)
                            && shared.take_slot(Instant::now())
                        {
                            shared.submit(frame, Instant::now());
                        }
                    }
                })
                .map_err(|e| e.to_string())?
        };

        // Sound is a bonus: a session without it still streams.
        let (audio, audio_capture) = if hello.audio {
            match super::audio::start(sink.clone()) {
                Ok((desc, c)) => (Some(desc), Some(c)),
                Err(e) => {
                    log::warn!("no sound for this session: {e}");
                    (None, None)
                }
            }
        } else {
            (None, None)
        };

        Ok(Started {
            codec: params.codec,
            width: params.width,
            height: params.height,
            fps: params.fps,
            encoder: name,
            guard: Box::new((
                audio_capture,
                Session {
                    capture: Some(capture),
                    stop,
                    repeater: Some(repeater),
                    shared: Some(shared),
                },
            )),
            input: Some(Box::new(super::input::injector())),
            clipboard: crate::clipboard::system(),
            audio,
        })
    }
}
