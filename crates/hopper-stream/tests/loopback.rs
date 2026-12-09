//! A host and a client talking over QUIC on localhost.

use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use hopper_proto::{InputEvent, MouseButton};
use hopper_stream::host::{
    self, AllowAll, Authorize, Clipboard, FrameSink, Input, Source, Started, VideoFrame, Viewers,
};
use hopper_stream::{Codec, Error, Hello, client, clock, quic};

/// Input the host received, across all test sessions (only one test sends any).
static INPUT_LOG: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// One clipboard shared by every test session; only the clipboard test
/// changes it.
static CLIPBOARD: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

struct TestClipboard;
impl Clipboard for TestClipboard {
    fn get(&mut self) -> Option<String> {
        CLIPBOARD.lock().unwrap().clone()
    }
    fn set(&mut self, text: &str) {
        *CLIPBOARD.lock().unwrap() = Some(text.to_string());
    }
}

/// Logs only sessions that sent input, so other tests' sessions ending
/// don't interleave their release calls.
#[derive(Default)]
struct LogInput {
    active: bool,
}
impl Input for LogInput {
    fn event(&mut self, event: &InputEvent) {
        self.active = true;
        INPUT_LOG.lock().unwrap().push(format!("{event:?}"));
    }
    fn release_all(&mut self) {
        if self.active {
            INPUT_LOG.lock().unwrap().push("release_all".into());
        }
    }
}

/// Emits numbered frames: big keyframes on request, small frames otherwise.
struct Numbers;

struct Stop(Arc<AtomicBool>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

fn payload(n: u32, key: bool) -> Vec<u8> {
    let len = if key { 50_000 } else { 3_000 };
    let mut v = n.to_le_bytes().to_vec();
    v.extend((0..len).map(|i| (i as u32 ^ n) as u8));
    v
}

impl Source for Numbers {
    fn start(&self, hello: &Hello, sink: FrameSink) -> Result<Started, String> {
        assert_eq!(hello.client_name, "test-client");
        let stop = Arc::new(AtomicBool::new(false));
        let s = stop.clone();
        let audio = hello.audio;
        std::thread::spawn(move || {
            let mut n = 0u32;
            while !s.load(Ordering::Acquire) {
                let key = sink.take_keyframe_request();
                let data = payload(n, key);
                if !sink.send(VideoFrame {
                    data: &data,
                    keyframe: key,
                    capture_time_us: clock::now_us(),
                    encode_time: Duration::from_millis(2),
                }) {
                    break;
                }
                if audio && !sink.send_audio(&[n as u8; 40], clock::now_us()) {
                    break;
                }
                n += 1;
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        Ok(Started {
            codec: Codec::H264,
            width: 640,
            height: 360,
            fps: 200,
            encoder: "numbers".into(),
            guard: Box::new(Stop(stop)),
            input: Some(Box::<LogInput>::default()),
            clipboard: Some(Box::new(TestClipboard)),
            audio: Some("numbers".into()),
        })
    }
}

struct Deny;
impl Authorize for Deny {
    fn authorize(
        &self,
        _: SocketAddr,
    ) -> Pin<Box<dyn Future<Output = Result<String, String>> + Send + '_>> {
        Box::pin(async { Err("node x belongs to someone else".to_string()) })
    }
}

fn hello() -> Hello {
    Hello {
        protocol_version: hopper_proto::PROTOCOL_VERSION,
        client_name: "test-client".into(),
        codecs: vec![Codec::H264],
        max_width: 1920,
        max_height: 1080,
        max_fps: 60,
        audio: false,
    }
}

fn start_host(auth: Arc<dyn Authorize>) -> SocketAddr {
    let ep = quic::server("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = ep.local_addr().unwrap();
    tokio::spawn(host::serve(
        ep,
        "loopback-host".into(),
        auth,
        Arc::new(Numbers),
    ));
    addr
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streams_frames_and_honours_keyframe_requests() {
    let addr = start_host(Arc::new(AllowAll));
    let (session, frames) = client::connect(addr, hello()).await.unwrap();
    assert_eq!(session.welcome.host_name, "loopback-host");
    assert_eq!(session.welcome.encoder, "numbers");

    let frames = Arc::new(std::sync::Mutex::new(frames));
    let recv = |n: usize| {
        let frames = frames.clone();
        tokio::task::spawn_blocking(move || {
            let rx = frames.lock().unwrap();
            (0..n)
                .map(|_| rx.recv_timeout(Duration::from_secs(5)).expect("frame"))
                .collect::<Vec<_>>()
        })
    };

    let got = recv(20).await.unwrap();
    assert!(got[0].keyframe, "a session starts with a keyframe");
    for f in &got {
        let n = u32::from_le_bytes(f.data[..4].try_into().unwrap());
        assert_eq!(f.data, payload(n, f.keyframe), "frame {n} intact");
    }

    session.request_keyframe();
    let got = recv(40).await.unwrap();
    assert!(got.iter().any(|f| f.keyframe), "keyframe after request");

    // Stats and the clock offset arrive within a couple of seconds.
    tokio::time::sleep(Duration::from_millis(2200)).await;
    let s = session.stats();
    assert!(s.host.fps > 10.0, "host stats: {s:?}");
    assert!(s.bitrate_bps > 0);
    assert!(s.max_datagram >= 1000);
    let local = session
        .host_to_local_us(clock::now_us())
        .expect("offset measured");
    // Same process, same clock: the offset is about zero.
    assert!(local.abs_diff(clock::now_us()) < 50_000);
    assert!(session.ended().is_none());
    drop(frames);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rejection_reason_reaches_the_client() {
    let addr = start_host(Arc::new(Deny));
    match client::connect(addr, hello()).await {
        Err(Error::Refused(reason)) => {
            assert!(reason.contains("belongs to someone else"), "{reason}")
        }
        Err(e) => panic!("wrong error: {e}"),
        Ok(_) => panic!("should be refused"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_client_replaces_the_old_one() {
    let addr = start_host(Arc::new(AllowAll));
    let (first, _f1) = client::connect(addr, hello()).await.unwrap();
    let (_second, f2) = client::connect(addr, hello()).await.unwrap();
    tokio::task::spawn_blocking(move || f2.recv_timeout(Duration::from_secs(5)).unwrap())
        .await
        .unwrap();
    for _ in 0..50 {
        if first.ended().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let why = first.ended().expect("first session ended");
    assert!(why.contains("another client"), "{why}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_sees_who_is_connected_and_can_end_it() {
    let ep = quic::server("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = ep.local_addr().unwrap();
    let viewers = Viewers::default();
    let changes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let c = changes.clone();
    viewers.on_change(move || {
        c.fetch_add(1, Ordering::SeqCst);
    });
    tokio::spawn(host::serve_with(
        ep,
        "loopback-host".into(),
        Arc::new(AllowAll),
        Arc::new(Numbers),
        viewers.clone(),
    ));
    assert!(viewers.current().is_none());
    let (session, _frames) = client::connect(addr, hello()).await.unwrap();
    let mut seen = None;
    for _ in 0..50 {
        seen = viewers.current();
        if seen.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let v = seen.expect("viewer listed");
    assert_eq!(v.client_name, "test-client");
    assert!(v.who.contains("unchecked"), "{}", v.who);

    viewers.disconnect();
    assert!(viewers.current().is_none());
    for _ in 0..50 {
        if session.ended().is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let why = session.ended().expect("session ended");
    assert!(why.contains("host ended"), "{why}");
    assert!(changes.load(Ordering::SeqCst) >= 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn version_mismatch_is_explained() {
    let addr = start_host(Arc::new(AllowAll));
    let mut h = hello();
    h.protocol_version = 1;
    match client::connect(addr, h).await {
        Err(Error::Refused(reason)) => assert!(reason.contains("version"), "{reason}"),
        Err(e) => panic!("wrong error: {e}"),
        Ok(_) => panic!("should be refused"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn input_reaches_the_host_in_order_and_is_released_at_the_end() {
    let addr = start_host(Arc::new(AllowAll));
    let (session, _frames) = client::connect(addr, hello()).await.unwrap();
    session.send_input(InputEvent::MouseMove { x: 0.25, y: 0.5 });
    session.send_input(InputEvent::MouseButton {
        button: MouseButton::Left,
        down: true,
    });
    session.send_input(InputEvent::Key {
        hid_usage: hopper_proto::hid::letter('a'),
        down: true,
    });
    session.send_input(InputEvent::ReleaseAll);
    let want = [
        "MouseMove { x: 0.25, y: 0.5 }",
        "MouseButton { button: Left, down: true }",
        "Key { hid_usage: 4, down: true }",
        "release_all",
    ];
    for _ in 0..100 {
        if INPUT_LOG.lock().unwrap().len() >= want.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(INPUT_LOG.lock().unwrap()[..want.len()], want);

    session.close();
    for _ in 0..100 {
        if INPUT_LOG.lock().unwrap().len() > want.len() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        INPUT_LOG.lock().unwrap().last().map(String::as_str),
        Some("release_all"),
        "keys are released when the session ends"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn clipboard_syncs_both_ways_without_echo() {
    *CLIPBOARD.lock().unwrap() = Some("on the host before".into());
    let addr = start_host(Arc::new(AllowAll));
    let (session, _frames) = client::connect(addr, hello()).await.unwrap();

    // Client -> host.
    session.send_clipboard("from the client".into());
    for _ in 0..100 {
        if CLIPBOARD.lock().unwrap().as_deref() == Some("from the client") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        CLIPBOARD.lock().unwrap().as_deref(),
        Some("from the client")
    );

    // Host -> client, and neither the old host text nor the client's own
    // text comes back.
    *CLIPBOARD.lock().unwrap() = Some("copied on the host".into());
    let mut got = None;
    for _ in 0..100 {
        got = session.take_clipboard();
        if got.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(got.as_deref(), Some("copied on the host"));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(session.take_clipboard(), None, "no repeats");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn audio_packets_arrive_numbered_when_asked_for() {
    let addr = start_host(Arc::new(AllowAll));
    let (session, _frames) = client::connect(addr, hello()).await.unwrap();
    assert_eq!(session.welcome.audio, None, "not asked for");
    drop(session);

    let mut h = hello();
    h.audio = true;
    let (session, _frames) = client::connect(addr, h).await.unwrap();
    assert_eq!(session.welcome.audio.as_deref(), Some("numbers"));
    let got = Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let got = got.clone();
        session.on_audio(Box::new(move |seq, _t, opus| {
            got.lock().unwrap().push((seq, opus.len()));
        }));
    }
    for _ in 0..100 {
        if got.lock().unwrap().len() >= 20 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let got = got.lock().unwrap();
    assert!(got.len() >= 20, "{} packets", got.len());
    assert!(got.iter().all(|(_, len)| *len == 40));
    assert!(
        got.windows(2).all(|w| w[1].0 > w[0].0),
        "sequence numbers count up"
    );
}
