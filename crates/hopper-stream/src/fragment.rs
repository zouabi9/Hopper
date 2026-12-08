//! Splitting encoded frames into datagrams and putting them back together.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use bytes::{BufMut, Bytes, BytesMut};
use hopper_proto::VideoFragmentHeader;

/// Most fragments one frame may have (about 5 MB at Tailscale's MTU). Keeps
/// a corrupt or hostile header from making the receiver allocate gigabytes.
pub const MAX_FRAGMENTS: usize = 4096;

/// Splits one encoded frame into datagrams no larger than `max_datagram`.
/// Every fragment but the last carries the same payload size.
pub fn fragment(
    frame_id: u32,
    keyframe: bool,
    capture_time_us: u64,
    data: &[u8],
    max_datagram: usize,
) -> Result<Vec<Bytes>, FragmentError> {
    let payload = max_datagram
        .checked_sub(VideoFragmentHeader::LEN)
        .filter(|p| *p > 0)
        .ok_or(FragmentError::DatagramTooSmall(max_datagram))?;
    let count = data.len().div_ceil(payload).max(1);
    if count > MAX_FRAGMENTS {
        return Err(FragmentError::FrameTooLarge(data.len()));
    }
    let mut out = Vec::with_capacity(count);
    let mut header = [0u8; VideoFragmentHeader::LEN];
    for index in 0..count {
        let chunk =
            &data[(index * payload).min(data.len())..((index + 1) * payload).min(data.len())];
        VideoFragmentHeader {
            frame_id,
            fragment_index: index as u16,
            fragment_count: count as u16,
            keyframe,
            capture_time_us,
        }
        .write(&mut header);
        let mut buf = BytesMut::with_capacity(header.len() + chunk.len());
        buf.put_slice(&header);
        buf.put_slice(chunk);
        out.push(buf.freeze());
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FragmentError {
    #[error("datagrams of {0} bytes are too small to carry video")]
    DatagramTooSmall(usize),
    #[error("a {0} byte frame needs more than {MAX_FRAGMENTS} datagrams")]
    FrameTooLarge(usize),
}

/// A frame put back together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assembled {
    pub frame_id: u32,
    pub keyframe: bool,
    pub capture_time_us: u64,
    pub data: Vec<u8>,
    /// One or more frames before this one were lost, so unless this is a
    /// keyframe the decoder can't use it.
    pub after_loss: bool,
}

struct Partial {
    keyframe: bool,
    capture_time_us: u64,
    chunks: Vec<Option<Bytes>>,
    received: usize,
    started: Instant,
}

/// Collects fragments into frames. Frames are delivered in `frame_id` order;
/// a frame that completes after a newer one is discarded, and anything still
/// missing when a newer frame completes counts as lost.
#[derive(Default)]
pub struct Reassembler {
    /// The frame after the last one delivered.
    next: Option<u32>,
    partials: BTreeMap<u32, Partial>,
}

/// `a` comes before `b`, allowing for wraparound.
fn before(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

impl Reassembler {
    /// Partial frames kept at once; older ones are dropped as lost.
    const MAX_PARTIALS: usize = 8;

    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one datagram. Returns a frame when this datagram completed it.
    pub fn push(&mut self, datagram: &[u8], now: Instant) -> Option<Assembled> {
        let (h, payload) = VideoFragmentHeader::read(datagram)?;
        if self.next.is_some_and(|n| before(h.frame_id, n)) {
            return None; // late: an even newer frame was already delivered
        }
        if h.fragment_count as usize > MAX_FRAGMENTS {
            return None;
        }
        if !self.partials.contains_key(&h.frame_id) && self.partials.len() >= Self::MAX_PARTIALS {
            // Drop the oldest; it shows up as a gap when the next frame lands.
            self.partials.pop_first();
        }
        let p = self.partials.entry(h.frame_id).or_insert_with(|| Partial {
            keyframe: h.keyframe,
            capture_time_us: h.capture_time_us,
            chunks: vec![None; h.fragment_count as usize],
            received: 0,
            started: now,
        });
        let slot = p.chunks.get_mut(h.fragment_index as usize)?;
        if slot.is_none() {
            *slot = Some(Bytes::copy_from_slice(payload));
            p.received += 1;
        }
        if p.received < p.chunks.len() {
            return None;
        }

        let p = self.partials.remove(&h.frame_id).expect("present");
        let mut after_loss = self.next.is_some_and(|n| n != h.frame_id);
        // Anything older still pending can never be delivered now.
        let older: Vec<u32> = self
            .partials
            .range(..h.frame_id)
            .map(|(id, _)| *id)
            .collect();
        after_loss |= !older.is_empty();
        for id in older {
            self.partials.remove(&id);
        }
        self.next = Some(h.frame_id.wrapping_add(1));
        let len = p.chunks.iter().flatten().map(Bytes::len).sum();
        let mut data = Vec::with_capacity(len);
        for c in p.chunks.into_iter().flatten() {
            data.extend_from_slice(&c);
        }
        Some(Assembled {
            frame_id: h.frame_id,
            keyframe: p.keyframe,
            capture_time_us: p.capture_time_us,
            data,
            after_loss,
        })
    }

    /// Drops partial frames that started more than `max_age` ago. Returns
    /// true if any were dropped, meaning a frame was lost.
    pub fn expire(&mut self, now: Instant, max_age: Duration) -> bool {
        let before = self.partials.len();
        self.partials
            .retain(|_, p| now.duration_since(p.started) <= max_age);
        self.partials.len() != before
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(len: usize, seed: u8) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
            .collect()
    }

    #[test]
    fn splits_and_rejoins() {
        let data = frame(10_000, 7);
        let dgrams = fragment(5, true, 99, &data, 1200).unwrap();
        assert_eq!(
            dgrams.len(),
            10_000usize.div_ceil(1200 - VideoFragmentHeader::LEN)
        );
        assert!(dgrams.iter().all(|d| d.len() <= 1200));
        let mut r = Reassembler::new();
        let now = Instant::now();
        // Out of order within the frame is fine.
        for d in dgrams.iter().rev().skip(1) {
            assert!(r.push(d, now).is_none());
        }
        let f = r.push(&dgrams[dgrams.len() - 1], now).unwrap();
        assert_eq!(f.data, data);
        assert!(f.keyframe && !f.after_loss);
        assert_eq!((f.frame_id, f.capture_time_us), (5, 99));
    }

    #[test]
    fn empty_frame_is_one_datagram() {
        let d = fragment(0, false, 0, &[], 1200).unwrap();
        assert_eq!(d.len(), 1);
        let f = Reassembler::new().push(&d[0], Instant::now()).unwrap();
        assert!(f.data.is_empty());
    }

    #[test]
    fn duplicate_fragments_are_ignored() {
        let data = frame(3000, 1);
        let d = fragment(0, false, 0, &data, 1000 + VideoFragmentHeader::LEN).unwrap();
        assert_eq!(d.len(), 3);
        let mut r = Reassembler::new();
        let now = Instant::now();
        assert!(r.push(&d[0], now).is_none());
        assert!(r.push(&d[0], now).is_none());
        assert!(r.push(&d[1], now).is_none());
        assert_eq!(r.push(&d[2], now).unwrap().data, data);
    }

    #[test]
    fn lost_fragment_marks_the_next_frame() {
        let mut r = Reassembler::new();
        let now = Instant::now();
        for d in fragment(0, true, 0, &frame(2000, 0), 1000).unwrap() {
            r.push(&d, now);
        }
        // Frame 1 loses its second fragment.
        let f1 = fragment(1, false, 0, &frame(2000, 1), 1000).unwrap();
        assert!(r.push(&f1[0], now).is_none());
        let mut got = None;
        for d in fragment(2, false, 0, &frame(500, 2), 1000).unwrap() {
            got = r.push(&d, now);
        }
        let f2 = got.unwrap();
        assert_eq!(f2.frame_id, 2);
        assert!(f2.after_loss);
        // The straggler for frame 1 is now too late.
        assert!(r.push(&f1[1], now).is_none());
        // And the next frame in sequence is clean again.
        let f3 = r
            .push(&fragment(3, false, 0, &[1, 2, 3], 1000).unwrap()[0], now)
            .unwrap();
        assert!(!f3.after_loss);
    }

    #[test]
    fn wholly_missing_frame_is_a_gap() {
        let mut r = Reassembler::new();
        let now = Instant::now();
        r.push(&fragment(10, true, 0, &[1], 100).unwrap()[0], now)
            .unwrap();
        let f = r
            .push(&fragment(12, false, 0, &[1], 100).unwrap()[0], now)
            .unwrap();
        assert!(f.after_loss);
    }

    #[test]
    fn expire_reports_stale_partials() {
        let mut r = Reassembler::new();
        let t0 = Instant::now();
        let d = fragment(0, true, 0, &frame(3000, 0), 1000).unwrap();
        r.push(&d[0], t0);
        assert!(!r.expire(t0 + Duration::from_millis(50), Duration::from_millis(100)));
        assert!(r.expire(t0 + Duration::from_millis(150), Duration::from_millis(100)));
        assert!(!r.expire(t0 + Duration::from_millis(200), Duration::from_millis(100)));
    }

    #[test]
    fn wraparound_ordering() {
        assert!(before(u32::MAX, 0));
        assert!(!before(0, u32::MAX));
        let mut r = Reassembler::new();
        let now = Instant::now();
        r.push(&fragment(u32::MAX, true, 0, &[1], 100).unwrap()[0], now)
            .unwrap();
        let f = r
            .push(&fragment(0, false, 0, &[1], 100).unwrap()[0], now)
            .unwrap();
        assert!(!f.after_loss);
    }

    #[test]
    fn rejects_tiny_datagrams_and_huge_frames() {
        assert_eq!(
            fragment(0, false, 0, &[1], 10),
            Err(FragmentError::DatagramTooSmall(10))
        );
        let big = vec![0u8; (MAX_FRAGMENTS + 1) * 100];
        assert!(matches!(
            fragment(0, false, 0, &big, 100 + VideoFragmentHeader::LEN),
            Err(FragmentError::FrameTooLarge(_))
        ));
    }
}
