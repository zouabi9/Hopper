//! Conversion from the length-prefixed NAL units that VideoToolbox (and most
//! Apple APIs) produce ("AVCC"/"HVCC" layout) to the Annex B byte stream that
//! raw `.h264`/`.hevc` files, ffplay and most network decoders expect.
//!
//! Pure Rust so it is tested on every OS, not just macOS.

/// 4-byte Annex B start code.
pub const START_CODE: [u8; 4] = [0, 0, 0, 1];

/// Which codec a bitstream belongs to; decides how NAL headers are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NalCodec {
    H264,
    Hevc,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnnexBError {
    /// `nal_length_size` was not 1, 2 or 4.
    BadLengthSize(usize),
    /// A length prefix pointed past the end of the buffer.
    Truncated {
        offset: usize,
        nal_len: usize,
        remaining: usize,
    },
}

impl std::fmt::Display for AnnexBError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadLengthSize(n) => write!(f, "unsupported NAL length size {n}"),
            Self::Truncated {
                offset,
                nal_len,
                remaining,
            } => write!(
                f,
                "NAL at offset {offset} claims {nal_len} bytes but only {remaining} remain"
            ),
        }
    }
}

impl std::error::Error for AnnexBError {}

/// Append each length-prefixed NAL unit in `src` to `out` with a start code
/// in front. Returns how many NAL units were written.
pub fn length_prefixed_to_annexb(
    src: &[u8],
    nal_length_size: usize,
    out: &mut Vec<u8>,
) -> Result<usize, AnnexBError> {
    if !matches!(nal_length_size, 1 | 2 | 4) {
        return Err(AnnexBError::BadLengthSize(nal_length_size));
    }
    let mut offset = 0;
    let mut count = 0;
    while offset < src.len() {
        let remaining = src.len() - offset;
        if remaining < nal_length_size {
            return Err(AnnexBError::Truncated {
                offset,
                nal_len: nal_length_size,
                remaining,
            });
        }
        let nal_len = src[offset..offset + nal_length_size]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | *b as usize);
        offset += nal_length_size;
        let remaining = src.len() - offset;
        if nal_len > remaining {
            return Err(AnnexBError::Truncated {
                offset,
                nal_len,
                remaining,
            });
        }
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(&src[offset..offset + nal_len]);
        offset += nal_len;
        count += 1;
    }
    Ok(count)
}

/// NAL unit type from the first byte(s) of a NAL unit (after the start code).
pub fn nal_type(codec: NalCodec, nal: &[u8]) -> Option<u8> {
    let first = *nal.first()?;
    Some(match codec {
        NalCodec::H264 => first & 0x1f,
        NalCodec::Hevc => (first >> 1) & 0x3f,
    })
}

/// True if the NAL unit type is a random access point (IDR for H.264,
/// IRAP for HEVC), i.e. a decoder can start here.
pub fn is_keyframe_nal(codec: NalCodec, nal_type: u8) -> bool {
    match codec {
        NalCodec::H264 => nal_type == 5,
        NalCodec::Hevc => (16..=23).contains(&nal_type),
    }
}

/// Walk a length-prefixed buffer and report whether any NAL is a keyframe.
pub fn contains_keyframe(codec: NalCodec, src: &[u8], nal_length_size: usize) -> bool {
    let mut offset = 0;
    while offset + nal_length_size <= src.len() {
        let nal_len = src[offset..offset + nal_length_size]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | *b as usize);
        offset += nal_length_size;
        let Some(nal) = src.get(offset..offset + nal_len) else {
            return false;
        };
        if nal_type(codec, nal).is_some_and(|t| is_keyframe_nal(codec, t)) {
            return true;
        }
        offset += nal_len;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_two_nals() {
        let src = [0, 0, 0, 2, 0x65, 0xAA, 0, 0, 0, 1, 0x41];
        let mut out = Vec::new();
        assert_eq!(length_prefixed_to_annexb(&src, 4, &mut out), Ok(2));
        assert_eq!(out, [0, 0, 0, 1, 0x65, 0xAA, 0, 0, 0, 1, 0x41]);
    }

    #[test]
    fn two_byte_lengths() {
        let src = [0, 1, 0x67];
        let mut out = Vec::new();
        assert_eq!(length_prefixed_to_annexb(&src, 2, &mut out), Ok(1));
        assert_eq!(out, [0, 0, 0, 1, 0x67]);
    }

    #[test]
    fn rejects_truncated() {
        let src = [0, 0, 0, 5, 0x65];
        let mut out = Vec::new();
        assert!(matches!(
            length_prefixed_to_annexb(&src, 4, &mut out),
            Err(AnnexBError::Truncated { .. })
        ));
        assert_eq!(
            length_prefixed_to_annexb(&src, 3, &mut out),
            Err(AnnexBError::BadLengthSize(3))
        );
    }

    #[test]
    fn detects_keyframes() {
        // H.264 IDR (type 5) vs non-IDR slice (type 1).
        assert!(contains_keyframe(NalCodec::H264, &[0, 0, 0, 1, 0x65], 4));
        assert!(!contains_keyframe(NalCodec::H264, &[0, 0, 0, 1, 0x41], 4));
        // HEVC IDR_W_RADL (type 19 -> first byte 0x26) vs TRAIL_R (type 1 -> 0x02).
        assert!(contains_keyframe(
            NalCodec::Hevc,
            &[0, 0, 0, 2, 0x26, 0x01],
            4
        ));
        assert!(!contains_keyframe(
            NalCodec::Hevc,
            &[0, 0, 0, 2, 0x02, 0x01],
            4
        ));
    }
}
