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
        // Not `write_rgba8`: that assumes BT.601, and Hopper hosts send
        // BT.709, so reds and greens came out shifted.
        yuv420_to_rgba_bt709(yuv.y(), yuv.u(), yuv.v(), yuv.strides(), (w, h), &mut data);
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

/// BT.709 limited-range YUV 4:2:0 to RGBA (what every Hopper host sends:
/// the Windows host converts with BT.709, the Mac host tags BT.709).
#[cfg_attr(any(target_os = "macos", not(feature = "software")), allow(dead_code))]
pub fn yuv420_to_rgba_bt709(
    y: &[u8],
    u: &[u8],
    v: &[u8],
    (ys, us, vs): (usize, usize, usize),
    (w, h): (usize, usize),
    out: &mut [u8],
) {
    // Coefficients x 256: 1.164, 1.793, 0.213, 0.533, 2.112.
    const CY: i32 = 298;
    const RV: i32 = 459;
    const GU: i32 = 55;
    const GV: i32 = 136;
    const BU: i32 = 541;
    let clamp = |x: i32| ((x + 128) >> 8).clamp(0, 255) as u8;
    let convert_rows = |first: usize, rows: &mut [u8]| {
        for (i, orow) in rows.chunks_exact_mut(w * 4).enumerate() {
            let row = first + i;
            let yrow = &y[row * ys..][..w];
            let urow = &u[(row / 2) * us..][..w.div_ceil(2)];
            let vrow = &v[(row / 2) * vs..][..w.div_ceil(2)];
            for (col, px) in orow.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let c = CY * (yrow[col] as i32 - 16);
                let d = urow[col / 2] as i32 - 128;
                let e = vrow[col / 2] as i32 - 128;
                px[0] = clamp(c + RV * e);
                px[1] = clamp(c - GU * d - GV * e);
                px[2] = clamp(c + BU * d);
                px[3] = 255;
            }
        }
    };
    // A 1080p frame takes a few ms on one core; split it into bands.
    let bands = if w * h >= 640 * 360 { 4 } else { 1 };
    let band_rows = h.div_ceil(bands);
    std::thread::scope(|s| {
        for (b, chunk) in out[..w * h * 4].chunks_mut(band_rows * w * 4).enumerate() {
            let convert_rows = &convert_rows;
            s.spawn(move || convert_rows(b * band_rows, chunk));
        }
    });
}

#[cfg(test)]
mod color_tests {
    /// BT.709 limited-range colour bars convert back to the right RGB (the
    /// inverse of the Windows host's `convert::rgb_to_yuv`).
    #[test]
    fn bt709_bars() {
        // (Y, U, V) for 75% bars in BT.709 limited range -> expected RGB.
        let cases = [
            ((16, 128, 128), (0, 0, 0)),
            ((235, 128, 128), (255, 255, 255)),
            ((63, 102, 240), (255, 0, 0)),
            ((173, 42, 26), (0, 255, 0)),
            ((32, 240, 118), (0, 0, 255)),
        ];
        for ((y, u, v), want) in cases {
            let mut out = [0u8; 2 * 2 * 4];
            super::yuv420_to_rgba_bt709(&[y; 4], &[u], &[v], (2, 1, 1), (2, 2), &mut out);
            let got = (out[0], out[1], out[2]);
            let close = |a: u8, b: u8| a.abs_diff(b) <= 3;
            assert!(close(got.0, want.0) && close(got.1, want.1) && close(got.2, want.2), "{y},{u},{v}: {got:?} != {want:?}");
            assert_eq!(out[3], 255);
        }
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
