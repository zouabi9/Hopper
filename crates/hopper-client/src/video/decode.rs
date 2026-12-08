//! Video decoders: VideoToolbox (hardware) on macOS, OpenH264 (software,
//! H.264 only) elsewhere.

use hopper_proto::Codec;

/// Byte order of a decoded picture's pixels.
// Each platform's decoder produces one of these.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PixelFormat {
    /// VideoToolbox output (macOS).
    Bgra,
    /// OpenH264 output.
    Rgba,
}

/// A decoded frame in system memory.
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// Bytes per row.
    pub stride: usize,
    pub format: PixelFormat,
    pub data: Vec<u8>,
}

pub trait Decoder: Send {
    /// Decodes one Annex B access unit. `Ok(None)` when the decoder needs
    /// more data before it can output a picture.
    fn decode(&mut self, annexb: &[u8]) -> Result<Option<Picture>, String>;
    /// Shown in the stats overlay.
    fn name(&self) -> String;
}

/// Codecs this machine can decode, best first.
pub fn supported_codecs() -> Vec<Codec> {
    if cfg!(target_os = "macos") {
        vec![Codec::H264, Codec::Hevc]
    } else {
        vec![Codec::H264]
    }
}

/// A decoder for `codec` on this platform.
pub fn create(codec: Codec) -> Result<Box<dyn Decoder>, String> {
    #[cfg(target_os = "macos")]
    return Ok(Box::new(super::vt::VtDecoder::new(codec)));
    #[cfg(all(not(target_os = "macos"), feature = "software"))]
    return match codec {
        Codec::H264 => Ok(Box::new(Software::new()?)),
        Codec::Hevc => Err("HEVC decoding needs macOS for now".into()),
    };
    #[cfg(all(not(target_os = "macos"), not(feature = "software")))]
    {
        let _ = codec;
        Err("this build has no video decoder".into())
    }
}

/// On macOS VideoToolbox is used instead; this is still built for tests.
#[cfg(feature = "software")]
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub struct Software {
    decoder: openh264::decoder::Decoder,
}

#[cfg(feature = "software")]
#[cfg_attr(target_os = "macos", allow(dead_code))]
impl Software {
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            decoder: openh264::decoder::Decoder::new().map_err(|e| format!("OpenH264: {e}"))?,
        })
    }
}

#[cfg(feature = "software")]
impl Decoder for Software {
    fn decode(&mut self, annexb: &[u8]) -> Result<Option<Picture>, String> {
        use openh264::formats::YUVSource;
        let Some(yuv) = self.decoder.decode(annexb).map_err(|e| e.to_string())? else {
            return Ok(None);
        };
        let (w, h) = yuv.dimensions();
        let mut data = vec![0u8; w * h * 4];
        yuv.write_rgba8(&mut data);
        Ok(Some(Picture {
            width: w as u32,
            height: h as u32,
            stride: w * 4,
            format: PixelFormat::Rgba,
            data,
        }))
    }

    fn name(&self) -> String {
        "OpenH264 (software)".into()
    }
}

#[cfg(all(test, feature = "software"))]
mod tests {
    use super::*;
    use openh264::OpenH264API;
    use openh264::encoder::{Encoder, EncoderConfig};
    use openh264::formats::YUVBuffer;

    #[test]
    fn software_decoder_outputs_rgba() {
        let (w, h) = (64, 48);
        let mut enc =
            Encoder::with_api_config(OpenH264API::from_source(), EncoderConfig::new()).unwrap();
        // Mid-grey frame.
        let mut yuv = vec![128u8; w * h * 3 / 2];
        yuv[..w * h].fill(126);
        let bits = enc
            .encode(&YUVBuffer::from_vec(yuv, w, h))
            .unwrap()
            .to_vec();
        let mut dec = Software::new().unwrap();
        let pic = dec.decode(&bits).unwrap().expect("a picture");
        assert_eq!(
            (pic.width, pic.height, pic.format),
            (64, 48, PixelFormat::Rgba)
        );
        assert_eq!(pic.data.len(), 64 * 48 * 4);
        let px = &pic.data[..4];
        assert!(
            px[0].abs_diff(px[1]) < 6 && px[1].abs_diff(px[2]) < 6,
            "grey, got {px:?}"
        );
    }
}
