//! Frame timing for `--bench`: the interval between frames, the work in each, and the CPU this
//! process used (the window and the reader thread, not the program in the terminal).

use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[derive(Debug, Default)]
pub struct Meter {
    last: Option<Instant>,
    intervals: Vec<Duration>,
    work: Vec<Duration>,
}

impl Meter {
    pub fn frame(&mut self, now: Instant, work: Duration) {
        if let Some(last) = self.last.replace(now) {
            self.intervals.push(now - last);
        }
        self.work.push(work);
    }

    pub fn report(&self, refresh_hz: f64) -> Value {
        let ms = |d: &Duration| d.as_secs_f64() * 1000.0;
        let frames: Vec<f64> = self.intervals.iter().map(ms).collect();
        let work: Vec<f64> = self.work.iter().map(ms).collect();
        let budget_ms = 1000.0 / refresh_hz;
        json!({
            "refresh_hz": refresh_hz,
            "frames": self.work.len(),
            "interval_ms": summary(&frames),
            "work_ms": summary(&work),
            "over_budget": work.iter().filter(|w| **w > budget_ms).count(),
        })
    }
}

/// p50, p99 and max, by nearest rank, to 0.01 ms.
fn summary(values: &[f64]) -> Value {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    let round = |v: f64| (v * 100.0).round() / 100.0;
    let rank = |p: f64| {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let ix = ((p / 100.0) * sorted.len() as f64).ceil() as usize;
        sorted
            .get(ix.clamp(1, sorted.len().max(1)) - 1)
            .copied()
            .map(round)
    };
    json!({ "p50": rank(50.0), "p99": rank(99.0), "max": sorted.last().copied().map(round) })
}

/// The CPU this process has used, user and system, in seconds.
#[allow(unsafe_code)]
pub fn cpu_seconds() -> f64 {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
    // SAFETY: getrusage writes a `rusage` into the pointer it is given, which points to one.
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) };
    if rc != 0 {
        return 0.0;
    }
    // SAFETY: getrusage returned 0, so it filled the struct (which was zeroed before, too).
    let u = unsafe { usage.assume_init() };
    #[allow(clippy::cast_precision_loss)]
    let secs = |t: libc::timeval| t.tv_sec as f64 + t.tv_usec as f64 / 1e6;
    secs(u.ru_utime) + secs(u.ru_stime)
}
