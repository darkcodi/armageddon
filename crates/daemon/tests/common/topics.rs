//! A client's view of a topic: its snapshot, then each push applied in order, which after
//! each change must equal a fresh snapshot of the same `seq`.

#![allow(dead_code)]

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::api::{Client, Harness};

/// A topic's state as a client keeps it: rows (or workstreams) by id, and the rest.
#[derive(Debug, PartialEq)]
pub struct Model {
    pub items: BTreeMap<String, Value>,
    pub rest: Value,
}

impl Model {
    pub fn of(topic: &str, snapshot: &Value) -> Self {
        let (list, id) = match topic {
            "inbox" => ("rows", "id"),
            "workstreams" => ("workstreams", "id"),
            "activity" => ("items", "id"),
            "pins" => ("pins", "id"),
            other => panic!("{other}"),
        };
        let items = snapshot
            .get(list)
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|i| (i[id].as_str().unwrap().to_owned(), i.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let mut rest = snapshot.clone();
        rest.as_object_mut().unwrap().remove(list);
        // `more` and Activity's `next` aren't pushed: the snapshot alone carries them.
        rest.as_object_mut().unwrap().remove("more");
        rest.as_object_mut().unwrap().remove("next");
        Self { items, rest }
    }

    pub fn apply(&mut self, push: &Value) {
        let data = &push["data"];
        if push["topic"] == "activity" {
            // An item new, or whose state changed: replace the one with its id, or add it.
            self.items
                .insert(data["id"].as_str().unwrap().to_owned(), data.clone());
            return;
        }
        match (
            push["topic"].as_str().unwrap(),
            data["change"].as_str().unwrap(),
        ) {
            ("inbox", "row") => {
                let row = &data["row"];
                self.items
                    .insert(row["id"].as_str().unwrap().to_owned(), row.clone());
            }
            ("inbox", "removed") => {
                self.items.remove(data["row"]["id"].as_str().unwrap());
            }
            ("inbox", "summary") => self.rest = data["summary"].clone(),
            ("workstreams", "changed") => {
                let head = &data["workstream"];
                self.items
                    .insert(head["id"].as_str().unwrap().to_owned(), head.clone());
            }
            ("workstreams", "removed") => {
                self.items.remove(data["id"].as_str().unwrap());
            }
            ("workstreams", "done") => self.rest["done"] = data["done"].clone(),
            ("pins", "changed") => {
                let pin = &data["pin"];
                self.items
                    .insert(pin["id"].as_str().unwrap().to_owned(), pin.clone());
            }
            ("pins", "removed") => {
                self.items.remove(data["id"].as_str().unwrap());
            }
            other => panic!("{other:?}"),
        }
    }
}

/// A subscriber to `inbox`, `workstreams`, `activity` or `pins` that keeps the topic's state from its snapshot and
/// pushes.
pub struct Sub {
    pub topic: &'static str,
    pub c: Client,
    pub seq: u64,
    pub model: Model,
}

impl Sub {
    pub async fn new(h: &Harness, topic: &'static str) -> Self {
        let mut c = h.client("armctl").await;
        let subscribed = c.ok("subscribe", json!({"topic": topic})).await;
        Self {
            topic,
            seq: subscribed["seq"].as_u64().unwrap(),
            model: Model::of(topic, &subscribed["snapshot"]),
            c,
        }
    }

    /// Reads and applies the next push.
    pub async fn next(&mut self) -> Value {
        let push = self.c.push().await;
        assert_eq!(push["topic"], self.topic, "{push}");
        assert_eq!(push["seq"].as_u64().unwrap(), self.seq + 1, "a gap: {push}");
        self.seq += 1;
        self.model.apply(&push);
        push
    }

    /// Reads and applies the pushes up to `seq`; how many.
    pub async fn catch_up(&mut self, seq: u64) -> Vec<Value> {
        let mut pushes = Vec::new();
        while self.seq < seq {
            let push = self.c.push().await;
            assert_eq!(push["topic"], self.topic, "{push}");
            assert_eq!(push["seq"].as_u64().unwrap(), self.seq + 1, "a gap: {push}");
            self.seq += 1;
            self.model.apply(&push);
            pushes.push(push);
        }
        pushes
    }

    /// Takes a fresh snapshot, reads up to its `seq`, and checks the two agree: the pushes read.
    pub async fn check(&mut self, h: &Harness, what: &str) -> Vec<Value> {
        let (seq, fresh) = fresh(h, self.topic).await;
        let pushes = self.catch_up(seq).await;
        assert_eq!(self.model, fresh, "{} after {what}", self.topic);
        pushes
    }
}

/// A new subscriber's `seq` and state.
pub async fn fresh(h: &Harness, topic: &str) -> (u64, Model) {
    let mut c = h.client("armctl").await;
    let subscribed = c.ok("subscribe", json!({"topic": topic})).await;
    (
        subscribed["seq"].as_u64().unwrap(),
        Model::of(topic, &subscribed["snapshot"]),
    )
}
