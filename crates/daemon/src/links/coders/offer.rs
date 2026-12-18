//! Each observed failure with no job is offered to the Coder once it can take it. The Coder runs
//! one job at a time, so a busy Coder is asked again, from 250 ms up to every 30 s; a lost
//! answer too, which the failure's job then answers. A refused failure may no longer be fixed:
//! it is set aside until the agents' settings change, or an hour passes with nothing new. Every
//! wake looks again from the oldest, since a failure is observed when its reads answer, not in
//! its generation's order.

use std::collections::BTreeSet;
use std::time::Duration;

use armageddon_agents::host::HostSessionId;
use armageddon_agents::host::coder::{CoderHost, Error, Key};
use armageddon_agents::runtime::BoxFuture;
use armageddon_proto::local_api::agents::settings::RoleSettings;
use tokio::sync::{Notify, watch};

use crate::{store::StoreHandle, timer::Timer};

const FIRST: Duration = Duration::from_millis(250);
const LAST: Duration = Duration::from_secs(30);
const AGAIN: Duration = Duration::from_secs(60 * 60);
const UNREADABLE: Duration = Duration::from_secs(5);
const PAGE: usize = 50;

pub(super) trait Offers: Send + Sync {
    /// The open failures after generation `after` with no job, oldest first. Err: unreadable.
    fn unoffered(&self, after: u64) -> BoxFuture<'_, Result<Vec<Key>, ()>>;
    fn offer(&self, key: Key) -> BoxFuture<'_, Result<HostSessionId, Error>>;
}

pub(super) struct Live {
    pub store: StoreHandle,
    pub host: CoderHost,
}

impl Offers for Live {
    fn unoffered(&self, after: u64) -> BoxFuture<'_, Result<Vec<Key>, ()>> {
        Box::pin(async move {
            match self
                .store
                .call(move |s| Ok(crate::agents::unoffered(s, after, PAGE)))
                .await
            {
                Ok(Ok(keys)) => Ok(keys),
                _ => Err(()),
            }
        })
    }

    fn offer(&self, key: Key) -> BoxFuture<'_, Result<HostSessionId, Error>> {
        Box::pin(self.host.offer(key))
    }
}

/// Until the Coder is closed.
pub(super) async fn run(
    o: &dyn Offers,
    wake: &Notify,
    mut roles: watch::Receiver<Vec<RoleSettings>>,
    timer: &dyn Timer,
) {
    let mut refused = BTreeSet::new();
    while pass(o, &mut refused, timer).await {
        tokio::select! {
            () = wake.notified() => {}
            () = changed(&mut roles) => refused.clear(),
            () = timer.sleep(AGAIN) => refused.clear(),
        }
    }
}

async fn changed(roles: &mut watch::Receiver<Vec<RoleSettings>>) {
    if roles.changed().await.is_err() {
        std::future::pending().await
    }
}

/// One pass over every failure with no job. False once the Coder is closed.
async fn pass(o: &dyn Offers, refused: &mut BTreeSet<u64>, timer: &dyn Timer) -> bool {
    let mut after = 0;
    loop {
        let page = match o.unoffered(after).await {
            Ok(page) => page,
            Err(()) => {
                tracing::error!("Could not read the failures the Coder may fix.");
                timer.sleep(UNREADABLE).await;
                continue;
            }
        };
        let Some(last) = page.last().map(|k| k.generation) else {
            return true;
        };
        for key in page {
            if !refused.contains(&key.generation) && !offered(o, key, refused, timer).await {
                return false;
            }
        }
        after = last;
    }
}

/// Offers `key` until the Coder takes it, refuses it or closes. False once it's closed.
async fn offered(o: &dyn Offers, key: Key, refused: &mut BTreeSet<u64>, timer: &dyn Timer) -> bool {
    let mut delay = FIRST;
    loop {
        match o.offer(key.clone()).await {
            Ok(_) => return true,
            Err(Error::Refused) => {
                tracing::info!(
                    generation = key.generation,
                    "The Coder didn't take a failed pipeline: it may no longer be fixed."
                );
                refused.insert(key.generation);
                return true;
            }
            Err(Error::Closed) => return false,
            Err(Error::Busy | Error::Uncertain) => {
                timer.sleep(delay).await;
                delay = (delay * 2).min(LAST);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::timer::SystemTimer;
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Arc, Mutex};

    fn key(generation: u64) -> Key {
        Key {
            bridge: "b1".parse().unwrap(),
            registration: [1; 16],
            pipeline: "gitlab:pipeline:pay/api#5520".parse().unwrap(),
            change: "gitlab:mr:pay/api!120".parse().unwrap(),
            generation,
        }
    }

    fn session() -> HostSessionId {
        "ses_01JFN00000000000000000000A".parse().unwrap()
    }

    /// Failures with no job, and what the Coder answers each offer of one: Ok by default,
    /// which gives it a job.
    #[derive(Default)]
    struct Fake {
        open: Mutex<BTreeSet<u64>>,
        answers: Mutex<BTreeMap<u64, VecDeque<Result<(), Error>>>>,
        offers: Mutex<Vec<u64>>,
        reads: Mutex<usize>,
    }

    impl Fake {
        fn with(open: impl IntoIterator<Item = u64>) -> Arc<Self> {
            let f = Arc::new(Self::default());
            f.open.lock().unwrap().extend(open);
            f
        }

        fn answer(&self, generation: u64, answers: impl IntoIterator<Item = Result<(), Error>>) {
            self.answers
                .lock()
                .unwrap()
                .entry(generation)
                .or_default()
                .extend(answers);
        }

        fn offers(&self) -> Vec<u64> {
            self.offers.lock().unwrap().clone()
        }

        fn reads(&self) -> usize {
            *self.reads.lock().unwrap()
        }
    }

    impl Offers for Fake {
        fn unoffered(&self, after: u64) -> BoxFuture<'_, Result<Vec<Key>, ()>> {
            *self.reads.lock().unwrap() += 1;
            let page = self
                .open
                .lock()
                .unwrap()
                .range(after + 1..)
                .take(PAGE)
                .map(|g| key(*g))
                .collect();
            Box::pin(async move { Ok(page) })
        }

        fn offer(&self, key: Key) -> BoxFuture<'_, Result<HostSessionId, Error>> {
            let g = key.generation;
            self.offers.lock().unwrap().push(g);
            let answer = self
                .answers
                .lock()
                .unwrap()
                .get_mut(&g)
                .and_then(VecDeque::pop_front)
                .unwrap_or(Ok(()));
            if answer.is_ok() {
                self.open.lock().unwrap().remove(&g);
            }
            Box::pin(async move { answer.map(|()| session()) })
        }
    }

    /// Lets the loop run, without letting paused time move.
    async fn settle() {
        for _ in 0..200 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn each_failure_is_offered_oldest_first_and_a_busy_coder_asked_again_later() {
        let f = Fake::with((1..=PAGE as u64 + 10).rev());
        f.answer(2, [Err(Error::Busy), Err(Error::Busy), Err(Error::Busy)]);
        let start = tokio::time::Instant::now();
        assert!(pass(&*f, &mut BTreeSet::new(), &SystemTimer).await);
        let mut want: Vec<u64> = vec![1, 2, 2, 2, 2];
        want.extend(3..=PAGE as u64 + 10);
        assert_eq!(f.offers(), want);
        // 250 ms, then 500 ms, then 1 s.
        assert_eq!(start.elapsed(), Duration::from_millis(1750));
    }

    #[tokio::test(start_paused = true)]
    async fn a_busy_coder_is_asked_at_most_every_30_seconds() {
        let f = Fake::with([1]);
        f.answer(1, std::iter::repeat_with(|| Err(Error::Busy)).take(10));
        let start = tokio::time::Instant::now();
        assert!(pass(&*f, &mut BTreeSet::new(), &SystemTimer).await);
        assert_eq!(f.offers().len(), 11);
        // 0.25 + 0.5 + 1 + 2 + 4 + 8 + 16, then 30 s three times.
        assert_eq!(start.elapsed(), Duration::from_millis(31_750 + 90_000));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_answer_is_asked_again_and_its_job_answers() {
        let f = Fake::with([1, 2]);
        f.answer(1, [Err(Error::Uncertain)]);
        assert!(pass(&*f, &mut BTreeSet::new(), &SystemTimer).await);
        assert_eq!(f.offers(), [1, 1, 2]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_refused_failure_is_set_aside_and_a_closed_coder_ends_the_pass() {
        let f = Fake::with([1, 2, 3]);
        f.answer(1, [Err(Error::Refused), Err(Error::Refused)]);
        f.answer(2, [Err(Error::Closed)]);
        let mut refused = BTreeSet::new();
        assert!(!pass(&*f, &mut refused, &SystemTimer).await);
        assert_eq!(f.offers(), [1, 2]);
        assert_eq!(refused, BTreeSet::from([1]));
        // The refused one isn't asked again; the rest are.
        assert!(pass(&*f, &mut refused, &SystemTimer).await);
        assert_eq!(f.offers(), [1, 2, 2, 3]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_wake_looks_again_from_the_oldest_and_new_settings_ask_a_refused_one_again() {
        let f = Fake::with([5]);
        f.answer(5, [Err(Error::Refused)]);
        let wake = Arc::new(Notify::new());
        let (roles, rx) = watch::channel(Vec::new());
        let task = tokio::spawn({
            let (f, wake) = (f.clone(), wake.clone());
            async move { run(&*f, &wake, rx, &SystemTimer).await }
        });
        settle().await;
        assert_eq!(f.offers(), [5]);
        // A failure older than the last one seen, observed later.
        f.open.lock().unwrap().insert(3);
        let reads = f.reads();
        wake.notify_one();
        settle().await;
        assert!(f.reads() > reads);
        assert_eq!(f.offers(), [5, 3]);
        // Only a change of settings sets the refused one back in line.
        roles.send_replace(Vec::new());
        settle().await;
        assert_eq!(f.offers(), [5, 3, 5]);
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn an_hour_with_nothing_new_asks_a_refused_one_again() {
        let f = Fake::with([5]);
        f.answer(5, [Err(Error::Refused)]);
        let wake = Notify::new();
        let (_roles, rx) = watch::channel(Vec::new());
        let run = run(&*f, &wake, rx, &SystemTimer);
        tokio::pin!(run);
        let _ = tokio::time::timeout(AGAIN - Duration::from_secs(1), &mut run).await;
        assert_eq!(f.offers(), [5]);
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut run).await;
        assert_eq!(f.offers(), [5, 5]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_coder_ends_the_loop() {
        let f = Fake::with([1]);
        f.answer(1, [Err(Error::Closed)]);
        let (_roles, rx) = watch::channel(Vec::new());
        tokio::time::timeout(
            Duration::from_secs(1),
            run(&*f, &Notify::new(), rx, &SystemTimer),
        )
        .await
        .unwrap();
    }
}
