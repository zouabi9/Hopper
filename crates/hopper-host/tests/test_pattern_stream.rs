//! End to end on one machine: the test-pattern source streams over QUIC and
//! every frame the client receives decodes.
#![cfg(feature = "software")]

use std::sync::Arc;
use std::time::Duration;

use hopper_host::session::HostPrefs;
use hopper_host::testpattern::TestPattern;
use hopper_proto::{Codec, Hello, PROTOCOL_VERSION};
use hopper_stream::host::{self, AllowAll};
use hopper_stream::{client, quic};
use openh264::decoder::Decoder;
use openh264::formats::YUVSource;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_pattern_streams_and_decodes() {
    let ep = quic::server("127.0.0.1:0".parse().unwrap()).unwrap();
    let addr = ep.local_addr().unwrap();
    tokio::spawn(host::serve(
        ep,
        "pattern-host".into(),
        Arc::new(AllowAll),
        Arc::new(TestPattern {
            prefs: HostPrefs::default(),
        }),
    ));
    let hello = Hello {
        protocol_version: PROTOCOL_VERSION,
        client_name: "test".into(),
        codecs: vec![Codec::H264],
        max_width: 640,
        max_height: 480,
        max_fps: 30,
        audio: true,
    };
    let (session, frames) = client::connect(addr, hello).await.unwrap();
    assert!(session.welcome.audio.is_some(), "the pattern beeps");
    let audio = Arc::new(std::sync::Mutex::new(Vec::new()));
    {
        let audio = audio.clone();
        let mut dec = hopper_audio::Decoder::new().unwrap();
        session.on_audio(Box::new(move |seq, _, opus| {
            let mut pcm = Vec::new();
            dec.decode(Some(opus), &mut pcm);
            let peak = pcm.iter().fold(0f32, |m, v| m.max(v.abs()));
            audio.lock().unwrap().push((seq, peak));
        }));
    }
    assert_eq!((session.welcome.width, session.welcome.height), (640, 360));
    assert_eq!(session.welcome.fps, 30);

    let sizes = tokio::task::spawn_blocking(move || {
        let mut dec = Decoder::new().unwrap();
        let mut sizes = Vec::new();
        for i in 0..15 {
            let f = frames.recv_timeout(Duration::from_secs(5)).expect("frame");
            if i == 0 {
                assert!(f.keyframe);
            }
            if let Some(img) = dec.decode(&f.data).expect("decodes") {
                sizes.push(img.dimensions());
            }
        }
        sizes
    })
    .await
    .unwrap();
    assert!(sizes.len() >= 14, "decoded {} of 15", sizes.len());
    assert!(sizes.iter().all(|s| *s == (640, 360)));

    // Half a second of frames at 30 fps took about as long: ~50 packets of
    // 10 ms audio, and one beep at the start of the first second.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let audio = audio.lock().unwrap();
    assert!(audio.len() >= 40, "{} audio packets", audio.len());
    assert!(
        audio.windows(2).all(|w| w[1].0 == w[0].0 + 1),
        "no gaps on localhost"
    );
    assert!(
        audio.iter().any(|(_, peak)| *peak > 0.1),
        "the beep is audible"
    );
}
