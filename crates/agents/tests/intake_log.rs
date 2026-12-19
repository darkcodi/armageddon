//! The intake's log, on its own: tracing caches which callsites a subscriber wants across
//! threads, so a subscriber set for one test races the binary's other tests that log the same
//! lines with none.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;
mod intake_world;

use intake_world::*;

// ---------------------------------------------------------------- a store that fails

#[derive(Clone, Default)]
struct Lines(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for Lines {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Lines {
    fn with(&self, words: &str) -> usize {
        String::from_utf8_lossy(&self.0.lock().unwrap())
            .lines()
            .filter(|l| l.contains(words))
            .count()
    }
}

/// A store that refuses four records: the intake waits 5, 10, 20 then 40 s before it reads
/// again (each burst then waits the collector's 20 s debounce), says so once, and once more
/// when the fifth records.
#[tokio::test(start_paused = true)]
async fn an_intake_whose_records_fail_waits_longer_each_time_and_says_so_once() {
    use tracing_subscriber::util::SubscriberInitExt;
    let lines = Lines::default();
    let log = lines.clone();
    let _log = tracing_subscriber::fmt()
        .with_writer(move || log.clone())
        .finish()
        .set_default();
    let store = MemoryStore::default();
    store.refuse_records_times(4);
    let quiet = json!({"verdicts": []});
    let x = world(store, vec![], vec![quiet; 7]).await;
    x.add(stored(message(10, THREAD_A, "message.channel", "lunch?")));
    x.until("recorded", |x| x.store.cursor() == Some(1)).await;
    let at = x.store.record_attempts();
    let gaps: Vec<u64> = at.windows(2).map(|w| (w[1] - w[0]).as_secs()).collect();
    assert_eq!(gaps, [25, 30, 40, 60]);
    assert_eq!(x.inference.requests().len(), 5);
    assert_eq!(x.store.triages().len(), 1);
    assert_eq!(lines.with("the intake can't go on"), 1);
    assert_eq!(lines.with("the intake records its triage again"), 1);
    // A record landed: the next failure starts again at 5 s, and is said again.
    x.store.refuse_records_times(1);
    x.add(stored(message(11, THREAD_A, "message.channel", "1pm?")));
    x.until("recorded again", |x| x.store.cursor() == Some(2))
        .await;
    let at = x.store.record_attempts();
    assert_eq!(at.len(), 7);
    assert_eq!((at[6] - at[5]).as_secs(), 25);
    assert_eq!(lines.with("the intake can't go on"), 2);
    assert_eq!(lines.with("the intake records its triage again"), 2);
}
