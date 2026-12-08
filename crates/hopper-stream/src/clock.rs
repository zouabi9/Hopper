//! A monotonic microsecond clock, local to this process. Host and client
//! clocks are unrelated; the client estimates the offset with pings.

use std::sync::OnceLock;
use std::time::Instant;

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Microseconds since this process first asked for the time.
pub fn now_us() -> u64 {
    epoch().elapsed().as_micros() as u64
}

/// The [`now_us`] value of an `Instant` (saturating at 0 for instants before
/// the clock started).
pub fn instant_us(at: Instant) -> u64 {
    at.saturating_duration_since(epoch()).as_micros() as u64
}

/// Estimates `host_clock - client_clock` from ping round trips. Keeps the
/// sample with the smallest round trip among the recent ones, since queueing
/// delay only ever adds error.
#[derive(Debug, Default, Clone)]
pub struct OffsetEstimator {
    samples: Vec<(u64, i64)>,
}

impl OffsetEstimator {
    const KEEP: usize = 16;

    /// Record a pong: the client sent at `sent_us`, the host stamped
    /// `host_us`, and the answer came back at `received_us` (client clock).
    pub fn add(&mut self, sent_us: u64, host_us: u64, received_us: u64) {
        if received_us < sent_us {
            return;
        }
        let rtt = received_us - sent_us;
        let midpoint = sent_us + rtt / 2;
        let offset = host_us as i64 - midpoint as i64;
        if self.samples.len() == Self::KEEP {
            self.samples.remove(0);
        }
        self.samples.push((rtt, offset));
    }

    /// `host_clock - client_clock` in microseconds, if any pong has arrived.
    pub fn offset_us(&self) -> Option<i64> {
        self.samples
            .iter()
            .min_by_key(|(rtt, _)| *rtt)
            .map(|(_, o)| *o)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offset_prefers_fastest_round_trip() {
        let mut e = OffsetEstimator::default();
        assert_eq!(e.offset_us(), None);
        // Host clock is 1_000_000 ahead. A slow sample with asymmetric delay...
        e.add(100, 1_000_100 + 5_000, 20_100);
        // ...and a fast, symmetric one.
        e.add(30_000, 1_030_500, 31_000);
        assert_eq!(e.offset_us(), Some(1_000_000));
    }
}
