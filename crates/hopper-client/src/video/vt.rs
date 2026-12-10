//! Hardware decoding with VideoToolbox. Frames are decoded synchronously
//! into BGRA pixel buffers (the media engine does the YUV conversion) and
//! copied out for upload to the GPU.

use std::ffi::c_void;
use std::ptr::{self, NonNull};
use std::sync::Mutex;

use hopper_proto::Codec;
use hopper_proto::annexb::{self, NalCodec};
use objc2_core_foundation::{
    CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType, kCFAllocatorNull,
};
use objc2_core_media::{
    CMBlockBuffer, CMFormatDescription, CMSampleBuffer,
    CMVideoFormatDescriptionCreateFromH264ParameterSets,
    CMVideoFormatDescriptionCreateFromHEVCParameterSets,
};
use objc2_core_video::{
    CVImageBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_32BGRA,
};
use objc2_video_toolbox::{
    VTDecodeFrameFlags, VTDecodeInfoFlags, VTDecompressionOutputCallbackRecord,
    VTDecompressionSession, kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder,
};

use super::decode::{Decoder, Picture, PixelFormat};

type Slot = Mutex<Option<Result<Picture, String>>>;

pub struct VtDecoder {
    codec: Codec,
    session: Option<CFRetained<VTDecompressionSession>>,
    format: Option<CFRetained<CMFormatDescription>>,
    /// Parameter sets the current session was made from.
    params: Vec<Vec<u8>>,
    /// Where the output callback puts the picture. Boxed so its address is
    /// stable for the callback's refcon.
    slot: Box<Slot>,
    scratch: Vec<u8>,
}

// SAFETY: the session is only used from the thread that owns the decoder;
// VideoToolbox objects may move between threads.
unsafe impl Send for VtDecoder {}

impl VtDecoder {
    pub fn new(codec: Codec) -> Self {
        Self {
            codec,
            session: None,
            format: None,
            params: Vec::new(),
            slot: Box::new(Mutex::new(None)),
            scratch: Vec::new(),
        }
    }

    fn nal(&self) -> NalCodec {
        match self.codec {
            Codec::H264 => NalCodec::H264,
            Codec::Hevc => NalCodec::Hevc,
        }
    }

    fn reset(&mut self) {
        if let Some(s) = self.session.take() {
            unsafe { s.invalidate() };
        }
        self.format = None;
    }

    fn open(&mut self, params: Vec<Vec<u8>>) -> Result<(), String> {
        self.reset();
        let ptrs: Vec<NonNull<u8>> = params
            .iter()
            .map(|p| NonNull::new(p.as_ptr() as *mut u8).expect("non-null"))
            .collect();
        let sizes: Vec<usize> = params.iter().map(Vec::len).collect();
        let mut format: *const CMFormatDescription = ptr::null();
        let status = unsafe {
            match self.codec {
                Codec::H264 => CMVideoFormatDescriptionCreateFromH264ParameterSets(
                    None,
                    ptrs.len(),
                    NonNull::new(ptrs.as_ptr() as *mut _).expect("non-null"),
                    NonNull::new(sizes.as_ptr() as *mut _).expect("non-null"),
                    4,
                    NonNull::from(&mut format),
                ),
                Codec::Hevc => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                    None,
                    ptrs.len(),
                    NonNull::new(ptrs.as_ptr() as *mut _).expect("non-null"),
                    NonNull::new(sizes.as_ptr() as *mut _).expect("non-null"),
                    4,
                    None,
                    NonNull::from(&mut format),
                ),
            }
        };
        if status != 0 || format.is_null() {
            return Err(format!("bad parameter sets (OSStatus {status})"));
        }
        let format = unsafe {
            CFRetained::from_raw(NonNull::new(format as *mut CMFormatDescription).expect("checked"))
        };

        let yes: &CFType = CFBoolean::new(true);
        let spec_key: &CFString =
            unsafe { kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder };
        let spec = CFDictionary::<CFString, CFType>::from_slices(&[spec_key], &[yes]);
        let bgra = CFNumber::new_i32(kCVPixelFormatType_32BGRA as i32);
        let attr_key: &CFString = unsafe { kCVPixelBufferPixelFormatTypeKey };
        let attrs =
            CFDictionary::<CFString, CFType>::from_slices(&[attr_key], &[&*bgra as &CFType]);
        let callback = VTDecompressionOutputCallbackRecord {
            decompressionOutputCallback: Some(output_callback),
            decompressionOutputRefCon: &*self.slot as *const Slot as *mut c_void,
        };
        let mut session: *mut VTDecompressionSession = ptr::null_mut();
        let status = unsafe {
            VTDecompressionSession::create(
                None,
                &format,
                Some(spec.as_opaque()),
                Some(attrs.as_opaque()),
                &callback,
                NonNull::from(&mut session),
            )
        };
        if status != 0 || session.is_null() {
            return Err(format!(
                "VTDecompressionSessionCreate failed (OSStatus {status})"
            ));
        }
        self.session =
            Some(unsafe { CFRetained::from_raw(NonNull::new(session).expect("checked")) });
        self.format = Some(format);
        self.params = params;
        Ok(())
    }
}

fn is_parameter_set(codec: Codec, t: u8) -> bool {
    match codec {
        Codec::H264 => matches!(t, 7 | 8),
        Codec::Hevc => matches!(t, 32..=34),
    }
}

impl Drop for VtDecoder {
    fn drop(&mut self) {
        self.reset();
    }
}

impl Decoder for VtDecoder {
    fn decode(&mut self, data: &[u8]) -> Result<Option<Picture>, String> {
        let (nal, codec) = (self.nal(), self.codec);
        let nals = annexb::annexb_nals(data);
        let params: Vec<Vec<u8>> = nals
            .iter()
            .filter(|n| annexb::nal_type(nal, n).is_some_and(|t| is_parameter_set(codec, t)))
            .map(|n| n.to_vec())
            .collect();
        if !params.is_empty() && params != self.params {
            self.open(params)?;
        }
        let (Some(session), Some(format)) = (&self.session, &self.format) else {
            return Ok(None); // nothing decodable before the first keyframe
        };

        self.scratch.clear();
        for n in nals
            .iter()
            .filter(|n| !annexb::nal_type(nal, n).is_some_and(|t| is_parameter_set(codec, t)))
        {
            self.scratch
                .extend_from_slice(&(n.len() as u32).to_be_bytes());
            self.scratch.extend_from_slice(n);
        }
        if self.scratch.is_empty() {
            return Ok(None);
        }
        let len = self.scratch.len();
        let mut block: *mut CMBlockBuffer = ptr::null_mut();
        // The block borrows `scratch` (kCFAllocatorNull: don't free it); the
        // decode below is synchronous, so it outlives every use.
        let status = unsafe {
            CMBlockBuffer::create_with_memory_block(
                None,
                self.scratch.as_mut_ptr().cast(),
                len,
                kCFAllocatorNull,
                ptr::null(),
                0,
                len,
                0,
                NonNull::from(&mut block),
            )
        };
        if status != 0 || block.is_null() {
            return Err(format!(
                "CMBlockBufferCreateWithMemoryBlock OSStatus {status}"
            ));
        }
        let block = unsafe { CFRetained::from_raw(NonNull::new(block).expect("checked")) };
        let mut sample: *mut CMSampleBuffer = ptr::null_mut();
        let status = unsafe {
            CMSampleBuffer::create_ready(
                None,
                Some(&block),
                Some(format),
                1,
                0,
                ptr::null(),
                1,
                &len,
                NonNull::from(&mut sample),
            )
        };
        if status != 0 || sample.is_null() {
            return Err(format!("CMSampleBufferCreateReady OSStatus {status}"));
        }
        let sample = unsafe { CFRetained::from_raw(NonNull::new(sample).expect("checked")) };

        *self.slot.lock().expect("slot") = None;
        let mut info = VTDecodeInfoFlags(0);
        // Flags 0 = synchronous: the callback runs before this returns.
        let status = unsafe {
            session.decode_frame(&sample, VTDecodeFrameFlags(0), ptr::null_mut(), &mut info)
        };
        if status != 0 {
            if status == -12903 || status == -12909 {
                // kVTInvalidSessionErr / kVTVideoDecoderBadDataErr: start over
                // at the next keyframe.
                self.reset();
                self.params.clear();
            }
            return Err(format!(
                "VTDecompressionSessionDecodeFrame OSStatus {status}"
            ));
        }
        self.slot.lock().expect("slot").take().transpose()
    }

    fn name(&self) -> String {
        format!("VideoToolbox {:?} (hardware)", self.codec)
    }
}

unsafe extern "C-unwind" fn output_callback(
    refcon: *mut c_void,
    _frame_refcon: *mut c_void,
    status: i32,
    _flags: VTDecodeInfoFlags,
    image: *mut CVImageBuffer,
    _pts: objc2_core_media::CMTime,
    _duration: objc2_core_media::CMTime,
) {
    // SAFETY: refcon is the decoder's boxed slot, alive while the session is.
    let slot = unsafe { &*(refcon as *const Slot) };
    let result = if status != 0 {
        Err(format!("decode callback OSStatus {status}"))
    } else if image.is_null() {
        return; // frame dropped by the decoder
    } else {
        Ok(unsafe { copy_bgra(&*image) })
    };
    *slot.lock().expect("slot") = Some(result);
}

unsafe fn copy_bgra(image: &CVImageBuffer) -> Picture {
    unsafe { CVPixelBufferLockBaseAddress(image, CVPixelBufferLockFlags::ReadOnly) };
    let width = CVPixelBufferGetWidth(image);
    let height = CVPixelBufferGetHeight(image);
    let stride = CVPixelBufferGetBytesPerRow(image);
    let base = CVPixelBufferGetBaseAddress(image) as *const u8;
    let data = if base.is_null() {
        vec![0; stride * height]
    } else {
        unsafe { std::slice::from_raw_parts(base, stride * height) }.to_vec()
    };
    unsafe { CVPixelBufferUnlockBaseAddress(image, CVPixelBufferLockFlags::ReadOnly) };
    Picture {
        width: width as u32,
        height: height as u32,
        stride,
        format: PixelFormat::Bgra,
        data,
    }
}

/// Diagnostic: decodes a raw H.264 file (e.g. the host's `m0_capture.h264`)
/// with both VideoToolbox and OpenH264 and compares the pictures. Run on a
/// Mac with `HOPPER_H264=path cargo test -p hopper-client --release
/// compare_decoders -- --ignored --nocapture`.
#[cfg(all(test, feature = "software"))]
mod compare {
    use super::*;

    /// Splits an Annex B H.264 stream into access units.
    fn access_units(data: &[u8]) -> Vec<Vec<u8>> {
        let mut aus: Vec<Vec<u8>> = Vec::new();
        let mut has_vcl = false;
        for n in annexb::annexb_nals(data) {
            let Some(t) = annexb::nal_type(NalCodec::H264, n) else { continue };
            let vcl = matches!(t, 1 | 5);
            let first_slice = vcl && n.get(1).is_some_and(|b| b & 0x80 != 0);
            if aus.is_empty() || (has_vcl && (matches!(t, 6..=9) || first_slice)) {
                aus.push(Vec::new());
                has_vcl = false;
            }
            has_vcl |= vcl;
            let au = aus.last_mut().expect("pushed");
            au.extend_from_slice(&[0, 0, 0, 1]);
            au.extend_from_slice(n);
        }
        aus
    }

    fn psnr(a: &[u8], b: &[u8]) -> f64 {
        let mse = a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).powi(2)).sum::<f64>()
            / a.len() as f64;
        if mse == 0.0 { 99.0 } else { 10.0 * (255.0f64 * 255.0 / mse).log10() }
    }

    #[test]
    #[ignore]
    fn compare_decoders() {
        let path = std::env::var("HOPPER_H264").expect("set HOPPER_H264");
        let data = std::fs::read(&path).expect("read file");
        let aus = access_units(&data);
        let mut vt = VtDecoder::new(Codec::H264);
        let mut sw = super::super::decode::Software::new().unwrap();
        let (mut both, mut vt_err, mut sw_err, mut sum, mut worst) = (0, 0, 0, 0.0, 99.0f64);
        let mut mean = ([0f64; 3], [0f64; 3]);
        for (i, au) in aus.iter().enumerate() {
            let a = vt.decode(au);
            let b = sw.decode(au);
            if let Err(e) = &a { vt_err += 1; eprintln!("frame {i}: VideoToolbox: {e}"); }
            if let Err(e) = &b { sw_err += 1; eprintln!("frame {i}: OpenH264: {e}"); }
            let (Ok(Some(a)), Ok(Some(b))) = (a, b) else { continue };
            // VT gives BGRA with padded rows; OpenH264 path gives packed RGBA.
            let (w, h) = (b.width as usize, b.height as usize);
            let mut a_rgb = Vec::with_capacity(w * h * 3);
            let mut b_rgb = Vec::with_capacity(w * h * 3);
            for y in 0..h {
                for x in 0..w {
                    let p = &a.data[y * a.stride + x * 4..][..4];
                    a_rgb.extend_from_slice(&[p[2], p[1], p[0]]);
                    let q = &b.data[(y * w + x) * 4..][..4];
                    b_rgb.extend_from_slice(&q[..3]);
                }
            }
            let p = psnr(&a_rgb, &b_rgb);
            if p < 35.0 { eprintln!("frame {i}: PSNR {p:.1} dB"); }
            sum += p;
            worst = worst.min(p);
            both += 1;
            for c in 0..3 {
                mean.0[c] += a_rgb.iter().skip(c).step_by(3).map(|v| *v as f64).sum::<f64>() / (w * h) as f64;
                mean.1[c] += b_rgb.iter().skip(c).step_by(3).map(|v| *v as f64).sum::<f64>() / (w * h) as f64;
            }
        }
        let n = both.max(1) as f64;
        eprintln!(
            "{} access units; {both} decoded by both; errors: VideoToolbox {vt_err}, OpenH264 {sw_err}",
            aus.len()
        );
        eprintln!("PSNR VideoToolbox vs OpenH264: average {:.1} dB, worst {worst:.1} dB", sum / n);
        eprintln!(
            "mean RGB: VideoToolbox {:.0}/{:.0}/{:.0}, OpenH264 (BT.709) {:.0}/{:.0}/{:.0}",
            mean.0[0] / n, mean.0[1] / n, mean.0[2] / n, mean.1[0] / n, mean.1[1] / n, mean.1[2] / n
        );
    }
}
