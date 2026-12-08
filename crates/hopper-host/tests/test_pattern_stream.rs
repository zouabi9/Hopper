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
    };
    let (session, frames) = client::connect(addr, hello).await.unwrap();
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
}
