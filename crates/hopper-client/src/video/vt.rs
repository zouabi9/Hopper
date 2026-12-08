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
