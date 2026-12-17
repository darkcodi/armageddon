//! A mark names only what the reader displayed, even across a delayed refresh.

use super::*;
use crate::store::proposals::tests::wire_migration::UNDO_V26;
use armageddon_proto::local_api::bounds::MAX_WORKSTREAM_BYTES;

const THREAD: &str = "slack:msg:C0777:0";

fn message(n: usize) -> Value {
    ev(
        &format!("slack:msg:C0777:{n}"),
        "message.channel",
        "10:00",
        THREAD,
        &[],
        "dana",
    )
}

#[test]
fn a_late_mark_leaves_new_arrivals_even_when_the_head_never_changed() {
    let mut store = world();
    let ws = new_ws(&mut store, "Thread", &[THREAD], t("10:00"));
    push(
        &mut store,
        "slack",
        vec![message(1), message(2)],
        t("10:00"),
    );
    let old = page(&store, &ws);
    assert_eq!(old.since_looked.len(), 2);
    let mut displayed = shown(&old);
    displayed.shown.truncate(1);
    // A viewer can miss both pushes. A local write can also finish first.
    push(&mut store, "slack", vec![message(3)], t("10:00"));
    push(&mut store, "slack", vec![message(4)], t("09:59"));
    store
        .add_note(
            &AddNote {
                id: ws.clone(),
                text: "Keep the rest".into(),
            },
            t("09:59"),
        )
        .unwrap();
    assert_eq!(page(&store, &ws).head, old.head);
    let before = timeline_ids(&store, &ws);
    store.mark_shown(&displayed, t("10:01")).unwrap();
    let next = page(&store, &ws);
    assert_eq!(
        since_ids(&next),
        [
            "slack:msg:C0777:3",
            "slack:msg:C0777:1",
            "slack:msg:C0777:4"
        ]
    );
    assert_eq!(next.notes[0].text, "Keep the rest");
    assert_eq!(next.head, old.head);
    assert_eq!(timeline_ids(&store, &ws), before);

    // Linking an old record after that mark still counts as a new arrival.
    let mut earlier = message(5);
    earlier["subject"] = json!("slack:msg:C0888:0");
    push(&mut store, "slack", vec![earlier], t("09:00"));
    link(
        store.connection(),
        &ws,
        &[r("slack:msg:C0888:0")],
        t("09:01"),
        &mut Executed::default(),
    )
    .unwrap();
    store.mark_shown(&shown(&next), t("09:02")).unwrap();
    let after = page(&store, &ws);
    assert_eq!(since_ids(&after), ["slack:msg:C0777:5"]);
    assert_eq!(after.looked_at, Some(ts("10:01")));
}

#[test]
fn overlapping_viewers_only_acknowledge_their_rows_on_the_selected_workstream() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("views.db");
    let mut first = Store::open(&path).unwrap();
    populate(&mut first);
    let ws = new_ws(&mut first, "One", &[THREAD], t("10:00"));
    let other = new_ws(&mut first, "Two", &[THREAD], t("10:00"));
    push(
        &mut first,
        "slack",
        vec![message(1), message(2)],
        t("10:00"),
    );
    let mut second = Store::open(&path).unwrap();
    let early = shown(&page(&first, &ws));
    push(&mut first, "slack", vec![message(3)], t("10:01"));
    let mut late = shown(&page(&second, &ws));
    late.shown.truncate(2);
    second.mark_shown(&late, t("10:02")).unwrap();
    assert_eq!(since_ids(&page(&first, &ws)), ["slack:msg:C0777:1"]);
    first.mark_shown(&early, t("10:03")).unwrap();
    let before = dump(&first);
    second.mark_shown(&late, t("10:04")).unwrap();
    assert_eq!(dump(&second), before);
    assert!(page(&second, &ws).since_looked.is_empty());
    assert_eq!(page(&second, &other).since_looked.len(), 3);
}

#[test]
fn stale_edits_tombstones_and_unlinked_rows_refuse_the_entire_mark() {
    let mut store = world();
    let ws = new_ws(&mut store, "Thread", &[THREAD], t("10:00"));
    push(
        &mut store,
        "slack",
        vec![message(1), message(2)],
        t("10:00"),
    );
    let old = shown(&page(&store, &ws));
    let mut edited = message(1);
    edited["text"] = json!("changed");
    push(&mut store, "slack", vec![edited], t("10:00"));
    let after_edit = shown(&page(&store, &ws));
    let mut deleted = message(1);
    deleted["deleted"] = json!(true);
    push(&mut store, "slack", vec![deleted], t("09:59"));
    let current = shown(&page(&store, &ws));
    assert_eq!(current.shown[1].revision, 3);
    let mut unlinked = current.clone();
    unlinked.shown[1].id = r(super::super::results::DANA);
    unlinked.shown[1].revision = 1;
    let mut wrong_bridge = current.clone();
    wrong_bridge.shown[1].bridge = bridge("jira");
    let before = dump(&store);
    for mark in [old, after_edit, unlinked, wrong_bridge] {
        assert_eq!(
            refused(store.mark_shown(&mark, t("10:01"))).code,
            ApiErrorCode::Conflict
        );
        assert_eq!(dump(&store), before);
    }
    let mut bad = current.clone();
    bad.shown.clear();
    assert_eq!(
        refused(store.mark_shown(&bad, t("10:01"))).code,
        ApiErrorCode::InvalidParams
    );
    bad = current.clone();
    bad.id = crate::ids::workstream_id(t("10:01")).unwrap();
    assert_eq!(
        refused(store.mark_shown(&bad, t("10:01"))).code,
        ApiErrorCode::NotFound
    );
    assert_eq!(
        refused(store.mark_looked(&MarkLooked { id: ws.clone() }, t("10:01"))).code,
        ApiErrorCode::Unavailable
    );
    assert_eq!(dump(&store), before);

    store
        .connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_look BEFORE UPDATE OF looked_at
        ON workstreams BEGIN SELECT RAISE(ABORT, 'display time'); END;",
        )
        .unwrap();
    assert!(matches!(
        store.mark_shown(&current, t("10:01")),
        Err(CallError::Store(_))
    ));
    assert_eq!(dump(&store), before);
    store
        .connection()
        .execute_batch("DROP TRIGGER fail_look")
        .unwrap();
    store.mark_shown(&current, t("10:01")).unwrap();
    let mut edited = message(2);
    edited["text"] = json!("same link after acknowledgment");
    push(&mut store, "slack", vec![edited], t("10:02"));
    assert!(page(&store, &ws).since_looked.is_empty());
}

#[test]
fn byte_shedding_leaves_the_omitted_arrivals_for_the_next_read() {
    let mut store = world();
    let ws = new_ws(&mut store, "Thread", &[THREAD], t("10:00"));
    // Each event is just over 2 MiB, well within a single bridge push.
    for n in 1..=7 {
        let mut event = message(n);
        let fields: serde_json::Map<String, Value> = (0..6)
            .map(|k| (format!("k{k}"), json!(vec!["x".repeat(4000); 90])))
            .collect();
        event["fields"] = Value::Object(fields);
        push(&mut store, "slack", vec![event], t("10:00"));
    }
    let first = page(&store, &ws);
    assert!(serde_json::to_vec(&first).unwrap().len() <= MAX_WORKSTREAM_BYTES);
    assert!(first.since_looked_more > 0 && !first.since_looked.is_empty());
    store.mark_shown(&shown(&first), t("10:01")).unwrap();
    let rest = page(&store, &ws);
    assert_eq!(rest.since_looked.len(), first.since_looked_more as usize);
    assert_eq!(rest.since_looked_more, 0);
    let all = [since_ids(&first), since_ids(&rest)].concat();
    assert_eq!(
        all,
        (1..=7)
            .rev()
            .map(|n| format!("slack:msg:C0777:{n}"))
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_v25_display_time_cannot_prove_which_links_were_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v25.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    let ws = new_ws(&mut store, "Thread", &[THREAD], t("09:00"));
    for (n, time) in [(1, "09:59"), (2, "10:00"), (3, "10:01")] {
        push(&mut store, "slack", vec![message(n)], t(time));
    }
    let timeline = timeline_ids(&store, &ws);
    store.connection().execute_batch(UNDO_V26).unwrap();
    store
        .connection()
        .execute(
            "UPDATE workstreams SET looked_at=?1",
            [now_ns(t("10:00")).unwrap()],
        )
        .unwrap();
    drop(store);

    let mut store = Store::open(&path).unwrap();
    let read = page(&store, &ws);
    assert_eq!(read.looked_at, Some(ts("10:00")));
    assert_eq!(since_ids(&read), timeline);
    store.mark_shown(&shown(&read), t("10:02")).unwrap();
    drop(store);
    let store = Store::open(&path).unwrap();
    let after = page(&store, &ws);
    assert!(after.since_looked.is_empty());
    assert_eq!(after.looked_at, Some(ts("10:02")));
    assert_eq!(timeline_ids(&store, &ws), timeline);
}
