//! The client's audio buffer: packets in, steady PCM out to the sound card.
//!
//! It keeps about [`Playout::TARGET_MS`] of audio queued. Lost packets are
//! concealed by Opus; if the queue runs dry the output goes silent until it
//! has refilled, and if it grows past [`Playout::MAX_MS`] (the host's sound
//! card runs a little fast, or a burst arrived) the oldest audio is dropped,
//! so delay never builds up.

use std::collections::VecDeque;
use std::sync::Mutex;

use crate::{CHANNELS, Decoder, Resampler, SAMPLE_RATE};

/// Most packets concealed for one gap; a bigger gap is a pause, not loss.
const MAX_CONCEAL: u32 = 5;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct PlayoutStats {
    pub buffered_ms: f32,
    pub packets: u64,
    pub concealed: u64,
    pub late: u64,
    pub underruns: u64,
    /// Times the oldest audio was dropped to cut delay.
    pub trims: u64,
}

pub struct Playout {
    out_rate: u32,
    inner: Mutex<Inner>,
}

struct Inner {
    decoder: Decoder,
    resampler: Resampler,
    next_seq: Option<u32>,
    /// Stereo, at the output rate.
    queue: VecDeque<f32>,
    playing: bool,
    pcm: Vec<f32>,
    resampled: Vec<f32>,
    stats: PlayoutStats,
}

impl Playout {
    pub const TARGET_MS: u32 = 40;
    pub const MAX_MS: u32 = 120;

    /// `out_rate`: the sound card's sample rate.
    pub fn new(out_rate: u32) -> Result<Self, String> {
        Ok(Self {
            out_rate,
            inner: Mutex::new(Inner {
                decoder: Decoder::new()?,
                resampler: Resampler::new(SAMPLE_RATE, out_rate, CHANNELS),
                next_seq: None,
                queue: VecDeque::new(),
                playing: false,
                pcm: Vec::new(),
                resampled: Vec::new(),
                stats: PlayoutStats::default(),
            }),
        })
    }

    fn samples(&self, ms: u32) -> usize {
        (self.out_rate as usize * ms as usize / 1000) * CHANNELS
    }

    /// A packet from the host, `seq` counting up by one per packet.
    pub fn push(&self, seq: u32, packet: &[u8]) {
        let mut g = self.inner.lock().expect("playout lock");
        let inner = &mut *g;
        let gap = match inner.next_seq {
            None => 0,
            Some(next) => seq.wrapping_sub(next) as i32,
        };
        if gap < 0 {
            inner.stats.late += 1;
            return;
        }
        inner.next_seq = Some(seq.wrapping_add(1));
        inner.stats.packets += 1;
        inner.pcm.clear();
        if (1..=MAX_CONCEAL as i32).contains(&gap) {
            for _ in 0..gap {
                inner.decoder.decode(None, &mut inner.pcm);
            }
            inner.stats.concealed += gap as u64;
        }
        inner.decoder.decode(Some(packet), &mut inner.pcm);
        inner.resampled.clear();
        inner.resampler.process(&inner.pcm, &mut inner.resampled);
        inner.queue.extend(inner.resampled.iter().copied());
        let max = self.samples(Self::MAX_MS);
        if inner.queue.len() > max {
            let excess = inner.queue.len() - self.samples(Self::TARGET_MS);
            inner.queue.drain(..excess);
            inner.stats.trims += 1;
        }
    }

    /// Fills the sound card's buffer (`channels` interleaved). Extra output
    /// channels get silence; a mono output gets the left/right average.
    pub fn fill(&self, out: &mut [f32], channels: usize) {
        let mut g = self.inner.lock().expect("playout lock");
        let frames = out.len() / channels.max(1);
        if !g.playing {
            if g.queue.len() >= self.samples(Self::TARGET_MS) {
                g.playing = true;
            } else {
                out.fill(0.0);
                return;
            }
        }
        for f in 0..frames {
            let (l, r) = if g.queue.len() >= CHANNELS {
                (
                    g.queue.pop_front().unwrap_or(0.0),
                    g.queue.pop_front().unwrap_or(0.0),
                )
            } else {
                if g.playing {
                    g.playing = false;
                    g.stats.underruns += 1;
                }
                (0.0, 0.0)
            };
            let frame = &mut out[f * channels..(f + 1) * channels];
            match channels {
                1 => frame[0] = (l + r) * 0.5,
                _ => {
                    frame[0] = l;
                    frame[1] = r;
                    frame[2..].fill(0.0);
                }
            }
        }
    }

    pub fn stats(&self) -> PlayoutStats {
        let g = self.inner.lock().expect("playout lock");
        PlayoutStats {
            buffered_ms: (g.queue.len() / CHANNELS) as f32 * 1000.0 / self.out_rate as f32,
            ..g.stats
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Encoder, FRAME};

    fn packets(n: usize) -> Vec<Vec<u8>> {
        let mut enc = Encoder::new(SAMPLE_RATE, 2).unwrap();
        let pcm: Vec<f32> = (0..n * FRAME)
            .flat_map(|i| {
                let v = 0.3 * (i as f32 * 0.05).sin();
                [v, v]
            })
            .collect();
        let mut out = Vec::new();
        enc.push(&pcm, |p| out.push(p.to_vec()));
        out
    }

    #[test]
    fn buffers_to_the_target_before_playing() {
        let p = Playout::new(48_000).unwrap();
        let pk = packets(10);
        let mut out = vec![1.0f32; 960];
        for (i, k) in pk.iter().take(3).enumerate() {
            p.push(i as u32, k);
        }
        p.fill(&mut out, 2);
        assert!(
            out.iter().all(|v| *v == 0.0),
            "30 ms queued is under the target"
        );
        p.push(3, &pk[3]);
        p.fill(&mut out, 2);
        assert!(out.iter().any(|v| *v != 0.0), "40 ms reached: playing");
    }

    #[test]
    fn gaps_are_concealed_and_late_packets_dropped() {
        let p = Playout::new(48_000).unwrap();
        let pk = packets(10);
        p.push(0, &pk[0]);
        p.push(3, &pk[3]);
        p.push(2, &pk[2]);
        let s = p.stats();
        assert_eq!((s.packets, s.concealed, s.late), (2, 2, 1));
        assert!((s.buffered_ms - 40.0).abs() < 0.5, "{s:?}");
    }

    #[test]
    fn delay_is_trimmed_and_underruns_rebuffer() {
        let p = Playout::new(44_100).unwrap();
        for (i, k) in packets(30).iter().enumerate() {
            p.push(i as u32, k);
        }
        let s = p.stats();
        assert!(
            s.trims >= 1 && s.buffered_ms <= Playout::MAX_MS as f32,
            "{s:?}"
        );
        // Drain everything and then some: one underrun, then silence.
        let mut out = vec![0f32; 44_100 / 10 * 2];
        for _ in 0..3 {
            p.fill(&mut out, 2);
        }
        assert_eq!(p.stats().underruns, 1);
        assert!(out.iter().all(|v| *v == 0.0));
    }
}
