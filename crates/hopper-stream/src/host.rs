//! Host side: accept sessions, check who is connecting, and stream frames
//! from a [`Source`] to the client.

use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use hopper_proto::{
    AudioPacketHeader, ClientMessage, Codec, Hello, HostMessage, HostStats, InputEvent,
    PROTOCOL_VERSION, Welcome,
};
use quinn::{Connection, Endpoint, SendDatagramError};
use tokio::sync::mpsc;

use crate::fragment::fragment;
use crate::{Error, clock, close, framing, quic};

/// Decides whether a remote address may open a session. `Ok` carries a name
/// for logs (e.g. `you@example.com on macbook-air`), `Err` the reason.
pub trait Authorize: Send + Sync + 'static {
    fn authorize(
        &self,
        remote: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>>;
}

/// Lets everyone in. Only for tests and `--allow-any` debugging.
pub struct AllowAll;

impl Authorize for AllowAll {
    fn authorize(
        &self,
        remote: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async move { Ok(format!("{remote} (unchecked)")) })
    }
}

/// Who is watching this host right now. Clones share state, so the app can
/// keep one and show it while [`serve_with`] updates it.
#[derive(Clone, Default)]
pub struct Viewers(Arc<Mutex<ViewersInner>>);

#[derive(Default)]
struct ViewersInner {
    current: Option<(Viewer, Connection)>,
    changed: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// A client with a running session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Viewer {
    /// From [`Authorize`], e.g. `you@example.com on macbook-air`.
    pub who: String,
    /// The name the client sent in its [`Hello`].
    pub client_name: String,
    pub since: SystemTime,
}

impl Viewers {
    /// `changed` runs whenever a session starts or ends.
    pub fn on_change(&self, changed: impl Fn() + Send + Sync + 'static) {
        self.0.lock().expect("viewers lock").changed = Some(Arc::new(changed));
    }

    pub fn current(&self) -> Option<Viewer> {
        self.0
            .lock()
            .expect("viewers lock")
            .current
            .as_ref()
            .map(|(v, _)| v.clone())
    }

    /// Ends the current session, if any. The client sees why.
    pub fn disconnect(&self) {
        let conn = self.0.lock().expect("viewers lock").current.take();
        if let Some((_, conn)) = conn {
            conn.close(close::KICKED, b"the host ended the session");
            self.notify();
        }
    }

    fn set(&self, viewer: Viewer, conn: &Connection) {
        self.0.lock().expect("viewers lock").current = Some((viewer, conn.clone()));
        self.notify();
    }

    fn clear(&self, conn: &Connection) {
        let cleared = {
            let mut inner = self.0.lock().expect("viewers lock");
            let mine = inner
                .current
                .as_ref()
                .is_some_and(|(_, c)| c.stable_id() == conn.stable_id());
            if mine {
                inner.current = None;
            }
            mine
        };
        if cleared {
            self.notify();
        }
    }

    fn notify(&self) {
        let changed = self.0.lock().expect("viewers lock").changed.clone();
        if let Some(f) = changed {
            f();
        }
    }
}

/// What a source reports once capture and encode are running.
pub struct Started {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Shown in the client's stats overlay.
    pub encoder: String,
    /// Dropped (on a blocking thread) when the session ends; stops capture.
    pub guard: Box<dyn Send>,
    /// Puts the client's keyboard and mouse onto the streamed display.
    /// `None` makes the session view-only.
    pub input: Option<Box<dyn Input>>,
    /// Shared with the client (text only). `None` disables clipboard sync.
    pub clipboard: Option<Box<dyn Clipboard>>,
    /// Describes the sound source when the source sends audio with
    /// [`FrameSink::send_audio`] (only if [`Hello::audio`] asked for it).
    pub audio: Option<String>,
}

/// Clipboard text larger than this isn't synced.
pub const MAX_CLIPBOARD: usize = 1 << 20;
/// How often the host looks for a new copy.
const CLIPBOARD_POLL: Duration = Duration::from_millis(500);

/// The host's clipboard, as text with `\n` line endings.
pub trait Clipboard: Send + 'static {
    /// Current text, or `None` if there is none (or it isn't text).
    fn get(&mut self) -> Option<String>;
    fn set(&mut self, text: &str);
}

/// Injects the client's keyboard and mouse into this machine. Calls come
/// from the session task and should return quickly.
pub trait Input: Send + 'static {
    /// Anything but [`InputEvent::ReleaseAll`], which arrives as
    /// [`Input::release_all`].
    fn event(&mut self, event: &InputEvent);
    /// Let go of every key and button this session is holding down. Also
    /// called when the session ends, so nothing stays stuck.
    fn release_all(&mut self);
}

/// Produces encoded video for a session: capture + encoder, or a test
/// pattern. `start` runs on a blocking thread and may take a while.
pub trait Source: Send + Sync + 'static {
    fn start(&self, hello: &Hello, sink: FrameSink) -> Result<Started, String>;
}

/// One encoded frame handed to [`FrameSink::send`].
pub struct VideoFrame<'a> {
    /// Annex B, with parameter sets in front of every keyframe.
    pub data: &'a [u8],
    pub keyframe: bool,
    /// [`clock::now_us`] when the frame was captured.
    pub capture_time_us: u64,
    /// Capture-to-encoded time, for the stats overlay.
    pub encode_time: Duration,
}

/// Video allowed to wait in QUIC's send queue before new non-keyframes are
/// skipped: about this many average frames, and never less than
/// [`QUEUE_MIN`]. Anything queued behind that only arrives late.
const QUEUE_FRAMES: usize = 3;
const QUEUE_MIN: usize = 64 * 1024;

#[derive(Default)]
struct Window {
    /// Frames skipped because the send queue was too deep.
    skipped: u32,
    /// Deepest send queue seen, in bytes.
    queue_max: usize,
    frames: u32,
    bytes: u64,
    keyframes: u32,
    encode_us: u64,
    started: Option<Instant>,
}

struct SinkInner {
    conn: Connection,
    next_frame: AtomicU32,
    next_audio: AtomicU32,
    keyframe_wanted: AtomicBool,
    closed: AtomicBool,
    /// Running average size of non-keyframes, in bytes.
    avg_frame: AtomicUsize,
    window: Mutex<Window>,
}

/// Where a source sends encoded frames. Cheap to clone and safe to call from
/// any thread (encoder callbacks included); it sends datagrams directly.
#[derive(Clone)]
pub struct FrameSink(Arc<SinkInner>);

impl FrameSink {
    pub fn new(conn: Connection) -> Self {
        FrameSink(Arc::new(SinkInner {
            conn,
            next_frame: AtomicU32::new(0),
            next_audio: AtomicU32::new(0),
            // The first frame of a session has to be a keyframe.
            keyframe_wanted: AtomicBool::new(true),
            closed: AtomicBool::new(false),
            avg_frame: AtomicUsize::new(0),
            window: Mutex::new(Window::default()),
        }))
    }

    /// True once per keyframe request: the source should make its next
    /// frame a keyframe. Requests come from the client after loss, from the
    /// start of the session, and from frames this sink had to skip.
    pub fn take_keyframe_request(&self) -> bool {
        self.0.keyframe_wanted.swap(false, Ordering::AcqRel)
    }

    /// Whether a keyframe request is waiting, without taking it. Lets a
    /// source re-encode its last frame when the screen is idle.
    pub fn keyframe_pending(&self) -> bool {
        self.0.keyframe_wanted.load(Ordering::Acquire)
    }

    pub fn request_keyframe(&self) {
        self.0.keyframe_wanted.store(true, Ordering::Release);
    }

    /// The session is over; the source can stop.
    pub fn is_closed(&self) -> bool {
        self.0.closed.load(Ordering::Acquire)
    }

    fn mark_closed(&self) {
        self.0.closed.store(true, Ordering::Release);
    }

    /// Fragments the frame and queues its datagrams. Returns false once the
    /// session is closed.
    ///
    /// If the network is backed up and a non-keyframe doesn't fit in the
    /// send buffer, the frame is skipped (its id is still used, so the client
    /// sees the gap) and the next frame is requested as a keyframe. Queueing
    /// it would only add latency.
    pub fn send(&self, frame: VideoFrame<'_>) -> bool {
        if self.is_closed() {
            return false;
        }
        let conn = &self.0.conn;
        if let Some(reason) = conn.close_reason() {
            log::debug!("frame not sent, connection closed: {reason}");
            self.mark_closed();
            return false;
        }
        let Some(max) = conn.max_datagram_size() else {
            log::error!("the client does not accept QUIC datagrams");
            self.mark_closed();
            return false;
        };
        let id = self.0.next_frame.fetch_add(1, Ordering::Relaxed);
        let dgrams = match fragment(id, frame.keyframe, frame.capture_time_us, frame.data, max) {
            Ok(d) => d,
            Err(e) => {
                log::warn!("frame {id} skipped: {e}");
                self.request_keyframe();
                return true;
            }
        };
        let total: usize = dgrams.iter().map(|d| d.len()).sum();
        // What is still waiting from earlier frames. Congestion control lets
        // datagrams out at the rate the network takes; when that is slower
        // than the video, every frame queued behind arrives later than the
        // last, so skip it and catch up with a keyframe instead.
        let queued = quic::DATAGRAM_SEND_BUFFER.saturating_sub(conn.datagram_send_buffer_space());
        let avg = self.0.avg_frame.load(Ordering::Relaxed);
        let budget = (avg * QUEUE_FRAMES).max(QUEUE_MIN);
        {
            let mut w = self.0.window.lock().expect("sink stats lock");
            w.queue_max = w.queue_max.max(queued);
        }
        if !frame.keyframe {
            self.0.avg_frame.store(
                if avg == 0 {
                    total
                } else {
                    (avg * 7 + total) / 8
                },
                Ordering::Relaxed,
            );
            if queued > budget || total > conn.datagram_send_buffer_space() {
                log::debug!("frame {id} skipped: {queued} bytes still queued");
                self.0.window.lock().expect("sink stats lock").skipped += 1;
                self.request_keyframe();
                return true;
            }
        }
        for d in dgrams {
            match conn.send_datagram(d) {
                Ok(()) => {}
                Err(SendDatagramError::ConnectionLost(_)) => {
                    self.mark_closed();
                    return false;
                }
                Err(e) => {
                    log::warn!("frame {id}: {e}");
                    self.request_keyframe();
                    break;
                }
            }
        }
        let mut w = self.0.window.lock().expect("sink stats lock");
        w.started.get_or_insert_with(Instant::now);
        w.frames += 1;
        w.bytes += frame.data.len() as u64;
        w.keyframes += frame.keyframe as u32;
        w.encode_us += frame.encode_time.as_micros() as u64;
        true
    }

    /// Sends one Opus packet (10 ms, 48 kHz stereo). Returns false once the
    /// session is closed. Dropped if the network is backed up: late audio
    /// is worse than a short gap.
    pub fn send_audio(&self, opus: &[u8], capture_time_us: u64) -> bool {
        if self.is_closed() {
            return false;
        }
        let conn = &self.0.conn;
        let seq = self.0.next_audio.fetch_add(1, Ordering::Relaxed);
        let mut header = [0u8; AudioPacketHeader::LEN];
        AudioPacketHeader {
            seq,
            capture_time_us,
        }
        .write(&mut header);
        let mut d = Vec::with_capacity(header.len() + opus.len());
        d.extend_from_slice(&header);
        d.extend_from_slice(opus);
        if conn.max_datagram_size().is_none_or(|m| d.len() > m)
            || d.len() > conn.datagram_send_buffer_space()
        {
            return true;
        }
        match conn.send_datagram(d.into()) {
            Err(SendDatagramError::ConnectionLost(_)) => {
                self.mark_closed();
                false
            }
            _ => true,
        }
    }

    /// Numbers since the last call, for [`HostMessage::Stats`].
    fn take_stats(&self) -> HostStats {
        let mut w = self.0.window.lock().expect("sink stats lock");
        let window = std::mem::take(&mut *w);
        w.started = Some(Instant::now());
        drop(w);
        if window.skipped > 0 {
            log::info!(
                "skipped {} frames: the network took video slower than it was made (up to {} KB queued)",
                window.skipped,
                window.queue_max / 1024
            );
        }
        let secs = window
            .started
            .map(|s| s.elapsed().as_secs_f32())
            .filter(|s| *s > 0.0)
            .unwrap_or(1.0);
        HostStats {
            fps: window.frames as f32 / secs,
            bitrate_bps: (window.bytes as f32 * 8.0 / secs) as u32,
            encode_ms: if window.frames > 0 {
                window.encode_us as f32 / window.frames as f32 / 1000.0
            } else {
                0.0
            },
            keyframes: window.keyframes,
        }
    }
}

/// Accepts sessions on `endpoint` until it is closed. One session at a time:
/// a new client replaces the current one (you moved to another machine).
pub async fn serve(
    endpoint: Endpoint,
    host_name: String,
    auth: Arc<dyn Authorize>,
    source: Arc<dyn Source>,
) {
    serve_with(endpoint, host_name, auth, source, Viewers::default()).await
}

/// [`serve`], keeping `viewers` up to date with who is connected.
pub async fn serve_with(
    endpoint: Endpoint,
    host_name: String,
    auth: Arc<dyn Authorize>,
    source: Arc<dyn Source>,
    viewers: Viewers,
) {
    let current: Arc<Mutex<Option<Connection>>> = Arc::new(Mutex::new(None));
    while let Some(incoming) = endpoint.accept().await {
        let (auth, source, current, host_name, viewers) = (
            auth.clone(),
            source.clone(),
            current.clone(),
            host_name.clone(),
            viewers.clone(),
        );
        tokio::spawn(async move {
            let remote = incoming.remote_address();
            let verdict = auth.authorize(remote).await;
            let conn = match incoming.accept() {
                Ok(connecting) => match connecting.await {
                    Ok(c) => c,
                    Err(e) => {
                        log::info!("{remote}: handshake failed: {e}");
                        return;
                    }
                },
                Err(e) => {
                    log::info!("{remote}: {e}");
                    return;
                }
            };
            let who = match verdict {
                Ok(who) => who,
                Err(reason) => {
                    log::warn!("rejected {remote}: {reason}");
                    conn.close(close::UNAUTHORIZED, reason.as_bytes());
                    return;
                }
            };
            log::info!("session from {who}");
            if let Some(old) = current.lock().expect("lock").replace(conn.clone()) {
                old.close(close::REPLACED, b"another client connected to this host");
            }
            match session(&conn, host_name, source, &who, &viewers).await {
                Ok(()) => log::info!("session from {who} ended"),
                Err(e) => log::warn!("session from {who} ended: {e}"),
            }
            viewers.clear(&conn);
            let mut cur = current.lock().expect("lock");
            if cur
                .as_ref()
                .is_some_and(|c| c.stable_id() == conn.stable_id())
            {
                *cur = None;
            }
        });
    }
}

async fn session(
    conn: &Connection,
    host_name: String,
    source: Arc<dyn Source>,
    who: &str,
    viewers: &Viewers,
) -> Result<(), Error> {
    let (mut send, mut recv) = conn.accept_bi().await?;
    let hello = match framing::read::<ClientMessage, _>(&mut recv).await? {
        ClientMessage::Hello(h) => h,
        other => return Err(Error::Protocol(format!("expected Hello, got {other:?}"))),
    };
    if hello.protocol_version != PROTOCOL_VERSION {
        let reason = format!(
            "protocol version mismatch: client {}, host {PROTOCOL_VERSION}. Update both to the same Hopper build.",
            hello.protocol_version
        );
        let _ = framing::write(
            &mut send,
            &HostMessage::Bye {
                reason: reason.clone(),
            },
        )
        .await;
        conn.close(close::VERSION, reason.as_bytes());
        return Err(Error::Protocol(reason));
    }

    let sink = FrameSink::new(conn.clone());
    let started = {
        let (sink, hello) = (sink.clone(), hello.clone());
        tokio::task::spawn_blocking(move || source.start(&hello, sink))
            .await
            .map_err(|e| Error::Protocol(format!("source panicked: {e}")))?
    };
    let started = match started {
        Ok(s) => s,
        Err(reason) => {
            let _ = framing::write(
                &mut send,
                &HostMessage::Bye {
                    reason: reason.clone(),
                },
            )
            .await;
            let _ = send.finish();
            conn.close(close::HOST_ERROR, reason.as_bytes());
            return Err(Error::Refused(reason));
        }
    };
    log::info!(
        "streaming {}x{}@{} {:?} with {} to {}",
        started.width,
        started.height,
        started.fps,
        started.codec,
        started.encoder,
        hello.client_name
    );
    let welcome = Welcome {
        protocol_version: PROTOCOL_VERSION,
        host_name,
        codec: started.codec,
        width: started.width,
        height: started.height,
        fps: started.fps,
        encoder: started.encoder.clone(),
        audio: started.audio.clone().filter(|_| hello.audio),
    };
    viewers.set(
        Viewer {
            who: who.to_string(),
            client_name: hello.client_name.clone(),
            since: SystemTime::now(),
        },
        conn,
    );
    let guard = started.guard;
    let mut input = started.input;
    if input.is_none() {
        log::info!("view-only session: this source can't inject input");
    }
    let mut clip = started.clipboard.map(ClipSync::new);
    let result = run(conn, &sink, &mut send, recv, welcome, &mut input, &mut clip).await;
    if let Some(i) = input.as_mut() {
        i.release_all();
    }
    sink.mark_closed();
    // Stopping capture can block (it waits for the capture thread).
    let _ = tokio::task::spawn_blocking(move || drop(guard)).await;
    result
}

async fn run(
    conn: &Connection,
    sink: &FrameSink,
    send: &mut quinn::SendStream,
    mut recv: quinn::RecvStream,
    welcome: Welcome,
    input: &mut Option<Box<dyn Input>>,
    clip: &mut Option<ClipSync>,
) -> Result<(), Error> {
    framing::write(send, &HostMessage::Welcome(welcome)).await?;

    // Reading a framed message isn't cancel-safe, so it gets its own task.
    let (tx, mut rx) = mpsc::unbounded_channel();
    let reader = tokio::spawn(async move {
        loop {
            let msg = framing::read::<ClientMessage, _>(&mut recv).await;
            let end = msg.is_err();
            if tx.send(msg).is_err() || end {
                break;
            }
        }
    });

    let mut stats = tokio::time::interval(Duration::from_secs(1));
    stats.tick().await;
    let mut clip_poll = tokio::time::interval(CLIPBOARD_POLL);
    clip_poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let result = loop {
        tokio::select! {
            msg = rx.recv() => match msg {
                Some(Ok(ClientMessage::RequestKeyframe)) => sink.request_keyframe(),
                Some(Ok(ClientMessage::Ping { client_time_us })) => {
                    let pong = HostMessage::Pong { client_time_us, host_time_us: clock::now_us() };
                    if let Err(e) = framing::write(send, &pong).await {
                        break Err(e.into());
                    }
                }
                Some(Ok(ClientMessage::Input(ev))) => {
                    if let Some(i) = input.as_mut() {
                        match ev {
                            InputEvent::ReleaseAll => i.release_all(),
                            ev => i.event(&ev),
                        }
                    }
                }
                Some(Ok(ClientMessage::Clipboard(text))) => {
                    if let Some(c) = clip.as_mut() {
                        c.set_from_client(text);
                    }
                }
                // Bitrate adaptation is M3.
                Some(Ok(_)) => {}
                Some(Err(framing::FramingError::Closed)) | None => break Ok(()),
                Some(Err(e)) => break Err(e.into()),
            },
            _ = clip_poll.tick(), if clip.is_some() => {
                if let Some(text) = clip.as_mut().and_then(ClipSync::changed)
                    && let Err(e) = framing::write(send, &HostMessage::Clipboard(text)).await
                {
                    break Err(e.into());
                }
            }
            _ = stats.tick() => {
                if let Err(e) = framing::write(send, &HostMessage::Stats(sink.take_stats())).await {
                    break Err(e.into());
                }
            }
            e = conn.closed() => break match e {
                quinn::ConnectionError::ApplicationClosed(_) | quinn::ConnectionError::LocallyClosed => Ok(()),
                e => Err(e.into()),
            },
        }
    };
    reader.abort();
    conn.close(close::DONE, b"");
    result
}

/// Keeps the two clipboards in step without echoing: text that came from
/// the client isn't sent back, and what was on the host's clipboard before
/// the session isn't pushed onto the client's.
struct ClipSync {
    clipboard: Box<dyn Clipboard>,
    last: Option<String>,
}

impl ClipSync {
    fn new(mut clipboard: Box<dyn Clipboard>) -> Self {
        let last = clipboard.get();
        Self { clipboard, last }
    }

    fn set_from_client(&mut self, text: String) {
        if text.len() > MAX_CLIPBOARD || self.last.as_ref() == Some(&text) {
            return;
        }
        self.clipboard.set(&text);
        self.last = Some(text);
    }

    /// New text copied on the host since the last call.
    fn changed(&mut self) -> Option<String> {
        let now = self.clipboard.get()?;
        if self.last.as_ref() == Some(&now) {
            return None;
        }
        self.last = Some(now.clone());
        if now.len() > MAX_CLIPBOARD {
            log::info!("not syncing {} KB of copied text", now.len() / 1024);
            return None;
        }
        Some(now)
    }
}
