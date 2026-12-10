//! Hardware H.264/HEVC encoding with VideoToolbox.
//!
//! Frames go in as `CVPixelBuffer`s (ScreenCaptureKit hands us NV12 IOSurface
//! buffers, which the Apple Silicon media engine encodes without a copy) and
//! come out as Annex B byte streams through a callback.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_media::{
    CMFormatDescription, CMSampleBuffer, CMTime, CMVideoCodecType,
    CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    CMVideoFormatDescriptionGetHEVCParameterSetAtIndex, kCMTimeInvalid, kCMVideoCodecType_H264,
    kCMVideoCodecType_HEVC,
};
use objc2_core_video::{
    CVImageBuffer, kCVImageBufferColorPrimaries_ITU_R_709_2,
    kCVImageBufferTransferFunction_ITU_R_709_2, kCVImageBufferYCbCrMatrix_ITU_R_709_2,
};
use objc2_video_toolbox::{
    VTCompressionSession, VTEncodeInfoFlags, VTSessionSetProperty,
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ColorPrimaries, kVTCompressionPropertyKey_TransferFunction,
    kVTCompressionPropertyKey_YCbCrMatrix,
    kVTCompressionPropertyKey_ExpectedFrameRate, kVTCompressionPropertyKey_MaxKeyFrameInterval,
    kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime,
    kVTEncodeFrameOptionKey_ForceKeyFrame, kVTProfileLevel_H264_High_AutoLevel,
    kVTProfileLevel_HEVC_Main_AutoLevel, kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
    kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder,
};

use crate::annexb::{self, NalCodec, START_CODE};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

impl Codec {
    fn cm_type(self) -> CMVideoCodecType {
        match self {
            Codec::H264 => kCMVideoCodecType_H264,
            Codec::Hevc => kCMVideoCodecType_HEVC,
        }
    }

    fn nal(self) -> NalCodec {
        match self {
            Codec::H264 => NalCodec::H264,
            Codec::Hevc => NalCodec::Hevc,
        }
    }

    /// File extension for a raw elementary stream of this codec.
    pub fn extension(self) -> &'static str {
        match self {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub codec: Codec,
    /// Seconds between keyframes. Real streaming will request keyframes on
    /// loss instead; for a file a periodic one keeps it seekable.
    pub keyframe_interval_secs: u32,
}

/// One encoded frame, ready to write to a raw `.h264`/`.hevc` file.
#[derive(Debug)]
pub struct EncodedFrame {
    /// Annex B bytes. Keyframes start with the parameter sets (SPS/PPS, plus
    /// VPS for HEVC) so a decoder can join at any keyframe.
    pub annexb: Vec<u8>,
    pub keyframe: bool,
    /// Time from `encode()` being called to the encoded frame arriving.
    pub latency: Duration,
    /// When `encode()` was called for this frame.
    pub submitted: Option<Instant>,
}

/// What the output callback reports.
pub enum EncoderEvent {
    Frame(EncodedFrame),
    Dropped,
    Error(String),
}

type Sink = Box<dyn FnMut(EncoderEvent) + Send>;

struct CallbackCtx {
    codec: Codec,
    sink: Mutex<Sink>,
}

pub struct VtEncoder {
    session: CFRetained<VTCompressionSession>,
    ctx: *mut CallbackCtx,
    frame_duration: CMTime,
    low_latency: bool,
    warnings: Vec<String>,
}

// SAFETY: VTCompressionSession is safe to drive from any thread (Apple's
// samples call it from capture queues), and CallbackCtx is only touched
// through its Mutex.
unsafe impl Send for VtEncoder {}
unsafe impl Sync for VtEncoder {}

#[derive(Debug)]
pub struct VtError {
    pub call: &'static str,
    pub status: i32,
}

impl std::fmt::Display for VtError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} failed with OSStatus {}", self.call, self.status)?;
        if self.status == -12908 {
            write!(
                f,
                " (kVTCouldNotFindVideoEncoderErr: no hardware encoder for these settings)"
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for VtError {}

fn check(call: &'static str, status: i32) -> Result<(), VtError> {
    if status == 0 {
        Ok(())
    } else {
        Err(VtError { call, status })
    }
}

impl VtEncoder {
    /// Create a hardware-only encoder, using VideoToolbox's low-latency rate
    /// control when the OS supports it for this codec. `sink` is called on a
    /// VideoToolbox thread for every frame submitted.
    pub fn new(
        cfg: &EncoderConfig,
        sink: impl FnMut(EncoderEvent) + Send + 'static,
    ) -> Result<Self, VtError> {
        let ctx = Box::into_raw(Box::new(CallbackCtx {
            codec: cfg.codec,
            sink: Mutex::new(Box::new(sink)),
        }));
        let mut warnings = Vec::new();
        let session = match unsafe { create_session(cfg, ctx, true) } {
            Ok(s) => s,
            Err(first) => {
                warnings.push(format!("low-latency rate control unavailable ({first}); using the standard hardware encoder"));
                match unsafe { create_session(cfg, ctx, false) } {
                    Ok(s) => s,
                    Err(e) => {
                        drop(unsafe { Box::from_raw(ctx) });
                        return Err(e);
                    }
                }
            }
        };
        let low_latency = warnings.is_empty();

        let mut enc = Self {
            session,
            ctx,
            frame_duration: unsafe { CMTime::new(1, cfg.fps as i32) },
            low_latency,
            warnings,
        };

        let profile = unsafe {
            match cfg.codec {
                Codec::H264 => kVTProfileLevel_H264_High_AutoLevel,
                Codec::Hevc => kVTProfileLevel_HEVC_Main_AutoLevel,
            }
        };
        unsafe {
            enc.set(
                "RealTime",
                kVTCompressionPropertyKey_RealTime,
                CFBoolean::new(true),
            )?;
            enc.set(
                "AverageBitRate",
                kVTCompressionPropertyKey_AverageBitRate,
                &CFNumber::new_i32(cfg.bitrate_bps as i32),
            )?;
            // Nice to have; a failure here is reported but not fatal.
            let optional: [(&'static str, &CFString, CFRetained<CFType>); 7] = [
                // Tag the stream BT.709 (limited range comes from the `420v`
                // input) so decoders don't fall back to guessing BT.601.
                (
                    "ColorPrimaries",
                    kVTCompressionPropertyKey_ColorPrimaries,
                    CFRetained::from(kCVImageBufferColorPrimaries_ITU_R_709_2 as &CFType),
                ),
                (
                    "TransferFunction",
                    kVTCompressionPropertyKey_TransferFunction,
                    CFRetained::from(kCVImageBufferTransferFunction_ITU_R_709_2 as &CFType),
                ),
                (
                    "YCbCrMatrix",
                    kVTCompressionPropertyKey_YCbCrMatrix,
                    CFRetained::from(kCVImageBufferYCbCrMatrix_ITU_R_709_2 as &CFType),
                ),
                (
                    "AllowFrameReordering",
                    kVTCompressionPropertyKey_AllowFrameReordering,
                    CFRetained::from(CFBoolean::new(false) as &CFType),
                ),
                (
                    "ProfileLevel",
                    kVTCompressionPropertyKey_ProfileLevel,
                    CFRetained::from(profile as &CFType),
                ),
                (
                    "ExpectedFrameRate",
                    kVTCompressionPropertyKey_ExpectedFrameRate,
                    CFRetained::from(&*CFNumber::new_i32(cfg.fps as i32) as &CFType),
                ),
                (
                    "MaxKeyFrameInterval",
                    kVTCompressionPropertyKey_MaxKeyFrameInterval,
                    CFRetained::from(&*CFNumber::new_i32(
                        (cfg.fps * cfg.keyframe_interval_secs.max(1)) as i32,
                    ) as &CFType),
                ),
            ];
            for (name, key, value) in optional {
                if let Err(e) = enc.set(name, key, &value) {
                    enc.warnings.push(e.to_string());
                }
            }
            check(
                "VTCompressionSessionPrepareToEncodeFrames",
                enc.session.prepare_to_encode_frames(),
            )?;
        }
        Ok(enc)
    }

    /// Whether low-latency rate control is on.
    pub fn low_latency(&self) -> bool {
        self.low_latency
    }

    /// Settings VideoToolbox refused; the encoder still works without them.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    unsafe fn set(
        &self,
        name: &'static str,
        key: &CFString,
        value: &CFType,
    ) -> Result<(), VtError> {
        let status = unsafe { VTSessionSetProperty(&self.session, key, Some(value)) };
        check(name, status).map_err(|e| VtError { call: name, ..e })
    }

    /// Submit one frame. Returns once VideoToolbox has queued it; the encoded
    /// result arrives through the sink.
    pub fn encode(&self, image: &CVImageBuffer, pts: CMTime) -> Result<(), VtError> {
        self.encode_with(image, pts, false)
    }

    /// Like [`encode`](Self::encode), optionally forcing a keyframe (used
    /// when a streaming client lost packets and needs a fresh start).
    pub fn encode_with(
        &self,
        image: &CVImageBuffer,
        pts: CMTime,
        force_keyframe: bool,
    ) -> Result<(), VtError> {
        let props = force_keyframe.then(|| {
            let key: &CFString = unsafe { kVTEncodeFrameOptionKey_ForceKeyFrame };
            let yes: &CFType = CFBoolean::new(true);
            CFDictionary::<CFString, CFType>::from_slices(&[key], &[yes])
        });
        let submitted = Box::into_raw(Box::new(Instant::now()));
        let mut flags = VTEncodeInfoFlags(0);
        let status = unsafe {
            self.session.encode_frame(
                image,
                pts,
                self.frame_duration,
                props.as_ref().map(|d| d.as_opaque()),
                submitted.cast(),
                &mut flags,
            )
        };
        // On failure VideoToolbox may or may not have called the callback, so
        // the small Instant box is leaked rather than risk a double free.
        check("VTCompressionSessionEncodeFrame", status)
    }

    /// Block until every submitted frame has come out of the encoder.
    pub fn flush(&self) -> Result<(), VtError> {
        check("VTCompressionSessionCompleteFrames", unsafe {
            self.session.complete_frames(kCMTimeInvalid)
        })
    }
}

impl Drop for VtEncoder {
    fn drop(&mut self) {
        unsafe {
            self.session.complete_frames(kCMTimeInvalid);
            self.session.invalidate();
            drop(Box::from_raw(self.ctx));
        }
    }
}

unsafe fn create_session(
    cfg: &EncoderConfig,
    ctx: *mut CallbackCtx,
    low_latency: bool,
) -> Result<CFRetained<VTCompressionSession>, VtError> {
    // Refuse the software encoder: the point of the spike is to prove the
    // hardware path. Low-latency rate control turns off B-frames and
    // lookahead; Apple recommends it for conferencing and streaming.
    let yes: &CFType = CFBoolean::new(true);
    let mut keys: Vec<&CFString> =
        vec![unsafe { kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder }];
    if low_latency {
        keys.push(unsafe { kVTVideoEncoderSpecification_EnableLowLatencyRateControl });
    }
    let values = vec![yes; keys.len()];
    let spec = CFDictionary::<CFString, CFType>::from_slices(&keys, &values);

    let mut raw: *mut VTCompressionSession = ptr::null_mut();
    let status = unsafe {
        VTCompressionSession::create(
            None,
            cfg.width as i32,
            cfg.height as i32,
            cfg.codec.cm_type(),
            Some(spec.as_opaque()),
            None,
            None,
            Some(output_callback),
            ctx.cast(),
            NonNull::from(&mut raw),
        )
    };
    check("VTCompressionSessionCreate", status)?;
    NonNull::new(raw)
        .map(|p| unsafe { CFRetained::from_raw(p) })
        .ok_or(VtError {
            call: "VTCompressionSessionCreate (null session)",
            status: 0,
        })
}

unsafe extern "C-unwind" fn output_callback(
    refcon: *mut c_void,
    source_frame_refcon: *mut c_void,
    status: i32,
    flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    // SAFETY: refcon is the CallbackCtx we created; it outlives the session.
    let ctx = unsafe { &*(refcon as *const CallbackCtx) };
    let submitted = if source_frame_refcon.is_null() {
        None
    } else {
        Some(*unsafe { Box::from_raw(source_frame_refcon as *mut Instant) })
    };
    let event = if status != 0 {
        EncoderEvent::Error(format!("encode callback OSStatus {status}"))
    } else if flags.0 & 0x2 != 0 || sample.is_null() {
        // 0x2 = kVTEncodeInfo_FrameDropped
        EncoderEvent::Dropped
    } else {
        let sample = unsafe { &*sample };
        match unsafe { to_annexb(ctx.codec, sample) } {
            Ok((annexb, keyframe)) => EncoderEvent::Frame(EncodedFrame {
                annexb,
                keyframe,
                latency: submitted.map(|t| t.elapsed()).unwrap_or_default(),
                submitted,
            }),
            Err(e) => EncoderEvent::Error(e),
        }
    };
    if let Ok(mut sink) = ctx.sink.lock() {
        sink(event);
    }
}

/// Copy the sample's NAL units out as Annex B, prefixed with parameter sets
/// on keyframes.
unsafe fn to_annexb(codec: Codec, sample: &CMSampleBuffer) -> Result<(Vec<u8>, bool), String> {
    let block = unsafe { sample.data_buffer() }.ok_or("encoded sample has no data buffer")?;
    let len = unsafe { block.data_length() };
    let mut avcc = vec![0u8; len];
    if len > 0 {
        let status = unsafe {
            block.copy_data_bytes(0, len, NonNull::new(avcc.as_mut_ptr().cast()).unwrap())
        };
        if status != 0 {
            return Err(format!("CMBlockBufferCopyDataBytes OSStatus {status}"));
        }
    }

    let format =
        unsafe { sample.format_description() }.ok_or("encoded sample has no format description")?;
    let (param_sets, nal_len_size) = unsafe { parameter_sets(codec, &format) }?;
    let keyframe = annexb::contains_keyframe(codec.nal(), &avcc, nal_len_size);

    let mut out = Vec::with_capacity(len + 64);
    if keyframe {
        for ps in &param_sets {
            out.extend_from_slice(&START_CODE);
            out.extend_from_slice(ps);
        }
    }
    annexb::length_prefixed_to_annexb(&avcc, nal_len_size, &mut out).map_err(|e| e.to_string())?;
    Ok((out, keyframe))
}

/// SPS/PPS (and VPS for HEVC) from the format description, plus the NAL
/// length-prefix size used in the sample data.
unsafe fn parameter_sets(
    codec: Codec,
    format: &CMFormatDescription,
) -> Result<(Vec<Vec<u8>>, usize), String> {
    let get = |index: usize,
               ptr: *mut *const u8,
               size: *mut usize,
               count: *mut usize,
               nal_len: *mut i32| unsafe {
        match codec {
            Codec::H264 => CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                format, index, ptr, size, count, nal_len,
            ),
            Codec::Hevc => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
                format, index, ptr, size, count, nal_len,
            ),
        }
    };
    let mut count = 0usize;
    let mut nal_len = 0i32;
    let status = get(
        0,
        ptr::null_mut(),
        ptr::null_mut(),
        &mut count,
        &mut nal_len,
    );
    if status != 0 {
        return Err(format!("reading parameter set count: OSStatus {status}"));
    }
    let mut sets = Vec::with_capacity(count);
    for i in 0..count {
        let mut p: *const u8 = ptr::null();
        let mut size = 0usize;
        let status = get(i, &mut p, &mut size, ptr::null_mut(), ptr::null_mut());
        if status != 0 || p.is_null() {
            return Err(format!("reading parameter set {i}: OSStatus {status}"));
        }
        sets.push(unsafe { std::slice::from_raw_parts(p, size) }.to_vec());
    }
    Ok((sets, nal_len.max(1) as usize))
}
