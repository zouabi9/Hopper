//! A live session: connect, decode on a background thread, hand pictures to
//! the UI through a short playout queue, and keep the numbers for the stats
//! overlay.
//!
//! Playout: frames don't arrive evenly (Wi-Fi in particular delivers them in
//! bursts), so decoded pictures wait in a queue of at most [`PLAYOUT_MAX`]
//! and the UI takes one per frame interval. A burst of two is then shown
//! 16 ms apart instead of the first being replaced by the second. When the
//! queue is full the oldest is dropped, so latency stays bounded.

pub mod audio;
pub mod clipboard;
pub mod decode;
pub mod input;
pub mod view;
#[cfg(target_os = "macos")]
mod vt;

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use eframe::egui;
use hopper_proto::{Hello, InputEvent, PROTOCOL_VERSION, Welcome};
use hopper_tailscale::OsKind;
use hopper_stream::client::{self, NetStats, ReceivedFrame, Session};
use hopper_stream::clock;

pub use decode::{Picture, PixelFormat};

/// Decoded pictures that may wait to be shown. Two covers a typical Wi-Fi
/// burst; more would only add latency.
const PLAYOUT_MAX: usize = 2;

/// A decoded frame waiting to be shown.
pub struct Decoded {
    pub picture: Picture,
    /// Capture time on this machine's clock, once the offset is known.
    pub captured_local_us: Option<u64>,
    pub received_at: Instant,
    pub decode_time: Duration,
}

pub enum State {
    Connecting,
    Streaming(Box<Welcome>),
    Ended(String),
}

/// Rolling one-second counters from the decoder thread.
#[derive(Default, Clone)]
pub struct DecodeStats {
    pub decoder: String,
    pub decoded: u64,
    pub errors: u64,
    /// Decoded frames dropped from a full playout queue, never shown.
    pub replaced: u64,
    pub last_error: Option<String>,
}

struct Shared {
    state: Mutex<State>,
    queue: Mutex<VecDeque<Decoded>>,
    /// Session frame rate once streaming; 0 before.
    fps: AtomicU32,
    /// Gaps between frames arriving from the network, in ms.
    arrivals: Mutex<Window>,
    stats: Mutex<DecodeStats>,
    session: Mutex<Option<Arc<Session>>>,
}

pub struct VideoSession {
    pub device_id: String,
    pub device_name: String,
    /// From Tailscale; `None` for `--connect`.
    pub host_os: Option<OsKind>,
    shared: Arc<Shared>,
    runtime: Option<tokio::runtime::Runtime>,
    decoder: Arc<Mutex<Option<JoinHandle<()>>>>,
}

/// Limits sent to the host.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_width: u32,
    pub max_height: u32,
    pub max_fps: u32,
    /// Ask the host for its sound.
    pub audio: bool,
}

impl VideoSession {
    pub fn start(
        ctx: egui::Context,
        device_id: String,
        device_name: String,
        host_os: Option<OsKind>,
        addr: SocketAddr,
        client_name: String,
        limits: Limits,
    ) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::Connecting),
            queue: Mutex::new(VecDeque::new()),
            fps: AtomicU32::new(0),
            arrivals: Mutex::new(Window::default()),
            stats: Mutex::new(DecodeStats::default()),
            session: Mutex::new(None),
        });
        let decoder = Arc::new(Mutex::new(None));
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("hopper-session")
            .enable_all()
            .build()
            .expect("tokio runtime");
        let hello = Hello {
            protocol_version: PROTOCOL_VERSION,
            client_name,
            codecs: decode::supported_codecs(),
            max_width: limits.max_width,
            max_height: limits.max_height,
            max_fps: limits.max_fps,
            audio: limits.audio,
        };
        {
            let (shared, decoder) = (shared.clone(), decoder.clone());
            runtime.spawn(async move {
                match client::connect(addr, hello).await {
                    Ok((session, frames)) => {
                        let session = Arc::new(session);
                        let welcome = session.welcome.clone();
                        log::info!(
                            "streaming {}x{}@{} {:?} from {} ({})",
                            welcome.width,
                            welcome.height,
                            welcome.fps,
                            welcome.codec,
                            welcome.host_name,
                            welcome.encoder
                        );
                        shared.fps.store(welcome.fps, Ordering::Release);
                        *shared.session.lock().expect("lock") = Some(session.clone());
                        *shared.state.lock().expect("lock") =
                            State::Streaming(Box::new(welcome.clone()));
                        let handle = {
                            let (shared, ctx) = (shared.clone(), ctx.clone());
                            std::thread::Builder::new()
                                .name("hopper-decode".into())
                                .spawn(move || decode_loop(frames, session, welcome, shared, ctx))
                                .expect("spawn decoder")
                        };
                        *decoder.lock().expect("lock") = Some(handle);
                    }
                    Err(e) => {
                        *shared.state.lock().expect("lock") = State::Ended(e.to_string());
                    }
                }
                ctx.request_repaint();
            });
        }
        Self {
            device_id,
            device_name,
            host_os,
            shared,
            runtime: Some(runtime),
            decoder,
        }
    }

    /// Connection state, updated with the transport's view of the session.
    pub fn state(&self) -> std::sync::MutexGuard<'_, State> {
        let ended = self.session().and_then(|s| s.ended());
        let mut state = self.shared.state.lock().expect("lock");
        if let (Some(reason), State::Streaming(_)) = (ended, &*state) {
            *state = State::Ended(reason);
        }
        state
    }

    pub fn session(&self) -> Option<Arc<Session>> {
        self.shared.session.lock().expect("lock").clone()
    }

    /// The next picture to show, if one is waiting and its slot has come:
    /// at most one per frame interval after `last_shown`. Otherwise, how long
    /// until a waiting picture may be shown.
    pub fn next_picture(
        &self,
        now: Instant,
        last_shown: Option<Instant>,
    ) -> (Option<Decoded>, Option<Duration>) {
        let mut q = self.shared.queue.lock().expect("lock");
        if q.is_empty() {
            return (None, None);
        }
        let fps = self.shared.fps.load(Ordering::Acquire).max(1);
        // Half a frame interval: enough to spread a burst of two over two
        // passes, loose enough that a pass which lands a few ms early (UI
        // passes follow vsync and repaint timers, not the stream) still
        // shows its picture. At 0.8 of an interval every other pass at 60 Hz
        // came in just under the gate and the screen ran at 30 fps.
        let slot = Duration::from_secs_f64(0.5 / fps as f64);
        if let Some(last) = last_shown {
            let since = now.duration_since(last);
            if since < slot {
                return (None, Some(slot - since));
            }
        }
        let picture = q.pop_front();
        let wait = (!q.is_empty()).then_some(slot);
        (picture, wait)
    }

    /// Mean and largest gap between frames arriving, over the last second.
    pub fn arrival_gaps(&self) -> (Option<f64>, Option<f64>) {
        let w = self.shared.arrivals.lock().expect("lock");
        (w.mean(), w.max())
    }

    /// Keyboard/mouse to the host; dropped until the session is up.
    pub fn send_input(&self, event: InputEvent) {
        if let Some(s) = self.session() {
            s.send_input(event);
        }
    }

    pub fn send_clipboard(&self, text: String) {
        if let Some(s) = self.session() {
            s.send_clipboard(text);
        }
    }

    /// Text copied on the host since the last call.
    pub fn take_clipboard(&self) -> Option<String> {
        self.session().and_then(|s| s.take_clipboard())
    }

    pub fn decode_stats(&self) -> DecodeStats {
        self.shared.stats.lock().expect("lock").clone()
    }

    pub fn net_stats(&self) -> Option<NetStats> {
        self.session().map(|s| s.stats())
    }

    pub fn to_local_us(&self, host_us: u64) -> Option<u64> {
        self.session().and_then(|s| s.host_to_local_us(host_us))
    }
}

impl Drop for VideoSession {
    fn drop(&mut self) {
        if let Some(s) = self.shared.session.lock().expect("lock").take() {
            s.close();
        }
        if let Some(rt) = self.runtime.take() {
            rt.shutdown_background();
        }
        // The decoder thread ends once the frame channel closes.
        if let Some(t) = self.decoder.lock().expect("lock").take() {
            let _ = t.join();
        }
    }
}

fn decode_loop(
    frames: Receiver<ReceivedFrame>,
    session: Arc<Session>,
    welcome: Welcome,
    shared: Arc<Shared>,
    ctx: egui::Context,
) {
    let mut decoder = match decode::create(welcome.codec) {
        Ok(d) => d,
        Err(e) => {
            *shared.state.lock().expect("lock") = State::Ended(e);
            session.close();
            ctx.request_repaint();
            return;
        }
    };
    shared.stats.lock().expect("lock").decoder = decoder.name();
    drop(welcome);
    let mut errors_in_a_row = 0;
    let mut last_arrival: Option<Instant> = None;
    while let Ok(frame) = frames.recv() {
        if let Some(prev) = last_arrival {
            let gap = frame.received_at.saturating_duration_since(prev);
            shared
                .arrivals
                .lock()
                .expect("lock")
                .push(frame.received_at, gap.as_secs_f64() * 1000.0);
        }
        last_arrival = Some(frame.received_at);
        let started = Instant::now();
        match decoder.decode(&frame.data) {
            Ok(Some(picture)) => {
                errors_in_a_row = 0;
                let decoded = Decoded {
                    picture,
                    captured_local_us: session.host_to_local_us(frame.capture_time_us),
                    received_at: frame.received_at,
                    decode_time: started.elapsed(),
                };
                let replaced = {
                    let mut q = shared.queue.lock().expect("lock");
                    q.push_back(decoded);
                    let over = q.len().saturating_sub(PLAYOUT_MAX);
                    q.drain(..over);
                    over > 0
                };
                let mut s = shared.stats.lock().expect("lock");
                s.decoded += 1;
                s.replaced += replaced as u64;
                drop(s);
                ctx.request_repaint();
            }
            Ok(None) => {}
            Err(e) => {
                errors_in_a_row += 1;
                log::warn!("decode error on frame {}: {e}", frame.frame_id);
                {
                    let mut s = shared.stats.lock().expect("lock");
                    s.errors += 1;
                    s.last_error = Some(e);
                }
                session.request_keyframe();
                if errors_in_a_row > 120 {
                    *shared.state.lock().expect("lock") =
                        State::Ended("the video can't be decoded on this machine".into());
                    session.close();
                    ctx.request_repaint();
                    return;
                }
            }
        }
    }
}

/// Samples kept for one-second averages in the overlay.
#[derive(Default)]
pub struct Window {
    samples: VecDeque<(Instant, f64)>,
}

impl Window {
    pub fn push(&mut self, now: Instant, v: f64) {
        self.samples.push_back((now, v));
        while self
            .samples
            .front()
            .is_some_and(|(t, _)| now.duration_since(*t) > Duration::from_secs(1))
        {
            self.samples.pop_front();
        }
    }

    pub fn count(&self, now: Instant) -> usize {
        self.samples
            .iter()
            .filter(|(t, _)| now.duration_since(*t) <= Duration::from_secs(1))
            .count()
    }

    pub fn sum(&self, now: Instant) -> f64 {
        self.samples
            .iter()
            .filter(|(t, _)| now.duration_since(*t) <= Duration::from_secs(1))
            .map(|(_, v)| v)
            .sum()
    }

    pub fn max(&self) -> Option<f64> {
        self.samples.iter().map(|(_, v)| *v).reduce(f64::max)
    }

    pub fn mean(&self) -> Option<f64> {
        (!self.samples.is_empty())
            .then(|| self.samples.iter().map(|(_, v)| v).sum::<f64>() / self.samples.len() as f64)
    }
}

/// `now` on the shared session clock.
pub fn now_us() -> u64 {
    clock::now_us()
}
