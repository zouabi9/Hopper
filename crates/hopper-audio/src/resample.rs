//! Linear-interpolation resampling for interleaved audio. Plenty for
//! desktop sound between common rates (44.1/48/96 kHz), and cheap.

pub struct Resampler {
    channels: usize,
    /// Input samples per output sample.
    step: f64,
    /// Position of the next output sample, relative to `prev`.
    pos: f64,
    /// The last input frame of the previous call (interpolation needs it).
    prev: Vec<f32>,
}

impl Resampler {
    pub fn new(from_rate: u32, to_rate: u32, channels: usize) -> Self {
        Self {
            channels,
            step: from_rate as f64 / to_rate as f64,
            pos: 1.0,
            prev: vec![0.0; channels],
        }
    }

    pub fn is_identity(&self) -> bool {
        self.step == 1.0
    }

    /// Appends the resampled `input` (interleaved) to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.channels;
        if self.is_identity() {
            out.extend_from_slice(input);
            return;
        }
        let frames = input.len() / ch;
        if frames == 0 {
            return;
        }
        // Frame i of the virtual stream [prev, input...] is prev for 0 and
        // input[i-1] after that.
        let at = |i: usize, c: usize| -> f32 {
            if i == 0 {
                self.prev[c]
            } else {
                input[(i - 1) * ch + c]
            }
        };
        let mut pos = self.pos;
        while pos <= frames as f64 {
            let i = pos.floor() as usize;
            let t = (pos - i as f64) as f32;
            for c in 0..ch {
                let a = at(i, c);
                let b = if i < frames { at(i + 1, c) } else { a };
                out.push(a + (b - a) * t);
            }
            pos += self.step;
        }
        self.pos = pos - frames as f64;
        self.prev
            .copy_from_slice(&input[(frames - 1) * ch..frames * ch]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rates_convert_in_proportion_across_calls() {
        for (from, to) in [(44_100, 48_000), (48_000, 44_100), (96_000, 48_000)] {
            let mut r = Resampler::new(from, to, 2);
            let mut out = Vec::new();
            let input = vec![0.5f32; from as usize * 2];
            for chunk in input.chunks(2 * 441) {
                r.process(chunk, &mut out);
            }
            let got = out.len() / 2;
            assert!(got.abs_diff(to as usize) <= 2, "{from}->{to}: {got}");
            assert!(out[4..].iter().all(|v| (v - 0.5).abs() < 1e-6));
        }
    }

    #[test]
    fn identity_passes_through() {
        let mut r = Resampler::new(48_000, 48_000, 2);
        let mut out = Vec::new();
        r.process(&[1.0, 2.0, 3.0, 4.0], &mut out);
        assert_eq!(out, [1.0, 2.0, 3.0, 4.0]);
    }
}
