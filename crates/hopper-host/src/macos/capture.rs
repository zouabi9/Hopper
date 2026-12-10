//! Display capture with ScreenCaptureKit.
//!
//! Frames arrive as NV12 (`420v`) `CVPixelBuffer`s backed by IOSurfaces, the
//! format VideoToolbox's hardware encoder takes directly.

use std::sync::mpsc;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{CVImageBuffer, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange};
use objc2_foundation::{NSArray, NSError, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamOutput, SCStreamOutputType,
};

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// Called on the capture queue for every new frame. Frames where nothing
/// changed on screen are not delivered.
pub type FrameHandler = Box<dyn Fn(&CVImageBuffer, CMTime) + Send + Sync>;

/// Called on the capture queue with interleaved f32 PCM: (samples, rate,
/// channels).
pub type AudioHandler = Box<dyn Fn(&[f32], u32, usize) + Send + Sync>;

/// What ScreenCaptureKit is asked to deliver; it resamples for us.
pub const AUDIO_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: usize = 2;

pub struct OutputIvars {
    on_frame: FrameHandler,
    on_audio: Option<AudioHandler>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and we don't implement Drop.
    #[unsafe(super(NSObject))]
    #[name = "HopperStreamOutput"]
    #[ivars = OutputIvars]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn did_output(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            if kind == SCStreamOutputType::Audio {
                if let Some(on_audio) = &self.ivars().on_audio {
                    deliver_audio(sample, on_audio);
                }
                return;
            }
            if kind != SCStreamOutputType::Screen {
                return;
            }
            // Idle/blank status frames carry no image buffer; skip them.
            let Some(image) = (unsafe { sample.image_buffer() }) else {
                return;
            };
            let pts = unsafe { sample.presentation_time_stamp() };
            (self.ivars().on_frame)(&image, pts);
        }
    }
);

impl StreamOutput {
    fn new(on_frame: FrameHandler, on_audio: Option<AudioHandler>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputIvars { on_frame, on_audio });
        unsafe { msg_send![super(this), init] }
    }
}

/// ScreenCaptureKit delivers audio as non-interleaved (planar) Float32 at
/// the configured rate; interleave it for the encoder.
fn deliver_audio(sample: &CMSampleBuffer, on_audio: &AudioHandler) {
    let frames = unsafe { sample.num_samples() }.max(0) as usize;
    let Some(block) = (unsafe { sample.data_buffer() }) else {
        return;
    };
    let len = unsafe { block.data_length() };
    if frames == 0 || len % (frames * 4) != 0 {
        return;
    }
    let channels = len / (frames * 4);
    if channels == 0 {
        return;
    }
    let mut planar = vec![0f32; frames * channels];
    let status = unsafe {
        block.copy_data_bytes(0, len, std::ptr::NonNull::from(&mut planar[..]).cast())
    };
    if status != 0 {
        return;
    }
    let mut interleaved = Vec::with_capacity(planar.len());
    for f in 0..frames {
        for c in 0..channels {
            interleaved.push(planar[c * frames + f]);
        }
    }
    on_audio(&interleaved, AUDIO_RATE, channels);
}

/// Moves Objective-C objects out of completion handlers. The objects are
/// only used again after the handler has returned.
struct SendBox<T>(T);
unsafe impl<T> Send for SendBox<T> {}

/// True if this process already has Screen Recording permission. If not,
/// macOS shows its prompt (once) and the program has to be restarted after
/// the permission is granted.
pub fn ensure_permission() -> bool {
    if objc2_core_graphics::CGPreflightScreenCaptureAccess() {
        return true;
    }
    objc2_core_graphics::CGRequestScreenCaptureAccess();
    false
}

/// A display chosen for capture, with its size in pixels.
pub struct Display {
    filter: Retained<SCContentFilter>,
    pub width: u32,
    pub height: u32,
    pub index: usize,
    pub count: usize,
    /// For Core Graphics (input injection uses its bounds).
    pub display_id: u32,
}

impl Display {
    /// Pick display `index` (0 = the first one ScreenCaptureKit lists,
    /// normally the main display).
    pub fn get(index: usize) -> Result<Self, Error> {
        let (tx, rx) = mpsc::channel();
        let handler = RcBlock::new(move |content: *mut SCShareableContent, err: *mut NSError| {
            let result = match unsafe { Retained::retain(content) } {
                Some(c) => Ok(c),
                None => Err(unsafe { Retained::retain(err) }
                    .map(|e| e.localizedDescription().to_string())
                    .unwrap_or_else(|| "unknown error".into())),
            };
            let _ = tx.send(SendBox(result));
        });
        unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
        let content = rx
            .recv_timeout(Duration::from_secs(10))
            .map_err(|_| "timed out waiting for ScreenCaptureKit shareable content")?
            .0
            .map_err(|e| format!("could not list displays: {e} (is Screen Recording allowed?)"))?;

        let displays = unsafe { content.displays() };
        let count = displays.count();
        if index >= count {
            return Err(format!("display {index} requested but only {count} found").into());
        }
        let display: Retained<SCDisplay> = displays.objectAtIndex(index);
        let filter = unsafe {
            SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::new(),
            )
        };
        // SCDisplay reports points; the filter knows the backing scale
        // (2.0 on Retina), which gives native pixels. macOS 14+.
        let scale = unsafe { filter.pointPixelScale() }.max(1.0) as f64;
        let rect = unsafe { filter.contentRect() };
        let even = |v: f64| ((v * scale).round() as u32) & !1;
        Ok(Self {
            width: even(rect.size.width),
            height: even(rect.size.height),
            filter,
            index,
            count,
            display_id: unsafe { display.displayID() },
        })
    }

    /// Start capturing at up to `fps`. Frames go to `on_frame` until the
    /// returned `Capture` is stopped or dropped.
    pub fn start(
        &self,
        fps: u32,
        show_cursor: bool,
        on_frame: FrameHandler,
    ) -> Result<Capture, Error> {
        self.start_scaled(self.width, self.height, fps, show_cursor, on_frame, None)
    }

    /// Like [`start`](Self::start), with ScreenCaptureKit scaling frames to
    /// `width`x`height` on the GPU. Keep the display's aspect ratio.
    pub fn start_scaled(
        &self,
        width: u32,
        height: u32,
        fps: u32,
        show_cursor: bool,
        on_frame: FrameHandler,
        on_audio: Option<AudioHandler>,
    ) -> Result<Capture, Error> {
        let config = unsafe { SCStreamConfiguration::new() };
        let audio = on_audio.is_some();
        if audio {
            unsafe {
                config.setCapturesAudio(true);
                config.setSampleRate(AUDIO_RATE as _);
                config.setChannelCount(AUDIO_CHANNELS as _);
                // The Hopper app may be playing another machine's sound.
                config.setExcludesCurrentProcessAudio(true);
            }
        }
        unsafe {
            config.setWidth(width as usize);
            config.setHeight(height as usize);
            config.setPixelFormat(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange);
            // Pin the colours: convert from whatever the display uses (a TV's
            // own profile, P3, ...) to sRGB, and to YCbCr with the BT.709
            // matrix, which is what the encoder tags and every Hopper client
            // decodes with.
            config.setColorSpaceName(objc2_core_graphics::kCGColorSpaceSRGB);
            config.setColorMatrix(objc2_core_graphics::kCGDisplayStreamYCbCrMatrix_ITU_R_709_2);
            config.setMinimumFrameInterval(CMTime::new(1, fps as i32));
            config.setShowsCursor(show_cursor);
            // Small queue: we want the newest frame, not a backlog. One more
            // than the minimum, since a streaming host holds on to the last
            // frame to re-encode it as a keyframe when the screen is idle.
            config.setQueueDepth(4);
        }

        let stream = unsafe {
            SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &self.filter,
                &config,
                None,
            )
        };
        let output = StreamOutput::new(on_frame, on_audio);
        let queue = DispatchQueue::new("hopper.capture", None);
        unsafe {
            stream.addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(&*output),
                SCStreamOutputType::Screen,
                Some(&queue),
            )
        }
        .map_err(|e| format!("addStreamOutput failed: {}", e.localizedDescription()))?;
        let audio_queue = DispatchQueue::new("hopper.capture.audio", None);
        if audio {
            unsafe {
                stream.addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Audio,
                    Some(&audio_queue),
                )
            }
            .map_err(|e| format!("adding audio output failed: {}", e.localizedDescription()))?;
        }

        wait_for(|handler| unsafe { stream.startCaptureWithCompletionHandler(Some(handler)) })
            .map_err(|e| format!("startCapture failed: {e}"))?;
        Ok(Capture {
            stream,
            _output: output,
            _queue: queue,
            _audio_queue: audio_queue,
            running: true,
        })
    }
}

/// Run an SCStream call that reports through a `^(NSError *)` block and wait
/// for it.
fn wait_for(call: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>)) -> Result<(), String> {
    let (tx, rx) = mpsc::channel();
    let handler = RcBlock::new(move |err: *mut NSError| {
        let msg = unsafe { Retained::retain(err) }.map(|e| e.localizedDescription().to_string());
        let _ = tx.send(msg);
    });
    call(&handler);
    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(None) => Ok(()),
        Ok(Some(e)) => Err(e),
        Err(_) => Err("timed out".into()),
    }
}

pub struct Capture {
    stream: Retained<SCStream>,
    _output: Retained<StreamOutput>,
    _queue: DispatchRetained<DispatchQueue>,
    _audio_queue: DispatchRetained<DispatchQueue>,
    running: bool,
}

impl Capture {
    pub fn stop(&mut self) -> Result<(), Error> {
        if !self.running {
            return Ok(());
        }
        self.running = false;
        wait_for(|handler| unsafe { self.stream.stopCaptureWithCompletionHandler(Some(handler)) })
            .map_err(|e| format!("stopCapture failed: {e}").into())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}
