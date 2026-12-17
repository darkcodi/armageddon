//! Current stored facts and scripted selections. No model or bridge.
#![allow(clippy::unwrap_used, clippy::panic, clippy::expect_used)]

mod common;
#[path = "commitments/inference.rs"]
mod inference;
use std::borrow::Cow;

use armageddon_agents::playbook::commitments::{
    Candidate, Error, Evidence, MAX_MESSAGES, Prepared, Reply, Source, batch_identity,
    checked_recipient, prepare, prepare_batches,
};
use armageddon_proto::{
    ActionOutcome, ActionStatus, BridgeId, EventKind, OpaqueId, ScopeId, System, TextFormat,
    local_api::{events::FoundEvent, ids::WorkstreamId},
    payloads::MessageReply,
};
use jiff::tz::TimeZone;
use serde_json::{Value, json};

const REG: &[u8] = &[1; 16];
const OLD: &[u8] = &[2; 16];
const AT: &str = "2026-12-15T11:24:00Z";
const ROOT: &str = "slack:msg:C0123:1734259000.000050";
const SENT: &str = "slack:msg:C0123:1734260714.000300";
const SIMPLE: &str = "I'll review PAY-42 by Wednesday.";

fn mask(s: &str) -> Cow<'_, str> {
    if s.contains("SECRET") {
        Cow::Borrowed("***")
    } else {
        Cow::Borrowed(s)
    }
}

fn sent(text: &str) -> FoundEvent {
    serde_json::from_value(json!({
        "bridge":"slack","revision":1,"observed_at":AT,"received_at":AT,"revised_at":AT,
        "event":{"id":SENT,"kind":"message.thread_reply","occurred_at":AT,
            "scope":"channel:C0123","subject":ROOT,"text":text,
            "actor":{"id":"U0ZZZ","name":"zzz","is_me":true},
            "raw":{"hidden":"private raw"},"title":"private heading","fields":{"other":"private field"}}
    })).unwrap()
}

struct Facts {
    bridge: BridgeId,
    account: OpaqueId,
    system: System,
    kinds: Vec<EventKind>,
    watched: Vec<ScopeId>,
    matches: Vec<WorkstreamId>,
}

impl Facts {
    fn new() -> Self {
        Self {
            bridge: "slack".try_into().unwrap(),
            account: "U0ZZZ".try_into().unwrap(),
            system: "slack".try_into().unwrap(),
            kinds: vec![
                "message.mention".try_into().unwrap(),
                "message.thread_reply".try_into().unwrap(),
            ],
            watched: vec!["channel:C0123".try_into().unwrap()],
            matches: vec!["ws_01JFW0000000000000000PAY42".try_into().unwrap()],
        }
    }

    fn source(&self) -> Source<'_> {
        Source {
            bridge: &self.bridge,
            registration: REG,
            system: &self.system,
            account: &self.account,
            enabled: true,
            watched: &self.watched,
            kinds: &self.kinds,
        }
    }

    fn row<'a>(&'a self, message: &'a FoundEvent) -> Evidence<'a> {
        Evidence {
            message,
            registration: REG,
            watched_since: "2025-01-01T00:00:00Z".parse().unwrap(),
            workstreams: &self.matches,
            reply: None,
        }
    }

    fn batch(&self, messages: &[FoundEvent]) -> Result<Prepared, Error> {
        let rows: Vec<_> = messages.iter().map(|m| self.row(m)).collect();
        prepare(&self.source(), &rows, &TimeZone::UTC, mask)
    }
}

fn data(p: &Prepared) -> Value {
    serde_json::from_str(p.prompt().data().unwrap()).unwrap()
}
fn choose(p: Prepared, items: Value) -> Result<Vec<Candidate>, Error> {
    p.finish(&serde_json::to_vec(&json!({"commitments":items})).unwrap())
}
fn one(p: Prepared) -> Candidate {
    let items = data(&p);
    let mut out = choose(p, items).unwrap();
    assert_eq!(out.len(), 1);
    out.pop().unwrap()
}

#[test]
fn pay_42_uses_the_sent_reply_and_dana_not_the_thread_root() {
    let card: Value =
        serde_json::from_str(include_str!("../../../fixtures/cards/reply-dana.json")).unwrap();
    let payload: MessageReply = serde_json::from_value(card["payload"].clone()).unwrap();
    let f = Facts::new();
    let mut message = sent(payload.text.as_str());
    message.event.refs.try_push(payload.r#in.clone()).unwrap();
    let mut target = sent("Can you look at PAY-42?");
    target.event.id = payload.r#in.clone();
    target.event.kind = "message.mention".try_into().unwrap();
    target.event.occurred_at = "2026-12-15T09:21:00Z".parse().unwrap();
    target.event.actor = Some(serde_json::from_value(card["cause"]["by"].clone()).unwrap());
    let outcome: ActionOutcome =
        serde_json::from_value(json!({"idempotency_key":"act_01JFAX3K6Q0W8M9V2B7N4C5D1E",
        "status":"succeeded","at":AT,"receipt":{"ref":SENT}}))
        .unwrap();
    let proof = || Reply {
        bridge: &f.bridge,
        registration: REG,
        account: &f.account,
        workstream: &f.matches[0],
        key: &outcome.idempotency_key,
        payload: &payload,
        outcome: &outcome,
        target: &target,
        target_registration: REG,
    };
    let with = |reply| {
        prepare(
            &f.source(),
            &[Evidence {
                reply,
                ..f.row(&message)
            }],
            &TimeZone::UTC,
            mask,
        )
    };
    assert!(one(with(None).unwrap()).to.is_none());
    let p = with(Some(proof())).unwrap();
    let row = Evidence {
        reply: Some(proof()),
        ..f.row(&message)
    };
    assert_eq!(
        checked_recipient(&f.source(), &row, &TimeZone::UTC, mask),
        target.event.actor
    );
    assert!(with(None).unwrap().batch().digest != p.batch().digest);
    let mut stale = message.clone();
    stale.event.deleted = true;
    assert!(
        checked_recipient(
            &f.source(),
            &Evidence {
                reply: Some(proof()),
                ..f.row(&stale)
            },
            &TimeZone::UTC,
            mask
        )
        .is_none()
    );
    for private in [
        "U0ZZZ",
        "private",
        "U0DANA",
        "Dana",
        ROOT,
        SENT,
        "ws_",
        "Pipeline passed",
    ] {
        assert!(!p.prompt().user().contains(private));
    }
    assert_eq!(data(&p)[0].as_object().unwrap().len(), 3);
    let c = one(p);
    assert_eq!(c.quote, payload.text.as_str());
    assert_eq!(c.date, "by Wednesday end of day");
    assert_eq!(c.local_day.to_string(), "2026-12-15");
    assert_eq!(c.due.to_string(), "2026-12-16");
    assert_eq!(c.to, target.event.actor);
    assert_eq!(c.sender, f.account);
    assert_eq!(c.workstream, f.matches[0]);
    assert_eq!(c.bridge, f.bridge);
    assert_eq!(c.event, message.event.id);
    assert_eq!(c.registration, REG);
    let mut private = target.clone();
    private.event.actor.as_mut().unwrap().display_name = Some("SECRET".into());
    let mut broadcast = payload.clone();
    broadcast.broadcast = true;
    let mut changed = payload.clone();
    changed.text = SIMPLE.try_into().unwrap();
    let mut indirect = outcome.clone();
    indirect.receipt.as_mut().unwrap().r#ref = Some(payload.r#in.clone());
    let mut unknown = outcome.clone();
    unknown.status = ActionStatus::Unknown;
    let mut wrong = payload.clone();
    wrong.r#in = ROOT.try_into().unwrap();
    let key = "act_01JFAX3K6Q0W8M9V2B7N4C5D1F".try_into().unwrap();
    let other = "other".try_into().unwrap();
    for invalid in [
        Reply {
            target: &private,
            ..proof()
        },
        Reply {
            payload: &broadcast,
            ..proof()
        },
        Reply {
            payload: &changed,
            ..proof()
        },
        Reply {
            outcome: &indirect,
            ..proof()
        },
        Reply {
            outcome: &unknown,
            ..proof()
        },
        Reply {
            key: &key,
            ..proof()
        },
        Reply {
            payload: &wrong,
            ..proof()
        },
        Reply {
            target_registration: OLD,
            ..proof()
        },
        Reply {
            bridge: &other,
            ..proof()
        },
        Reply {
            registration: OLD,
            ..proof()
        },
    ] {
        let row = Evidence {
            reply: Some(invalid),
            ..f.row(&message)
        };
        assert!(checked_recipient(&f.source(), &row, &TimeZone::UTC, mask).is_none());
        assert!(matches!(with(row.reply), Err(Error::Empty)));
    }
    let edit = sent(&payload.text.as_str().replace("reviewed", "merged"));
    let c = one(f.batch(&[edit]).unwrap());
    assert!(c.quote.contains("merged"));
    assert!(c.to.is_none());
}

#[test]
fn only_the_confirmed_sender_in_one_active_watched_workstream_is_eligible() {
    let f = Facts::new();
    let m = sent(SIMPLE);
    let source = f.source();
    assert!(matches!(
        prepare(
            &Source {
                enabled: false,
                ..source
            },
            &[f.row(&m)],
            &TimeZone::UTC,
            mask
        ),
        Err(Error::Empty)
    ));
    for row in [
        Evidence {
            workstreams: &[],
            ..f.row(&m)
        },
        Evidence {
            workstreams: &[f.matches[0].clone(), f.matches[0].clone()],
            ..f.row(&m)
        },
        Evidence {
            watched_since: "2026-12-16T00:00:00Z".parse().unwrap(),
            ..f.row(&m)
        },
    ] {
        assert!(matches!(
            prepare(&source, &[row], &TimeZone::UTC, mask),
            Err(Error::Empty)
        ));
    }
    for i in 0..13 {
        let mut m = sent(SIMPLE);
        let e = &mut m.event;
        match i {
            0 => e.actor = None,
            1 => e.actor.as_mut().unwrap().is_me = false,
            2 => e.actor.as_mut().unwrap().is_bot = true,
            3 => e.actor.as_mut().unwrap().id = "U0SAM".try_into().unwrap(),
            4 => e.kind = "message.channel".try_into().unwrap(),
            5 => e.scope = Some("other".try_into().unwrap()),
            6 => e.scope = None,
            7 => e.deleted = true,
            8 => e.truncated = true,
            9 => e.text_format = Some(TextFormat::Markdown),
            10 => e.request_id = Some("req_01JFAX3K6Q0W8M9V2B7N4C5D1E".try_into().unwrap()),
            11 => e.subject = "jira:issue:PAY-42".try_into().unwrap(),
            _ => m.revision = 0,
        }
        assert!(matches!(f.batch(&[m]), Err(Error::Empty)), "{i}");
    }
}

#[test]
fn a_changed_registration_or_repeated_event_invalidates_the_batch() {
    let f = Facts::new();
    let m = sent(SIMPLE);
    let row = Evidence {
        registration: OLD,
        ..f.row(&m)
    };
    assert!(matches!(
        prepare(&f.source(), &[row], &TimeZone::UTC, mask),
        Err(Error::Source)
    ));
    let mut m2 = m.clone();
    m2.revision = 2;
    assert!(matches!(
        f.batch(&[m.clone(), m2.clone()]),
        Err(Error::Source)
    ));
    m2.bridge = "other".try_into().unwrap();
    assert!(matches!(f.batch(&[m, m2]), Err(Error::Source)));
}

#[test]
fn jira_comment_uses_its_own_account_and_never_the_assignee() {
    let f = Facts {
        bridge: "jira".try_into().unwrap(),
        system: "jira".try_into().unwrap(),
        account: "557058:zed".try_into().unwrap(),
        watched: vec!["pay".try_into().unwrap()],
        kinds: vec![
            "ticket.commented".try_into().unwrap(),
            "ticket.assigned".try_into().unwrap(),
        ],
        ..Facts::new()
    };
    let mut m = sent("I will review 🦀 tomorrow.");
    m.bridge = f.bridge.clone();
    m.event.id = "jira:comment:PAY-42:10288".try_into().unwrap();
    m.event.kind = f.kinds[0].clone();
    m.event.actor.as_mut().unwrap().id = f.account.clone();
    m.event.subject = "jira:issue:PAY-42".try_into().unwrap();
    m.event.scope = Some(f.watched[0].clone());
    let c = one(f.batch(&[m.clone()]).unwrap());
    assert!(c.to.is_none());
    assert_eq!(c.date, "tomorrow");
    m.event.kind = f.kinds[1].clone();
    assert!(matches!(f.batch(&[m]), Err(Error::Empty)));
}

#[test]
fn the_whole_message_must_support_one_unqualified_promise() {
    let f = Facts::new();
    for text in [
        "If CI passes, I'll review by Wednesday.",
        "If CI passes. I'll review by Wednesday.",
        "Get approval and I'll review by Wednesday if possible.",
        "I will review by Wednesday unless delayed.",
        "I will try to review by Wednesday.",
        "I will only review with approval by Wednesday.",
        "I will review Monday-Friday by Wednesday.",
        "I will review on 2026-12-17 by Wednesday.",
        "I will review by Wednesday if CI passes.",
        "I will review by Wednesday end of day if ready.",
        "It depends on approval and I'll review by Wednesday.",
        "I will review if-needed by Wednesday.",
        "I will not review by Wednesday.",
        "I’ll review by Wednesday or Thursday.",
        "I'll review Thursday by Wednesday.",
        "I'll review by Tuesday.",
        "I'll review by next Wednesday.",
        "I'll review by release.",
        "I'll review by 2026-12-14.",
        "I'll review by 2027-02-29.",
        "I'll review by Wednesday. I will merge tomorrow.",
        "I'll review by Wednesday. Maybe.",
        "They wrote. I'll review by Wednesday.",
        "“I'll review by Wednesday.”",
        "> I'll review by Wednesday.",
        "I'll review by Wednesday?",
        "I'll review \u{202e} by Wednesday.",
        "I'll review\nby Wednesday.",
        "I'll review SECRET by Wednesday.",
        "She'll review by Wednesday.",
        "I'll review.",
    ] {
        assert!(
            matches!(f.batch(&[sent(text)]), Err(Error::Empty)),
            "{text}"
        );
    }
}

#[test]
fn use_the_occurrence_day_across_midnight_dst_and_year_boundaries() {
    let f = Facts::new();
    let eastern = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
    for (at, phrase, expected) in [
        ("2026-03-08T04:50:00Z", "tomorrow", "2026-03-08"),
        ("2026-11-01T04:10:00Z", "by tomorrow", "2026-11-02"),
        ("2026-12-16T02:00:00Z", "by Wednesday", "2026-12-16"),
        ("2026-12-16T02:00:00Z", "today", "2026-12-15"),
        ("2026-01-01T03:59:59Z", "tomorrow", "2026-01-01"),
        ("2026-12-15T10:00:00Z", "by 2028-02-29", "2028-02-29"),
    ] {
        let mut m = sent(&format!("I’ll review café {phrase}."));
        m.event.occurred_at = at.parse().unwrap();
        let c = one(prepare(&f.source(), &[f.row(&m)], &eastern, mask).unwrap());
        assert_eq!(c.date, phrase);
        assert_eq!(c.due.to_string(), expected);
    }
}

#[test]
fn an_edit_on_a_different_or_unknown_day_cannot_move_the_deadline() {
    let mut m = sent("I'll merge tomorrow.");
    m.revision = 2;
    let f = Facts::new();
    for edit in [
        None,
        Some("2026-12-16T00:01:00Z"),
        Some("2026-12-15T00:00:00Z"),
    ] {
        m.event.edited_at = edit.map(|s| s.parse().unwrap());
        assert!(matches!(f.batch(&[m.clone()]), Err(Error::Empty)));
    }
    m.event.edited_at = Some("2026-12-15T11:25:00Z".parse().unwrap());
    assert_eq!(one(f.batch(&[m]).unwrap()).revision, 2);
}

fn burst(count: usize, s: &str) -> Vec<FoundEvent> {
    (0..count)
        .map(|i| {
            let mut m = sent(s);
            m.event.id = format!("slack:msg:C0123:{i}").try_into().unwrap();
            m
        })
        .collect()
}

#[test]
fn never_truncate_a_quote_or_prepare_an_oversized_batch() {
    let f = Facts::new();
    let text = format!("I'll review {} tomorrow.", "🦀".repeat(478));
    assert_eq!(text.chars().count(), 500);
    assert_eq!(one(f.batch(&[sent(&text)]).unwrap()).quote, text);
    assert!(matches!(
        f.batch(&[sent(&text.replace("review", "reviews"))]),
        Err(Error::Empty)
    ));
    assert!(matches!(
        f.batch(&burst(MAX_MESSAGES, &text)),
        Err(Error::Limit)
    ));
    assert!(matches!(
        f.batch(&burst(MAX_MESSAGES + 1, SIMPLE)),
        Err(Error::Limit)
    ));
    let p = f.batch(&burst(MAX_MESSAGES, SIMPLE)).unwrap();
    let items = data(&p);
    assert_eq!(choose(p, items).unwrap().len(), MAX_MESSAGES);
    let p = f.batch(&[sent(SIMPLE)]).unwrap();
    assert!(matches!(p.finish(&vec![b' '; 40000]), Err(Error::Limit)));
}

#[test]
fn selections_are_exact_even_across_unicode_and_cannot_be_replayed() {
    let f = Facts::new();
    let mut rows = burst(3, SIMPLE);
    rows[1].event.text = sent("I’ll review café 🦀 by Wednesday.").event.text;
    rows[2].event.text = sent("I’ll review SECRET by Wednesday.").event.text;
    let batch = || f.batch(&rows).unwrap();
    let p = batch();
    assert!(!p.prompt().user().contains("SECRET"));
    assert_eq!(data(&p).as_array().unwrap().len(), 2);
    let old = data(&p);
    let p2 = batch();
    assert_ne!(p.prompt().nonce(), p2.prompt().nonce());
    assert!(matches!(choose(p2, old.clone()), Err(Error::Answer)));
    let chosen = choose(p, json!([old[1], old[0]])).unwrap();
    assert_eq!(chosen[0].event, rows[0].event.id);
    assert_eq!(chosen[1].quote, "I’ll review café 🦀 by Wednesday.");
    assert!(choose(batch(), json!([])).unwrap().is_empty());
    for i in 0..7 {
        let p = batch();
        let all = data(&p);
        let mut pick = all[1].clone();
        match i {
            0 => pick["handle"] = all[0]["handle"].clone(),
            1 => pick["quote"] = json!("I’ll review cafe\u{301} 🦀 by Wednesday."),
            2 => pick["date"] = json!("Wednesday"),
            3 => pick["quote"] = json!("review café 🦀 by Wednesday"),
            4 => pick["to"] = json!("Dana"),
            5 => pick["due"] = json!("2026-12-16"),
            _ => pick = all[0].clone(),
        }
        let items = if i == 0 {
            json!([pick])
        } else {
            json!([all[0], pick])
        };
        assert!(matches!(choose(p, items), Err(Error::Answer)), "{i}");
    }
}

#[test]
fn no_positional_records_duplicate_fields_or_partial_json() {
    let f = Facts::new();
    let batch = || f.batch(&[sent(SIMPLE)]).unwrap();
    for bad in [
        r#"[[]]"#,
        r#"{"commitments":[],"commitments":[]}"#,
        r#"{"commitments":[],"extra":1}"#,
        r#"{"commitments":null}"#,
        r#"{"commitments":[]"#,
        r#"{"commitments":[]}{}"#,
    ] {
        assert!(matches!(batch().finish(bad.as_bytes()), Err(Error::Answer)));
    }
    let p = batch();
    let q = &data(&p)[0];
    let positional = json!([[q["handle"], q["quote"], q["date"]]]);
    assert!(matches!(choose(p, positional), Err(Error::Answer)));
    let p = batch();
    let answer = json!({"commitments":data(&p)})
        .to_string()
        .replace("\"quote\":", "\"quote\":\"other\",\"quote\":");
    assert!(matches!(p.finish(answer.as_bytes()), Err(Error::Answer)));
}

#[test]
fn the_model_cannot_shorten_or_reassign_the_pay_42_promise() {
    let card: Value =
        serde_json::from_str(include_str!("../../../fixtures/cards/reply-dana.json")).unwrap();
    let f = Facts::new();
    let p = f
        .batch(&[sent(card["payload"]["text"].as_str().unwrap())])
        .unwrap();
    let mut items = data(&p);
    items[0]["quote"] = json!("I'll have it reviewed by Wednesday end of day.");
    assert!(matches!(choose(p, items), Err(Error::Answer)));
}

#[test]
fn split_on_encoded_bytes_keep_neighbors_and_recheck_only_the_ordered_members() {
    let f = Facts::new();
    let text = format!("I'll review {} tomorrow.", "🦀".repeat(478));
    let mut messages = burst(MAX_MESSAGES, &text);
    messages[2].event.text = sent(&text.replace("review", "reviews")).event.text;
    messages[14].event.text = sent("I'll review SECRET tomorrow.").event.text;
    let expected: Vec<_> = messages
        .iter()
        .enumerate()
        .filter(|(i, _)| !matches!(i, 2 | 14))
        .map(|(_, m)| (m.event.id.clone(), m.revision))
        .collect();
    let rows: Vec<_> = messages.iter().map(|m| f.row(m)).collect();
    let batches = prepare_batches(&f.source(), &rows, &TimeZone::UTC, mask).unwrap();
    assert_eq!(batches.len(), 2);
    assert_eq!(
        batches
            .iter()
            .flat_map(|b| b.batch().members.iter().cloned())
            .collect::<Vec<_>>(),
        expected
    );
    for p in batches {
        assert!(p.prompt().data().unwrap().len() <= 32 * 1024);
        let selected: Vec<_> = p
            .batch()
            .members
            .iter()
            .map(|(id, _)| f.row(messages.iter().find(|m| &m.event.id == id).unwrap()))
            .collect();
        let id = batch_identity(&f.source(), &selected, &TimeZone::UTC, mask).unwrap();
        assert!(p.batch() == &id);
        let again = prepare(&f.source(), &selected, &TimeZone::UTC, mask).unwrap();
        assert!(again.batch() == &id);
        assert_ne!(again.prompt().nonce(), p.prompt().nonce());
        assert_ne!(data(&p)[0]["handle"], data(&again)[0]["handle"]);
        let answer = data(&p);
        assert_eq!(choose(p, answer).unwrap().len(), selected.len());
    }
    let mut bad = rows;
    bad[MAX_MESSAGES - 1] = f.row(&messages[0]);
    assert!(matches!(
        prepare_batches(&f.source(), &bad, &TimeZone::UTC, mask),
        Err(Error::Source)
    ));
}

#[test]
fn identity_binds_words_order_registration_and_calendar_even_without_a_revision_change() {
    let f = Facts::new();
    let mut events = burst(2, SIMPLE);
    let id = |events: &[FoundEvent]| {
        let rows: Vec<_> = events.iter().map(|e| f.row(e)).collect();
        batch_identity(&f.source(), &rows, &TimeZone::UTC, mask)
    };
    let first = id(&events).unwrap();
    events.reverse();
    assert_ne!(id(&events).unwrap().digest, first.digest);
    events.reverse();
    let old: Vec<_> = events
        .iter()
        .map(|m| Evidence {
            registration: OLD,
            ..f.row(m)
        })
        .collect();
    let other = Source {
        registration: OLD,
        ..f.source()
    };
    assert_ne!(
        batch_identity(&other, &old, &TimeZone::UTC, mask)
            .unwrap()
            .digest,
        first.digest
    );
    let zone = TimeZone::posix("EST5").unwrap();
    let rows = [f.row(&events[0]), f.row(&events[1])];
    assert_ne!(
        batch_identity(&f.source(), &rows, &zone, mask)
            .unwrap()
            .digest,
        first.digest
    );
    events[0].event.text = sent("I'll merge PAY-42 by Wednesday.").event.text;
    assert_ne!(id(&events).unwrap().digest, first.digest);
    events[0].event.text = sent("I'll review SECRET tomorrow.").event.text;
    assert!(id(&events).is_err());
    events[1].event.deleted = true;
    assert!(
        prepare_batches(
            &f.source(),
            &[f.row(&events[0]), f.row(&events[1])],
            &TimeZone::UTC,
            mask
        )
        .unwrap()
        .is_empty()
    );
}
