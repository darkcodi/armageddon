//! One independent database per generated history, including during shrinking.
//! Copy the blank store so the 512 histories share only the cost of migration.

use armageddon_proto::{BridgeId, EventId, EventsResponse};
use proptest::prelude::*;
use serde_json::{Value, json};

use super::{blank, t};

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
        let b = BridgeId::try_from("slack").unwrap();
        let mut store = blank();
        let id = EventId::try_from("slack:msg:C1:1").unwrap();
        prop_assert!(store.event(&b, &id).unwrap().is_none());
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
            let events: Vec<_> = batch.iter()
                .map(|v| serde_json::from_value(v.json()).unwrap())
                .collect();
            let got = store
                .ingest_events(&b, &events, t(&format!("11:{minute:02}")))
                .unwrap().0;
            prop_assert_eq!(got, expected);
        }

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
