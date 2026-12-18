//! Workstreams: links by exact refs, since you last looked, watches, deferrals that come back,
//! notes, commitments and states, each answer whole and bounded.

use armageddon_proto::local_api::autonomy::Level;
use armageddon_proto::local_api::proposals::{DeferProposal, RestoreProposal, SaveDraft, WatchFor};
use armageddon_proto::local_api::workstreams::{
    AddCommitment, AddNote, AddWatch, GetTimeline, GetWorkstream, ListWorkstreams, MAX_COMMITMENTS,
    MAX_DECISIONS, MAX_LINKS, MAX_NOTES, MAX_SINCE_LOOKED, MAX_WAITING_ON, MAX_WORKSTREAMS,
    MarkLooked, MarkShown, SetWorkstreamState, ShownEvent, TimelineFilter, TimelineItem,
    Workstream, WorkstreamState,
};
use armageddon_proto::local_api::{StateName, WorkstreamId};
use armageddon_proto::{Ref, Timestamp};
use rusqlite::params;
use rusqlite::types::Value as Sql;

use super::super::workstreams::read::{LAST_SEEN, SINCE_LOOKED, UNREAD_COUNT, WAITING_ON, label};
use super::super::workstreams::timeline::{ACTIONS, EVENTS, action_filter, event_filter};
use super::super::workstreams::{
    ACKNOWLEDGE, BY_REF, BY_SUBJECT, DEFERRED_DUE, EXPIRED, LINKED_TO, NEWEST_BY_REF,
    NEWEST_ON_SUBJECT, SHOWN, WATCHING, link,
};
use super::super::{ROW_COLUMNS, now_ns};
use super::autonomy::set;
use super::*;
use crate::effects::{Effect, Ended, Executed};
use crate::store::WATCH_LIFE;

mod create;
mod done;
mod fixes;
mod lines;
mod moves;
mod shown;

fn ts(hm: &str) -> Timestamp {
    Timestamp::from(t(hm))
}

fn day(n: i64, hm: &str) -> jiff::Timestamp {
    t(hm)
        .checked_add(jiff::SignedDuration::from_hours(24 * n))
        .unwrap()
}

fn r(text: &str) -> Ref {
    Ref::try_from(text).unwrap()
}

/// A workstream titled `title` linked to `refs`, made at `now` as `dev.propose` makes one.
pub(super) fn new_ws(
    store: &mut Store,
    title: &str,
    refs: &[&str],
    now: jiff::Timestamp,
) -> WorkstreamId {
    let id = crate::ids::workstream_id(now).unwrap();
    let conn = store.connection();
    conn.execute(
        "INSERT INTO workstreams (id, title, state, created_at, updated_at)
         VALUES (?1, ?2, 'next', ?3, ?3)",
        params![id.as_str(), title, now_ns(now).unwrap()],
    )
    .unwrap();
    let refs: Vec<Ref> = refs.iter().map(|x| r(x)).collect();
    link(conn, &id, &refs, now, &mut Executed::default()).unwrap();
    id
}

/// An event of `kind` at `hm` on `subject`, carrying `refs`, by `actor`.
fn ev(id: &str, kind: &str, hm: &str, subject: &str, refs: &[&str], actor: &str) -> Value {
    json!({"id": id, "kind": kind, "occurred_at": format!("2026-12-15T{hm}:00Z"), "scope": "c",
        "subject": subject, "refs": refs, "text": "words",
        "actor": {"id": actor, "name": actor.to_lowercase()}})
}

/// Ingests `events` from `on` at `now`: what changed.
fn push(store: &mut Store, on: &str, events: Vec<Value>, now: jiff::Timestamp) -> Executed {
    let batch: Vec<PerItem<Event>> = events
        .into_iter()
        .map(|e| serde_json::from_value(e).unwrap())
        .collect();
    let (response, out) = store.ingest_events(&bridge(on), &batch, now).unwrap();
    assert!(response.rejected.is_empty(), "{:?}", response.rejected);
    out
}

fn page(store: &Store, id: &WorkstreamId) -> Workstream {
    store.workstream(&GetWorkstream { id: id.clone() }).unwrap()
}

pub(super) fn shown(page: &Workstream) -> MarkShown {
    MarkShown {
        id: page.head.id.clone(),
        shown: page.since_looked.iter().map(ShownEvent::from).collect(),
    }
}

/// The ids of the events a workstream's timeline shows, newest first.
fn timeline_ids(store: &Store, id: &WorkstreamId) -> Vec<String> {
    let page = store
        .timeline(&GetTimeline {
            id: id.clone(),
            filter: TimelineFilter::All,
            before: None,
            limit: Some(200),
        })
        .unwrap();
    page.items
        .iter()
        .filter_map(|item| match item {
            TimelineItem::Event { event } => Some(event.event.id.to_string()),
            _ => None,
        })
        .collect()
}

fn since_ids(page: &Workstream) -> Vec<String> {
    page.since_looked
        .iter()
        .map(|e| e.event.id.to_string())
        .collect()
}

fn watch_for(subject: &str, kinds: &[&str], by: Option<&str>) -> WatchFor {
    let mut watch = json!({"subject": subject, "kinds": kinds});
    if let Some(by) = by {
        watch["by"] = json!({"id": by, "name": by.to_lowercase()});
    }
    serde_json::from_value(watch).unwrap()
}

fn add_watch(
    store: &mut Store,
    id: &WorkstreamId,
    watch: WatchFor,
    now: jiff::Timestamp,
) -> (Watch, Executed) {
    store
        .add_watch(
            &AddWatch {
                id: id.clone(),
                watch,
            },
            now,
        )
        .unwrap()
}

use armageddon_proto::local_api::proposals::Watch;

/// A watch's end as stored: `(ended, fired_event's id)`.
fn ended(store: &Store, watch: &Watch) -> (Option<String>, Option<String>) {
    store
        .connection()
        .query_row(
            "SELECT w.ended, e.id FROM watches w LEFT JOIN events e ON e.rowid = w.fired_event
             WHERE w.id = ?1",
            [watch.id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap()
}

/// Dana's reply proposed in `ws`, under `key`.
fn reply_in(store: &mut Store, ws: &WorkstreamId, key: &str) -> ProposalId {
    let mut params = dev(&previews()[0], key);
    params.workstream = Target::Existing { id: ws.clone() };
    store
        .propose(&params, &Author::Dev, &Accept, t("11:18"))
        .unwrap()
        .0
        .proposal
}

fn defer_until(store: &mut Store, id: &ProposalId, until: Value, now: jiff::Timestamp) -> Executed {
    let params: DeferProposal = serde_json::from_value(json!({"id": id, "until": until})).unwrap();
    store.defer(&params, now).unwrap().1
}

// ---------------------------------------------------------------------------------------------
// Links.

/// An event joins by its subject, or by a ref it carries, equal to a link; one that only names
/// "PAY-77" in its text or title doesn't.
#[test]
fn an_event_is_linked_by_its_subject_or_a_ref_and_never_by_its_words() {
    let mut store = world();
    let ws = new_ws(
        &mut store,
        "PAY-77 Refund rounding",
        &["jira:issue:PAY-77"],
        t("10:00"),
    );
    push(
        &mut store,
        "jira",
        vec![ev(
            "jira:event:1",
            "ticket.updated",
            "10:01",
            "jira:issue:PAY-77",
            &[],
            "U0DANA",
        )],
        t("10:02"),
    );
    let mut named = ev(
        "slack:msg:C0999:2",
        "message.channel",
        "10:03",
        "slack:msg:C0999:2",
        &[],
        "U0DANA",
    );
    named["text"] = json!("PAY-77 needs looking at: jira:issue:PAY-77");
    named["title"] = json!("PAY-77");
    named["subject_title"] = json!("PAY-77 Refund rounding");
    let out = push(
        &mut store,
        "slack",
        vec![
            ev(
                "slack:msg:C0999:1",
                "message.channel",
                "10:02",
                "slack:msg:C0999:1",
                &["jira:issue:PAY-77"],
                "U0DANA",
            ),
            named,
            // Refs are compared byte for byte (SPEC §6.1).
            ev(
                "slack:msg:C0999:3",
                "message.channel",
                "10:03",
                "slack:msg:C0999:3",
                &["jira:issue:pay-77", "jira:issue:PAY-7"],
                "U0DANA",
            ),
        ],
        t("10:04"),
    );
    assert_eq!(out.workstreams, vec![ws.clone()]);
    assert_eq!(
        timeline_ids(&store, &ws),
        ["slack:msg:C0999:1", "jira:event:1"]
    );
}

/// One event in two workstreams: one by its subject, the other by its ref.
#[test]
fn one_event_joins_every_workstream_it_names() {
    let mut store = world();
    let a = new_ws(&mut store, "A", &["slack:msg:C0999:1"], t("10:00"));
    let b = new_ws(&mut store, "B", &["gitlab:mr:pay/api!123"], t("10:00"));
    let c = new_ws(&mut store, "C", &["gitlab:mr:pay/api!999"], t("10:00"));
    let out = push(
        &mut store,
        "slack",
        vec![ev(
            "slack:msg:C0999:1",
            "message.channel",
            "10:01",
            "slack:msg:C0999:1",
            &["gitlab:mr:pay/api!123"],
            "U0DANA",
        )],
        t("10:02"),
    );
    let mut touched = out.workstreams.clone();
    touched.sort();
    let mut want = vec![a.clone(), b.clone()];
    want.sort();
    assert_eq!(touched, want);
    assert_eq!(timeline_ids(&store, &a), ["slack:msg:C0999:1"]);
    assert_eq!(timeline_ids(&store, &b), ["slack:msg:C0999:1"]);
    assert!(timeline_ids(&store, &c).is_empty());
}

/// An update that comes to carry a linked ref links it; a tombstone stays linked, deleted.
#[test]
fn an_update_links_by_its_new_ref_and_a_deleted_event_stays_linked() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-77", &["jira:issue:PAY-77"], t("10:00"));
    let first = ev(
        "slack:msg:C0999:1",
        "message.channel",
        "10:01",
        "slack:msg:C0999:1",
        &[],
        "U0DANA",
    );
    push(&mut store, "slack", vec![first.clone()], t("10:02"));
    assert!(timeline_ids(&store, &ws).is_empty());
    let mut edited = first;
    edited["refs"] = json!(["jira:issue:PAY-77"]);
    edited["text"] = json!("about jira:issue:PAY-77");
    let out = push(&mut store, "slack", vec![edited], t("10:03"));
    assert_eq!(out.workstreams, vec![ws.clone()]);
    assert_eq!(timeline_ids(&store, &ws), ["slack:msg:C0999:1"]);

    let tombstone = json!({"id": "slack:msg:C0999:1", "kind": "message.channel",
        "occurred_at": "2026-12-15T10:01:00Z", "subject": "slack:msg:C0999:1", "deleted": true});
    push(&mut store, "slack", vec![tombstone], t("10:04"));
    let seen = page(&store, &ws);
    let TimelineItem::Event { event } = &seen.timeline[0] else {
        panic!("{:?}", seen.timeline)
    };
    assert!(event.event.deleted);
    assert_eq!(event.event.id.as_str(), "slack:msg:C0999:1");
}

/// A duplicate changes nothing on a page, so it touches no workstream.
#[test]
fn a_duplicate_touches_nothing() {
    let mut store = world();
    new_ws(&mut store, "PAY-42", &["jira:issue:PAY-42"], t("10:00"));
    let event = ev(
        "slack:msg:C0999:1",
        "message.channel",
        "10:01",
        "slack:msg:C0999:1",
        &["jira:issue:PAY-42"],
        "U0DANA",
    );
    push(&mut store, "slack", vec![event.clone()], t("10:02"));
    let out = push(&mut store, "slack", vec![event], t("10:03"));
    assert!(out.workstreams.is_empty(), "{out:?}");
}

/// A link given after the events finds them: by their subject, and among their refs.
#[test]
fn a_link_given_later_finds_the_events_already_stored() {
    let mut store = world();
    push(
        &mut store,
        "gitlab",
        vec![
            ev(
                "gitlab:event:1",
                "change.approved",
                "09:00",
                "gitlab:mr:pay/api!123",
                &[],
                "1012",
            ),
            ev(
                "gitlab:event:2",
                "pipeline.succeeded",
                "09:05",
                "gitlab:pipeline:pay/api#5531",
                &["gitlab:mr:pay/api!123"],
                "1012",
            ),
            ev(
                "gitlab:event:3",
                "change.approved",
                "09:10",
                "gitlab:mr:pay/api!999",
                &[],
                "1012",
            ),
        ],
        t("09:30"),
    );
    let ws = new_ws(&mut store, "!123", &["gitlab:mr:pay/api!123"], t("10:00"));
    assert_eq!(
        timeline_ids(&store, &ws),
        ["gitlab:event:2", "gitlab:event:1"]
    );
    // Never looked: they're all new to it.
    assert_eq!(
        since_ids(&page(&store, &ws)),
        ["gitlab:event:2", "gitlab:event:1"]
    );
}

/// Each lookup a link, a watch, a page or a wake makes is one index range: no SCAN.
#[test]
fn each_lookup_uses_its_index() {
    let store = world();
    let text = |s: &str| Sql::Text(s.to_owned());
    let int = Sql::Integer;
    let events = EVENTS.replace("{filter}", event_filter(TimelineFilter::Messages));
    let actions = ACTIONS
        .replace("{ROW_COLUMNS}", ROW_COLUMNS)
        .replace("{filter}", action_filter(TimelineFilter::Agents));
    let cases: Vec<(&str, Vec<Sql>)> = vec![
        (
            super::super::workstreams::create::SUBJECT,
            vec![text("jira"), text("jira:issue:PAY-42"), text("jira")],
        ),
        (super::super::workstreams::create::REPLAY, vec![text("key")]),
        (LINKED_TO, vec![text("jira:issue:PAY-42")]),
        (
            BY_SUBJECT,
            vec![text("jira:issue:PAY-42"), text("ws_x"), int(0)],
        ),
        (
            BY_REF,
            vec![text("jira:issue:PAY-42"), text("ws_x"), int(0)],
        ),
        (WATCHING, vec![text("jira:issue:PAY-42"), int(0)]),
        (LAST_SEEN, vec![text("jira:issue:PAY-42")]),
        (SINCE_LOOKED, vec![text("ws_x"), int(20)]),
        (UNREAD_COUNT, vec![text("ws_x")]),
        (
            SHOWN,
            vec![text("ws_x"), text("slack"), text("slack:msg:1"), int(1)],
        ),
        (ACKNOWLEDGE, vec![text("ws_x"), int(1), int(1)]),
        (WAITING_ON, vec![text("ws_x"), int(50)]),
        (&events, vec![text("ws_x"), int(0), int(0), int(11)]),
        (&actions, vec![text("ws_x"), int(0), int(0), int(11)]),
        (DEFERRED_DUE, vec![int(0)]),
        (EXPIRED, vec![int(0)]),
        (NEWEST_ON_SUBJECT, vec![text("jira:issue:PAY-42")]),
        (NEWEST_BY_REF, vec![text("jira:issue:PAY-42")]),
    ];
    for (sql, params) in cases {
        let conn = store.connection();
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let plan: Vec<String> = stmt
            .query_map(rusqlite::params_from_iter(params), |r| r.get(3))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert!(!plan.is_empty());
        if matches!(sql, SINCE_LOOKED | UNREAD_COUNT) {
            assert!(
                plan.iter().any(|s| s.contains("workstream_events_unread")),
                "{sql}: {plan:?}"
            );
            assert!(
                plan.iter().all(|s| !s.contains("TEMP B-TREE")),
                "{sql}: {plan:?}"
            );
        }
        for step in &plan {
            assert!(!step.contains("SCAN"), "{sql}: {plan:?}");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The page.

/// A link as last seen: the newest undeleted event on it gives its bridge, url and the standard
/// fields that aren't lists; its label is the ref's key, or a thread's place, cut to its bound.
#[test]
fn a_link_shows_as_last_seen() {
    let mut store = world();
    let long = format!("jira:issue:{}", "K".repeat(300));
    let ws = new_ws(
        &mut store,
        "PAY-42",
        &[
            "jira:issue:PAY-42",
            "gitlab:mr:pay/api!123",
            "slack:msg:C0123:1734259000.000050",
            "jira:issue:NEVER-1",
            &long,
        ],
        t("10:00"),
    );
    let mut older = ev(
        "jira:event:1",
        "ticket.updated",
        "09:00",
        "jira:issue:PAY-42",
        &[],
        "U0DANA",
    );
    older["fields"] = json!({"status": "To Do"});
    let mut newest = ev(
        "jira:event:2",
        "ticket.updated",
        "09:30",
        "jira:issue:PAY-42",
        &[],
        "U0DANA",
    );
    newest["fields"] = json!({"status": "In Progress", "priority": "High",
        "labels": ["money"], "story_points": 3});
    newest["url"] = json!("https://acme.atlassian.net/browse/PAY-42");
    let mut long_event = ev(
        "jira:event:4",
        "ticket.updated",
        "09:30",
        &long,
        &[],
        "U0DANA",
    );
    long_event["fields"] = json!({"status": "Done"});
    push(
        &mut store,
        "jira",
        vec![older, newest, long_event],
        t("10:01"),
    );
    let mut deleted_later = ev(
        "jira:event:3",
        "ticket.updated",
        "09:45",
        "jira:issue:PAY-42",
        &[],
        "U0DANA",
    );
    deleted_later["fields"] = json!({"status": "Gone"});
    push(&mut store, "jira", vec![deleted_later], t("10:02"));
    push(
        &mut store,
        "jira",
        vec![json!({"id": "jira:event:3", "kind": "ticket.updated",
            "occurred_at": "2026-12-15T09:45:00Z", "subject": "jira:issue:PAY-42", "deleted": true})],
        t("10:03"),
    );
    push(
        &mut store,
        "gitlab",
        vec![ev(
            "gitlab:event:1",
            "change.approved",
            "09:00",
            "gitlab:mr:pay/api!123",
            &[],
            "1012",
        )],
        t("10:01"),
    );
    let mut thread = ev(
        "slack:msg:C0123:1734259000.000050",
        "message.channel",
        "09:00",
        "slack:msg:C0123:1734259000.000050",
        &[],
        "U0DANA",
    );
    thread["location"] = json!({"label": "#team-payments", "ref": "slack:channel:C0123"});
    push(&mut store, "slack", vec![thread], t("10:01"));

    let links = page(&store, &ws).links;
    let shown: Vec<(&str, &str, &str)> = links
        .iter()
        .map(|l| (l.r#ref.as_str(), l.bridge.as_str(), l.label.as_str()))
        .collect();
    let cut = format!("{}…", "K".repeat(199));
    assert_eq!(
        shown,
        [
            ("jira:issue:PAY-42", "jira", "PAY-42"),
            ("gitlab:mr:pay/api!123", "gitlab", "pay/api!123"),
            (
                "slack:msg:C0123:1734259000.000050",
                "slack",
                "#team-payments thread"
            ),
            (long.as_str(), "jira", cut.as_str()),
        ],
        "a link no event has named yet waits"
    );
    assert_eq!(
        serde_json::to_value(&links[0].fields).unwrap(),
        json!({"status": "In Progress", "priority": "High"})
    );
    assert_eq!(
        links[0].url.as_ref().map(|u| u.as_str()),
        Some("https://acme.atlassian.net/browse/PAY-42")
    );
}

/// The label reads only the ref and the place: never the event's words.
#[test]
fn a_label_is_the_refs_key_or_a_threads_place() {
    let event: Event = serde_json::from_value(ev(
        "x:y:1",
        "message.channel",
        "09:00",
        "slack:msg:C1:2",
        &[],
        "U0DANA",
    ))
    .unwrap();
    assert_eq!(label(&r("slack:msg:C1:2"), &event), "C1:2");
    assert_eq!(label(&r("url:https://a.b/c"), &event), "https://a.b/c");
    let mut placed = event.clone();
    placed.location = serde_json::from_value(json!({"label": "#ops\nnow"})).unwrap();
    assert_eq!(label(&r("slack:msg:C1:2"), &placed), "#ops now thread");
    assert_eq!(label(&r("jira:issue:PAY-1"), &placed), "PAY-1");
}

/// Since you last looked: the linked events that came after it, newest first, at its bound
/// with the count past it; one linked later counts as new.
#[test]
fn since_you_last_looked_holds_what_came_after() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &["jira:issue:PAY-42"], t("10:00"));
    push(
        &mut store,
        "slack",
        vec![ev(
            "slack:msg:C0999:0",
            "message.channel",
            "10:01",
            "slack:msg:C0999:0",
            &["jira:issue:PAY-42"],
            "U0DANA",
        )],
        t("10:01"),
    );
    store
        .mark_shown(&shown(&page(&store, &ws)), t("10:30"))
        .unwrap();
    assert_eq!(page(&store, &ws).looked_at, Some(ts("10:30")));
    assert!(page(&store, &ws).since_looked.is_empty());

    let extra = MAX_SINCE_LOOKED + 4;
    let events: Vec<Value> = (1..=extra)
        .map(|n| {
            ev(
                &format!("slack:msg:C0999:{n}"),
                "message.channel",
                &format!("10:{:02}", 30 + n),
                &format!("slack:msg:C0999:{n}"),
                &["jira:issue:PAY-42"],
                "U0DANA",
            )
        })
        .collect();
    push(&mut store, "slack", events, t("11:00"));
    // An old event, already stored, linked after you looked by a link added now.
    push(
        &mut store,
        "gitlab",
        vec![ev(
            "gitlab:event:1",
            "change.approved",
            "08:00",
            "gitlab:mr:pay/api!123",
            &[],
            "1012",
        )],
        t("09:00"),
    );
    link(
        store.connection(),
        &ws,
        &[r("gitlab:mr:pay/api!123")],
        t("11:05"),
        &mut Executed::default(),
    )
    .unwrap();

    let seen = page(&store, &ws);
    assert_eq!(seen.since_looked.len(), MAX_SINCE_LOOKED);
    assert_eq!(seen.since_looked_more, 5);
    assert_eq!(since_ids(&seen)[0], "gitlab:event:1");
    assert_eq!(since_ids(&seen)[1], format!("slack:msg:C0999:{extra}"));
    assert!(seen.since_looked.iter().all(|e| e.event.raw.is_none()));
    assert!(!since_ids(&seen).contains(&"slack:msg:C0999:0".to_owned()));

    store.mark_shown(&shown(&seen), t("11:10")).unwrap();
    let rest = page(&store, &ws);
    assert_eq!(rest.since_looked.len(), 5);
    assert_eq!(rest.since_looked_more, 0);
    assert!(
        since_ids(&rest)
            .iter()
            .all(|id| !since_ids(&seen).contains(id))
    );
    store.mark_shown(&shown(&rest), t("11:10")).unwrap();
    let seen = page(&store, &ws);
    assert!(seen.since_looked.is_empty());
    assert_eq!(seen.since_looked_more, 0);
}

// ---------------------------------------------------------------------------------------------
// Watches.

/// A watch fires once, at the first new event that matches it by subject or ref, of its kinds,
/// by its actor, and not history; nothing more fires it.
#[test]
fn a_watch_fires_once_at_its_first_match() {
    let mut store = world();
    let ws = new_ws(&mut store, "!123", &["gitlab:mr:pay/api!123"], t("08:00"));
    // Already stored, and newer than the watch: a duplicate of it never fires.
    push(
        &mut store,
        "gitlab",
        vec![ev(
            "gitlab:event:0",
            "change.approved",
            "10:05",
            "gitlab:mr:pay/api!123",
            &[],
            "1012",
        )],
        t("10:06"),
    );
    let (watch, out) = add_watch(
        &mut store,
        &ws,
        watch_for("gitlab:mr:pay/api!123", &["change.approved"], Some("1012")),
        t("10:00"),
    );
    assert_eq!(
        out.effects,
        [Effect::WakeAt {
            at: Timestamp::from(t("10:00").checked_add(WATCH_LIFE).unwrap())
        }]
    );
    assert_eq!(page(&store, &ws).waiting_on, vec![watch.clone()]);

    let none = push(
        &mut store,
        "gitlab",
        vec![
            ev(
                "gitlab:event:0",
                "change.approved",
                "10:05",
                "gitlab:mr:pay/api!123",
                &[],
                "1012",
            ),
            // A scan's backfill: older than the newest stored on the change when the watch was
            // made (10:05) and than the watch less its grace (09:00).
            ev(
                "gitlab:event:1",
                "change.approved",
                "08:59",
                "gitlab:mr:pay/api!123",
                &[],
                "1012",
            ),
            ev(
                "gitlab:event:2",
                "change.commented",
                "10:10",
                "gitlab:mr:pay/api!123",
                &[],
                "1012",
            ),
            ev(
                "gitlab:event:3",
                "change.approved",
                "10:11",
                "gitlab:mr:pay/api!123",
                &[],
                "1099",
            ),
            ev(
                "gitlab:event:4",
                "change.approved",
                "10:12",
                "gitlab:mr:pay/api!999",
                &[],
                "1012",
            ),
        ],
        t("10:15"),
    );
    assert!(none.watches.is_empty(), "{none:?}");
    assert_eq!(ended(&store, &watch), (None, None));

    // Through a ref: Sam's approval reported on a pipeline that names the change.
    let fired = push(
        &mut store,
        "gitlab",
        vec![
            ev(
                "gitlab:event:5",
                "change.approved",
                "10:20",
                "gitlab:pipeline:pay/api#1",
                &["gitlab:mr:pay/api!123"],
                "1012",
            ),
            ev(
                "gitlab:event:6",
                "change.approved",
                "10:21",
                "gitlab:mr:pay/api!123",
                &[],
                "1012",
            ),
        ],
        t("10:25"),
    );
    assert_eq!(fired.watches.len(), 1, "{fired:?}");
    assert_eq!(fired.watches[0].watch, watch.id);
    assert_eq!(fired.watches[0].workstream.as_ref(), Some(&ws));
    assert_eq!(
        fired.watches[0].ended,
        Ended::Fired {
            bridge: bridge("gitlab"),
            event: "gitlab:event:5".try_into().unwrap()
        }
    );
    assert_eq!(
        ended(&store, &watch),
        (Some("fired".into()), Some("gitlab:event:5".into()))
    );
    assert!(page(&store, &ws).waiting_on.is_empty());

    let again = push(
        &mut store,
        "gitlab",
        vec![ev(
            "gitlab:event:7",
            "change.approved",
            "10:30",
            "gitlab:mr:pay/api!123",
            &[],
            "1012",
        )],
        t("10:31"),
    );
    assert!(again.watches.is_empty());
    assert_eq!(
        ended(&store, &watch),
        (Some("fired".into()), Some("gitlab:event:5".into()))
    );
    // The database holds it to once.
    let twice = store.connection().execute(
        "UPDATE watches SET ended = 'expired', fired_event = NULL WHERE id = ?1",
        [watch.id.as_str()],
    );
    assert!(twice.unwrap_err().to_string().contains("a watch ends once"));
}

/// The reply the person waits for, sent a minute before they deferred and brought after it,
/// brings the proposal back: its bridge brought it late, or the source's clock runs behind.
#[test]
fn a_reply_sent_just_before_the_defer_and_brought_after_it_brings_it_back() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &["jira:issue:PAY-42"], t("08:00"));
    let id = reply_in(&mut store, &ws, "deferred");
    let thread = "slack:msg:C0123:1734259200.000100";
    defer_until(
        &mut store,
        &id,
        json!({"on": "event", "subject": thread, "kinds": ["message.thread_reply"],
            "by": {"id": "U0DANA", "name": "dana"}}),
        t("11:20"),
    );
    let reply = ev(
        "slack:msg:C0123:1765800000.000200",
        "message.thread_reply",
        "11:19",
        thread,
        &[],
        "U0DANA",
    );
    let out = push(&mut store, "slack", vec![reply], t("11:24"));
    assert_eq!(out.returned, vec![id.clone()]);
    assert_eq!(get(&store, &id).brief.state.name(), StateName::Pending);
}

/// The machine slept through the night: Dana's reply, sent at 02:00, is brought at 11:23, long
/// after the grace. It is newer than anything the store had on the thread when the person
/// deferred, so it brings the proposal back.
#[test]
fn a_reply_brought_after_the_machine_slept_brings_it_back() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &["jira:issue:PAY-42"], t("08:00"));
    let thread = "slack:msg:C0777:1765700000.000100";
    let mut last = ev(
        "slack:msg:C0777:1765700000.000100",
        "message.channel",
        "00:00",
        thread,
        &[],
        "U0SAM",
    );
    last["occurred_at"] = json!("2026-12-14T18:00:00Z");
    push(&mut store, "slack", vec![last], day(-1, "18:01"));
    let id = reply_in(&mut store, &ws, "deferred");
    defer_until(
        &mut store,
        &id,
        json!({"on": "event", "subject": thread, "kinds": ["message.thread_reply"],
            "by": {"id": "U0DANA", "name": "dana"}}),
        t("11:20"),
    );
    let reply = ev(
        "slack:msg:C0777:1765760400.000200",
        "message.thread_reply",
        "02:00",
        thread,
        &[],
        "U0DANA",
    );
    let out = push(&mut store, "slack", vec![reply], t("11:23"));
    assert_eq!(out.returned, vec![id.clone()]);
    assert_eq!(get(&store, &id).brief.state.name(), StateName::Pending);

    // The same when what the store had named the subject only among its refs: a pipeline
    // last evening on the change.
    let change = "gitlab:mr:pay/api!555";
    let mut pipeline = ev(
        "gitlab:pipeline:pay/api#55",
        "pipeline.failed",
        "00:00",
        "gitlab:pipeline:pay/api#55",
        &[change],
        "B02",
    );
    pipeline["occurred_at"] = json!("2026-12-14T18:00:00Z");
    push(&mut store, "gitlab", vec![pipeline], day(-1, "18:01"));
    let (watch, _) = add_watch(
        &mut store,
        &ws,
        watch_for(change, &["change.commented"], None),
        t("11:30"),
    );
    let out = push(
        &mut store,
        "gitlab",
        vec![ev(
            "gitlab:event:55",
            "change.commented",
            "02:00",
            change,
            &[],
            "1012",
        )],
        t("11:33"),
    );
    assert_eq!(out.watches.len(), 1, "{out:?}");
    assert_eq!(out.watches[0].watch, watch.id);
}

/// One source, scopes at different paces: a comment on the change, newer than the pipeline's
/// end, is stored before the watch; the pipeline's end is brought after it, within the hour's
/// grace, and fires it.
#[test]
fn an_event_brought_late_by_a_slower_scope_fires_within_the_grace() {
    let mut store = world();
    let change = "gitlab:mr:pay/api!123";
    let ws = new_ws(&mut store, "!123", &[change], t("08:00"));
    push(
        &mut store,
        "gitlab",
        vec![ev(
            "gitlab:event:1",
            "change.commented",
            "10:30",
            change,
            &[],
            "1012",
        )],
        t("10:31"),
    );
    let (watch, _) = add_watch(
        &mut store,
        &ws,
        watch_for(change, &["pipeline.succeeded"], None),
        t("10:40"),
    );
    let out = push(
        &mut store,
        "gitlab",
        vec![ev(
            "gitlab:pipeline:pay/api#7",
            "pipeline.succeeded",
            "10:20",
            "gitlab:pipeline:pay/api#7",
            &[change],
            "B02",
        )],
        t("10:45"),
    );
    assert_eq!(out.watches.len(), 1, "{out:?}");
    assert_eq!(out.watches[0].watch, watch.id);
}

/// A tombstone is no reply: a deletion on the subject, even one never seen before, fires
/// nothing.
#[test]
fn a_deletion_never_fires_a_watch() {
    let mut store = world();
    let ws = new_ws(&mut store, "!123", &["gitlab:mr:pay/api!123"], t("08:00"));
    let (watch, _) = add_watch(
        &mut store,
        &ws,
        watch_for("gitlab:mr:pay/api!123", &[], None),
        t("10:00"),
    );
    let out = push(
        &mut store,
        "gitlab",
        vec![json!({"id": "gitlab:event:9", "kind": "change.commented",
            "occurred_at": "2026-12-15T10:05:00Z", "subject": "gitlab:mr:pay/api!123",
            "deleted": true})],
        t("10:06"),
    );
    assert!(out.watches.is_empty(), "{out:?}");
    assert_eq!(ended(&store, &watch), (None, None));
}

/// A watch with no event in [`WATCH_LIFE`] ends: through `next_wake` and `wake`, and an event
/// after its expiry, before the wake, doesn't fire it.
#[test]
fn a_watch_expires_through_next_wake_and_wake() {
    let mut store = world();
    let ws = new_ws(&mut store, "!123", &["gitlab:mr:pay/api!123"], t("08:00"));
    let (watch, _) = add_watch(
        &mut store,
        &ws,
        watch_for("gitlab:mr:pay/api!123", &[], None),
        t("10:00"),
    );
    let expiry = t("10:00").checked_add(WATCH_LIFE).unwrap();
    assert_eq!(store.next_wake().unwrap(), Some(Timestamp::from(expiry)));
    let early = store
        .wake(
            expiry
                .checked_sub(jiff::SignedDuration::from_secs(1))
                .unwrap(),
        )
        .unwrap();
    assert!(early.watches.is_empty());
    assert_eq!(ended(&store, &watch), (None, None));

    let late = push(
        &mut store,
        "gitlab",
        vec![ev(
            "gitlab:event:1",
            "change.approved",
            "10:01",
            "gitlab:mr:pay/api!123",
            &[],
            "1012",
        )],
        expiry,
    );
    assert!(late.watches.is_empty());

    let out = store.wake(expiry).unwrap();
    assert_eq!(out.watches.len(), 1);
    assert_eq!(out.watches[0].ended, Ended::Expired);
    assert_eq!(out.workstreams, vec![ws.clone()]);
    assert!(out.returned.is_empty());
    assert_eq!(ended(&store, &watch), (Some("expired".into()), None));
    assert!(page(&store, &ws).waiting_on.is_empty());
    assert_eq!(store.next_wake().unwrap(), None);
    assert!(store.wake(day(30, "10:00")).unwrap().watches.is_empty());
}

// ---------------------------------------------------------------------------------------------
// Deferrals.

/// Deferred until Dana replies: the reply brings it back pending, needing you, at the same
/// revision with its draft, never approved or sent by it, even with its kind at *Auto*.
#[test]
fn a_deferral_until_a_reply_comes_back_when_it_comes() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &["jira:issue:PAY-42"], t("08:00"));
    let id = reply_in(&mut store, &ws, "deferred");
    set(&mut store, "slack", "message.reply", None, Level::Auto).unwrap();
    store
        .save_draft(
            &SaveDraft {
                id: id.clone(),
                base_revision: 1,
                payload: Some(json!({"in": "slack:msg:C0123:1734259200.000100", "text": "Later"})),
            },
            t("11:19"),
        )
        .unwrap();
    let thread = "slack:msg:C0123:1734259200.000100";
    let out = defer_until(
        &mut store,
        &id,
        json!({"on": "event", "subject": thread, "kinds": ["message.thread_reply"],
            "by": {"id": "U0DANA", "name": "dana"}}),
        t("11:20"),
    );
    assert_eq!(
        out.effects,
        [Effect::WakeAt {
            at: Timestamp::from(t("11:20").checked_add(WATCH_LIFE).unwrap())
        }]
    );
    assert_eq!(get(&store, &id).brief.state.name(), StateName::Deferred);
    assert_eq!(
        page(&store, &ws).waiting_on.len(),
        1,
        "it shows under Waiting on"
    );
    let activity = count(&store, "activity");

    let mut reply = ev(
        "slack:msg:C0123:1765800000.000200",
        "message.thread_reply",
        "11:40",
        thread,
        &[],
        "U0DANA",
    );
    reply["location"] = json!({"label": "#team-payments", "ref": "slack:channel:C0123"});
    let out = push(&mut store, "slack", vec![reply], t("11:41"));
    assert_eq!(out.returned, vec![id.clone()]);
    assert_eq!(out.watches.len(), 1);
    assert_eq!(out.watches[0].proposal.as_ref(), Some(&id));
    assert!(out.effects.is_empty(), "never sent by it: {out:?}");
    assert!(out.changed.is_empty());
    let back = get(&store, &id);
    assert_eq!(back.brief.state, ProposalState::Pending);
    assert!(back.brief.needs_you);
    let What::Action(brief) = &back.brief.what else {
        panic!("a suggestion")
    };
    assert_eq!(brief.revision, 1);
    assert_eq!(count(&store, "drafts"), 1);
    assert_eq!(count(&store, "approvals"), 0);
    assert_eq!(count(&store, "actions"), 0);
    assert_eq!(count(&store, "activity"), activity);
    assert!(page(&store, &ws).waiting_on.is_empty());
}

/// A deferral's watch that expires brings it back too: a defer is "not now", never "never".
#[test]
fn a_deferral_whose_watch_expires_comes_back() {
    let mut store = world();
    let id = reply(&mut store, "expires");
    defer_until(
        &mut store,
        &id,
        json!({"on": "event", "subject": "slack:msg:C0123:1734259200.000100"}),
        t("11:20"),
    );
    let expiry = t("11:20").checked_add(WATCH_LIFE).unwrap();
    assert_eq!(store.next_wake().unwrap(), Some(Timestamp::from(expiry)));
    let activity = count(&store, "activity");
    let out = store.wake(expiry).unwrap();
    assert_eq!(out.returned, vec![id.clone()]);
    assert_eq!(out.watches[0].ended, Ended::Expired);
    assert_eq!(out.watches[0].workstream, None);
    assert!(out.effects.is_empty());
    assert_eq!(get(&store, &id).brief.state, ProposalState::Pending);
    assert_eq!(count(&store, "activity"), activity);
}

/// A deferral until a time comes back at its time and not before; both kinds side by side in
/// one wake, the earliest first.
#[test]
fn a_deferral_until_a_time_comes_back_at_it() {
    let mut store = world();
    let early = reply(&mut store, "early");
    let later = reply(&mut store, "later");
    let watched = reply(&mut store, "watched");
    let out = defer_until(
        &mut store,
        &later,
        json!({"on": "time", "at": "2026-12-16T09:00:00Z"}),
        t("11:20"),
    );
    assert_eq!(
        out.effects,
        [Effect::WakeAt {
            at: "2026-12-16T09:00:00Z".parse().unwrap()
        }]
    );
    defer_until(
        &mut store,
        &early,
        json!({"on": "time", "at": "2026-12-15T12:00:00Z"}),
        t("11:20"),
    );
    defer_until(
        &mut store,
        &watched,
        json!({"on": "event", "subject": "slack:msg:C0123:1734259200.000100"}),
        day(-14, "12:00"),
    );
    assert_eq!(store.next_wake().unwrap(), Some(ts("12:00")));

    let before = store.wake(t("11:59")).unwrap();
    assert!(before.returned.is_empty());
    assert_eq!(get(&store, &early).brief.state.name(), StateName::Deferred);

    let both = store.wake(t("12:00")).unwrap();
    assert_eq!(both.returned, [early.clone(), watched.clone()]);
    assert_eq!(get(&store, &early).brief.state, ProposalState::Pending);
    assert_eq!(get(&store, &watched).brief.state, ProposalState::Pending);
    assert_eq!(get(&store, &later).brief.state.name(), StateName::Deferred);
    assert_eq!(
        store.next_wake().unwrap(),
        Some("2026-12-16T09:00:00Z".parse().unwrap())
    );
    assert_eq!(count(&store, "approvals"), 0);
}

/// Undoing a deferral until something happens withdraws its watch, quietly: restore, defer
/// again, dismiss.
#[test]
fn undoing_a_deferral_withdraws_its_watch() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &[], t("08:00"));
    let id = reply_in(&mut store, &ws, "undo");
    let until = json!({"on": "event", "subject": "slack:msg:C0123:1734259200.000100"});
    let live = |store: &Store| -> i64 {
        store
            .connection()
            .query_row(
                "SELECT count(*) FROM watches WHERE ended IS NULL",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    defer_until(&mut store, &id, until.clone(), t("11:20"));
    defer_until(&mut store, &id, until.clone(), t("11:21"));
    assert_eq!(live(&store), 1, "deferring again replaces it");
    store
        .restore(&RestoreProposal { id: id.clone() }, t("11:22"))
        .unwrap();
    assert_eq!(live(&store), 0);
    defer_until(&mut store, &id, until.clone(), t("11:23"));
    defer_until(
        &mut store,
        &id,
        json!({"on": "time", "at": "2026-12-16T09:00:00Z"}),
        t("11:24"),
    );
    assert_eq!(live(&store), 0);
    let withdrawn: i64 = store
        .connection()
        .query_row(
            "SELECT count(*) FROM watches WHERE ended = 'withdrawn'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(withdrawn, 3);
    assert!(page(&store, &ws).waiting_on.is_empty());
    // A reply now brings nothing back.
    let out = push(
        &mut store,
        "slack",
        vec![ev(
            "slack:msg:C0123:9",
            "message.thread_reply",
            "11:40",
            "slack:msg:C0123:1734259200.000100",
            &[],
            "U0DANA",
        )],
        t("11:41"),
    );
    assert!(out.returned.is_empty() && out.watches.is_empty());
}

// ---------------------------------------------------------------------------------------------
// Bounds, states, notes and commitments.

/// Every list of a page at its bound, with the count past it; the list of workstreams too.
#[test]
fn every_list_is_held_to_its_bound() {
    let mut store = world();
    let refs: Vec<String> = (0..=MAX_LINKS)
        .map(|n| format!("jira:issue:K-{n}"))
        .collect();
    let ref_strs: Vec<&str> = refs.iter().map(String::as_str).collect();
    let ws = new_ws(&mut store, "Big", &ref_strs, t("08:00"));
    let events: Vec<Value> = (0..=MAX_LINKS)
        .map(|n| {
            ev(
                &format!("jira:event:{n}"),
                "ticket.updated",
                "09:00",
                &refs[n],
                &[],
                "U0DANA",
            )
        })
        .collect();
    push(&mut store, "jira", events, t("09:01"));
    for n in 0..=MAX_DECISIONS {
        let mut params = dev(&previews()[0], &format!("d{n}"));
        params.workstream = Target::Existing { id: ws.clone() };
        store
            .propose(&params, &Author::Dev, &Accept, t("11:18"))
            .unwrap();
    }
    for n in 0..=MAX_WAITING_ON {
        add_watch(
            &mut store,
            &ws,
            watch_for(&format!("jira:issue:W-{n}"), &[], None),
            t("10:00"),
        );
    }
    for n in 0..=MAX_COMMITMENTS {
        store
            .add_commitment(
                &AddCommitment {
                    workstream: ws.clone(),
                    to: None,
                    text: format!("c{n}"),
                    due: None,
                },
                t("10:00"),
            )
            .unwrap();
    }
    for n in 0..=MAX_NOTES {
        store
            .add_note(
                &AddNote {
                    id: ws.clone(),
                    text: format!("n{n}"),
                },
                t("10:00"),
            )
            .unwrap();
    }
    let seen = page(&store, &ws);
    assert_eq!(seen.links.len(), MAX_LINKS);
    assert_eq!(seen.decisions.len(), MAX_DECISIONS);
    assert_eq!(seen.decisions_more, 1);
    assert_eq!(seen.waiting_on.len(), MAX_WAITING_ON);
    assert_eq!(seen.waiting_on_more, 1);
    assert_eq!(seen.commitments.len(), MAX_COMMITMENTS);
    assert_eq!(seen.commitments_more, 1);
    assert_eq!(seen.notes.len(), MAX_NOTES);
    assert_eq!(seen.notes_more, 1);
    assert_eq!(seen.since_looked.len(), MAX_SINCE_LOOKED);
    assert_eq!(seen.since_looked_more, 1);
    assert!(seen.timeline_more);
    assert_eq!(
        seen.head.needs_you,
        u32::try_from(MAX_DECISIONS + 1).unwrap()
    );

    let conn = store.connection();
    for n in 0..MAX_WORKSTREAMS {
        conn.execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'w', 'doing', 0, ?2)",
            params![format!("ws_01JFW{:021}", n), i64::try_from(n).unwrap()],
        )
        .unwrap();
    }
    let list = store.workstreams(&ListWorkstreams::default()).unwrap();
    assert_eq!(list.workstreams.len(), MAX_WORKSTREAMS);
    assert_eq!(list.more, 1);
    assert_eq!(
        list.workstreams[0].id, ws,
        "the most recently updated first"
    );
}

/// The state is the person's: set to each, and done and archived ones listed only when asked.
#[test]
fn the_state_is_set_by_you_and_done_ones_are_listed_when_asked() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &[], t("08:00"));
    let other = new_ws(&mut store, "PAY-57", &[], t("08:00"));
    for state in [
        WorkstreamState::Doing,
        WorkstreamState::Waiting,
        WorkstreamState::Next,
        WorkstreamState::Archived,
        WorkstreamState::Done,
    ] {
        let head = store
            .set_workstream_state(
                &SetWorkstreamState {
                    id: ws.clone(),
                    state,
                },
                t("09:00"),
            )
            .unwrap();
        assert_eq!(head.state, state);
        assert_eq!(head.updated_at, ts("09:00"));
    }
    let listed = |store: &Store, include_done: bool| -> Vec<WorkstreamId> {
        store
            .workstreams(&ListWorkstreams { include_done })
            .unwrap()
            .workstreams
            .into_iter()
            .map(|h| h.id)
            .collect()
    };
    assert_eq!(listed(&store, false), vec![other.clone()]);
    assert_eq!(listed(&store, true), [ws.clone(), other]);
    let unknown = WorkstreamId::try_from("ws_01JFW0000000000000000PAY99").unwrap();
    let missing = store.set_workstream_state(
        &SetWorkstreamState {
            id: unknown.clone(),
            state: WorkstreamState::Done,
        },
        t("09:00"),
    );
    assert_eq!(refused(missing).code, ApiErrorCode::NotFound);
    assert_eq!(
        refused(store.mark_looked(
            &MarkLooked {
                id: unknown.clone()
            },
            t("09:00")
        ))
        .code,
        ApiErrorCode::NotFound
    );
    assert_eq!(
        refused(store.workstream(&GetWorkstream { id: unknown })).code,
        ApiErrorCode::NotFound
    );
}

/// Notes and commitments: yours, in your words, bounded; a commitment's due is a day, and
/// they're shown due first.
#[test]
fn notes_and_commitments_are_kept_as_given() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &[], t("08:00"));
    let note = store
        .add_note(
            &AddNote {
                id: ws.clone(),
                text: "Half-up, says finance.".into(),
            },
            t("09:00"),
        )
        .unwrap();
    assert_eq!(note.by, Author::You);
    let dana = json!({"id": "U0DANA", "name": "dana", "display_name": "Dana Kim"});
    let commitment = |text: &str, due: Option<&str>| -> AddCommitment {
        serde_json::from_value(json!({"workstream": ws, "to": dana, "text": text, "due": due}))
            .unwrap()
    };
    let later = store
        .add_commitment(&commitment("later", Some("2026-12-18")), t("09:01"))
        .unwrap();
    let undated = store
        .add_commitment(&commitment("undated", None), t("09:02"))
        .unwrap();
    let sooner = store
        .add_commitment(&commitment("!123 merged", Some("2026-12-16")), t("09:03"))
        .unwrap();
    let seen = page(&store, &ws);
    assert_eq!(seen.notes, [note]);
    assert_eq!(seen.commitments, [sooner.clone(), later, undated]);
    assert_eq!(sooner.due.unwrap().to_string(), "2026-12-16");
    assert_eq!(seen.head.updated_at, ts("09:03"));

    let before = dump(&store);
    assert_invalid_at(
        store.add_note(
            &AddNote {
                id: ws.clone(),
                text: "x".repeat(4_001),
            },
            t("09:05"),
        ),
        "text",
    );
    assert_invalid_at(
        store.add_note(
            &AddNote {
                id: ws.clone(),
                text: " ".into(),
            },
            t("09:05"),
        ),
        "text",
    );
    assert_invalid_at(
        store.add_commitment(&commitment(&"x".repeat(501), None), t("09:05")),
        "text",
    );
    let unknown = WorkstreamId::try_from("ws_01JFW0000000000000000PAY99").unwrap();
    assert_eq!(
        refused(store.add_note(
            &AddNote {
                id: unknown.clone(),
                text: "a".into()
            },
            t("09:05")
        ))
        .code,
        ApiErrorCode::NotFound
    );
    let mut lost = commitment("a", None);
    lost.workstream = unknown.clone();
    assert_eq!(
        refused(store.add_commitment(&lost, t("09:05"))).code,
        ApiErrorCode::NotFound
    );
    let watch = store.add_watch(
        &AddWatch {
            id: unknown,
            watch: watch_for("jira:issue:PAY-42", &[], None),
        },
        t("09:05"),
    );
    assert_eq!(refused(watch).code, ApiErrorCode::NotFound);
    assert_eq!(dump(&store), before);
}

// ---------------------------------------------------------------------------------------------
// The timeline.

/// Events and decisions merged newest first, a run of bots' messages one line (a bot's
/// pipeline is its own), a page at a time by its cursor, and each filter.
#[test]
fn the_timeline_merges_pages_and_filters() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-77", &["jira:issue:PAY-77"], t("08:00"));
    let on = |n: u32, kind: &str, hm: &str, actor: Value| -> Value {
        let mut e = ev(
            &format!("slack:msg:C0999:{n}"),
            kind,
            hm,
            &format!("slack:msg:C0999:{n}"),
            &["jira:issue:PAY-77"],
            "x",
        );
        e["actor"] = actor;
        e
    };
    let dana = json!({"id": "U0DANA", "name": "dana"});
    let bot = json!({"id": "B01", "name": "ci", "is_bot": true});
    let me = json!({"id": "U0ME", "name": "zzz", "is_me": true});
    push(
        &mut store,
        "slack",
        vec![
            on(1, "message.channel", "09:00", dana.clone()),
            on(2, "message.channel", "09:10", bot.clone()),
            on(3, "message.channel", "09:11", bot.clone()),
            on(4, "message.channel", "09:12", bot),
            on(
                5,
                "pipeline.succeeded",
                "09:20",
                json!({"id": "B02", "name": "ci", "is_bot": true}),
            ),
            on(6, "message.channel", "09:30", me),
        ],
        t("09:31"),
    );
    // A decision at 09:25: Dana's reply, rejected.
    let id = reply_in(&mut store, &ws, "decided");
    store
        .reject(
            &armageddon_proto::local_api::proposals::RejectProposal {
                id: id.clone(),
                reason: None,
            },
            t("09:25"),
        )
        .unwrap();

    let lines = |page: &[TimelineItem]| -> Vec<String> {
        page.iter()
            .map(|item| match item {
                TimelineItem::Event { event } => event.event.id.to_string(),
                TimelineItem::Action { proposal } => {
                    format!("action {}", proposal.state.name() as u8)
                }
                TimelineItem::Hidden { count, at } => format!("hidden {count} {at}"),
            })
            .collect()
    };
    let get_page = |filter, before, limit| {
        store
            .timeline(&GetTimeline {
                id: ws.clone(),
                filter,
                before,
                limit: Some(limit),
            })
            .unwrap()
    };
    let rejected = format!("action {}", StateName::Rejected as u8);
    let all = get_page(TimelineFilter::All, None, 50);
    assert_eq!(
        lines(&all.items),
        [
            "slack:msg:C0999:6".to_owned(),
            rejected.clone(),
            "slack:msg:C0999:5".to_owned(),
            "hidden 3 2026-12-15T09:12:00Z".to_owned(),
            "slack:msg:C0999:1".to_owned(),
        ]
    );
    assert_eq!(all.next, None);

    // Two lines a page, continued by the cursor, give the same lines.
    let mut paged = Vec::new();
    let mut before = None;
    loop {
        let p = get_page(TimelineFilter::All, before.clone(), 2);
        paged.extend(lines(&p.items));
        match p.next {
            Some(next) => before = Some(next),
            None => break,
        }
    }
    assert_eq!(paged, lines(&all.items));

    let messages = get_page(TimelineFilter::Messages, None, 50);
    assert_eq!(
        lines(&messages.items),
        [
            "slack:msg:C0999:6",
            "hidden 3 2026-12-15T09:12:00Z",
            "slack:msg:C0999:1"
        ]
    );
    assert_eq!(
        lines(&get_page(TimelineFilter::Pipelines, None, 50).items),
        ["slack:msg:C0999:5"]
    );
    assert_eq!(
        lines(&get_page(TimelineFilter::AsYou, None, 50).items),
        ["slack:msg:C0999:6"]
    );
    assert!(get_page(TimelineFilter::Agents, None, 50).items.is_empty());

    assert_invalid_at(
        store.timeline(&GetTimeline {
            id: ws.clone(),
            filter: TimelineFilter::All,
            before: Some("nonsense".try_into().unwrap()),
            limit: None,
        }),
        "before",
    );

    let first = page(&store, &ws);
    assert_eq!(first.timeline.len(), 5);
    assert!(!first.timeline_more);
}

/// A timeline's cursor names a line of that workstream: an event linked to it, or a proposal of
/// it. A line it never had, a line of the other stream, and another workstream's line are
/// refused; a real one pages.
#[test]
fn a_timeline_cursor_names_a_line_of_its_workstream() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-77", &["jira:issue:PAY-77"], t("08:00"));
    let other = new_ws(&mut store, "PAY-78", &["jira:issue:PAY-78"], t("08:00"));
    push(
        &mut store,
        "slack",
        vec![
            ev(
                "slack:msg:C0999:1",
                "message.channel",
                "09:00",
                "slack:msg:C0999:1",
                &["jira:issue:PAY-77"],
                "U0DANA",
            ),
            ev(
                "slack:msg:C0999:2",
                "message.channel",
                "09:10",
                "slack:msg:C0999:2",
                &["jira:issue:PAY-77", "jira:issue:PAY-78"],
                "U0DANA",
            ),
        ],
        t("09:31"),
    );
    let id = reply_in(&mut store, &ws, "decided");
    store
        .reject(
            &armageddon_proto::local_api::proposals::RejectProposal {
                id: id.clone(),
                reason: None,
            },
            t("09:25"),
        )
        .unwrap();
    let (event, occurred): (i64, i64) = store
        .connection()
        .query_row(
            "SELECT event, occurred_at FROM workstream_events WHERE workstream_id = ?1
             ORDER BY occurred_at LIMIT 1",
            [ws.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let (seq, decided): (i64, i64) = store
        .connection()
        .query_row(
            "SELECT seq, state_at FROM proposals WHERE id = ?1",
            [id.as_str()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    let page = |of: &WorkstreamId, before: &str| {
        store.timeline(&GetTimeline {
            id: of.clone(),
            filter: TimelineFilter::All,
            before: Some(before.try_into().unwrap()),
            limit: Some(1),
        })
    };
    let at_event = format!("{occurred}.e.{event}");
    let at_action = format!("{decided}.a.{seq}");
    page(&ws, &at_event).unwrap();
    assert_eq!(page(&ws, &at_action).unwrap().items.len(), 1);
    for bad in [
        format!("{occurred}.e.{}", event + 1000),
        format!("{decided}.a.{}", seq + 1000),
        format!("{decided}.e.{seq}"),
        "0.e.0".to_owned(),
        "-1.a.-1".to_owned(),
    ] {
        assert_invalid_at(page(&ws, &bad), "before");
    }
    // The first event is linked to PAY-77 alone; the action is PAY-77's.
    assert_invalid_at(page(&other, &at_event), "before");
    assert_invalid_at(page(&other, &at_action), "before");
}

/// The timeline of `ws` before `cursor`, at most `limit`: each line's event id, or "action".
fn lines_before(store: &Store, ws: &WorkstreamId, cursor: &str, limit: u32) -> Vec<String> {
    store
        .timeline(&GetTimeline {
            id: ws.clone(),
            filter: TimelineFilter::All,
            before: Some(cursor.try_into().unwrap()),
            limit: Some(limit),
        })
        .unwrap()
        .items
        .into_iter()
        .map(|item| match item {
            TimelineItem::Event { event } => event.event.id.to_string(),
            TimelineItem::Action { .. } => "action".to_owned(),
            TimelineItem::Hidden { .. } => "hidden".to_owned(),
        })
        .collect()
}

/// A decision restored between pages moves its time; the cursor that named it still pages on
/// from where it was given.
#[test]
fn a_timeline_cursor_pages_on_after_its_action_is_restored() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-77", &["jira:issue:PAY-77"], t("08:00"));
    let first = reply_in(&mut store, &ws, "first");
    let second = reply_in(&mut store, &ws, "second");
    for (id, at) in [(&first, "11:20"), (&second, "11:25")] {
        store
            .reject(
                &armageddon_proto::local_api::proposals::RejectProposal {
                    id: id.clone(),
                    reason: None,
                },
                t(at),
            )
            .unwrap();
    }
    let page = store
        .timeline(&GetTimeline {
            id: ws.clone(),
            filter: TimelineFilter::All,
            before: None,
            limit: Some(1),
        })
        .unwrap();
    let next = page.next.unwrap();
    store
        .restore(&RestoreProposal { id: second }, t("11:30"))
        .unwrap();
    assert_eq!(lines_before(&store, &ws, next.as_str(), 10), ["action"]);
}

/// An event whose revision moves its time between pages: the cursor that named it still pages
/// on from where it was given, and the event, now earlier, is on a later page.
#[test]
fn a_timeline_cursor_pages_on_after_its_event_moves() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-77", &["jira:issue:PAY-77"], t("08:00"));
    let one = |hm: &str, text: &str| {
        let mut e = ev(
            "slack:msg:C0999:2",
            "message.channel",
            hm,
            "slack:msg:C0999:2",
            &["jira:issue:PAY-77"],
            "U0DANA",
        );
        e["text"] = text.into();
        e
    };
    push(
        &mut store,
        "slack",
        vec![
            ev(
                "slack:msg:C0999:1",
                "message.channel",
                "09:00",
                "slack:msg:C0999:1",
                &["jira:issue:PAY-77"],
                "U0DANA",
            ),
            one("09:10", "words"),
        ],
        t("09:31"),
    );
    let page = store
        .timeline(&GetTimeline {
            id: ws.clone(),
            filter: TimelineFilter::All,
            before: None,
            limit: Some(1),
        })
        .unwrap();
    let next = page.next.unwrap();
    assert!(next.as_str().contains(".e."));
    push(
        &mut store,
        "slack",
        vec![one("09:05", "words, edited")],
        t("09:40"),
    );
    let moved: i64 = store
        .connection()
        .query_row(
            "SELECT occurred_at FROM workstream_events WHERE workstream_id = ?1
             ORDER BY occurred_at DESC LIMIT 1",
            [ws.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(moved, now_ns(t("09:05")).unwrap());
    assert_eq!(
        lines_before(&store, &ws, next.as_str(), 10),
        ["slack:msg:C0999:2", "slack:msg:C0999:1"]
    );
}
