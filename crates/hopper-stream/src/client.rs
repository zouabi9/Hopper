//! Client side: connect to a host, receive and reassemble frames, keep the
//! stream decodable (keyframe requests), and measure the connection.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use hopper_proto::{
    AudioPacketHeader, ClientMessage, Hello, HostMessage, HostStats, InputEvent, Welcome, datagram,
};
use quinn::{Connection, ConnectionError, Endpoint};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use crate::clock::{self, OffsetEstimator};
use crate::fragment::Reassembler;
use crate::{Error, framing, quic};

/// How long the host may take to start capture and answer.
const WELCOME_TIMEOUT: Duration = Duration::from_secs(20);
/// A frame still incomplete after this long is treated as lost.
const PARTIAL_MAX_AGE: Duration = Duration::from_millis(150);
/// Re-ask for a keyframe this often until one arrives.
const KEYFRAME_RETRY: Duration = Duration::from_millis(300);
/// Complete frames waiting for the decoder. More than a couple means the
/// decoder is behind; then frames are dropped and a keyframe requested.
const FRAME_QUEUE: usize = 16;

/// A complete, decodable-in-order frame.
#[derive(Debug)]
pub struct ReceivedFrame {
    pub frame_id: u32,
    pub keyframe: bool,
    /// Annex B.
    pub data: Vec<u8>,
    /// Host clock; see [`Session::host_to_local_us`].
    pub capture_time_us: u64,
    /// When the last fragment arrived.
    pub received_at: Instant,
}

/// Connection numbers for the stats overlay, refreshed every second.
#[derive(Debug, Clone, Default)]
pub struct NetStats {
    pub rtt: Duration,
    /// Video bits received in the last second.
    pub bitrate_bps: u64,
    /// Complete frames received in the last second.
    pub fps: f32,
    /// Frames lost since the session started.
    pub frames_lost: u64,
    /// Frames thrown away while waiting for a keyframe.
    pub frames_skipped: u64,
    pub keyframe_requests: u64,
    pub host: HostStats,
    /// Largest datagram the path allows right now.
    pub max_datagram: usize,
    /// QUIC packets the transport counted as lost since the session started.
    pub packets_lost: u64,
}

struct Shared {
    stats: Mutex<NetStats>,
    /// host clock - client clock, or i64::MIN until the first pong.
    offset_us: AtomicI64,
    need_keyframe: AtomicBool,
    ended: Mutex<Option<String>>,
    /// Newest text copied on the host, not yet taken.
    clipboard: Mutex<Option<String>>,
    audio: Mutex<Option<AudioHandler>>,
}

/// Called for each audio packet: sequence number, host capture time, Opus.
pub type AudioHandler = Box<dyn FnMut(u32, u64, &[u8]) + Send>;

/// An open session. Dropping it closes the connection.
pub struct Session {
    pub welcome: Welcome,
    pub remote: SocketAddr,
    conn: Connection,
    control: UnboundedSender<ClientMessage>,
    shared: Arc<Shared>,
    _endpoint: Endpoint,
}

/// Opens a session: QUIC handshake, Hello, wait for Welcome. Frames arrive
/// on the returned receiver, already in order and starting at a keyframe.
pub async fn connect(
    remote: SocketAddr,
    hello: Hello,
) -> Result<(Session, Receiver<ReceivedFrame>), Error> {
    let endpoint = quic::client(remote)?;
    let conn = endpoint
        .connect(remote, quic::SERVER_NAME)?
        .await
        .map_err(explain)?;
    let (mut send, mut recv) = conn.open_bi().await.map_err(explain)?;
    framing::write(&mut send, &ClientMessage::Hello(hello)).await?;

    let reply = tokio::select! {
        r = framing::read::<HostMessage, _>(&mut recv) => r,
        e = conn.closed() => return Err(explain(e)),
        _ = tokio::time::sleep(WELCOME_TIMEOUT) => {
            return Err(Error::Protocol("the host did not answer in time".into()))
        }
    };
    let welcome = match reply {
        Ok(HostMessage::Welcome(w)) => w,
        Ok(HostMessage::Bye { reason }) => return Err(Error::Refused(reason)),
        Ok(other) => return Err(Error::Protocol(format!("expected Welcome, got {other:?}"))),
        Err(e) => {
            // The host may have closed with a reason (e.g. WhoIs rejection).
            if let Some(reason) = conn.close_reason() {
                return Err(explain(reason));
            }
            return Err(e.into());
        }
    };

    let shared = Arc::new(Shared {
        stats: Mutex::new(NetStats::default()),
        offset_us: AtomicI64::new(i64::MIN),
        need_keyframe: AtomicBool::new(false),
        ended: Mutex::new(None),
        clipboard: Mutex::new(None),
        audio: Mutex::new(None),
    });
    let (control, control_rx) = unbounded_channel();
    // Measure the clock offset right away so latency shows up quickly.
    let _ = control.send(ClientMessage::Ping {
        client_time_us: clock::now_us(),
    });
    let (frames_tx, frames_rx) = sync_channel(FRAME_QUEUE);

    tokio::spawn(write_control(send, control_rx));
    let estimator = Arc::new(Mutex::new(OffsetEstimator::default()));
    tokio::spawn(read_control(recv, shared.clone(), estimator));
    tokio::spawn(receive_video(
        conn.clone(),
        shared.clone(),
        control.clone(),
        frames_tx,
    ));
    {
        let (conn, shared) = (conn.clone(), shared.clone());
        tokio::spawn(async move {
            let e = conn.closed().await;
            let msg = match explain(e) {
                Error::Refused(r) => r,
                other => other.to_string(),
            };
            shared.ended.lock().expect("lock").get_or_insert(msg);
        });
    }

    Ok((
        Session {
            welcome,
            remote,
            conn,
            control,
            shared,
            _endpoint: endpoint,
        },
        frames_rx,
    ))
}

impl Session {
    /// Ask for a keyframe, e.g. after a decode error. Frames are dropped
    /// until it arrives.
    pub fn request_keyframe(&self) {
        self.shared.need_keyframe.store(true, Ordering::Release);
        let _ = self.control.send(ClientMessage::RequestKeyframe);
    }

    /// Sends keyboard or mouse input to the host, in order.
    pub fn send_input(&self, event: InputEvent) {
        let _ = self.control.send(ClientMessage::Input(event));
    }

    /// Where audio packets go (if the host sends audio); replaces any
    /// earlier handler. Runs on the network task, so keep it quick.
    pub fn on_audio(&self, handler: AudioHandler) {
        *self.shared.audio.lock().expect("lock") = Some(handler);
    }

    /// Puts text on the host's clipboard.
    pub fn send_clipboard(&self, text: String) {
        if text.len() <= crate::host::MAX_CLIPBOARD {
            let _ = self.control.send(ClientMessage::Clipboard(text));
        }
    }

    /// Text copied on the host since the last call.
    pub fn take_clipboard(&self) -> Option<String> {
        self.shared.clipboard.lock().expect("lock").take()
    }

    pub fn stats(&self) -> NetStats {
        self.shared.stats.lock().expect("lock").clone()
    }

    /// Converts a host timestamp to this machine's [`clock::now_us`] scale,
    /// once a ping has measured the offset.
    pub fn host_to_local_us(&self, host_us: u64) -> Option<u64> {
        let off = self.shared.offset_us.load(Ordering::Acquire);
        (off != i64::MIN).then(|| (host_us as i64 - off).max(0) as u64)
    }

    /// Why the session ended, once it has.
    pub fn ended(&self) -> Option<String> {
        self.shared.ended.lock().expect("lock").clone()
    }

    pub fn close(&self) {
        self.conn.close(crate::close::DONE, b"client disconnected");
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.close();
    }
}

/// Turns QUIC's errors into something a person can act on.
fn explain(e: ConnectionError) -> Error {
    match e {
        ConnectionError::ApplicationClosed(c) => {
            let reason = String::from_utf8_lossy(&c.reason).into_owned();
            if c.error_code == crate::close::UNAUTHORIZED {
                Error::Refused(format!("not allowed: {reason}"))
            } else if reason.is_empty() {
                Error::Refused("the host ended the session".into())
            } else {
                Error::Refused(reason)
            }
        }
        ConnectionError::TimedOut => Error::Protocol(
            "the host did not respond. Is hopper-host running there, and is UDP port 9010 allowed through its firewall?"
                .into(),
        ),
        e => Error::Connection(e),
    }
}

async fn write_control(
    mut send: quinn::SendStream,
    mut rx: tokio::sync::mpsc::UnboundedReceiver<ClientMessage>,
) {
    while let Some(msg) = rx.recv().await {
        if framing::write(&mut send, &msg).await.is_err() {
            break;
        }
    }
    let _ = send.finish();
}

async fn read_control(
    mut recv: quinn::RecvStream,
    shared: Arc<Shared>,
    estimator: Arc<Mutex<OffsetEstimator>>,
) {
    loop {
        match framing::read::<HostMessage, _>(&mut recv).await {
            Ok(HostMessage::Pong {
                client_time_us,
                host_time_us,
            }) => {
                let mut e = estimator.lock().expect("lock");
                e.add(client_time_us, host_time_us, clock::now_us());
                if let Some(off) = e.offset_us() {
                    shared.offset_us.store(off, Ordering::Release);
                }
            }
            Ok(HostMessage::Stats(s)) => shared.stats.lock().expect("lock").host = s,
            Ok(HostMessage::Clipboard(text)) => {
                *shared.clipboard.lock().expect("lock") = Some(text);
            }
            Ok(HostMessage::Bye { reason }) => {
                shared.ended.lock().expect("lock").get_or_insert(reason);
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
}

async fn receive_video(
    conn: Connection,
    shared: Arc<Shared>,
    control: UnboundedSender<ClientMessage>,
    frames: SyncSender<ReceivedFrame>,
) {
    let mut reasm = Reassembler::new();
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    let mut last_request: Option<Instant> = None;
    let mut window_start = Instant::now();
    let (mut window_bytes, mut window_frames) = (0u64, 0u32);
    let (mut lost, mut skipped, mut requests) = (0u64, 0u64, 0u64);

    let ask = |last: &mut Option<Instant>, requests: &mut u64| {
        if last.is_none_or(|t| t.elapsed() >= KEYFRAME_RETRY) {
            *last = Some(Instant::now());
            *requests += 1;
            let _ = control.send(ClientMessage::RequestKeyframe);
        }
    };

    loop {
        tokio::select! {
            d = conn.read_datagram() => {
                let Ok(d) = d else { break };
                if d.first() == Some(&datagram::AUDIO) {
                    if let Some((h, opus)) = AudioPacketHeader::read(&d)
                        && let Some(handler) = shared.audio.lock().expect("lock").as_mut()
                    {
                        handler(h.seq, h.capture_time_us, opus);
                    }
                    continue;
                }
                let now = Instant::now();
                window_bytes += d.len() as u64;
                let Some(f) = reasm.push(&d, now) else { continue };
                if f.after_loss {
                    lost += 1;
                    shared.need_keyframe.store(true, Ordering::Release);
                }
                if shared.need_keyframe.load(Ordering::Acquire) {
                    if !f.keyframe {
                        skipped += 1;
                        ask(&mut last_request, &mut requests);
                        continue;
                    }
                    shared.need_keyframe.store(false, Ordering::Release);
                }
                window_frames += 1;
                let frame = ReceivedFrame {
                    frame_id: f.frame_id,
                    keyframe: f.keyframe,
                    data: f.data,
                    capture_time_us: f.capture_time_us,
                    received_at: now,
                };
                match frames.try_send(frame) {
                    Ok(()) => {}
                    Err(TrySendError::Full(_)) => {
                        // The decoder fell behind; start over from a keyframe.
                        skipped += 1;
                        shared.need_keyframe.store(true, Ordering::Release);
                        ask(&mut last_request, &mut requests);
                    }
                    Err(TrySendError::Disconnected(_)) => break,
                }
            }
            _ = tick.tick() => {
                if reasm.expire(Instant::now(), PARTIAL_MAX_AGE) {
                    lost += 1;
                    shared.need_keyframe.store(true, Ordering::Release);
                }
                if shared.need_keyframe.load(Ordering::Acquire) {
                    ask(&mut last_request, &mut requests);
                }
                let elapsed = window_start.elapsed();
                if elapsed >= Duration::from_secs(1) {
                    let secs = elapsed.as_secs_f64();
                    let qs = conn.stats();
                    {
                        let mut s = shared.stats.lock().expect("lock");
                        s.rtt = conn.rtt();
                        s.bitrate_bps = (window_bytes as f64 * 8.0 / secs) as u64;
                        s.fps = (window_frames as f64 / secs) as f32;
                        s.frames_lost = lost;
                        s.frames_skipped = skipped;
                        s.keyframe_requests = requests;
                        s.max_datagram = conn.max_datagram_size().unwrap_or(0);
                        s.packets_lost = qs.path.lost_packets;
                    }
                    let _ = control.send(ClientMessage::Ping { client_time_us: clock::now_us() });
                    window_start = Instant::now();
                    window_bytes = 0;
                    window_frames = 0;
                }
            }
        }
    }
}
