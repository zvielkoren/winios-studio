//! Rolling frames-per-second calculator.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Hard cap on stored samples so a misbehaving source cannot grow memory unbounded.
const MAX_SAMPLES: usize = 2048;

/// Counts frames inside a sliding time window (1 s by default).
///
/// Time is injected (`now`) so the calculator is deterministic in tests.
#[derive(Debug, Clone)]
pub struct FpsCounter {
    window: Duration,
    samples: VecDeque<Instant>,
}

impl Default for FpsCounter {
    fn default() -> Self {
        Self::new(Duration::from_secs(1))
    }
}

impl FpsCounter {
    /// Counter with the given sliding window (clamped to at least 1 ms).
    pub fn new(window: Duration) -> Self {
        Self {
            window: window.max(Duration::from_millis(1)),
            samples: VecDeque::new(),
        }
    }

    /// Record one frame at `now`.
    pub fn record(&mut self, now: Instant) {
        self.prune(now);
        if self.samples.len() >= MAX_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back(now);
    }

    /// Frames per second over the window ending at `now`.
    pub fn fps(&mut self, now: Instant) -> f32 {
        self.prune(now);
        (self.samples.len() as f64 / self.window.as_secs_f64()) as f32
    }

    /// Forget all samples.
    pub fn reset(&mut self) {
        self.samples.clear();
    }

    fn prune(&mut self, now: Instant) {
        while let Some(&front) = self.samples.front() {
            if now.saturating_duration_since(front) >= self.window {
                self.samples.pop_front();
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_frames_in_window() {
        let t0 = Instant::now();
        let mut c = FpsCounter::default();
        assert_eq!(c.fps(t0), 0.0);
        for i in 0..30 {
            c.record(t0 + Duration::from_millis(i * 33));
        }
        let now = t0 + Duration::from_millis(990);
        assert_eq!(c.fps(now), 30.0);
        // Half a second later only frames from the last 1 s remain.
        let later = t0 + Duration::from_millis(1500);
        let expected = (0..30).filter(|i| i * 33 > 500).count() as f32;
        assert_eq!(c.fps(later), expected);
        // Long after: decays to zero.
        assert_eq!(c.fps(t0 + Duration::from_secs(5)), 0.0);
    }

    #[test]
    fn custom_window_and_reset() {
        let t0 = Instant::now();
        let mut c = FpsCounter::new(Duration::from_millis(500));
        for i in 0..10 {
            c.record(t0 + Duration::from_millis(i * 40));
        }
        assert_eq!(c.fps(t0 + Duration::from_millis(400)), 20.0);
        c.reset();
        assert_eq!(c.fps(t0 + Duration::from_millis(400)), 0.0);
    }

    #[test]
    fn sample_count_is_bounded() {
        let t0 = Instant::now();
        let mut c = FpsCounter::default();
        for _ in 0..(MAX_SAMPLES * 2) {
            c.record(t0);
        }
        assert_eq!(c.fps(t0), MAX_SAMPLES as f32);
    }
}
