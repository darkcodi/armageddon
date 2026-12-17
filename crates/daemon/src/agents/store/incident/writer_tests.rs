//! V40 over a private store thread and the typed host interface only.
#![allow(clippy::unwrap_used, clippy::panic)]
use super::{
    job,
    tests::{evidence, owner, seed, t},
};
use crate::{
    agents::{CoreStore, tests::drop_waiter},
    store::StoreThread,
    timer::ManualTimer,
};
use armageddon_agents::{
    host::{HostStore, NewAsk, SessionRecord},
    mcp::RunRef,
};
use armageddon_core::store::{LedgerCharge, LedgerReservation, Store};
use armageddon_proto::local_api::{
    AgentRole,
    agents::{
        Failure, SessionState,
        asks::{Answer, AskBrief, AskState, PermissionChoice},
    },
};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const LEDGER: &str = "01234567-8910-7abc-bdef-0123456789ab";
struct Fixture {
    thread: StoreThread,
    api: CoreStore,
    c: job::Claim,
    clock: Arc<ManualTimer>,
    fresh: Arc<AtomicBool>,
}

impl Fixture {
    fn new(mapped: bool) -> Self {
        let (s, k) = seed(Store::open_in_memory().unwrap(), mapped, mapped, true);
        let c = owner(&evidence(&s, &k));
        Self::attach(s, c)
    }
    fn attach(s: Store, c: job::Claim) -> Self {
        let (thread, handle) = StoreThread::spawn(s, 8).unwrap();
        let mut api = CoreStore::new(handle);
        let clock = Arc::new(ManualTimer::new(t(25).as_jiff()));
        assert!(api.incidents().is_none());
        let fresh = Arc::new(AtomicBool::new(true));
        let live = fresh.clone();
        api.investigations = Some(Arc::new(super::Writer {
            store: api.store.clone(),
            changes: api.changes.clone(),
            timer: clock.clone(),
            carry: None,
            tamper: None,
            access: super::writer::Access::Fixture(
                Arc::new(move |id| id.as_str() == "splunk" || live.load(Ordering::SeqCst)),
                |text| text.contains("fixture-private"),
            ),
        }));
        Self {
            thread,
            api,
            c,
            clock,
            fresh,
        }
    }
    fn writer(&self) -> &dyn job::IncidentStore {
        self.api.incidents().unwrap()
    }
    async fn claim(&self) {
        let result = self
            .writer()
            .claim(self.c.key.clone(), self.c.candidate.clone())
            .await
            .unwrap();
        assert!(matches!(result,job::Claimed::New(c) if *c==self.c));
    }
    async fn reserve(&self) -> job::Begin {
        let mut record = self.c.record();
        let session = record.claude.as_str().to_owned();
        self.api
            .store
            .call(move |s| {
                Ok(s.ledger_reserve(&LedgerReservation {
                    run: LEDGER.into(),
                    role: AgentRole::Investigator,
                    most: Some(0),
                    at: t(25),
                    session: Some(session),
                }))
            })
            .await
            .unwrap()
            .unwrap();
        record.state = SessionState::Working { doing: None };
        record.running_since = Some(t(25));
        job::Begin {
            run: job::Run {
                claim: self.c.clone(),
                id: RunRef(format!("{}/{LEDGER}", record.id)),
            },
            record,
        }
    }
    async fn open(&self) -> (job::Begin, job::Snapshot) {
        self.claim().await;
        let begin = self.reserve().await;
        let snap = self
            .writer()
            .begin(job::Begin {
                run: begin.run.clone(),
                record: begin.record.clone(),
            })
            .await
            .unwrap()
            .unwrap();
        assert!(self.c.matches(&snap));
        (begin, snap)
    }
    async fn charge(&self, failed: bool) {
        self.api
            .store
            .call(move |s| {
                Ok(s.ledger_charge(
                    LEDGER,
                    &LedgerCharge {
                        at: t(27),
                        usd: 0,
                        session_total: Some(0),
                        estimated: false,
                        failed,
                    },
                ))
            })
            .await
            .unwrap()
            .unwrap();
        self.clock.set(t(28).as_jiff());
    }
}

fn finish(b: &job::Begin, outcome: job::Outcome) -> job::Finish {
    let mut record = b.record.clone();
    record.running_since = None;
    record.ended_at = Some(t(28));
    record.ran_ms = 180000;
    record.cost_micros = Some(0);
    let done = |s: &str| SessionState::Done {
        summary: Some(s.into()),
    };
    record.state = match &outcome {
        job::Outcome::Observed => done("Alert observed. No search configured."),
        job::Outcome::Denied => done("Search declined."),
        job::Outcome::Expired => done("Search permission expired."),
        job::Outcome::Stopped => SessionState::Stopped,
        job::Outcome::Interrupted => SessionState::Failed {
            why: Failure::Interrupted,
            retry: false,
        },
        _ => panic!(),
    };
    job::Finish {
        claim: b.run.claim.clone(),
        record,
        run: Some(b.run.id.clone()),
        outcome,
    }
}

#[tokio::test]
async fn lost_claim_and_close_replies_publish_once_without_generic_access() {
    let f = Fixture::new(false);
    let c = &f.c;
    let api = &f.api;
    let id = c.candidate.session.clone();
    drop_waiter(
        &api.store,
        f.writer().claim(c.key.clone(), c.candidate.clone()),
    )
    .await;
    assert!(api.changes.take().agents);
    let existing = f
        .writer()
        .claim(c.key.clone(), c.candidate.clone())
        .await
        .unwrap();
    assert!(matches!(existing,job::Claimed::Existing(owned) if owned==id));
    assert!(api.session(id.clone()).await.unwrap() == Some(c.record()));
    assert!(api.open_sessions().await.unwrap().is_empty());
    assert!(api.save(c.record(), t(25)).await.is_err());
    assert!(api.changes.take().is_empty());
    let begin = f.reserve().await;
    let view = f
        .writer()
        .begin(job::Begin {
            run: begin.run.clone(),
            record: begin.record.clone(),
        })
        .await
        .unwrap()
        .unwrap();
    assert!(view.search.is_none() && api.changes.take().agents);
    assert_eq!(api.interrupt_runs().await.unwrap().runs, 0);
    api.changes.take();
    f.charge(false).await;
    drop_waiter(
        &api.store,
        f.writer().finish(finish(&begin, job::Outcome::Observed)),
    )
    .await;
    assert!(api.changes.take().agents);
    f.writer()
        .finish(finish(&begin, job::Outcome::Observed))
        .await
        .unwrap();
    assert!(api.changes.take().is_empty());
    assert!(matches!(
        api.session(id).await.unwrap().unwrap().state,
        SessionState::Done { .. }
    ));
    assert!(f.writer().pending(None, 8).await.unwrap().is_empty());
}

fn prompt(b: &job::Begin, view: &job::Snapshot) -> (NewAsk, SessionRecord) {
    let id: armageddon_proto::local_api::ids::AskId =
        "ask_00000000000000000000000001".try_into().unwrap();
    let prepared = super::tests::plan(view).prepare(Some(id.clone())).unwrap();
    let what = prepared.permission().unwrap().clone();
    let mut waiting = b.record.clone();
    waiting.state = SessionState::NeedsYou {
        ask: Box::new(AskBrief {
            id: id.clone(),
            what: what.clone(),
        }),
    };
    (
        NewAsk {
            id,
            session: b.record.id.clone(),
            key: prepared.key().into(),
            what,
            rule: None,
            asked_at: view.current.as_of(),
            by_rule: false,
        },
        waiting,
    )
}

#[tokio::test]
async fn only_the_frozen_permission_can_be_answered_once_and_published_at_its_original_time() {
    let f = Fixture::new(true);
    let (b, view) = f.open().await;
    assert_eq!(view.search.as_ref().unwrap().deadline, t(30));
    let api = &f.api;
    let (a, waiting) = prompt(&b, &view);
    api.changes.take();
    let mut bad = a.clone();
    bad.key.push('x');
    assert!(api.ask(bad, Some(waiting.clone())).await.is_err());
    assert!(api.changes.take().is_empty());
    drop_waiter(&api.store, api.ask(a.clone(), Some(waiting.clone()))).await;
    let dirty = api.changes.take();
    assert!(dirty.agents && dirty.proposals && dirty.workstreams);
    assert!(api.changes.take_asks().asked.contains(&a.id));
    assert!(api.session(a.session.clone()).await.unwrap() == Some(waiting.clone()));
    assert!(api.ask(a.clone(), Some(waiting)).await.is_err());
    f.clock.set(t(27).as_jiff());
    let answer = |choice, at| {
        api.answer_ask(
            a.id.clone(),
            Answer::Permission(choice),
            at,
            b.record.clone(),
        )
    };
    assert!(answer(PermissionChoice::AlwaysAllow, t(26)).await.is_err());
    assert!(
        answer(
            PermissionChoice::DenyAndExplain {
                words: "fixture-private".into()
            },
            t(26)
        )
        .await
        .is_err()
    );
    assert!(answer(PermissionChoice::AllowOnce, t(28)).await.is_err());
    assert!(
        api.withdraw_ask(a.id.clone(), t(26), Some(b.record.clone()))
            .await
            .is_err()
    );
    assert!(api.changes.take().is_empty());
    let ended = answer(PermissionChoice::Deny, t(26)).await.unwrap();
    assert_eq!(
        ended.ask.state,
        AskState::Answered {
            answer: Answer::Permission(PermissionChoice::Deny),
            at: t(26)
        }
    );
    assert_eq!(
        api.changes.take_asks().removed,
        std::slice::from_ref(&ended.ask)
    );
    assert!(answer(PermissionChoice::AllowOnce, t(26)).await.is_err());
    f.charge(true).await;
    api.changes.watch_session(&a.session);
    drop_waiter(
        &api.store,
        f.writer().finish(finish(&b, job::Outcome::Denied)),
    )
    .await;
    let entries = api.changes.take_entries(&a.session).unwrap();
    assert_eq!(entries.rows.len(), 1);
    let entry = &entries.rows.get(&1).unwrap().0;
    assert_eq!(entry.at, a.asked_at);
    use armageddon_proto::local_api::agents::{
        asks::{AskWhat, Call},
        transcript::EntryWhat,
    };
    // The permission owner saw the exact call. The transcript carries the
    // same answer and timing without disclosing the search arguments.
    let mut expected = ended.ask;
    let AskWhat::Permission(permission) = &mut expected.what else {
        panic!("expected a permission");
    };
    let Call::Bridge { params, .. } = &mut permission.call else {
        panic!("expected a bridge request");
    };
    assert!(params.contains(super::tests::QUERY));
    *params = "{}".into();
    assert!(matches!(&entry.what, EntryWhat::Ask { ask } if **ask == expected));
    f.writer()
        .finish(finish(&b, job::Outcome::Denied))
        .await
        .unwrap();
    assert!(!api.changes.entries_pending());
    assert_eq!(
        api.store
            .call(|s| s.open_requests(&"splunk".try_into().unwrap()))
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn independent_permission_timeout_can_expire_before_the_frozen_deadline() {
    let f = Fixture::new(true);
    let (b, view) = f.open().await;
    let (a, waiting) = prompt(&b, &view);
    f.api.ask(a.clone(), Some(waiting)).await.unwrap();
    f.clock.set(t(26).as_jiff());
    let expired = f
        .api
        .expire_ask(a.id, t(26), Some(b.record.clone()))
        .await
        .unwrap();
    assert!(matches!(expired.ask.state,AskState::Expired{at} if at==t(26)));
    f.charge(true).await;
    f.writer()
        .finish(finish(&b, job::Outcome::Expired))
        .await
        .unwrap();
    assert!(matches!(
        f.api.session(a.session).await.unwrap().unwrap().state,
        SessionState::Done { .. }
    ));
}

#[tokio::test]
async fn stale_publication_and_missing_settlement_cannot_be_reported_as_success() {
    let f = Fixture::new(true);
    f.fresh.store(false, Ordering::SeqCst);
    assert!(
        f.writer()
            .claim(f.c.key.clone(), f.c.candidate.clone())
            .await
            .is_err()
    );
    assert!(f.api.changes.take().is_empty());
    f.fresh.store(true, Ordering::SeqCst);
    f.claim().await;
    let b = f.reserve().await;
    f.fresh.store(false, Ordering::SeqCst);
    assert!(f.writer().begin(b).await.unwrap().is_none());
    let f = Fixture::new(false);
    let (b, _) = f.open().await;
    f.clock.set(t(28).as_jiff());
    f.writer()
        .finish(finish(&b, job::Outcome::Observed))
        .await
        .unwrap();
    assert!(matches!(
        f.api.session(b.record.id).await.unwrap().unwrap().state,
        SessionState::Failed { retry: false, .. }
    ));
}

#[tokio::test]
async fn late_admission_shortens_the_plan_and_a_queued_answer_cannot_cross_the_deadline() {
    let f = Fixture::new(true);
    f.clock.set(t(49).as_jiff());
    let (b, view) = f.open().await;
    assert_eq!(view.search.as_ref().unwrap().deadline, t(51));
    let (a, waiting) = prompt(&b, &view);
    f.api.ask(a.clone(), Some(waiting)).await.unwrap();
    f.clock.set(t(51).as_jiff());
    assert!(
        f.api
            .answer_ask(
                a.id,
                Answer::Permission(PermissionChoice::AllowOnce),
                t(50),
                b.record
            )
            .await
            .is_err()
    );
}

#[tokio::test]
async fn an_early_command_delivered_at_the_search_deadline_cannot_grant_permission() {
    let f = Fixture::new(true);
    let (b, view) = f.open().await;
    let (a, waiting) = prompt(&b, &view);
    f.api.ask(a.clone(), Some(waiting)).await.unwrap();
    f.api.changes.take();
    f.clock.set(t(30).as_jiff());
    assert!(
        f.api
            .answer_ask(
                a.id.clone(),
                Answer::Permission(PermissionChoice::AllowOnce),
                t(29),
                b.record
            )
            .await
            .is_err()
    );
    assert!(f.api.ask_row(a.id).await.unwrap().unwrap().needs_you);
    assert!(f.api.changes.take().is_empty());
}

#[tokio::test]
async fn restart_interrupts_every_phase_before_generic_recovery_even_without_publication() {
    for phase in ["queued", "working", "waiting"] {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("private");
        let (s, k) = seed(Store::open(&db).unwrap(), true, true, true);
        let c = owner(&evidence(&s, &k));
        let f = Fixture::attach(s, c.clone());
        if phase == "queued" {
            f.claim().await;
        } else {
            let (b, view) = f.open().await;
            if phase == "waiting" {
                let (a, w) = prompt(&b, &view);
                f.api.ask(a, Some(w)).await.unwrap();
            }
        }
        drop(f.api);
        f.thread.join();
        let f = Fixture::attach(Store::open(&db).unwrap(), c.clone());
        f.fresh.store(false, Ordering::SeqCst);
        f.clock.set(t(28).as_jiff());
        let mut rows = f.writer().pending(None, 8).await.unwrap();
        assert_eq!(rows.len(), 1);
        let p = rows.pop().unwrap();
        assert!(p.claim == c);
        assert_eq!(p.run.is_some(), phase != "queued");
        assert_eq!(p.waiting.is_some(), phase == "waiting");
        let id = p.record.id.clone();
        assert!(
            f.writer()
                .pending(Some(id.clone()), 8)
                .await
                .unwrap()
                .is_empty()
        );
        f.api.changes.watch_session(&id);
        let mut record = p.record;
        if record.running_since.take().is_some() {
            record.ran_ms = 180000;
        }
        record.cost_micros = Some(0);
        record.ended_at = Some(t(28));
        record.state = SessionState::Failed {
            why: Failure::Interrupted,
            retry: false,
        };
        f.writer()
            .finish(job::Finish {
                claim: p.claim,
                run: p.run,
                record: record.clone(),
                outcome: job::Outcome::Interrupted,
            })
            .await
            .unwrap();
        assert!(f.api.session(id.clone()).await.unwrap() == Some(record));
        assert_eq!(
            f.api.changes.take_asks().removed.len(),
            usize::from(phase == "waiting")
        );
        assert_eq!(
            f.api.changes.take_entries(&id).is_some(),
            phase == "waiting"
        );
        assert!(f.writer().pending(None, 8).await.unwrap().is_empty());
        assert_eq!(f.api.interrupt_runs().await.unwrap().runs, 0);
        assert!(f.api.open_sessions().await.unwrap().is_empty());
        assert!(
            matches!(f.writer().claim(c.key,c.candidate).await.unwrap(),job::Claimed::Existing(s) if s==id)
        );
        drop(f.api);
        f.thread.join();
        let s = Store::open(&db).unwrap();
        assert!(s.pending_incidents(None, 8).unwrap().is_empty());
        assert_eq!(s.open_requests(&k.bridge).unwrap(), 0);
    }
}

#[tokio::test]
async fn a_secret_match_or_unpublished_source_refuses_claim_without_a_receipt() {
    for secret in [true, false] {
        let mut f = Fixture::new(true);
        let writer = Arc::get_mut(f.api.investigations.as_mut().unwrap()).unwrap();
        writer.access = if secret {
            super::writer::Access::Fixture(Arc::new(|_| true), |field| {
                field.contains("index=fixture")
            })
        } else {
            super::writer::Access::Fixture(Arc::new(|id| id.as_str() != "splunk"), |_| false)
        };
        let r = f
            .writer()
            .claim(f.c.key.clone(), f.c.candidate.clone())
            .await;
        assert!(
            matches!(r,Err(armageddon_agents::host::StoreError::Failed(message)) if message=="Investigation unavailable.")
        );
        assert!(f.writer().pending(None, 8).await.unwrap().is_empty());
        assert!(f.api.changes.take().is_empty());
    }
}

#[tokio::test]
async fn a_lost_publication_blocks_approval_but_not_stop_or_withdrawal() {
    let f = Fixture::new(true);
    let (b, v) = f.open().await;
    let (a, waiting) = prompt(&b, &v);
    let api = &f.api;
    api.ask(a.clone(), Some(waiting)).await.unwrap();
    api.changes.take();
    f.clock.set(t(28).as_jiff());
    f.fresh.store(false, Ordering::SeqCst);
    assert!(
        api.answer_ask(
            a.id.clone(),
            Answer::Permission(PermissionChoice::AllowOnce),
            t(26),
            b.record.clone()
        )
        .await
        .is_err()
    );
    assert!(api.changes.take().is_empty());
    f.writer()
        .finish(finish(&b, job::Outcome::Stopped))
        .await
        .unwrap();
    assert!(matches!(
        api.ask_row(a.id).await.unwrap().unwrap().state,
        AskState::Withdrawn { .. }
    ));
    assert!(matches!(
        api.session(a.session).await.unwrap().unwrap().state,
        SessionState::Stopped
    ));
}

#[tokio::test]
async fn a_one_off_allowance_is_consumed_without_opening_a_request_or_permitting_generic_writes() {
    use armageddon_agents::host::RunOutcome;
    use armageddon_proto::local_api::agents::transcript::EntryWhat;
    let f = Fixture::new(true);
    let (b, v) = f.open().await;
    let (a, waiting) = prompt(&b, &v);
    let api = &f.api;
    let id = a.session.clone();
    api.ask(a.clone(), Some(waiting)).await.unwrap();
    api.changes.take();
    let words = EntryWhat::Words {
        text: "ordinary".into(),
    };
    assert!(api.append(id.clone(), t(25), words.clone()).await.is_err());
    assert!(api.update(id.clone(), 1, words).await.is_err());
    assert!(
        api.end_run(id, RunOutcome::Failed, t(25), None)
            .await
            .is_err()
    );
    let mut forged = b.record.clone();
    forged.setup.first.kind = armageddon_agents::host::TurnKind::First;
    assert!(
        api.answer_ask(
            a.id.clone(),
            Answer::Permission(PermissionChoice::AllowOnce),
            t(25),
            forged
        )
        .await
        .is_err()
    );
    assert!(api.changes.take().is_empty());
    f.clock.set(t(27).as_jiff());
    let allowance = || {
        api.answer_ask(
            a.id.clone(),
            Answer::Permission(PermissionChoice::AllowOnce),
            t(26),
            b.record.clone(),
        )
    };
    let granted = allowance().await.unwrap();
    assert!(matches!(granted.ask.state,AskState::Answered{at,..} if at==t(26)));
    assert!(allowance().await.is_err());
    assert_eq!(
        api.store
            .call(|s| s.open_requests(&"splunk".try_into().unwrap()))
            .await
            .unwrap(),
        0
    );
}
