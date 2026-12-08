//! M0 spike: prove screen capture (and on Windows, hardware encode) from Rust.
//!
//! Windows: captures the primary monitor with Windows.Graphics.Capture and
//! encodes it through Media Foundation (which uses NVENC on an RTX card) to
//! `m0_capture.mp4`, timing every encoder submit.
//!
//! macOS: captures the main display with ScreenCaptureKit at native
//! resolution and hardware-encodes it with VideoToolbox to a raw
//! `m0_capture.h264` (or `.hevc`) Annex B file, timing every encoder submit
//! and the full submit-to-output encode latency.
//!
//! Usage: cargo run --release -p hopper-host --example m0_capture -- [seconds] [h264|hevc]
//!
//! Capture only delivers a frame when the screen changes, so play a 60 fps
//! video or drag a window around while it runs, or the fps will look low.

use std::time::Duration;

fn args() -> (Duration, bool) {
    let mut it = std::env::args().skip(1);
    let secs = it.next().and_then(|s| s.parse().ok()).unwrap_or(10u64);
    let hevc = it.next().is_some_and(|c| c.eq_ignore_ascii_case("hevc"));
    (Duration::from_secs(secs), hevc)
}

#[cfg(windows)]
mod platform {
    use std::time::{Duration, Instant};

    use hopper_host::stats::FrameStats;
    use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
    use windows_capture::encoder::{
        AudioSettingsBuilder, ContainerSettingsBuilder, VideoEncoder, VideoSettingsBuilder,
        VideoSettingsSubType,
    };
    use windows_capture::frame::Frame;
    use windows_capture::graphics_capture_api::InternalCaptureControl;
    use windows_capture::monitor::Monitor;
    use windows_capture::settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    };

    struct Flags {
        width: u32,
        height: u32,
        duration: Duration,
        hevc: bool,
    }

    struct Spike {
        encoder: Option<VideoEncoder>,
        stats: FrameStats,
        start: Instant,
        duration: Duration,
    }

    impl GraphicsCaptureApiHandler for Spike {
        type Flags = Flags;
        type Error = Box<dyn std::error::Error + Send + Sync>;

        fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
            let f = ctx.flags;
            let codec = if f.hevc { VideoSettingsSubType::HEVC } else { VideoSettingsSubType::H264 };
            let encoder = VideoEncoder::new(
                VideoSettingsBuilder::new(f.width, f.height)
                    .sub_type(codec)
                    .bitrate(20_000_000)
                    .frame_rate(60),
                AudioSettingsBuilder::default().disabled(true),
                ContainerSettingsBuilder::default(),
                "m0_capture.mp4",
            )?;
            Ok(Self {
                encoder: Some(encoder),
                stats: FrameStats::new(),
                start: Instant::now(),
                duration: f.duration,
            })
        }

        fn on_frame_arrived(
            &mut self,
            frame: &mut Frame,
            control: InternalCaptureControl,
        ) -> Result<(), Self::Error> {
            let now = Instant::now();
            self.stats.frame_arrived(now);
            if let Some(encoder) = self.encoder.as_mut() {
                encoder.send_frame(frame)?;
                self.stats.work_took(now.elapsed());
            }
            if self.start.elapsed() >= self.duration {
                if let Some(encoder) = self.encoder.take() {
                    encoder.finish()?;
                }
                match self.stats.summary() {
                    Some(s) => println!("\n{s}wrote m0_capture.mp4"),
                    None => println!("\nToo few frames; move something on screen while it runs."),
                }
                control.stop();
            }
            Ok(())
        }
    }

    pub fn run(duration: Duration, hevc: bool) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let monitor = Monitor::primary()?;
        let (width, height) = (monitor.width()?, monitor.height()?);
        println!(
            "Capturing primary monitor {width}x{height} for {}s, encoding {} to m0_capture.mp4",
            duration.as_secs(),
            if hevc { "HEVC" } else { "H.264" }
        );
        let settings = Settings::new(
            monitor,
            CursorCaptureSettings::Default,
            DrawBorderSettings::WithoutBorder,
            SecondaryWindowSettings::Default,
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            Flags { width, height, duration, hevc },
        );
        Spike::start(settings)?;
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::fs::File;
    use std::io::{BufWriter, Write};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use hopper_host::macos::capture::{self, Display};
    use hopper_host::macos::encode::{Codec, EncoderConfig, EncoderEvent, VtEncoder};
    use hopper_host::stats::FrameStats;

    const FPS: u32 = 60;

    #[derive(Default)]
    struct Totals {
        bytes: u64,
        keyframes: u64,
        dropped: u64,
        errors: Vec<String>,
        write_error: Option<std::io::Error>,
    }

    pub fn run(duration: Duration, hevc: bool) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        if !capture::ensure_permission() {
            return Err("Screen Recording permission is missing. macOS should have opened a prompt: \
                 allow your terminal app in System Settings > Privacy & Security > Screen & System Audio Recording, \
                 then quit and reopen the terminal and run this again."
                .into());
        }

        let display = Display::get(0)?;
        let codec = if hevc { Codec::Hevc } else { Codec::H264 };
        let path = format!("m0_capture.{}", codec.extension());
        // ~0.1 bits per pixel per frame: ~25 Mbps at 2560x1440@60, plenty for
        // a desktop. Real streaming will adapt this to the network.
        let bitrate = ((display.width as u64 * display.height as u64 * FPS as u64) / 10).min(80_000_000) as u32;
        println!(
            "Capturing display 1 of {} at {}x{} for {}s, hardware-encoding {:?} at {:.0} Mbps to {path}",
            display.count,
            display.width,
            display.height,
            duration.as_secs(),
            codec,
            bitrate as f64 / 1e6,
        );

        let stats = Arc::new(Mutex::new(FrameStats::new()));
        let totals = Arc::new(Mutex::new(Totals::default()));
        let file = Arc::new(Mutex::new(BufWriter::new(File::create(&path)?)));

        let encoder = {
            let (stats, totals, file) = (stats.clone(), totals.clone(), file.clone());
            VtEncoder::new(
                &EncoderConfig {
                    width: display.width,
                    height: display.height,
                    fps: FPS,
                    bitrate_bps: bitrate,
                    codec,
                    keyframe_interval_secs: 2,
                },
                move |event| {
                    let mut t = totals.lock().unwrap();
                    match event {
                        EncoderEvent::Frame(f) => {
                            stats.lock().unwrap().latency_took(f.latency);
                            t.bytes += f.annexb.len() as u64;
                            t.keyframes += f.keyframe as u64;
                            if let Err(e) = file.lock().unwrap().write_all(&f.annexb) {
                                t.write_error.get_or_insert(e);
                            }
                        }
                        EncoderEvent::Dropped => t.dropped += 1,
                        EncoderEvent::Error(e) => t.errors.push(e),
                    }
                },
            )?
        };
        println!(
            "encoder:         VideoToolbox hardware, low-latency rate control {}",
            if encoder.low_latency() { "on" } else { "off" }
        );
        for w in encoder.warnings() {
            eprintln!("warning: {w}");
        }
        let encoder = Arc::new(encoder);

        let mut capture = {
            let (stats, totals, encoder) = (stats.clone(), totals.clone(), encoder.clone());
            display.start(
                FPS,
                true,
                Box::new(move |image, pts| {
                    let now = Instant::now();
                    let result = encoder.encode(image, pts);
                    let mut s = stats.lock().unwrap();
                    s.frame_arrived(now);
                    s.work_took(now.elapsed());
                    if let Err(e) = result {
                        totals.lock().unwrap().errors.push(e.to_string());
                    }
                }),
            )?
        };

        std::thread::sleep(duration);
        capture.stop()?;
        encoder.flush()?;
        file.lock().unwrap().flush()?;

        let summary = stats.lock().unwrap().summary();
        match summary {
            Some(s) => print!("\n{s}"),
            None => println!("\nToo few frames; move something on screen while it runs."),
        }
        let t = totals.lock().unwrap();
        println!(
            "output:          {path}, {:.1} MB, {} keyframes, {} dropped by encoder, average {:.1} Mbps",
            t.bytes as f64 / 1e6,
            t.keyframes,
            t.dropped,
            t.bytes as f64 * 8.0 / duration.as_secs_f64() / 1e6,
        );
        if let Some(e) = &t.write_error {
            return Err(format!("writing {path} failed: {e}").into());
        }
        if !t.errors.is_empty() {
            eprintln!("{} encoder errors, first: {}", t.errors.len(), t.errors[0]);
        }
        println!("Play it with: ffplay {path}   (or open in VLC/IINA)");
        Ok(())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod platform {
    use std::time::Duration;

    pub fn run(_: Duration, _: bool) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        Err("the M0 spike runs on Windows and macOS only".into())
    }
}

fn main() {
    let (duration, hevc) = args();
    if let Err(e) = platform::run(duration, hevc) {
        eprintln!("m0_capture failed: {e}");
        std::process::exit(1);
    }
}
