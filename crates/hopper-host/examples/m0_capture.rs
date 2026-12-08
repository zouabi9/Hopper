//! M0 spike: prove screen capture (and on Windows, hardware encode) from Rust.
//!
//! Windows: captures the primary monitor with Windows.Graphics.Capture and
//! encodes it through Media Foundation (which uses NVENC on an RTX card) to
//! `m0_capture.mp4`, timing every encoder submit.
//!
//! macOS: captures the main display with ScreenCaptureKit and reports how
//! steadily frames arrive. Encoding with VideoToolbox is the next M0 step.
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
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use hopper_host::stats::FrameStats;
    use screencapturekit::prelude::*;

    struct Handler(Arc<Mutex<FrameStats>>);

    impl SCStreamOutputTrait for Handler {
        fn did_output_sample_buffer(&self, _sample: CMSampleBuffer, _of_type: SCStreamOutputType) {
            if let Ok(mut stats) = self.0.lock() {
                stats.frame_arrived(Instant::now());
            }
        }
    }

    pub fn run(duration: Duration, _hevc: bool) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let content = SCShareableContent::get()?;
        let display = content
            .displays()
            .into_iter()
            .next()
            .ok_or("no display found; is Screen Recording permission granted?")?;
        let (width, height) = (display.width(), display.height());
        println!("Capturing main display {width}x{height} for {}s (capture only)", duration.as_secs());

        let filter = SCContentFilter::create()
            .with_display(&display)
            .with_excluding_windows(&[])
            .build()?;
        let config = SCStreamConfiguration::new()
            .with_width(width)
            .with_height(height)
            .with_pixel_format(PixelFormat::BGRA);

        let stats = Arc::new(Mutex::new(FrameStats::new()));
        let mut stream = SCStream::new(&filter, &config)?;
        stream.add_output_handler(Handler(stats.clone()), SCStreamOutputType::Screen)?;
        stream.start_capture()?;
        std::thread::sleep(duration);
        stream.stop_capture()?;

        let summary = stats.lock().map_err(|_| "stats lock poisoned")?.summary();
        match summary {
            Some(s) => println!("{s}"),
            None => println!("Too few frames; move something on screen while it runs."),
        }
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
