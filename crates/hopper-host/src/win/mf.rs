//! A Media Foundation H.264/HEVC encoder fed with NV12 frames from memory.
//!
//! Hardware encoder MFTs are asynchronous: they announce through events
//! when they want input and when output is ready. All MFT calls happen on
//! one dedicated thread, which polls those events and a frame channel. A
//! synchronous MFT (Microsoft's software encoder) is driven the classic way
//! and only used when no hardware encoder works.

use std::mem::ManuallyDrop;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::thread::JoinHandle;
use std::time::Duration;

use hopper_proto::Codec;
use hopper_proto::annexb::{self, NalCodec};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface};

/// Encoder settings.
#[derive(Debug, Clone, Copy)]
pub struct Config {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub codec: Codec,
}

/// One NV12 frame to encode.
pub struct Input {
    pub nv12: Arc<Vec<u8>>,
    /// `hopper_stream::clock` microseconds at capture.
    pub capture_time_us: u64,
    pub force_keyframe: bool,
}

/// One encoded frame.
pub struct Output {
    /// Annex B, parameter sets in front of keyframes.
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub capture_time_us: u64,
}

/// Handle to the encoder thread. Dropping it stops the thread.
pub struct Encoder {
    tx: Option<SyncSender<Input>>,
    thread: Option<JoinHandle<()>>,
    pub name: String,
}

impl Encoder {
    /// Starts the encoder thread and waits until an encoder is running.
    /// `on_output` is called on that thread.
    pub fn start(
        cfg: Config,
        on_output: impl FnMut(Output) + Send + 'static,
    ) -> Result<Self, String> {
        // Capacity 1: if the encoder is busy, the capture side drops the
        // frame rather than queue it (queueing only adds latency).
        let (tx, rx) = mpsc::sync_channel::<Input>(1);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<String, String>>();
        let thread = std::thread::Builder::new()
            .name("mf-encoder".into())
            .spawn(move || run(cfg, rx, ready_tx, on_output))
            .map_err(|e| e.to_string())?;
        match ready_rx.recv() {
            Ok(Ok(name)) => Ok(Self {
                tx: Some(tx),
                thread: Some(thread),
                name,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => Err("encoder thread exited during setup".into()),
        }
    }

    /// Queues a frame. Returns false if the encoder is still busy with the
    /// previous one (the frame is dropped) or has stopped.
    pub fn submit(&self, input: Input) -> bool {
        self.tx
            .as_ref()
            .is_some_and(|tx| tx.try_send(input).is_ok())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        self.tx.take();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn hr<T>(what: &str, r: windows::core::Result<T>) -> Result<T, String> {
    r.map_err(|e| format!("{what}: {e}"))
}

fn run(
    cfg: Config,
    rx: Receiver<Input>,
    ready: mpsc::Sender<Result<String, String>>,
    mut on_output: impl FnMut(Output),
) {
    // SAFETY: plain COM/MF initialisation for this thread, undone below.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
            let _ = ready.send(Err(format!("MFStartup: {e}")));
            CoUninitialize();
            return;
        }
    }
    match open(&cfg) {
        Ok(mut enc) => {
            let _ = ready.send(Ok(enc.name.clone()));
            if let Err(e) = enc.pump(&rx, &mut on_output) {
                log::error!("encoder stopped: {e}");
            }
            enc.shutdown();
        }
        Err(e) => {
            let _ = ready.send(Err(e));
        }
    }
    unsafe {
        let _ = MFShutdown();
        CoUninitialize();
    }
}

struct Mft {
    mft: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    provides_samples: bool,
    output_size: u32,
    cfg: Config,
    /// SPS/PPS(/VPS) as Annex B, from the output type.
    sequence_header: Vec<u8>,
    name: String,
}

/// Finds an encoder: hardware first, then software.
fn open(cfg: &Config) -> Result<Mft, String> {
    let subtype = match cfg.codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
    };
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let mut errors = Vec::new();
    for (flags, kind) in [
        (
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            "hardware",
        ),
        (
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            "software",
        ),
    ] {
        for activate in enumerate(flags, &input, &output)? {
            let name = friendly_name(&activate).unwrap_or_else(|| "unnamed encoder".into());
            match configure(&activate, cfg) {
                Ok(mut m) => {
                    m.name = format!("{name} ({kind})");
                    if kind == "software" {
                        log::warn!(
                            "no hardware encoder worked ({}); using {name}",
                            errors.join("; ")
                        );
                    }
                    return Ok(m);
                }
                Err(e) => {
                    log::warn!("{name}: {e}");
                    errors.push(format!("{name}: {e}"));
                    let _ = unsafe { activate.ShutdownObject() };
                }
            }
        }
    }
    Err(if errors.is_empty() {
        format!("Windows has no {:?} encoder for NV12 input", cfg.codec)
    } else {
        format!("no encoder could be started: {}", errors.join("; "))
    })
}

fn enumerate(
    flags: MFT_ENUM_FLAG,
    input: &MFT_REGISTER_TYPE_INFO,
    output: &MFT_REGISTER_TYPE_INFO,
) -> Result<Vec<IMFActivate>, String> {
    let mut ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    hr("MFTEnumEx", unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(input),
            Some(output),
            &mut ptr,
            &mut count,
        )
    })?;
    let mut out = Vec::with_capacity(count as usize);
    if !ptr.is_null() {
        for i in 0..count as usize {
            // SAFETY: MFTEnumEx returned `count` initialised entries; each is
            // moved out once and the array itself freed below.
            if let Some(a) = unsafe { std::ptr::read(ptr.add(i)) } {
                out.push(a);
            }
        }
        unsafe { CoTaskMemFree(Some(ptr as *const _)) };
    }
    Ok(out)
}

fn friendly_name(activate: &IMFActivate) -> Option<String> {
    let mut buf = windows::core::PWSTR::null();
    let mut len = 0u32;
    unsafe {
        activate
            .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, &mut len)
            .ok()?;
        let s = buf.to_string().ok();
        CoTaskMemFree(Some(buf.0 as *const _));
        s
    }
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

fn video_type(subtype: &GUID, cfg: &Config) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(cfg.width, cfg.height))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(cfg.fps, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        // BT.709 limited range, matching crate::convert.
        let _ = t.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
        let _ = t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
        Ok(t)
    }
}

fn configure(activate: &IMFActivate, cfg: &Config) -> Result<Mft, String> {
    let mft: IMFTransform = hr("ActivateObject", unsafe { activate.ActivateObject() })?;
    let attrs = hr("GetAttributes", unsafe { mft.GetAttributes() })?;
    let is_async = unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) != 0;
    if is_async {
        hr("unlock async MFT", unsafe {
            attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
        })?;
    }
    let _ = unsafe { attrs.SetUINT32(&MF_LOW_LATENCY, 1) };

    let codec_api: Option<ICodecAPI> = mft.cast().ok();
    if let Some(api) = &codec_api {
        // Each is best effort: encoders differ in what they accept.
        let settings: [(&GUID, VARIANT, &str); 5] = [
            (
                &CODECAPI_AVLowLatencyMode,
                VARIANT::from(true),
                "low-latency mode",
            ),
            (
                &CODECAPI_AVEncCommonRateControlMode,
                VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
                "CBR",
            ),
            (
                &CODECAPI_AVEncCommonMeanBitRate,
                VARIANT::from(cfg.bitrate_bps),
                "bitrate",
            ),
            (
                &CODECAPI_AVEncMPVDefaultBPictureCount,
                VARIANT::from(0u32),
                "no B-frames",
            ),
            // Keyframes come on request; a periodic one is only a safety net.
            (
                &CODECAPI_AVEncMPVGOPSize,
                VARIANT::from(cfg.fps * 60),
                "GOP size",
            ),
        ];
        for (key, value, what) in settings {
            if let Err(e) = unsafe { api.SetValue(key, &value) } {
                log::debug!("encoder ignored {what}: {e}");
            }
        }
    }

    let subtype = match cfg.codec {
        Codec::H264 => MFVideoFormat_H264,
        Codec::Hevc => MFVideoFormat_HEVC,
    };
    let out = hr("output type", video_type(&subtype, cfg))?;
    unsafe {
        let _ = out.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_bps);
        if cfg.codec == Codec::H264 {
            let _ = out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32);
        }
    }
    hr("SetOutputType", unsafe { mft.SetOutputType(0, &out, 0) })?;
    let input = hr("input type", video_type(&MFVideoFormat_NV12, cfg))?;
    hr("SetInputType (NV12)", unsafe {
        mft.SetInputType(0, &input, 0)
    })?;

    let info = hr("GetOutputStreamInfo", unsafe { mft.GetOutputStreamInfo(0) })?;
    let provides_samples = info.dwFlags
        & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
        != 0;
    let events = if is_async {
        Some(hr("event generator", mft.cast::<IMFMediaEventGenerator>())?)
    } else {
        None
    };
    unsafe {
        let _ = mft.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
        hr(
            "begin streaming",
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0),
        )?;
        hr(
            "start of stream",
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0),
        )?;
    }
    let mut m = Mft {
        mft,
        events,
        codec_api,
        provides_samples,
        output_size: info.cbSize.max(cfg.width * cfg.height),
        cfg: *cfg,
        sequence_header: Vec::new(),
        name: String::new(),
    };
    m.refresh_sequence_header();
    Ok(m)
}

impl Mft {
    fn nal(&self) -> NalCodec {
        match self.cfg.codec {
            Codec::H264 => NalCodec::H264,
            Codec::Hevc => NalCodec::Hevc,
        }
    }

    fn refresh_sequence_header(&mut self) {
        let Ok(t) = (unsafe { self.mft.GetOutputCurrentType(0) }) else {
            return;
        };
        let Ok(size) = (unsafe { t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) }) else {
            return;
        };
        let mut blob = vec![0u8; size as usize];
        if unsafe { t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None) }.is_ok() {
            self.sequence_header = blob;
        }
    }

    /// Main loop: until the frame channel closes.
    fn pump(
        &mut self,
        rx: &Receiver<Input>,
        on_output: &mut impl FnMut(Output),
    ) -> Result<(), String> {
        if self.events.is_none() {
            // Synchronous MFT: input, then drain output.
            while let Ok(input) = rx.recv() {
                self.feed(input)?;
                while self.pull(on_output)? {}
            }
            return Ok(());
        }
        let mut need_input = 0u32;
        loop {
            let mut busy = false;
            // Drain pending events.
            loop {
                let events = self.events.as_ref().expect("async");
                match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                    Ok(ev) => {
                        busy = true;
                        let kind = hr("event type", unsafe { ev.GetType() })?;
                        if kind == METransformNeedInput.0 as u32 {
                            need_input += 1;
                        } else if kind == METransformHaveOutput.0 as u32 {
                            self.pull(on_output)?;
                        }
                    }
                    Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => break,
                    Err(e) => return Err(format!("GetEvent: {e}")),
                }
            }
            if need_input > 0 {
                match rx.try_recv() {
                    Ok(input) => {
                        self.feed(input)?;
                        need_input -= 1;
                        busy = true;
                    }
                    Err(TryRecvError::Empty) => {}
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
            if !busy {
                // std's sleep uses a high-resolution timer on Windows 10+.
                std::thread::sleep(Duration::from_micros(500));
            }
        }
    }

    fn feed(&mut self, input: Input) -> Result<(), String> {
        let len = input.nv12.len() as u32;
        let sample = unsafe {
            let buffer = hr("MFCreateMemoryBuffer", MFCreateMemoryBuffer(len))?;
            let mut ptr = std::ptr::null_mut();
            hr("lock input", buffer.Lock(&mut ptr, None, None))?;
            std::ptr::copy_nonoverlapping(input.nv12.as_ptr(), ptr, len as usize);
            hr("unlock input", buffer.Unlock())?;
            hr("SetCurrentLength", buffer.SetCurrentLength(len))?;
            let sample = hr("MFCreateSample", MFCreateSample())?;
            hr("AddBuffer", sample.AddBuffer(&buffer))?;
            // Timestamps in 100 ns units. Encoders copy them to the output,
            // which is how the capture time gets back out.
            hr(
                "SetSampleTime",
                sample.SetSampleTime(input.capture_time_us as i64 * 10),
            )?;
            hr(
                "SetSampleDuration",
                sample.SetSampleDuration(10_000_000 / self.cfg.fps as i64),
            )?;
            sample
        };
        if input.force_keyframe
            && let Some(api) = &self.codec_api
            && let Err(e) =
                unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32)) }
        {
            log::warn!("could not force a keyframe: {e}");
        }
        match unsafe { self.mft.ProcessInput(0, &sample, 0) } {
            Ok(()) => Ok(()),
            // A sync MFT with output pending; drop this frame.
            Err(e) if e.code() == MF_E_NOTACCEPTING => Ok(()),
            Err(e) => Err(format!("ProcessInput: {e}")),
        }
    }

    /// Fetches one output sample. Returns false when the MFT has none.
    fn pull(&mut self, on_output: &mut impl FnMut(Output)) -> Result<bool, String> {
        let provided = if self.provides_samples {
            None
        } else {
            unsafe {
                let buffer = hr(
                    "MFCreateMemoryBuffer",
                    MFCreateMemoryBuffer(self.output_size),
                )?;
                let sample = hr("MFCreateSample", MFCreateSample())?;
                hr("AddBuffer", sample.AddBuffer(&buffer))?;
                Some(sample)
            }
        };
        let mut buf = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(provided),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        let result = unsafe { self.mft.ProcessOutput(0, &mut buf, &mut status) };
        // SAFETY: each field is taken exactly once, so the COM references
        // are released exactly once.
        let sample = unsafe { ManuallyDrop::take(&mut buf[0].pSample) };
        drop(unsafe { ManuallyDrop::take(&mut buf[0].pEvents) });
        match result {
            Ok(()) => {}
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                unsafe {
                    let t = hr(
                        "GetOutputAvailableType",
                        self.mft.GetOutputAvailableType(0, 0),
                    )?;
                    hr(
                        "SetOutputType after change",
                        self.mft.SetOutputType(0, &t, 0),
                    )?;
                }
                self.refresh_sequence_header();
                return Ok(true);
            }
            Err(e) => return Err(format!("ProcessOutput: {e}")),
        }
        let Some(sample) = sample else {
            return Ok(false);
        };
        let (bytes, time) = unsafe {
            let buffer = hr(
                "ConvertToContiguousBuffer",
                sample.ConvertToContiguousBuffer(),
            )?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0u32;
            hr("lock output", buffer.Lock(&mut ptr, None, Some(&mut len)))?;
            let bytes = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            let _ = buffer.Unlock();
            (bytes, sample.GetSampleTime().unwrap_or(0))
        };
        let clean_point =
            unsafe { sample.GetUINT32(&MFSampleExtension_CleanPoint) }.unwrap_or(0) != 0;
        let keyframe = clean_point || annexb::annexb_has_keyframe(self.nal(), &bytes);
        let mut data = bytes;
        if keyframe && !self.sequence_header.is_empty() && !has_parameter_sets(self.nal(), &data) {
            let mut with = self.sequence_header.clone();
            with.extend_from_slice(&data);
            data = with;
        }
        on_output(Output {
            data,
            keyframe,
            capture_time_us: (time.max(0) / 10) as u64,
        });
        Ok(true)
    }

    fn shutdown(&mut self) {
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            if let Ok(shutdown) = self.mft.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

/// True if the buffer already starts with an SPS (H.264 type 7, HEVC VPS 32
/// or SPS 33).
fn has_parameter_sets(codec: NalCodec, data: &[u8]) -> bool {
    annexb::annexb_nals(data).into_iter().any(|nal| {
        matches!(
            (codec, annexb::nal_type(codec, nal)),
            (NalCodec::H264, Some(7)) | (NalCodec::Hevc, Some(32 | 33))
        )
    })
}
