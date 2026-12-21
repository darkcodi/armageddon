//! Your own event matched to the action it is the result of (SPEC §21.3 step 4): by its id or a
//! ref equal to the receipt's, on every road to `succeeded`, whichever comes first; every such
//! event, for every receipt it names; never by text, another bridge's, someone else's; once; and
//! never new input.

use armageddon_proto::local_api::activity::{ActivityItem, Happened, ListActivity};
use armageddon_proto::local_api::proposals::WatchFor;
use armageddon_proto::local_api::workstreams::{
    AddWatch, GetTimeline, GetWorkstream, TimelineItem,
};
use armageddon_proto::local_api::{ActivityId, ProposalId, WorkstreamId};
use armageddon_proto::{
    ActionOutcome, ActionReply, ActionStatus, IdempotencyKey, PerItem, Receipt, Ref, Timestamp,
};
use jiff::SignedDuration;

use super::*;
use crate::effects::{Effect, Executed, GetAnswer, PostAnswer, Pushed};

/// The receipt the bridge gives for your reply to Dana.
pub(super) const RECEIPT: &str = "slack:msg:C0123:1734260714.000300";
/// The thread Dana's mention is in.
pub(super) const THREAD: &str = "slack:msg:C0123:1734259000.000050";
/// Dana's mention: what the reply acts on, its target.
pub(super) const DANA: &str = "slack:msg:C0123:1734259200.000100";

/// `hm` plus `s` seconds.
pub(super) fn at(hm: &str, s: i64) -> jiff::Timestamp {
    t(hm).checked_add(SignedDuration::from_secs(s)).unwrap()
}

/// Ingests `events` from `on` at `now`: what changed.
pub(super) fn push(
    store: &mut Store,
    on: &str,
    events: Vec<Value>,
    now: jiff::Timestamp,
) -> Executed {
    let batch: Vec<PerItem<Event>> = events
        .into_iter()
        .map(|e| serde_json::from_value(e).unwrap())
        .collect();
    let (response, out) = store.ingest_events(&bridge(on), &batch, now).unwrap();
    assert!(response.rejected.is_empty(), "{:?}", response.rejected);
    out
}

/// A message in Dana's thread at `hm`, by `actor` (`me` is you).
pub(super) fn message(id: &str, hm: &str, refs: &[&str], actor: &str, text: &str) -> Value {
    let actor = match actor {
        "me" => json!({"id": "U0ZED", "name": "zzz", "is_me": true}),
        "bot" => json!({"id": "B0CI", "name": "ci", "is_bot": true}),
        other => json!({"id": other, "name": other.to_lowercase()}),
    };
    json!({"id": id, "kind": "message.thread_reply", "occurred_at": format!("2026-12-15T{hm}:00Z"),
        "scope": "channel:C0123", "subject": THREAD, "refs": refs, "text": text, "actor": actor})
}

/// Your reply to Dana, as the bridge reports it at its next scan: its id is the receipt's ref.
pub(super) fn my_reply() -> Value {
    message(RECEIPT, "11:25", &[], "me", "Yes, I'm on PAY-42 now.")
}

/// Dana's reply proposed under `name` and approved at 11:24: its proposal, key and Post call.
pub(super) fn approved(store: &mut Store, name: &str) -> (ProposalId, IdempotencyKey, u32) {
    let ws = default_ws(store);
    let mut params = dev(&previews()[0], name);
    params.workstream = Target::Existing { id: ws };
    let id = store
        .propose(&params, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal;
    let done = store
        .approve(&approve_params(store, &id), t("11:24"))
        .unwrap();
    let Some(Effect::Post { key, call, .. }) = done.effects.first().cloned() else {
        panic!("no Post: {:?}", done.effects)
    };
    (id, key, call)
}

/// The bridge's outcome for `key`, with its receipt when it succeeded.
pub(super) fn outcome(
    key: &IdempotencyKey,
    status: ActionStatus,
    at: jiff::Timestamp,
) -> ActionOutcome {
    ActionOutcome {
        idempotency_key: key.clone(),
        status,
        at: Timestamp::from(at),
        receipt: (status == ActionStatus::Succeeded).then(|| Receipt {
            external_id: None,
            r#ref: Some(RECEIPT.parse().unwrap()),
            url: None,
        }),
        error: (status == ActionStatus::Failed).then(|| {
            armageddon_proto::ErrorDetail::new(armageddon_proto::ErrorCode::UpstreamError, "no")
        }),
    }
}

/// The Post is taken, then the outcome pushed: `succeeded` with the receipt.
pub(super) fn succeed(store: &mut Store, key: &IdempotencyKey, call: u32) -> Executed {
    succeed_with(store, key, call, RECEIPT)
}

/// The same, with the receipt `receipt`.
fn succeed_with(store: &mut Store, key: &IdempotencyKey, call: u32, receipt: &str) -> Executed {
    let mut done = outcome(key, ActionStatus::Succeeded, at("11:24", 2));
    done.receipt = Some(Receipt {
        external_id: None,
        r#ref: Some(receipt.parse().unwrap()),
        url: None,
    });
    store
        .post_answered(
            key,
            call,
            PostAnswer::Reply(ActionReply::Accepted),
            at("11:24", 1),
        )
        .unwrap();
    let (pushed, out) = store
        .outcome_pushed(&bridge("slack"), done, at("11:24", 3))
        .unwrap();
    assert_eq!(pushed, Pushed::Recorded);
    out
}

/// The ids of the events that are `key`'s results, earliest first.
pub(super) fn results_of(store: &Store, key: &IdempotencyKey) -> Vec<String> {
    store
        .connection()
        .prepare(
            "SELECT e.id FROM action_results r JOIN events e ON e.rowid = r.event
             WHERE r.idempotency_key = ?1 ORDER BY e.occurred_at, e.rowid",
        )
        .unwrap()
        .query_map([key.as_str()], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// The id of `key`'s earliest result.
pub(super) fn result_of(store: &Store, key: &IdempotencyKey) -> Option<String> {
    results_of(store, key).into_iter().next()
}

/// The Activity item of `key`'s approval.
pub(super) fn item_of(store: &Store, key: &IdempotencyKey) -> ActivityId {
    let id: String = store
        .connection()
        .query_row(
            "SELECT id FROM activity WHERE idempotency_key = ?1",
            [key.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    ActivityId::try_from(id.as_str()).unwrap()
}

/// Activity's items, newest first, the first page (from the first workstream with activity).
pub(super) fn activity(store: &Store) -> Vec<ActivityItem> {
    let ws: Option<String> = store
        .connection()
        .query_row("SELECT workstream_id FROM activity LIMIT 1", [], |r| {
            r.get(0)
        })
        .ok();
    let Some(ws) = ws else { return Vec::new() };
    store
        .activity(&ListActivity {
            workstream_id: ws.parse().unwrap(),
            filter: armageddon_proto::local_api::activity::ActivityFilter::All,
            archived: false,
            before: None,
            limit: None,
        })
        .unwrap()
        .items
}

/// Your event that arrives after the pushed outcome is its result, by its id; Activity's item is
/// named as changed.
#[test]
fn your_event_after_the_outcome_is_its_result() {
    let mut store = world();
    let (_, key, call) = approved(&mut store, "after");
    let out = succeed(&mut store, &key, call);
    assert_eq!(result_of(&store, &key), None);
    assert!(out.activity.is_empty(), "no event yet: {out:?}");
    let out = push(&mut store, "slack", vec![my_reply()], t("11:30"));
    assert_eq!(result_of(&store, &key).as_deref(), Some(RECEIPT));
    assert_eq!(out.activity, [item_of(&store, &key)]);
    // Brought again, a duplicate: nothing more.
    let out = push(&mut store, "slack", vec![my_reply()], t("11:31"));
    assert!(out.activity.is_empty(), "{out:?}");
    assert_eq!(count(&store, "action_results"), 1);
}

/// The scan brings your event before the outcome; the outcome, on whatever road it comes, makes
/// it the result: here a pushed outcome.
#[test]
fn your_event_before_a_pushed_outcome_is_its_result() {
    let mut store = world();
    let (_, key, call) = approved(&mut store, "pushed");
    push(&mut store, "slack", vec![my_reply()], t("11:24"));
    let out = succeed(&mut store, &key, call);
    assert_eq!(result_of(&store, &key).as_deref(), Some(RECEIPT));
    assert_eq!(out.activity, [item_of(&store, &key)]);
}

/// The same, by a final answer to the Post: "200 final".
#[test]
fn your_event_before_a_final_answer_to_the_post_is_its_result() {
    let mut store = world();
    let (_, key, call) = approved(&mut store, "post");
    push(&mut store, "slack", vec![my_reply()], t("11:24"));
    let out = store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(ActionReply::Final {
                outcome: Box::new(outcome(&key, ActionStatus::Succeeded, at("11:24", 1))),
            }),
            at("11:24", 1),
        )
        .unwrap();
    assert_eq!(result_of(&store, &key).as_deref(), Some(RECEIPT));
    assert_eq!(out.activity, [item_of(&store, &key)]);
}

/// The same, by a final answer to a Get after the Post's connection dropped; the same outcome
/// pushed again after it matches nothing more.
#[test]
fn your_event_before_a_final_answer_to_a_get_is_its_result_once() {
    let mut store = world();
    let (_, key, call) = approved(&mut store, "get");
    push(&mut store, "slack", vec![my_reply()], t("11:24"));
    let out = store
        .post_answered(
            &key,
            call,
            PostAnswer::NoAnswer("reset".into()),
            at("11:24", 1),
        )
        .unwrap();
    let Some(get) = out.effects.iter().find_map(|e| match e {
        Effect::Get { call, .. } => Some(*call),
        _ => None,
    }) else {
        panic!("no Get: {out:?}")
    };
    let done = outcome(&key, ActionStatus::Succeeded, at("11:24", 2));
    let out = store
        .get_answered(
            &key,
            get,
            GetAnswer::Reply(ActionReply::Final {
                outcome: Box::new(done.clone()),
            }),
            at("11:24", 2),
        )
        .unwrap();
    assert_eq!(result_of(&store, &key).as_deref(), Some(RECEIPT));
    assert_eq!(out.activity, [item_of(&store, &key)]);
    let (pushed, out) = store
        .outcome_pushed(&bridge("slack"), done, at("11:24", 3))
        .unwrap();
    assert_eq!(pushed, Pushed::Duplicate);
    assert!(out.activity.is_empty(), "{out:?}");
    assert_eq!(count(&store, "action_results"), 1);
}

/// The same, by `unknown` replaced by `succeeded`.
#[test]
fn your_event_before_unknown_turns_succeeded_is_its_result() {
    let mut store = world();
    let (_, key, call) = approved(&mut store, "unknown");
    push(&mut store, "slack", vec![my_reply()], t("11:24"));
    store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(ActionReply::Accepted),
            at("11:24", 1),
        )
        .unwrap();
    store
        .outcome_pushed(
            &bridge("slack"),
            outcome(&key, ActionStatus::Unknown, at("11:24", 2)),
            at("11:24", 2),
        )
        .unwrap();
    assert_eq!(result_of(&store, &key), None, "unknown has no receipt");
    let (pushed, out) = store
        .outcome_pushed(
            &bridge("slack"),
            outcome(&key, ActionStatus::Succeeded, at("11:24", 3)),
            at("11:24", 3),
        )
        .unwrap();
    assert_eq!(pushed, Pushed::Recorded);
    assert_eq!(result_of(&store, &key).as_deref(), Some(RECEIPT));
    assert_eq!(out.activity, [item_of(&store, &key)]);
}

/// A ref equal to the receipt matches too, after the outcome or before it; and each match counts,
/// by id and by ref alike.
#[test]
fn a_ref_equal_to_the_receipt_matches_and_each_match_counts() {
    // After: your event names the receipt among its refs.
    let mut store = world();
    let (_, key, call) = approved(&mut store, "ref");
    succeed(&mut store, &key, call);
    let named = message(
        "slack:msg:C0123:1734260800.000310",
        "11:26",
        &[RECEIPT],
        "me",
        "x",
    );
    push(&mut store, "slack", vec![named], t("11:30"));
    assert_eq!(
        result_of(&store, &key).as_deref(),
        Some("slack:msg:C0123:1734260800.000310")
    );

    // Before, by ref only.
    let mut store = world();
    let (_, key, call) = approved(&mut store, "ref-first");
    let named = message(
        "slack:msg:C0123:1734260800.000310",
        "11:20",
        &[RECEIPT],
        "me",
        "x",
    );
    push(&mut store, "slack", vec![named], t("11:24"));
    succeed(&mut store, &key, call);
    assert_eq!(
        result_of(&store, &key).as_deref(),
        Some("slack:msg:C0123:1734260800.000310")
    );

    // Before: one by ref came first, one by id too; the outcome takes both.
    let mut store = world();
    let (_, key, call) = approved(&mut store, "both");
    let named = message(
        "slack:msg:C0123:1734260800.000310",
        "11:20",
        &[RECEIPT],
        "me",
        "x",
    );
    let also = message(
        "slack:msg:C0123:1734260810.000311",
        "11:21",
        &[RECEIPT],
        "me",
        "y",
    );
    push(
        &mut store,
        "slack",
        vec![named, my_reply(), also],
        t("11:24"),
    );
    let out = succeed(&mut store, &key, call);
    assert_eq!(
        results_of(&store, &key),
        [
            "slack:msg:C0123:1734260800.000310",
            "slack:msg:C0123:1734260810.000311",
            RECEIPT
        ]
    );
    assert_eq!(out.activity, [item_of(&store, &key)], "named once");
}

/// Never by text, never another bridge's event, never someone else's, never a failed action's.
#[test]
fn nothing_else_matches() {
    let mut store = world();
    let (_, key, call) = approved(&mut store, "none");
    let text = message(
        "slack:msg:C0123:1734260900.000320",
        "11:26",
        &[],
        "me",
        &format!("posted {RECEIPT}"),
    );
    let theirs = message(
        "slack:msg:C0123:1734260950.000330",
        "11:26",
        &[RECEIPT],
        "U0DANA",
        "x",
    );
    push(&mut store, "slack", vec![text, theirs], t("11:24"));
    let mut elsewhere = my_reply();
    elsewhere["scope"] = json!("c");
    // Another bridge's, by ref, before the outcome.
    let mut named = message(
        "slack:msg:C0123:1734260990.000335",
        "11:26",
        &[RECEIPT],
        "me",
        "x",
    );
    named["scope"] = json!("c");
    push(&mut store, "jira", vec![elsewhere, named], t("11:24"));
    succeed(&mut store, &key, call);
    // Another bridge's, after the outcome.
    let mut later = message(
        "slack:msg:C0123:1734261500.000340",
        "11:27",
        &[RECEIPT],
        "me",
        "x",
    );
    later["scope"] = json!("c");
    push(&mut store, "jira", vec![later], t("11:30"));
    let theirs_after = message(
        "slack:msg:C0123:1734261600.000350",
        "11:28",
        &[RECEIPT],
        "U0DANA",
        "x",
    );
    push(&mut store, "slack", vec![theirs_after], t("11:30"));
    assert_eq!(result_of(&store, &key), None);
    assert_eq!(count(&store, "action_results"), 0);

    // A failed action has no result, even with a receipt, whatever arrives, before or after.
    let mut store = world();
    let (_, key, call) = approved(&mut store, "failed");
    push(&mut store, "slack", vec![my_reply()], t("11:24"));
    store
        .post_answered(
            &key,
            call,
            PostAnswer::Reply(ActionReply::Accepted),
            at("11:24", 1),
        )
        .unwrap();
    let mut failed = outcome(&key, ActionStatus::Failed, at("11:24", 2));
    failed.receipt = Some(Receipt {
        external_id: None,
        r#ref: Some(RECEIPT.parse().unwrap()),
        url: None,
    });
    let (pushed, _) = store
        .outcome_pushed(&bridge("slack"), failed, at("11:24", 2))
        .unwrap();
    assert_eq!(pushed, Pushed::Recorded);
    let named = message(
        "slack:msg:C0123:1734261700.000360",
        "11:29",
        &[RECEIPT],
        "me",
        "x",
    );
    push(&mut store, "slack", vec![named], t("11:30"));
    assert_eq!(count(&store, "action_results"), 0);
}

/// A result is no news: the workstream's timeline and *Since you last looked* leave it out, and
/// it fires no watch. Someone else's reply in the thread is news.
#[test]
fn a_result_is_never_new_input() {
    let mut store = world();
    let ws = WorkstreamId::try_from("ws_01JFAX7Z9Y8X7W6V5U4T3S2R01").unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'PAY-42', 'doing', 0, 0)",
            [ws.as_str()],
        )
        .unwrap();
    super::super::workstreams::link(
        store.connection(),
        &ws,
        &[Ref::try_from(THREAD).unwrap()],
        t("08:00"),
        &mut Executed::default(),
    )
    .unwrap();
    let page = store.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
    store
        .mark_shown(&super::workstreams::shown(&page), t("11:00"))
        .unwrap();
    let (_, key, call) = approved(&mut store, "news");
    succeed(&mut store, &key, call);
    store
        .add_watch(
            &AddWatch {
                id: ws.clone(),
                watch: WatchFor {
                    subject: Ref::try_from(THREAD).unwrap(),
                    kinds: vec![],
                    by: None,
                },
            },
            t("11:24"),
        )
        .unwrap();
    let out = push(&mut store, "slack", vec![my_reply()], t("11:30"));
    assert!(out.watches.is_empty(), "your result fired a watch: {out:?}");
    let page = store.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
    assert!(
        page.since_looked
            .iter()
            .all(|e| e.event.id.as_str() != RECEIPT),
        "{:?}",
        page.since_looked
    );
    let timeline = store
        .timeline(&GetTimeline {
            id: ws.clone(),
            filter: Default::default(),
            before: None,
            limit: None,
        })
        .unwrap();
    assert!(
        !timeline.items.iter().any(
            |i| matches!(i, TimelineItem::Event { event } if event.event.id.as_str() == RECEIPT)
        ),
        "{:?}",
        timeline.items
    );

    let marco = message(
        "slack:msg:C0123:1734261000.000400",
        "11:30",
        &[],
        "U0MARCO",
        "thanks",
    );
    let out = push(&mut store, "slack", vec![marco], t("11:31"));
    assert_eq!(out.watches.len(), 1, "{out:?}");
    let page = store.workstream(&GetWorkstream { id: ws }).unwrap();
    let since: Vec<&str> = page
        .since_looked
        .iter()
        .map(|e| e.event.id.as_str())
        .collect();
    assert!(
        since.contains(&"slack:msg:C0123:1734261000.000400"),
        "news present: {since:?}"
    );
    assert!(
        !since.contains(&RECEIPT),
        "your result is never in since_looked: {since:?}"
    );
}

/// Who answered: the first event after your result in its thread, on its bridge, by someone
/// else, not a bot, not deleted. Activity's item is named when it arrives, not for a second.
#[test]
fn the_first_answer_after_the_result_answers_it() {
    let mut store = world();
    let (_, key, call) = approved(&mut store, "answered");
    succeed(&mut store, &key, call);
    let answered = |store: &Store| {
        let items = activity(store);
        let Happened::Action { answered, .. } = &items[0].item else {
            panic!("{:?}", items[0])
        };
        answered.clone()
    };
    // Before your result: nothing answers it.
    let early = message(
        "slack:msg:C0123:1734260000.000200",
        "11:20",
        &[],
        "U0MARCO",
        "?",
    );
    push(&mut store, "slack", vec![early], t("11:24"));
    push(&mut store, "slack", vec![my_reply()], t("11:30"));
    assert_eq!(answered(&store), None);

    let bot = message(
        "slack:msg:C0123:1734261000.000400",
        "11:26",
        &[],
        "bot",
        "build",
    );
    let me = message(
        "slack:msg:C0123:1734261060.000410",
        "11:27",
        &[],
        "me",
        "also",
    );
    let mut gone = message(
        "slack:msg:C0123:1734261090.000415",
        "11:27",
        &[],
        "U0PRIYA",
        "x",
    );
    gone["deleted"] = json!(true);
    let out = push(&mut store, "slack", vec![bot, me, gone], t("11:31"));
    assert!(out.activity.is_empty(), "{out:?}");
    // Another bridge's event on the same subject answers nothing here.
    let mut elsewhere = message(
        "slack:msg:C0123:1734261100.000418",
        "11:27",
        &[],
        "U0JIRA",
        "x",
    );
    elsewhere["scope"] = json!("c");
    let out = push(&mut store, "jira", vec![elsewhere], t("11:31"));
    assert!(out.activity.is_empty(), "{out:?}");
    assert_eq!(answered(&store), None);

    let marco = message(
        "slack:msg:C0123:1734261120.000420",
        "11:28",
        &[],
        "U0MARCO",
        "thanks",
    );
    let out = push(&mut store, "slack", vec![marco], t("11:32"));
    assert_eq!(out.activity, [item_of(&store, &key)]);
    let got = answered(&store).unwrap();
    assert_eq!(got.by.id.as_str(), "U0MARCO");
    assert_eq!(got.at, Timestamp::from(t("11:28")));

    let later = message(
        "slack:msg:C0123:1734261180.000430",
        "11:29",
        &[],
        "U0DANA",
        "ok",
    );
    let out = push(&mut store, "slack", vec![later], t("11:33"));
    assert!(out.activity.is_empty(), "a second answer: {out:?}");
    assert_eq!(answered(&store).unwrap().by.id.as_str(), "U0MARCO");
}

/// A workstream linked to the thread, looked at 11:00, with a watch on it from 11:24.
fn watched(store: &mut Store) -> WorkstreamId {
    let ws = WorkstreamId::try_from("ws_01JFAX7Z9Y8X7W6V5U4T3S2R01").unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'PAY-42', 'doing', 0, 0)",
            [ws.as_str()],
        )
        .unwrap();
    super::super::workstreams::link(
        store.connection(),
        &ws,
        &[Ref::try_from(THREAD).unwrap()],
        t("08:00"),
        &mut Executed::default(),
    )
    .unwrap();
    let page = store.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
    store
        .mark_shown(&super::workstreams::shown(&page), t("11:00"))
        .unwrap();
    store
        .add_watch(
            &AddWatch {
                id: ws.clone(),
                watch: WatchFor {
                    subject: Ref::try_from(THREAD).unwrap(),
                    kinds: vec![],
                    by: None,
                },
            },
            t("11:24"),
        )
        .unwrap();
    ws
}

/// The ids of the events on `ws`'s timeline and in its *Since you last looked*.
fn seen_on(store: &Store, ws: &WorkstreamId) -> (Vec<String>, Vec<String>) {
    let timeline = store
        .timeline(&GetTimeline {
            id: ws.clone(),
            filter: Default::default(),
            before: None,
            limit: None,
        })
        .unwrap()
        .items
        .into_iter()
        .filter_map(|i| match i {
            TimelineItem::Event { event } => Some(event.event.id.as_str().to_owned()),
            _ => None,
        })
        .collect();
    let since = store
        .workstream(&GetWorkstream { id: ws.clone() })
        .unwrap()
        .since_looked
        .into_iter()
        .map(|e| e.event.id.as_str().to_owned())
        .collect();
    (timeline, since)
}

#[test]
fn an_arrival_recognized_as_a_result_after_display_needs_no_mark() {
    let mut store = world();
    let (_, key, call) = approved(&mut store, "late-result");
    let ws = watched(&mut store);
    push(&mut store, "slack", vec![my_reply()], t("11:25"));
    let read = store.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
    assert!(
        read.since_looked
            .iter()
            .any(|e| e.event.id.as_str() == RECEIPT)
    );
    succeed(&mut store, &key, call);
    let after = store.workstream(&GetWorkstream { id: ws }).unwrap();
    assert!(
        after
            .since_looked
            .iter()
            .all(|e| e.event.id.as_str() != RECEIPT)
    );
}

/// Two events of yours name one succeeded action's receipt, after its outcome, in either order:
/// the posted message by its id, and another naming it by ref. Both are its results; the second
/// is no more new input than the first.
#[test]
fn every_event_of_yours_naming_the_receipt_is_a_result() {
    const NAMED: &str = "slack:msg:C0123:1734260800.000310";
    let named = || message(NAMED, "11:26", &[RECEIPT], "me", "x");
    for (first, second) in [(named(), my_reply()), (my_reply(), named())] {
        let mut store = world();
        let (_, key, call) = approved(&mut store, "two");
        succeed(&mut store, &key, call);
        let ws = watched(&mut store);
        for (event, now) in [(first.clone(), t("11:30")), (second.clone(), t("11:31"))] {
            let out = push(&mut store, "slack", vec![event.clone()], now);
            assert!(
                out.watches.is_empty(),
                "{} fired a watch: {out:?}",
                event["id"]
            );
        }
        assert_eq!(results_of(&store, &key), [RECEIPT, NAMED]);
        for id in [RECEIPT, NAMED] {
            let rowid: i64 = store
                .connection()
                .query_row(
                    "SELECT rowid FROM events WHERE bridge_id = 'slack' AND id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(
                super::super::results::is_result(store.connection(), rowid).unwrap(),
                "{id}"
            );
        }
        let (timeline, since) = seen_on(&store, &ws);
        for id in [RECEIPT, NAMED] {
            assert!(!timeline.iter().any(|e| e == id), "{id} on {timeline:?}");
            assert!(!since.iter().any(|e| e == id), "{id} in {since:?}");
        }
    }
}

/// One event of yours naming two actions' receipts is a result of both, whether it arrives
/// after their outcomes or before.
#[test]
fn an_event_naming_two_receipts_is_a_result_of_both() {
    const OTHER: &str = "slack:msg:C0123:1734260720.000301";
    const BOTH: &str = "slack:msg:C0123:1734260900.000320";
    let both = || message(BOTH, "11:26", &[RECEIPT, OTHER], "me", "x");

    // After.
    let mut store = world();
    let (_, one, call) = approved(&mut store, "one");
    succeed_with(&mut store, &one, call, RECEIPT);
    let (_, two, call) = approved(&mut store, "two");
    succeed_with(&mut store, &two, call, OTHER);
    let out = push(&mut store, "slack", vec![both()], t("11:30"));
    assert_eq!(results_of(&store, &one), [BOTH]);
    assert_eq!(results_of(&store, &two), [BOTH]);
    let mut named = out.activity.clone();
    named.sort();
    let mut want = vec![item_of(&store, &one), item_of(&store, &two)];
    want.sort();
    assert_eq!(named, want);

    // Before.
    let mut store = world();
    let (_, one, call_one) = approved(&mut store, "one");
    let (_, two, call_two) = approved(&mut store, "two");
    push(&mut store, "slack", vec![both()], t("11:24"));
    succeed_with(&mut store, &one, call_one, RECEIPT);
    succeed_with(&mut store, &two, call_two, OTHER);
    assert_eq!(results_of(&store, &one), [BOTH]);
    assert_eq!(results_of(&store, &two), [BOTH]);
}

/// Who answered counts from the earliest result, whichever was stored first: the posted message
/// at 11:25, not your later event naming it at 11:40, stored before it.
#[test]
fn answered_counts_from_the_earliest_result() {
    let mut store = world();
    let (_, key, call) = approved(&mut store, "earliest");
    succeed(&mut store, &key, call);
    let later = message(
        "slack:msg:C0123:1734262000.000500",
        "11:40",
        &[RECEIPT],
        "me",
        "x",
    );
    push(&mut store, "slack", vec![later], t("11:41"));
    push(&mut store, "slack", vec![my_reply()], t("11:42"));
    assert_eq!(
        result_of(&store, &key).as_deref(),
        Some(RECEIPT),
        "earliest by time"
    );
    let marco = message(
        "slack:msg:C0123:1734261000.000400",
        "11:28",
        &[],
        "U0MARCO",
        "thanks",
    );
    let out = push(&mut store, "slack", vec![marco], t("11:43"));
    assert_eq!(out.activity, [item_of(&store, &key)]);
    let Happened::Action { answered, .. } = &activity(&store)[0].item else {
        panic!()
    };
    let answered = answered.as_ref().expect("Marco answered");
    assert_eq!(answered.by.id.as_str(), "U0MARCO");
    assert_eq!(answered.at, Timestamp::from(t("11:28")));
}
