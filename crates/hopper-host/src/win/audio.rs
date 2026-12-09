//! System sound on Windows: WASAPI loopback of the default output device
//! (what you'd hear from the speakers), Opus-encoded for the client.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use hopper_stream::clock;
use hopper_stream::host::FrameSink;

/// Stops capture when dropped.
pub struct Capture {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Starts loopback capture. Returns a description for the client and the
/// guard. The cpal stream lives on its own thread (it isn't `Send`).
pub fn start(sink: FrameSink) -> Result<(String, Capture), String> {
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_tx, ready_rx) = mpsc::channel();
    let thread = {
        let stop = stop.clone();
        std::thread::Builder::new()
            .name("audio-capture".into())
            .spawn(move || match open(sink) {
                Ok((desc, stream)) => {
                    let _ = ready_tx.send(Ok(desc));
                    while !stop.load(Ordering::Acquire) {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                    drop(stream);
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| e.to_string())?
    };
    let capture = Capture {
        stop,
        thread: Some(thread),
    };
    let desc = ready_rx
        .recv_timeout(Duration::from_secs(5))
        .map_err(|_| "sound capture didn't start".to_string())??;
    Ok((desc, capture))
}

fn open(sink: FrameSink) -> Result<(String, cpal::Stream), String> {
    let device = cpal::default_host()
        .default_output_device()
        .ok_or("no sound output device to capture")?;
    let name = device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "speakers".into());
    let supported = device
        .default_output_config()
        .map_err(|e| format!("{name}: {e}"))?;
    let config = supported.config();
    let (rate, channels) = (config.sample_rate, config.channels as usize);
    let mut encoder = hopper_audio::Encoder::new(rate, channels)?;
    let err = |e| log::warn!("sound capture: {e}");
    // Building an input stream on an output device makes cpal's WASAPI
    // backend open it in loopback mode.
    let stream = match supported.sample_format() {
        cpal::SampleFormat::F32 => device.build_input_stream(
            config,
            move |pcm: &[f32], _| {
                let now = clock::now_us();
                encoder.push(pcm, |p| {
                    sink.send_audio(p, now);
                });
            },
            err,
            None,
        ),
        cpal::SampleFormat::I16 => {
            let mut buf = Vec::new();
            device.build_input_stream(
                config,
                move |pcm: &[i16], _| {
                    let now = clock::now_us();
                    buf.clear();
                    buf.extend(pcm.iter().map(|v| *v as f32 / 32768.0));
                    encoder.push(&buf, |p| {
                        sink.send_audio(p, now);
                    });
                },
                err,
                None,
            )
        }
        other => return Err(format!("{name}: unsupported sample format {other:?}")),
    }
    .map_err(|e| format!("{name}: {e}"))?;
    stream.play().map_err(|e| format!("{name}: {e}"))?;
    let desc = format!("{name} (WASAPI loopback, {rate} Hz, {channels} ch)");
    log::info!("capturing sound: {desc}");
    Ok((desc, stream))
}
