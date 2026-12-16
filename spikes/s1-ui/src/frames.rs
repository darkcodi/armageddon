//! Frame timing for S4: the time between successive frames while the window
//! is asked to draw every frame, how many of them missed the refresh, and how
//! long each frame's own work took on the main thread.
//!
//! The interval is what a person sees, but it is paced by the compositor: an
//! Agent Screen sends frame callbacks at about 30 Hz. The work (from our
//! render to the end of our paint) is what decides whether a 60 or 120 Hz
//! display would get every frame, wherever it runs.

use std::time::{Duration, Instant};

use serde::Serialize;

/// Records one instant per frame drawn.
#[derive(Debug, Default)]
pub struct Meter {
    last: Option<Instant>,
    intervals: Vec<Duration>,
    /// Time spent in our render (building the element tree) per frame.
    renders: Vec<Duration>,
    /// From the start of our render to the end of our paint, per frame: the
    /// tree built, laid out, prepainted and painted.
    work: Vec<Duration>,
    /// Push → applied in the view, per card.
    latencies_us: Vec<u64>,
}

impl Meter {
    pub fn frame(&mut self, now: Instant) {
        if let Some(last) = self.last.replace(now) {
            self.intervals.push(now - last);
        }
    }

    pub fn render_took(&mut self, took: Duration) {
        self.renders.push(took);
    }

    pub fn work_took(&mut self, took: Duration) {
        self.work.push(took);
    }

    pub fn latency(&mut self, us: u64) {
        self.latencies_us.push(us);
    }

    pub fn report(&self, refresh_hz: f64) -> Report {
        let ms = |d: &Duration| d.as_secs_f64() * 1000.0;
        let frames: Vec<f64> = self.intervals.iter().map(ms).collect();
        let renders: Vec<f64> = self.renders.iter().map(ms).collect();
        let work: Vec<f64> = self.work.iter().map(ms).collect();
        let latencies: Vec<f64> = self
            .latencies_us
            .iter()
            .map(|us| *us as f64 / 1000.0)
            .collect();
        let budget_ms = 1000.0 / refresh_hz;
        Report {
            refresh_hz,
            frames: frames.len(),
            frame_ms: Summary::of(&frames),
            // A frame that took more than one and a half refreshes skipped one.
            dropped: frames.iter().filter(|f| **f > budget_ms * 1.5).count(),
            render_ms: Summary::of(&renders),
            work_ms: Summary::of(&work),
            // Work that alone would miss a frame at this refresh.
            over_budget: work.iter().filter(|w| **w > budget_ms).count(),
            over_budget_frames: (work.iter().enumerate())
                .filter(|(_, w)| **w > budget_ms)
                .map(|(ix, _)| ix)
                .collect(),
            cards: latencies.len(),
            latency_ms: Summary::of(&latencies),
        }
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Report {
    pub refresh_hz: f64,
    pub frames: usize,
    pub frame_ms: Summary,
    pub dropped: usize,
    pub render_ms: Summary,
    pub work_ms: Summary,
    pub over_budget: usize,
    /// Which frames (from 0): the first ones are the window's start.
    pub over_budget_frames: Vec<usize>,
    pub cards: usize,
    pub latency_ms: Summary,
}

#[derive(Debug, Serialize, PartialEq, Default)]
pub struct Summary {
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

impl Summary {
    /// Nearest-rank percentiles.
    pub fn of(values: &[f64]) -> Self {
        if values.is_empty() {
            return Self::default();
        }
        let mut sorted = values.to_vec();
        sorted.sort_by(f64::total_cmp);
        let rank = |p: f64| {
            let ix = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
            sorted[ix.clamp(1, sorted.len()) - 1]
        };
        Self {
            p50: round(rank(50.0)),
            p95: round(rank(95.0)),
            p99: round(rank(99.0)),
            max: round(sorted[sorted.len() - 1]),
        }
    }
}

fn round(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_by_nearest_rank() {
        let values: Vec<f64> = (1..=100).map(f64::from).collect();
        let s = Summary::of(&values);
        assert_eq!(
            s,
            Summary {
                p50: 50.0,
                p95: 95.0,
                p99: 99.0,
                max: 100.0
            }
        );
        assert_eq!(Summary::of(&[]), Summary::default());
        assert_eq!(Summary::of(&[3.0]).p99, 3.0);
    }

    #[test]
    fn a_frame_over_one_and_a_half_refreshes_is_dropped() {
        let mut meter = Meter::default();
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        for at in [0, 16, 33, 50, 80, 96] {
            meter.frame(t0 + ms(at));
        }
        let report = meter.report(60.0);
        assert_eq!(report.frames, 5);
        // 50 → 80 is 30 ms, over 25 ms; the rest are 16 or 17.
        assert_eq!(report.dropped, 1);
    }

    #[test]
    fn work_over_one_refresh_is_over_budget() {
        let mut meter = Meter::default();
        for ms in [2, 16, 17, 40] {
            meter.work_took(Duration::from_millis(ms));
        }
        let report = meter.report(60.0);
        assert_eq!(report.over_budget, 2);
        assert_eq!(report.over_budget_frames, vec![2, 3]);
        assert_eq!(report.work_ms.max, 40.0);
    }
}
