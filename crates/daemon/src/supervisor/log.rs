//! A bridge's log as the supervisor keeps it: the ring ([`LogRing`]), and the subscribers of
//! its `bridge_log:<id>` topic. Both sit behind one lock, so a subscriber's snapshot and the
//! first line it is sent can't miss or repeat one: each line's own `seq` is its push's `seq`.

use armageddon_core::bridge_run::log::{DaemonEvent, LogLine, LogRing, Stream};
use jiff::Timestamp;
use tokio::sync::broadcast;

/// A new subscription to a bridge's log.
pub struct LogSubscription {
    /// The newest lines, oldest first.
    pub lines: Vec<LogLine>,
    /// Older lines are kept.
    pub more: bool,
    /// The newest line's `seq`, kept or not: the snapshot reflects it.
    pub seq: u64,
    /// Every line from `seq + 1` on.
    pub lines_after: broadcast::Receiver<LogLine>,
}

#[derive(Debug, Default)]
pub struct Log {
    ring: LogRing,
    /// Made on the first subscription; dropped at the first line after the last one goes.
    subscribers: Option<broadcast::Sender<LogLine>>,
}

impl Log {
    pub fn push_bridge(&mut self, at: Timestamp, stream: Stream, text: String, cut: bool) -> u64 {
        let seq = self.ring.push_bridge(at, stream, text, cut);
        self.publish();
        seq
    }

    pub fn push_event(&mut self, at: Timestamp, event: DaemonEvent) -> u64 {
        let seq = self.ring.push_event(at, event);
        self.publish();
        seq
    }

    /// Sends the newest line to the subscribers, if any are left.
    fn publish(&mut self) {
        let Some(tx) = &self.subscribers else {
            return;
        };
        if tx.receiver_count() == 0 {
            self.subscribers = None;
            return;
        }
        if let Some(line) = self.ring.newest() {
            // A send fails only with no receivers, which was just ruled out.
            let _ = tx.send(line.clone());
        }
    }

    /// The newest `n` lines and every line after them. A subscriber more than `capacity` lines
    /// behind is told it lagged.
    pub fn subscribe(&mut self, n: usize, capacity: usize) -> LogSubscription {
        let tx = self
            .subscribers
            .get_or_insert_with(|| broadcast::channel(capacity.max(1)).0);
        let lines_after = tx.subscribe();
        let (lines, more) = self.ring.before(None, n);
        LogSubscription {
            lines,
            more,
            seq: self.ring.last_seq(),
            lines_after,
        }
    }

    pub fn ring(&self) -> &LogRing {
        &self.ring
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> Timestamp {
        "2026-12-15T11:24:00Z".parse().unwrap()
    }

    #[test]
    fn a_subscriber_gets_every_line_after_its_snapshot_and_the_sender_goes_with_it() {
        let mut log = Log::default();
        for i in 0..3 {
            log.push_bridge(at(), Stream::Stdout, format!("{i}"), false);
        }
        let mut sub = log.subscribe(2, 16);
        assert_eq!(sub.seq, 3);
        assert_eq!(
            sub.lines.iter().map(LogLine::seq).collect::<Vec<_>>(),
            [2, 3]
        );
        assert!(sub.more);
        log.push_bridge(at(), Stream::Stderr, "4".into(), false);
        assert_eq!(sub.lines_after.try_recv().unwrap().seq(), 4);
        drop(sub);
        log.push_bridge(at(), Stream::Stderr, "5".into(), false);
        assert!(log.subscribers.is_none());
    }
}
