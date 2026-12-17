//! Events in: dedupe, updates, tombstones and revisions (SPEC §10.2, §10.3), lateness (§10.4),
//! and batches with bad items in them (§8.2).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_core::store::Store;
use armageddon_proto::{ErrorCode, EventId, EventsResponse};
use common::*;
use proptest::prelude::*;
use serde_json::{Value, json};

// The model, from SPEC §10.2 and §10.3 in words:
//
// 1. The first arrival of an id is accepted, and becomes the record.
// 2. A later arrival with the same kind, title, text and deleted as the record is a duplicate.
//    The record's other fields become the arrival's ("refreshed silently, latest wins").
// 3. A later arrival that differs in any of those four is an update. The record as it was is
//    kept as a revision, and the arrival becomes the record.
// 4. A tombstone (deleted: true) needs only id, kind, occurred_at, subject and deleted. What it
//    leaves out, the record keeps; only then is it compared as in 2 and 3.
//
// `other` stands for every other field (here, subject_title).

#[derive(Clone, Debug, PartialEq, Eq)]
struct Variant {
    kind: &'static str,
    title: Option<&'static str>,
    text: Option<&'static str>,
    deleted: bool,
    other: Option<&'static str>,
}

type Compared = (
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
    bool,
);

impl Variant {
    fn compared(&self) -> Compared {
        (self.kind, self.title, self.text, self.deleted)
    }

    fn json(&self) -> Value {
        let mut v = json!({
            "id": "slack:msg:C1:1",
            "kind": self.kind,
            "occurred_at": "2026-12-15T10:00:00Z",
            "scope": "channel:C1",
            "subject": "slack:msg:C1:1",
            "deleted": self.deleted,
        });
        if self.deleted {
            // A bare tombstone: no scope either.
            v.as_object_mut().unwrap().remove("scope");
        }
        for (key, value) in [
            ("title", self.title),
            ("text", self.text),
            ("subject_title", self.other),
        ] {
            if let Some(value) = value {
                v[key] = json!(value);
            }
        }
        v
    }
}

#[derive(Default)]
struct Model {
    record: Option<Variant>,
    revisions: Vec<Compared>,
}

impl Model {
    fn arrive(&mut self, v: &Variant, counts: &mut EventsResponse) {
        let Some(record) = &self.record else {
            counts.accepted += 1;
            self.record = Some(v.clone());
            return;
        };
        let arrival = if v.deleted {
            Variant {
                title: v.title.or(record.title),
                text: v.text.or(record.text),
                other: v.other.or(record.other),
                ..v.clone()
            }
        } else {
            v.clone()
        };
        if arrival.compared() == record.compared() {
            counts.duplicates += 1;
        } else {
            counts.updated += 1;
            self.revisions.push(record.compared());
        }
        self.record = Some(arrival);
    }
}

fn variant() -> impl Strategy<Value = Variant> {
    (
        prop::sample::select(vec!["message.channel", "message.mention"]),
        prop::sample::select(vec![None, Some("T1"), Some("T2")]),
        prop::sample::select(vec![None, Some("one"), Some("two")]),
        any::<bool>(),
        prop::sample::select(vec![None, Some("s1"), Some("s2")]),
    )
        .prop_map(|(kind, title, text, deleted, other)| Variant {
            kind,
            title,
            text,
            deleted,
            other,
        })
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(512))]

    #[test]
    fn arrivals_in_any_order_count_and_revise_as_spec_says(
        arrivals in prop::collection::vec(variant(), 1..14),
        cuts in prop::collection::vec(any::<bool>(), 14),
    ) {
        let b = bridge("slack");
        let mut store = Store::open_in_memory().unwrap();
        let mut model = Model::default();
        // Cut the arrivals into batches where `cuts` says, so the same id comes both within a
        // batch and across batches.
        let mut batches: Vec<Vec<&Variant>> = vec![Vec::new()];
        for (v, cut) in arrivals.iter().zip(&cuts) {
            batches.last_mut().unwrap().push(v);
            if *cut {
                batches.push(Vec::new());
            }
        }
        let mut minute = 0;
        for batch in batches.into_iter().filter(|b| !b.is_empty()) {
            let mut expected = EventsResponse::default();
            for v in &batch {
                model.arrive(v, &mut expected);
            }
            minute += 1;
            let got = store
                .ingest_events(&b, &events(batch.iter().map(|v| v.json())), now(&format!("11:{minute:02}")))
                .unwrap().0;
            prop_assert_eq!(got, expected);
        }

        let id = EventId::try_from("slack:msg:C1:1").unwrap();
        let stored = store.event(&b, &id).unwrap().unwrap();
        let record = model.record.unwrap();
        prop_assert_eq!(stored.event.kind.as_str(), record.kind);
        prop_assert_eq!(stored.event.title.as_deref(), record.title);
        prop_assert_eq!(stored.event.text.as_ref().map(|t| t.as_str()), record.text);
        prop_assert_eq!(stored.event.deleted, record.deleted);
        prop_assert_eq!(stored.event.subject_title.as_deref(), record.other);
        prop_assert_eq!(stored.revision as usize, model.revisions.len() + 1);
        let revisions: Vec<(String, Option<String>, Option<String>, bool)> = store
            .revisions(&b, &id)
            .unwrap()
            .into_iter()
            .map(|r| (r.kind.as_str().to_owned(), r.title, r.text, r.deleted))
            .collect();
        let expected: Vec<(String, Option<String>, Option<String>, bool)> = model
            .revisions
            .iter()
            .map(|(k, title, text, d)| {
                ((*k).to_owned(), title.map(str::to_owned), text.map(str::to_owned), *d)
            })
            .collect();
        prop_assert_eq!(revisions, expected);
    }
}

#[test]
fn an_edit_keeps_the_previous_revision_with_its_times() {
    let b = bridge("slack");
    let mut store = Store::open_in_memory().unwrap();
    let id = EventId::try_from("slack:msg:C0123:1").unwrap();
    store
        .ingest_events(
            &b,
            &events([message(1, "c", "10:00", "first")]),
            now("10:01"),
        )
        .unwrap();
    let mut edit = message(1, "c", "10:00", "second");
    edit["edited_at"] = json!("2026-12-15T10:04:00Z");
    let got = store
        .ingest_events(&b, &events([edit]), now("10:05"))
        .unwrap()
        .0;
    assert_eq!(got.updated, 1);

    let stored = store.event(&b, &id).unwrap().unwrap();
    assert_eq!(stored.event.text.unwrap().as_str(), "second");
    assert_eq!(stored.received_at, at("10:01"));
    assert_eq!(stored.revised_at, at("10:05"));
    assert_eq!(stored.observed_at, at("10:01"));
    let revisions = store.revisions(&b, &id).unwrap();
    assert_eq!(revisions.len(), 1);
    assert_eq!(revisions[0].text.as_deref(), Some("first"));
    assert_eq!(revisions[0].received_at, at("10:01"));
    assert_eq!(revisions[0].replaced_at, at("10:05"));

    // A duplicate moves only seen_at.
    let mut again = message(1, "c", "10:00", "second");
    again["edited_at"] = json!("2026-12-15T10:04:00Z");
    store
        .ingest_events(&b, &events([again]), now("10:09"))
        .unwrap();
    let stored = store.event(&b, &id).unwrap().unwrap();
    assert_eq!(
        (stored.revised_at, stored.seen_at),
        (at("10:05"), at("10:09"))
    );
}

#[test]
fn a_batch_of_500_with_bad_items_stores_the_good_and_rejects_each_bad_by_index() {
    let b = bridge("slack");
    let mut store = Store::open_in_memory().unwrap();
    let mut values: Vec<Value> = (0..500).map(|n| message(n, "c", "10:00", "hi")).collect();
    // Not a time at all: proto rejects it as it reads the batch.
    values[7]["occurred_at"] = json!("yesterday");
    // Valid alone, but no scope and no request_id (Event::check).
    values[99].as_object_mut().unwrap().remove("scope");
    // A real time the store can't hold.
    values[250]["occurred_at"] = json!("1600-01-01T00:00:00Z");
    // Over 64 KiB of text.
    values[499]["text"] = json!("x".repeat(70 * 1024));
    let got = store
        .ingest_events(&b, &events(values), now("10:01"))
        .unwrap()
        .0;

    assert_eq!((got.accepted, got.duplicates, got.updated), (496, 0, 0));
    let rejected: Vec<(u32, String, Option<String>, Option<String>)> = got
        .rejected
        .iter()
        .map(|r| {
            (
                r.index,
                r.error.code.as_str().to_owned(),
                r.error.field.clone(),
                r.id.as_ref().map(|id| id.as_str().to_owned()),
            )
        })
        .collect();
    assert_eq!(
        rejected,
        [
            (
                7,
                "invalid_field".into(),
                Some("occurred_at".into()),
                Some("slack:msg:C0123:7".into())
            ),
            (
                99,
                "invalid_field".into(),
                Some("scope".into()),
                Some("slack:msg:C0123:99".into())
            ),
            (
                250,
                "invalid_field".into(),
                Some("occurred_at".into()),
                Some("slack:msg:C0123:250".into())
            ),
            (
                499,
                "too_large".into(),
                Some("text".into()),
                Some("slack:msg:C0123:499".into())
            ),
        ]
    );
    for n in [0, 6, 8, 98, 100, 249, 251, 498] {
        let id = EventId::try_from(format!("slack:msg:C0123:{n}")).unwrap();
        assert!(store.event(&b, &id).unwrap().is_some(), "{n}");
    }
    for n in [7, 99, 250, 499] {
        let id = EventId::try_from(format!("slack:msg:C0123:{n}")).unwrap();
        assert!(store.event(&b, &id).unwrap().is_none(), "{n}");
    }
    assert_eq!(got.rejected[0].error.code, ErrorCode::InvalidField);
}

#[test]
fn a_tombstone_keeps_the_record_and_a_resend_undeletes_it() {
    let b = bridge("slack");
    let mut store = Store::open_in_memory().unwrap();
    let id = EventId::try_from("slack:msg:C0123:1").unwrap();
    let mut first = message(1, "c", "10:00", "hello");
    first["title"] = json!("Dana");
    store
        .ingest_events(&b, &events([first.clone()]), now("10:01"))
        .unwrap();
    let tombstone = json!({
        "id": "slack:msg:C0123:1", "kind": "message.channel",
        "occurred_at": "2026-12-15T10:00:00Z", "subject": "slack:msg:C0123:1", "deleted": true
    });
    let got = store
        .ingest_events(&b, &events([tombstone.clone(), tombstone]), now("10:02"))
        .unwrap()
        .0;
    assert_eq!((got.updated, got.duplicates), (1, 1));
    let stored = store.event(&b, &id).unwrap().unwrap();
    assert!(stored.event.deleted);
    assert_eq!(stored.event.text.as_ref().unwrap().as_str(), "hello");
    assert_eq!(stored.event.title.as_deref(), Some("Dana"));
    assert_eq!(stored.event.scope.as_ref().unwrap().as_str(), "c");

    // SPEC's letter: the same id, not deleted, is an update that undeletes.
    let got = store
        .ingest_events(&b, &events([first]), now("10:03"))
        .unwrap()
        .0;
    assert_eq!(got.updated, 1);
    assert!(!store.event(&b, &id).unwrap().unwrap().event.deleted);
    assert_eq!(store.revisions(&b, &id).unwrap().len(), 2);
}

#[test]
fn bridges_have_their_own_ids() {
    let mut store = Store::open_in_memory().unwrap();
    let e = || events([message(1, "c", "10:00", "hi")]);
    let a = store
        .ingest_events(&bridge("one"), &e(), now("10:01"))
        .unwrap()
        .0;
    let b = store
        .ingest_events(&bridge("two"), &e(), now("10:01"))
        .unwrap()
        .0;
    assert_eq!((a.accepted, b.accepted), (1, 1));
}

#[test]
fn late_is_an_accepted_event_inside_an_earlier_complete_report() {
    let b = bridge("slack");
    let mut store = store_with("slack", &[("c", Some(300)), ("d", Some(300))], "09:00");
    // Accepted before the report: on time, and its duplicate after the report is not late.
    store
        .ingest_events(
            &b,
            &events([message(1, "c", "10:02", "early")]),
            now("10:03"),
        )
        .unwrap();
    store
        .ingest_scans(
            &b,
            &reports([report("s1", "c", "10:00", "10:10", "complete")]),
            now("10:10"),
        )
        .unwrap();
    // Partial reports prove nothing.
    store
        .ingest_scans(
            &b,
            &reports([report("s2", "d", "10:00", "10:10", "partial")]),
            now("10:10"),
        )
        .unwrap();

    let mut answer = message(9, "c", "10:05", "an answer");
    answer.as_object_mut().unwrap().remove("scope");
    answer["request_id"] = json!("req_01JF6GZ4T5V6W7X8Y9Z0ABCDEF");
    let got = store
        .ingest_events(
            &b,
            &events([
                message(1, "c", "10:02", "early"),     // duplicate
                message(2, "c", "10:00", "at from"),   // late
                message(3, "c", "10:09:59", "inside"), // late
                message(4, "c", "10:10", "at to"),     // not covered: [from, to)
                message(5, "c", "09:59:59", "before"), // not covered
                message(6, "d", "10:05", "partial"),   // not late
                answer,                                // no scope: never late
            ]),
            now("10:11"),
        )
        .unwrap()
        .0;
    assert_eq!((got.accepted, got.duplicates), (6, 1));
    let late: Vec<u32> = (1..=9)
        .filter(|n| {
            let id = EventId::try_from(format!("slack:msg:C0123:{n}")).unwrap();
            store.event(&b, &id).unwrap().is_some_and(|e| e.late)
        })
        .collect();
    assert_eq!(late, [2, 3]);
    let coverage = store
        .coverage(&b, &"c".try_into().unwrap(), None, now("10:11"))
        .unwrap();
    assert_eq!(coverage.late, 2);
}

fn threaded(n: u32, time: &str, text: &str) -> Value {
    let mut event = message(n, "c", time, text);
    event["subject"] = json!("slack:msg:C0123:1");
    event
}

#[test]
fn wire_thread_reads_the_latest_live_revisions_of_one_bridge_and_subject() {
    let mut store = Store::open_in_memory().unwrap();
    let b = bridge("slack");
    let thread = "slack:msg:C0123:1".parse().unwrap();
    let mut deleted = threaded(5, "10:05", "deleted");
    deleted["deleted"] = json!(true);
    let batch = events([
        threaded(2, "10:02", "old"),
        threaded(3, "10:02", "third"),
        threaded(1, "10:00", "first"),
        threaded(2, "10:02", "edited"),
        message(4, "c", "10:04", "other thread"),
        deleted,
    ]);
    let receipt = store
        .ingest_events_with_changes(&b, &batch, now("10:06"))
        .unwrap();
    assert_eq!(receipt.through, Some(6));
    store
        .ingest_events(
            &bridge("other"),
            &events([threaded(6, "10:06", "other bridge")]),
            now("10:06"),
        )
        .unwrap();
    let names = |n| {
        store
            .thread_events(&b, &thread, n)
            .unwrap()
            .into_iter()
            .map(|e| (e.event.id.to_string(), e.revision))
            .collect::<Vec<_>>()
    };
    assert!(names(0).is_empty());
    assert_eq!(names(1), [("slack:msg:C0123:3".into(), 1)]);
    assert_eq!(
        names(2),
        [
            ("slack:msg:C0123:2".into(), 2),
            ("slack:msg:C0123:3".into(), 1)
        ]
    );
    assert_eq!(names(10).len(), 3);
}

#[test]
fn wire_event_receipts_ignore_duplicates_and_rejections_even_after_a_change() {
    let mut store = Store::open_in_memory().unwrap();
    let b = bridge("slack");
    let first = threaded(1, "10:01", "first");
    let later = threaded(2, "10:02", "later");
    let edit = threaded(1, "10:01", "edited");
    let mut send = |items| {
        store
            .ingest_events_with_changes(&b, &events(items), now("10:10"))
            .unwrap()
    };
    assert_eq!(send(vec![first, later.clone()]).through, Some(2));
    let mut duplicate = later.clone();
    duplicate["subject_title"] = json!("silent refresh");
    let receipt = send(vec![edit, duplicate.clone(), json!({})]);
    assert_eq!(receipt.response.updated, 1);
    assert_eq!(receipt.response.duplicates, 1);
    assert_eq!(receipt.response.rejected.len(), 1);
    assert_eq!(receipt.through, Some(3));
    assert_eq!(send(vec![later, json!({})]).through, None);
    assert_eq!(send(vec![]).through, None);
    assert_eq!(store.events_after(2, 10).unwrap()[0].seq, 3);
}

#[test]
fn wire_thread_caps_both_count_and_serialized_bytes() {
    let mut store = Store::open_in_memory().unwrap();
    let b = bridge("slack");
    let thread = "slack:msg:C0123:1".parse().unwrap();
    let page = |text: &str| events((10..42).map(|i| threaded(i, "10:00", text)));
    store
        .ingest_events(&b, &page("short"), now("10:10"))
        .unwrap();
    let rows = store.thread_events(&b, &thread, usize::MAX).unwrap();
    assert_eq!(rows.len(), 30);
    assert_eq!(rows[0].event.id.as_str(), "slack:msg:C0123:12");
    // Every control character takes six JSON bytes. The input is fixed at 32 × 64 KiB.
    let receipt = store
        .ingest_events_with_changes(&b, &page(&"\u{1}".repeat(65536)), now("10:11"))
        .unwrap();
    assert_eq!(receipt.response.updated, 32);
    let rows = store.thread_events(&b, &thread, usize::MAX).unwrap();
    assert_eq!(rows.len(), 21);
    assert_eq!(rows.last().unwrap().event.id.as_str(), "slack:msg:C0123:41");
}
