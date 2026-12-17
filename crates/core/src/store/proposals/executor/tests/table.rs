//! Every state an action can be in, against every input the executor takes: the state it ends
//! in, and whether it calls out. An answer for a call not in flight changes nothing at all, and
//! an answer that comes after the action settled only ends its call.

use armageddon_proto::local_api::ProposalState;
use armageddon_proto::local_api::proposals::{AnswerUnknown, ConfirmedBy};
use armageddon_proto::local_api::recent::CheckAction;
use armageddon_proto::{ActionReply, ActionStatus, ErrorCode, ErrorDetail, Event, PerItem};
use serde_json::json;

use super::*;
use crate::effects::{GetAnswer, PostAnswer, Pushed};
use crate::store::proposals::tests::{bridge, dump, previews};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Setup {
    /// Approved at 11:24 (deadline 11:39): its Post in flight.
    SentPost,
    /// The Post went unanswered: a Get in flight.
    SentGet,
    /// The Post never connected: waiting to send again.
    WaitSend,
    /// The Post and its Get went unanswered: waiting to ask again.
    WaitGet,
    /// `202`: waiting for the outcome, or 11:54.
    Accepted,
    /// 11:55: the Get after the deadline in flight.
    DeadlineGet,
    /// The outcome was pushed while the Post was in flight.
    SettledInFlight,
    Succeeded,
    Failed,
    /// A `422`: the executor's own `rejected`, never acknowledged.
    Rejected,
    /// The bridge's own `rejected`, in a Post's `200`.
    RejectedByBridge,
    UnknownBridge,
    /// A `409`: the executor's own unknown.
    UnknownDaemon,
    /// The executor's own unknown, with *Check* in flight.
    UnknownCheck,
    /// No Post ever connected, and the deadline passed.
    ExpiredNever,
    /// A Post that may have arrived, then `404` past the deadline.
    ExpiredAfter,
    /// You had already replied in the thread: nothing sent.
    NotSent,
}

const SETUPS: [Setup; 17] = [
    Setup::SentPost,
    Setup::SentGet,
    Setup::WaitSend,
    Setup::WaitGet,
    Setup::Accepted,
    Setup::DeadlineGet,
    Setup::SettledInFlight,
    Setup::Succeeded,
    Setup::Failed,
    Setup::Rejected,
    Setup::RejectedByBridge,
    Setup::UnknownBridge,
    Setup::UnknownDaemon,
    Setup::UnknownCheck,
    Setup::ExpiredNever,
    Setup::ExpiredAfter,
    Setup::NotSent,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Input {
    PostAccepted,
    PostFinal,
    PostRefused,
    PostConflict,
    PostNoAnswer,
    PostNotDelivered,
    /// An answer quoting a call that isn't in flight.
    PostStale,
    GetPending,
    GetFinal,
    GetNotFound,
    /// A `404` at 11:45, past the deadline.
    GetNotFoundLate,
    GetNoAnswer,
    GetStale,
    PushSucceeded,
    PushFailed,
    PushUnknown,
    /// At 12:00, every wake due.
    Wake,
    Resume,
    Hello,
    Check,
    /// *Check*, and its Get answered `pending`.
    CheckPending,
    /// *Check*, and its Get answered with a `failed` outcome.
    CheckFinal,
    /// *Check*, and its Get answered `404`.
    CheckNotFound,
    AnswerYes,
}

const INPUTS: [Input; 24] = [
    Input::PostAccepted,
    Input::PostFinal,
    Input::PostRefused,
    Input::PostConflict,
    Input::PostNoAnswer,
    Input::PostNotDelivered,
    Input::PostStale,
    Input::GetPending,
    Input::GetFinal,
    Input::GetNotFound,
    Input::GetNotFoundLate,
    Input::GetNoAnswer,
    Input::GetStale,
    Input::PushSucceeded,
    Input::PushFailed,
    Input::PushUnknown,
    Input::Wake,
    Input::Resume,
    Input::Hello,
    Input::Check,
    Input::CheckPending,
    Input::CheckFinal,
    Input::CheckNotFound,
    Input::AnswerYes,
];

/// What an input does outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Out {
    Nothing,
    Post,
    Get,
    /// `answer_unknown` refused.
    Refused,
}

fn call_of(store: &Store, key: &IdempotencyKey) -> u32 {
    store
        .connection()
        .query_row(
            "SELECT call FROM actions WHERE idempotency_key = ?1",
            [key.as_str()],
            |row| row.get(0),
        )
        .unwrap()
}

fn calling(store: &Store, key: &IdempotencyKey) -> Option<String> {
    store
        .connection()
        .query_row(
            "SELECT calling FROM actions WHERE idempotency_key = ?1",
            [key.as_str()],
            |row| row.get(0),
        )
        .unwrap()
}

/// Your own reply in Dana's thread at 11:00, after the 09:21 it answers.
fn your_reply(store: &mut Store) {
    let target = previews()[0].action.as_ref().unwrap().payload["in"]
        .as_str()
        .unwrap()
        .to_owned();
    let subject: String = store
        .connection()
        .query_row(
            "SELECT subject FROM events WHERE bridge_id = 'slack' AND id = ?1",
            [target.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    let yours: Event = serde_json::from_value(json!({
        "id": "slack:msg:C0123:1765796400.000100", "kind": "message.thread_reply",
        "occurred_at": "2026-12-15T11:00:00Z", "scope": "threads", "subject": subject,
        "text": "on it", "actor": {"id": "UZZZ", "name": "zzz", "is_me": true}}))
    .unwrap();
    store
        .ingest_events(&bridge("slack"), &[PerItem::Valid(yours)], t("11:01"))
        .unwrap();
}

/// A store with one action in `setup`: its proposal, key and the time it got there.
pub(super) fn set_up(setup: Setup) -> (Store, ProposalId, IdempotencyKey, jiff::Timestamp) {
    if setup == Setup::NotSent {
        let mut store = world();
        your_reply(&mut store);
        let id = reply(&mut store, "table");
        let done = store
            .approve(&approve_params(&store, &id), t("11:24"))
            .unwrap();
        assert!(done.effects.is_empty(), "{done:?}");
        assert!(
            matches!(card(&store, &id), ProposalState::NotSent { .. }),
            "{:?}",
            card(&store, &id)
        );
        let key = super::super::approval_key(&card(&store, &id))
            .unwrap()
            .clone();
        return (store, id, key, t("11:24"));
    }
    let (mut store, id, key, post_call) = one();
    let slack = bridge("slack");
    let mut now = t("11:24");
    let answer = |store: &mut Store, a: PostAnswer, now| {
        store.post_answered(&key, post_call, a, now).unwrap()
    };
    match setup {
        Setup::SentPost => {}
        Setup::SentGet => {
            now = at("11:24", 1);
            answer(&mut store, PostAnswer::NoAnswer("reset".into()), now);
        }
        Setup::WaitSend => {
            now = at("11:24", 1);
            answer(&mut store, PostAnswer::NotDelivered("refused".into()), now);
        }
        Setup::WaitGet => {
            now = at("11:24", 2);
            let out = answer(&mut store, PostAnswer::NoAnswer("reset".into()), now);
            store
                .get_answered(
                    &key,
                    get_call(&out),
                    GetAnswer::NoAnswer("timeout".into()),
                    now,
                )
                .unwrap();
        }
        Setup::Accepted | Setup::DeadlineGet => {
            now = at("11:24", 1);
            answer(&mut store, PostAnswer::Reply(ActionReply::Accepted), now);
            if setup == Setup::DeadlineGet {
                now = t("11:55");
                get_call(&store.wake(now).unwrap());
            }
        }
        Setup::SettledInFlight => {
            now = at("11:24", 1);
            let o = outcome(&key, ActionStatus::Succeeded, now);
            store.outcome_pushed(&slack, o, now).unwrap();
        }
        Setup::Succeeded | Setup::Failed | Setup::UnknownBridge => {
            now = at("11:24", 1);
            answer(&mut store, PostAnswer::Reply(ActionReply::Accepted), now);
            let status = match setup {
                Setup::Succeeded => ActionStatus::Succeeded,
                Setup::Failed => ActionStatus::Failed,
                _ => ActionStatus::Unknown,
            };
            now = at("11:24", 2);
            store
                .outcome_pushed(&slack, outcome(&key, status, now), now)
                .unwrap();
        }
        Setup::Rejected => {
            now = at("11:24", 1);
            let error = ErrorDetail::new(ErrorCode::InvalidPayload, "too long");
            answer(&mut store, PostAnswer::Refused(error), now);
        }
        Setup::RejectedByBridge => {
            now = at("11:24", 1);
            let o = outcome(&key, ActionStatus::Rejected, now);
            answer(&mut store, PostAnswer::Reply(final_reply(o)), now);
        }
        Setup::UnknownDaemon | Setup::UnknownCheck => {
            now = at("11:24", 1);
            let error = ErrorDetail::new(ErrorCode::Conflict, "another body");
            answer(&mut store, PostAnswer::Conflict(error), now);
            if setup == Setup::UnknownCheck {
                now = at("11:24", 2);
                let check = CheckAction {
                    bridge: slack.clone(),
                    idempotency_key: key.clone(),
                };
                get_call(&store.check_action(&check, now).unwrap());
            }
        }
        Setup::ExpiredNever => {
            now = at("11:24", 1);
            answer(&mut store, PostAnswer::NotDelivered("refused".into()), now);
            now = t("11:40");
            store.wake(now).unwrap();
        }
        Setup::ExpiredAfter => {
            now = at("11:24", 1);
            let out = answer(&mut store, PostAnswer::NoAnswer("reset".into()), now);
            now = t("11:40");
            store
                .get_answered(&key, get_call(&out), GetAnswer::NotFound, now)
                .unwrap();
        }
        Setup::NotSent => {}
    }
    (store, id, key, now)
}

/// The state each setup is in.
fn starts(setup: Setup) -> ActionState {
    use ActionState as A;
    match setup {
        Setup::SentPost | Setup::SentGet | Setup::WaitSend | Setup::WaitGet => A::Sent,
        Setup::Accepted | Setup::DeadlineGet => A::Accepted,
        Setup::SettledInFlight | Setup::Succeeded => A::Succeeded,
        Setup::Failed => A::Failed,
        Setup::Rejected | Setup::RejectedByBridge => A::Rejected,
        Setup::UnknownBridge | Setup::UnknownDaemon | Setup::UnknownCheck => A::Unknown,
        Setup::ExpiredNever | Setup::ExpiredAfter => A::Expired,
        Setup::NotSent => A::NotSent,
    }
}

/// The table: the state `input` leaves `setup` in, and what it does outside.
fn expect(setup: Setup, input: Input) -> (ActionState, Out) {
    use ActionState as A;
    use Input as I;
    use Out::{Get, Nothing, Post, Refused};
    use Setup as S;
    let same = (starts(setup), Nothing);
    let open = matches!(
        setup,
        S::SentPost | S::SentGet | S::WaitSend | S::WaitGet | S::Accepted | S::DeadlineGet
    );
    let unknown = matches!(setup, S::UnknownBridge | S::UnknownDaemon | S::UnknownCheck);
    let in_flight = matches!(
        setup,
        S::SentPost | S::SentGet | S::DeadlineGet | S::SettledInFlight | S::UnknownCheck
    );
    match input {
        // A Post's answer: only the Post in flight takes it.
        I::PostStale => same,
        I::PostAccepted
        | I::PostFinal
        | I::PostRefused
        | I::PostConflict
        | I::PostNoAnswer
        | I::PostNotDelivered => match setup {
            S::SentPost => match input {
                I::PostAccepted => (A::Accepted, Nothing),
                I::PostFinal => (A::Succeeded, Nothing),
                I::PostRefused => (A::Rejected, Nothing),
                I::PostConflict => (A::Unknown, Nothing),
                I::PostNoAnswer => (A::Sent, Get),
                _ => (A::Sent, Nothing),
            },
            // It came after the outcome: it only ends the call.
            S::SettledInFlight => same,
            _ => same,
        },
        // A Get's answer: only a Get in flight takes it.
        I::GetStale => same,
        I::GetPending | I::GetFinal | I::GetNotFound | I::GetNotFoundLate | I::GetNoAnswer => {
            match (setup, input) {
                (S::SentGet, I::GetPending) => (A::Accepted, Nothing),
                (S::SentGet, I::GetNotFound) => (A::Sent, Post),
                (S::SentGet, I::GetNoAnswer) => (A::Sent, Nothing),
                (S::DeadlineGet, I::GetPending | I::GetNoAnswer) => (A::Unknown, Nothing),
                // The bridge took it (`202`, `409`): a 404 means it lost its store.
                (S::DeadlineGet, I::GetNotFound | I::GetNotFoundLate) => (A::Unknown, Nothing),
                (S::UnknownCheck, I::GetPending | I::GetNotFound | I::GetNoAnswer) => same,
                (S::UnknownCheck, I::GetNotFoundLate) => same,
                (S::SentGet | S::DeadlineGet | S::UnknownCheck, I::GetFinal) => {
                    (A::Succeeded, Nothing)
                }
                (S::SentGet, I::GetNotFoundLate) => (A::Expired, Nothing),
                _ => same,
            }
        }
        I::PushSucceeded | I::PushFailed | I::PushUnknown => {
            let status = match input {
                I::PushSucceeded => A::Succeeded,
                I::PushFailed => A::Failed,
                _ => A::Unknown,
            };
            match setup {
                _ if open => (status, Nothing),
                // The bridge's unknown is replaced once, by succeeded or failed.
                S::UnknownBridge if input != I::PushUnknown => (status, Nothing),
                // The executor's own unknown takes the bridge's first word.
                S::UnknownDaemon | S::UnknownCheck => (status, Nothing),
                // 404 past the deadline, then the bridge says it happened, or may have.
                S::ExpiredAfter if input != I::PushFailed => (status, Nothing),
                _ => same,
            }
        }
        I::Wake => match setup {
            S::WaitSend => (A::Expired, Nothing),
            S::WaitGet | S::Accepted => (starts(setup), Get),
            _ => same,
        },
        I::Resume => match setup {
            S::WaitSend => (A::Sent, Post),
            _ if open => (starts(setup), Get),
            _ => same,
        },
        I::Hello => match setup {
            S::WaitSend => (A::Sent, Post),
            S::UnknownBridge | S::UnknownDaemon => (A::Unknown, Get),
            _ => same,
        },
        I::Check => {
            if in_flight {
                same
            } else {
                (starts(setup), Get)
            }
        }
        I::CheckPending | I::CheckFinal | I::CheckNotFound if in_flight => same,
        // A Check never sends; a 404 for a key the bridge took is its lost store.
        I::CheckNotFound => match setup {
            S::Accepted => (A::Unknown, Get),
            _ => (starts(setup), Get),
        },
        I::CheckPending => match setup {
            S::WaitSend | S::WaitGet | S::Accepted => (A::Accepted, Get),
            // The bridge holds what it answered 404 for: it may still happen.
            S::ExpiredAfter => (A::Unknown, Get),
            _ => (starts(setup), Get),
        },
        I::CheckFinal => match setup {
            S::WaitSend | S::WaitGet | S::Accepted => (A::Failed, Get),
            S::UnknownBridge | S::UnknownDaemon => (A::Failed, Get),
            _ => (starts(setup), Get),
        },
        I::AnswerYes => {
            if unknown {
                (A::Unknown, Nothing)
            } else {
                (starts(setup), Refused)
            }
        }
    }
}

/// How many anomalies `input` reports in `setup`.
fn anomalies(setup: Setup, input: Input) -> usize {
    use Input as I;
    use Setup as S;
    usize::from(matches!(
        (setup, input),
        (S::SentPost | S::SettledInFlight, I::PostConflict)
            | (
                S::DeadlineGet | S::UnknownCheck,
                I::GetNotFound | I::GetNotFoundLate
            )
            | (
                S::ExpiredNever | S::NotSent,
                I::PushSucceeded | I::PushFailed | I::PushUnknown
            )
            | (S::ExpiredAfter, I::PushSucceeded | I::PushUnknown)
            // The bridge holds a key that never reached it, or one it answered 404 for.
            | (S::ExpiredNever | S::NotSent, I::CheckPending | I::CheckFinal)
            | (S::ExpiredAfter, I::CheckPending)
            // The bridge refused it (`422`), then says it holds it or did it.
            | (S::Rejected, I::CheckPending | I::PushSucceeded | I::PushUnknown)
            // A 404 for a key the bridge acknowledged.
            | (
                S::Accepted
                    | S::Succeeded
                    | S::Failed
                    | S::RejectedByBridge
                    | S::UnknownBridge
                    | S::UnknownDaemon,
                I::CheckNotFound
            )
    ))
}

/// Applies `input` at its time after `now`.
fn apply(
    store: &mut Store,
    id: &ProposalId,
    key: &IdempotencyKey,
    input: Input,
    now: jiff::Timestamp,
) -> (Out, Executed) {
    let soon = now.checked_add(SignedDuration::from_secs(1)).unwrap();
    let late = soon.max(t("11:45"));
    let call = call_of(store, key);
    let slack = bridge("slack");
    let post = |store: &mut Store, a| store.post_answered(key, call, a, soon).unwrap();
    let get = |store: &mut Store, a, when| store.get_answered(key, call, a, when).unwrap();
    let push = |store: &mut Store, status| {
        let (_, out) = store
            .outcome_pushed(&slack, outcome(key, status, soon), soon)
            .unwrap();
        out
    };
    let done = || final_reply(outcome(key, ActionStatus::Succeeded, soon));
    let out = match input {
        Input::PostAccepted => post(store, PostAnswer::Reply(ActionReply::Accepted)),
        Input::PostFinal => post(store, PostAnswer::Reply(done())),
        Input::PostRefused => post(
            store,
            PostAnswer::Refused(ErrorDetail::new(ErrorCode::InvalidPayload, "no")),
        ),
        Input::PostConflict => post(
            store,
            PostAnswer::Conflict(ErrorDetail::new(ErrorCode::Conflict, "no")),
        ),
        Input::PostNoAnswer => post(store, PostAnswer::NoAnswer("reset".into())),
        Input::PostNotDelivered => post(store, PostAnswer::NotDelivered("refused".into())),
        Input::PostStale => store
            .post_answered(
                key,
                call + 100,
                PostAnswer::Reply(ActionReply::Accepted),
                soon,
            )
            .unwrap(),
        Input::GetPending => get(store, GetAnswer::Reply(ActionReply::Pending), soon),
        Input::GetFinal => get(store, GetAnswer::Reply(done()), soon),
        Input::GetNotFound => get(store, GetAnswer::NotFound, soon),
        Input::GetNotFoundLate => get(store, GetAnswer::NotFound, late),
        Input::GetNoAnswer => get(store, GetAnswer::NoAnswer("timeout".into()), soon),
        Input::GetStale => store
            .get_answered(key, call + 100, GetAnswer::NotFound, soon)
            .unwrap(),
        Input::PushSucceeded => push(store, ActionStatus::Succeeded),
        Input::PushFailed => push(store, ActionStatus::Failed),
        Input::PushUnknown => push(store, ActionStatus::Unknown),
        Input::Wake => store.wake(soon.max(t("12:00"))).unwrap(),
        Input::Resume => store.resume(soon).unwrap(),
        Input::Hello => store.bridge_hello(&slack, soon).unwrap(),
        Input::Check => store
            .check_action(
                &CheckAction {
                    bridge: slack.clone(),
                    idempotency_key: key.clone(),
                },
                soon,
            )
            .unwrap(),
        Input::CheckPending | Input::CheckFinal | Input::CheckNotFound => {
            let check = CheckAction {
                bridge: slack.clone(),
                idempotency_key: key.clone(),
            };
            let mut out = store.check_action(&check, soon).unwrap();
            let asked = out.effects.iter().find_map(|e| match e {
                Effect::Get { call, .. } => Some(*call),
                _ => None,
            });
            if let Some(call) = asked {
                let answer = match input {
                    Input::CheckPending => GetAnswer::Reply(ActionReply::Pending),
                    Input::CheckNotFound => GetAnswer::NotFound,
                    _ => GetAnswer::Reply(final_reply(outcome(key, ActionStatus::Failed, soon))),
                };
                let more = store.get_answered(key, call, answer, soon).unwrap();
                out.effects.extend(more.effects);
                out.changed.extend(more.changed);
            }
            out
        }
        Input::AnswerYes => {
            let params = AnswerUnknown {
                id: id.clone(),
                posted: true,
            };
            match store.answer_unknown(&params, soon) {
                Ok((_, out)) => out,
                Err(_) => return (Out::Refused, Executed::default()),
            }
        }
    };
    let posts = out
        .effects
        .iter()
        .filter(|e| matches!(e, Effect::Post { .. }))
        .count();
    let gets = out
        .effects
        .iter()
        .filter(|e| matches!(e, Effect::Get { .. }))
        .count();
    let what = match (posts, gets) {
        (0, 0) => Out::Nothing,
        (1, 0) => Out::Post,
        (0, 1) => Out::Get,
        _ => panic!("{input:?}: more than one call out: {out:?}"),
    };
    (what, out)
}

/// Each input starts on its own connection, with the exact keys and in-flight
/// calls we checked for this state. Copying the database keeps real commits
/// and rollbacks in the executor without migrating and populating it 408 times.
fn copy_setup(source: &Store) -> Store {
    use rusqlite::backup::{Backup, StepResult};

    let mut conn = rusqlite::Connection::open_in_memory().unwrap();
    {
        let backup = Backup::new(source.connection(), &mut conn).unwrap();
        assert!(matches!(backup.step(-1).unwrap(), StepResult::Done));
    }
    Store::init(conn).unwrap()
}

#[test]
fn every_state_against_every_input() {
    for setup in SETUPS {
        let (seed, id, key, now) = set_up(setup);
        assert_eq!(state(&seed, &key), starts(setup), "{setup:?} sets up");
        let before = dump(&seed);
        for input in INPUTS {
            let case = format!("{setup:?} × {input:?}");
            let mut store = copy_setup(&seed);
            assert_eq!(dump(&store), before, "{case} starts on a fresh copy");
            let (out, executed) = apply(&mut store, &id, &key, input, now);
            let (state_after, calls) = expect(setup, input);
            assert_eq!(state(&store, &key), state_after, "{case}: {executed:?}");
            assert_eq!(out, calls, "{case}: {executed:?}");
            let reported = executed
                .effects
                .iter()
                .filter(|e| matches!(e, Effect::Anomaly { .. }))
                .count();
            assert_eq!(reported, anomalies(setup, input), "{case}: {executed:?}");
            if matches!(input, Input::PostStale | Input::GetStale) {
                assert_eq!(
                    dump(&store),
                    before,
                    "{case}: a stale answer changes nothing"
                );
            }
            // An answer that comes after the action settled only ends its call.
            if setup == Setup::SettledInFlight && format!("{input:?}").starts_with("Post") {
                let ended = input != Input::PostStale;
                assert_eq!(calling(&store, &key).is_none(), ended, "{case}");
            }
            // The card is the action's.
            assert_eq!(
                Some(card(&store, &id)),
                store.action_state(&key).unwrap(),
                "{case}"
            );
            if input == Input::AnswerYes && out != Out::Refused {
                assert!(
                    matches!(
                        card(&store, &id),
                        ProposalState::Sent {
                            confirmed: ConfirmedBy::You,
                            ..
                        }
                    ),
                    "{case}"
                );
            }
        }
    }
}

/// How each push is answered, by state: the bridge learns to stop or not.
#[test]
fn each_push_is_answered() {
    use Pushed::{Conflict, Duplicate, Recorded};
    let rows: [(Setup, ActionStatus, Pushed); 14] = [
        (Setup::Accepted, ActionStatus::Succeeded, Recorded),
        (Setup::Succeeded, ActionStatus::Failed, Conflict),
        (Setup::UnknownBridge, ActionStatus::Succeeded, Recorded),
        (Setup::UnknownBridge, ActionStatus::Unknown, Conflict),
        (Setup::UnknownDaemon, ActionStatus::Rejected, Recorded),
        (Setup::ExpiredNever, ActionStatus::Succeeded, Conflict),
        (Setup::ExpiredAfter, ActionStatus::Succeeded, Recorded),
        (Setup::ExpiredAfter, ActionStatus::Failed, Duplicate),
        (Setup::NotSent, ActionStatus::Succeeded, Conflict),
        // Refused with a 422, then the bridge's own word: rejected or failed agrees.
        (Setup::Rejected, ActionStatus::Rejected, Duplicate),
        (Setup::Rejected, ActionStatus::Failed, Duplicate),
        (Setup::Rejected, ActionStatus::Succeeded, Conflict),
        // The bridge's own rejected: another final answer is a conflict.
        (Setup::RejectedByBridge, ActionStatus::Failed, Conflict),
        (Setup::RejectedByBridge, ActionStatus::Rejected, Conflict),
    ];
    for (setup, status, answer) in rows {
        let (mut store, _, key, now) = set_up(setup);
        let now = now.checked_add(SignedDuration::from_secs(1)).unwrap();
        let mut o = outcome(&key, status, now);
        if status == ActionStatus::Rejected {
            o.error = Some(ErrorDetail::new(ErrorCode::Expired, "late"));
        }
        let (pushed, out) = store.outcome_pushed(&bridge("slack"), o, now).unwrap();
        assert_eq!(pushed, answer, "{setup:?} × {status:?}");
        let anomalies = out
            .effects
            .iter()
            .filter(|e| matches!(e, Effect::Anomaly { .. }))
            .count();
        let expected = usize::from(matches!(
            (setup, &pushed),
            (Setup::ExpiredNever | Setup::NotSent, _)
                | (Setup::ExpiredAfter, Recorded)
                | (Setup::Rejected, Conflict)
        ));
        assert_eq!(anomalies, expected, "{setup:?} × {status:?}: {out:?}");
    }
    // Another bridge's push for the key: not_found.
    let (mut store, _, key, now) = set_up(Setup::Accepted);
    let o = outcome(&key, ActionStatus::Succeeded, now);
    let (pushed, _) = store.outcome_pushed(&bridge("jira"), o, now).unwrap();
    assert_eq!(pushed, Pushed::NotFound);
    assert_eq!(state(&store, &key), ActionState::Accepted);
}
