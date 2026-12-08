//! Frame timing statistics for spikes and the stats overlay.

use std::time::{Duration, Instant};

/// Collects per-frame arrival times and per-frame work durations.
#[derive(Debug, Default)]
pub struct FrameStats {
    arrivals: Vec<Instant>,
    work: Vec<Duration>,
    latency: Vec<Duration>,
}

/// Summary printed at the end of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub frames: usize,
    pub fps: f64,
    pub interval_p50_ms: f64,
    pub interval_p95_ms: f64,
    pub interval_max_ms: f64,
    pub work_p50_ms: Option<f64>,
    pub work_p95_ms: Option<f64>,
    pub work_max_ms: Option<f64>,
    pub latency_p50_ms: Option<f64>,
    pub latency_p95_ms: Option<f64>,
    pub latency_max_ms: Option<f64>,
}

impl FrameStats {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record that a frame arrived now.
    pub fn frame_arrived(&mut self, at: Instant) {
        self.arrivals.push(at);
    }

    /// Record how long the per-frame work (e.g. encoder submit) took.
    pub fn work_took(&mut self, d: Duration) {
        self.work.push(d);
    }

    /// Record end-to-end encode latency (submit until the encoded frame is
    /// back), for encoders that report it asynchronously.
    pub fn latency_took(&mut self, d: Duration) {
        self.latency.push(d);
    }

    pub fn summary(&self) -> Option<Summary> {
        if self.arrivals.len() < 2 {
            return None;
        }
        let first = self.arrivals.first()?;
        let last = self.arrivals.last()?;
        let span = last.duration_since(*first).as_secs_f64();
        let mut intervals: Vec<f64> = self
            .arrivals
            .windows(2)
            .map(|w| w[1].duration_since(w[0]).as_secs_f64() * 1000.0)
            .collect();
        let ms = |v: &[Duration]| v.iter().map(|d| d.as_secs_f64() * 1000.0).collect::<Vec<f64>>();
        let mut work = ms(&self.work);
        let mut latency = ms(&self.latency);
        Some(Summary {
            frames: self.arrivals.len(),
            fps: if span > 0.0 { (self.arrivals.len() - 1) as f64 / span } else { 0.0 },
            interval_p50_ms: percentile(&mut intervals, 50.0)?,
            interval_p95_ms: percentile(&mut intervals, 95.0)?,
            interval_max_ms: percentile(&mut intervals, 100.0)?,
            work_p50_ms: percentile(&mut work, 50.0),
            work_p95_ms: percentile(&mut work, 95.0),
            work_max_ms: percentile(&mut work, 100.0),
            latency_p50_ms: percentile(&mut latency, 50.0),
            latency_p95_ms: percentile(&mut latency, 95.0),
            latency_max_ms: percentile(&mut latency, 100.0),
        })
    }
}

impl std::fmt::Display for Summary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(f, "frames:          {}", self.frames)?;
        writeln!(f, "average fps:     {:.1}", self.fps)?;
        writeln!(
            f,
            "frame interval:  p50 {:.2} ms, p95 {:.2} ms, max {:.2} ms",
            self.interval_p50_ms, self.interval_p95_ms, self.interval_max_ms
        )?;
        if let (Some(p50), Some(p95), Some(max)) = (self.work_p50_ms, self.work_p95_ms, self.work_max_ms) {
            writeln!(f, "encode submit:   p50 {p50:.2} ms, p95 {p95:.2} ms, max {max:.2} ms")?;
        }
        if let (Some(p50), Some(p95), Some(max)) = (self.latency_p50_ms, self.latency_p95_ms, self.latency_max_ms) {
            writeln!(f, "encode latency:  p50 {p50:.2} ms, p95 {p95:.2} ms, max {max:.2} ms")?;
        }
        Ok(())
    }
}

/// Nearest-rank percentile; sorts `values` in place.
fn percentile(values: &mut [f64], p: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let rank = ((p / 100.0) * values.len() as f64).ceil() as usize;
    Some(values[rank.clamp(1, values.len()) - 1])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_60fps() {
        let start = Instant::now();
        let mut s = FrameStats::new();
        for i in 0..61 {
            s.frame_arrived(start + Duration::from_micros(16_667 * i));
            s.work_took(Duration::from_millis(2));
        }
        let sum = s.summary().unwrap();
        assert_eq!(sum.frames, 61);
        assert!((sum.fps - 60.0).abs() < 0.1, "fps {}", sum.fps);
        assert!((sum.interval_p95_ms - 16.667).abs() < 0.01);
        assert_eq!(sum.work_p50_ms, Some(2.0));
        assert_eq!(sum.latency_p50_ms, None);
    }

    #[test]
    fn too_few_frames() {
        let mut s = FrameStats::new();
        s.frame_arrived(Instant::now());
        assert!(s.summary().is_none());
    }

    #[test]
    fn percentile_picks_nearest_rank() {
        let mut v = vec![5.0, 1.0, 4.0, 2.0, 3.0];
        assert_eq!(percentile(&mut v, 50.0), Some(3.0));
        assert_eq!(percentile(&mut v, 100.0), Some(5.0));
        assert_eq!(percentile(&mut v, 0.0), Some(1.0));
    }
}
