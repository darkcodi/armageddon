//! Local creation, guarded selections and replay on private stores.
use super::*;
use crate::store::proposals::tests::wire_migration::UNDO_V27;
use armageddon_proto::local_api::search::{RefHit, SearchQuery, Section};
use armageddon_proto::local_api::workstreams::{CreateWorkstream, Priority, WorkstreamLink};

const A: &str = "jira:issue:NEW-91";
const B: &str = "jira:issue:NEW-92";
const URL: &str = "https://example.invalid/work/Case";

fn issue(name: &str) -> Value {
    let mut e = ev(name, "ticket.updated", "09:10", name, &[], "dana");
    e["url"] = json!(URL);
    e["subject_title"] = json!("Due soon");
    e["fields"] = json!({"status":"open"});
    e
}
fn submit(links: Vec<WorkstreamLink>) -> CreateWorkstream {
    CreateWorkstream {
        key: "one".try_into().unwrap(),
        title: "  Fix refunds ".into(),
        goal: Some("  Recover all  ".into()),
        priority: Priority::High,
        links,
    }
}
fn refs(store: &Store, text: &str) -> Vec<RefHit> {
    store
        .search_query(&SearchQuery {
            text: text.into(),
            section: Some(Section::Refs),
            ..Default::default()
        })
        .unwrap()
        .refs
}
fn pick(store: &Store, name: &str) -> WorkstreamLink {
    let hits = refs(store, name);
    assert_eq!(hits.len(), 1);
    hits[0].workstream_link().unwrap()
}
fn reject(store: &mut Store, p: &CreateWorkstream) {
    let before = store.connection().total_changes();
    let err = refused(store.create_workstream(p, t("10:00")));
    assert_eq!(err.code, ApiErrorCode::Conflict);
    assert!(!err.message.contains("example.invalid"));
    assert_eq!(store.connection().total_changes(), before);
}

#[test]
fn identical_normalized_replay_uses_the_current_head_after_restart_and_removal() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("replay.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    push(&mut store, "jira", vec![issue(A), issue(B)], t("09:20"));
    let mut p = submit(vec![pick(&store, B), pick(&store, A)]);
    let (head, out) = store.create_workstream(&p, t("10:00")).unwrap();
    assert_eq!(
        out,
        Executed {
            workstreams: vec![head.id.clone()],
            ..Default::default()
        }
    );
    assert_eq!(head.title, "Fix refunds");
    assert_eq!(head.state, WorkstreamState::Next);
    assert_eq!(head.priority, Some(Priority::High));
    let show = page(&store, &head.id);
    assert_eq!(show.head, head);
    assert_eq!(show.goal.as_deref(), Some("Recover all"));
    assert_eq!(
        show.links
            .iter()
            .map(|l| l.r#ref.as_str())
            .collect::<Vec<_>>(),
        [B, A]
    );
    assert_eq!(
        store
            .workstreams(&ListWorkstreams::default())
            .unwrap()
            .workstreams
            .as_slice(),
        std::slice::from_ref(&head)
    );
    let hits = store
        .search_query(&SearchQuery {
            text: "Fix refunds".into(),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(hits.workstreams[0].item, head);
    let current = store
        .set_workstream_state(
            &SetWorkstreamState {
                id: head.id,
                state: WorkstreamState::Doing,
            },
            t("11:00"),
        )
        .unwrap();
    store.forget_bridge(&bridge("jira"), t("10:01")).unwrap();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    p.title = "Fix refunds".into();
    p.goal = Some("Recover all".into());
    let before = store.connection().total_changes();
    assert_eq!(
        store.create_workstream(&p, t("12:00")).unwrap(),
        (current, Executed::default())
    );
    assert_eq!(store.connection().total_changes(), before);
    for i in 0..6 {
        let mut changed = p.clone();
        match i {
            0 => changed.title.push('!'),
            1 => changed.goal = None,
            2 => changed.priority = Priority::Low,
            3 => changed.links.reverse(),
            4 => changed.links[0].bridge = bridge("slack"),
            _ => changed.links[0].revision = "other".try_into().unwrap(),
        }
        reject(&mut store, &changed);
    }
}

#[test]
fn empty_links_need_no_registration_and_the_title_is_not_a_key() {
    let mut store = blank();
    let mut p = submit(vec![]);
    p.goal = Some(" ".into());
    let (one, _) = store.create_workstream(&p, t("10:00")).unwrap();
    assert_eq!(page(&store, &one.id).goal, None);
    p.goal = None;
    assert_eq!(
        store.create_workstream(&p, t("10:01")).unwrap(),
        (one.clone(), Executed::default())
    );
    p.key = "two".try_into().unwrap();
    let (two, _) = store.create_workstream(&p, t("10:00")).unwrap();
    assert_ne!(one.id, two.id);
    p.title = " ".into();
    assert_invalid_at(store.create_workstream(&p, t("10:01")), "title");
}

#[test]
fn exact_urls_are_paged_selections_and_mentions_never_supply_ownership() {
    let mut store = world();
    let url = format!("{URL}/{}", "a".repeat(1000));
    let mut a = issue(A);
    let mut b = issue(B);
    a["url"] = json!(url);
    b["url"] = json!(url);
    push(&mut store, "jira", vec![a, b], t("09:20"));
    push(
        &mut store,
        "slack",
        vec![ev(
            "slack:msg:91",
            "message.channel",
            "09:30",
            "slack:msg:91",
            &[A],
            "dana",
        )],
        t("09:30"),
    );
    let mut q = SearchQuery {
        text: url.clone(),
        section: Some(Section::Refs),
        limit: Some(1),
        ..Default::default()
    };
    let first = store.search_query(&q).unwrap();
    assert_eq!(first.refs.len(), 1);
    assert_eq!(first.refs[0].r#ref, r(A));
    q.before = Some(first.next.unwrap());
    let last = store.search_query(&q).unwrap();
    assert_eq!(last.refs[0].r#ref, r(B));
    assert!(last.next.is_none());
    assert!(refs(&store, &url.to_lowercase()).is_empty());
    let hits = refs(&store, A);
    assert_eq!(hits.len(), 2);
    assert!(hits[1].workstream_link().is_none());
    let selected = hits[0].workstream_link().unwrap();
    assert_eq!(first.refs[0].workstream_link().unwrap(), selected);
    let mut forged = selected.clone();
    forged.bridge = bridge("slack");
    reject(&mut store, &submit(vec![forged.clone()]));
    assert_invalid_at(
        store.create_workstream(&submit(vec![selected.clone(), forged]), t("10:00")),
        "links[1].ref",
    );
    let (head, _) = store
        .create_workstream(&submit(vec![selected]), t("10:00"))
        .unwrap();
    assert_eq!(timeline_ids(&store, &head.id), ["slack:msg:91", A]);
    push(
        &mut store,
        "slack",
        vec![ev(
            "slack:msg:92",
            "message.channel",
            "10:10",
            "slack:msg:92",
            &[A],
            "dana",
        )],
        t("10:10"),
    );
    assert_eq!(
        timeline_ids(&store, &head.id),
        ["slack:msg:92", "slack:msg:91", A]
    );
    assert_eq!(page(&store, &head.id).links[0].bridge, bridge("jira"));
}

#[test]
fn a_stale_last_selection_rolls_back_the_whole_submission() {
    let mut store = world();
    push(&mut store, "jira", vec![issue(A), issue(B)], t("09:20"));
    let p = submit(vec![pick(&store, A), pick(&store, B)]);
    let mut b = issue(B);
    b["url"] = json!("https://example.invalid/other");
    push(&mut store, "jira", vec![b.clone()], t("09:20"));
    reject(&mut store, &p);
    assert_eq!(refs(&store, URL).len(), 1);
    let p = submit(vec![pick(&store, A), pick(&store, B)]);
    b["text"] = json!("edited");
    push(&mut store, "jira", vec![b.clone()], t("09:19"));
    reject(&mut store, &p);
    let p = submit(vec![pick(&store, A), pick(&store, B)]);
    b["deleted"] = json!(true);
    push(&mut store, "jira", vec![b], t("09:20"));
    reject(&mut store, &p);
    assert!(
        store
            .workstreams(&ListWorkstreams::default())
            .unwrap()
            .workstreams
            .is_empty()
    );
}

#[test]
fn a_replacement_or_changed_sender_cannot_take_over_a_chip() {
    for replace in [true, false] {
        let mut store = world();
        let jira = bridge("jira");
        push(&mut store, "jira", vec![issue(A)], t("09:20"));
        let mut p = submit(vec![pick(&store, A)]);
        let (head, _) = store.create_workstream(&p, t("09:30")).unwrap();
        assert_eq!(
            page(&store, &head.id).links[0]
                .url
                .as_ref()
                .unwrap()
                .as_str(),
            URL
        );
        p.key = "other".try_into().unwrap();
        store.set_bridge_enabled(&jira, false, t("09:20")).unwrap();
        reject(&mut store, &p);
        store.set_bridge_enabled(&jira, true, t("09:20")).unwrap();
        reject(&mut store, &p);
        p.links[0] = pick(&store, A);
        let mut hello = hello("jira", world_kinds("jira"));
        if replace {
            let registration = store
                .bridges()
                .unwrap()
                .into_iter()
                .find(|b| b.id == jira)
                .unwrap();
            store.forget_bridge(&jira, t("09:20")).unwrap();
            store.insert_bridge(&registration).unwrap();
        } else {
            hello.account =
                Some(serde_json::from_value(json!({"id":"replacement","name":"new"})).unwrap());
        }
        store.set_hello(&jira, &hello, t("09:20")).unwrap();
        assert!(refs(&store, A)[0].workstream_link().is_none());
        reject(&mut store, &p);
        push(&mut store, "jira", vec![issue(A)], t("09:20"));
        reject(&mut store, &p);
        p.links[0] = pick(&store, A);
        let (new, _) = store.create_workstream(&p, t("10:00")).unwrap();
        let old = &page(&store, &head.id).links[0];
        assert_eq!(old.label, "NEW-91");
        assert!(old.url.is_none() && old.fields == Default::default());
        assert!(page(&store, &new.id).links[0].url.is_some());
        assert_eq!(timeline_ids(&store, &head.id), [A]);
    }
}

#[test]
fn v26_preserves_prior_links_and_unread_history_without_inventing_a_source() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v26.db");
    let mut store = Store::open(&path).unwrap();
    populate(&mut store);
    push(&mut store, "jira", vec![issue(A)], t("09:20"));
    let legacy = new_ws(&mut store, "Older", &[A], t("10:00"));
    let before = page(&store, &legacy);
    store.connection().execute_batch(UNDO_V27).unwrap();
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(page(&store, &legacy), before);
    let p = submit(vec![pick(&store, A)]);
    let (new, _) = store.create_workstream(&p, t("10:01")).unwrap();
    assert_ne!(new.id, legacy);
    assert_eq!(timeline_ids(&store, &legacy), timeline_ids(&store, &new.id));
}

#[test]
fn a_url_ref_has_no_implied_owner_and_old_or_unsafe_urls_are_not_selections() {
    let mut store = world();
    let name = format!("url:{URL}");
    for id in ["slack", "jira"] {
        let mut event = issue(&name);
        event["id"] = json!(format!("{id}:event:link"));
        event.as_object_mut().unwrap().remove("url");
        push(&mut store, id, vec![event], t("09:10"));
    }
    let both = refs(&store, URL);
    assert_eq!(both.len(), 2);
    assert_ne!(both[0].bridge, both[1].bridge);
    let first = both[0].workstream_link().unwrap();
    let second = both[1].workstream_link().unwrap();
    assert_invalid_at(
        store.create_workstream(&submit(vec![first, second.clone()]), t("09:20")),
        "links[1].ref",
    );
    let (head, _) = store
        .create_workstream(&submit(vec![second.clone()]), t("09:20"))
        .unwrap();
    let show = page(&store, &head.id);
    assert_eq!(show.links[0].bridge, second.bridge);
    assert_eq!(show.since_looked.len(), 2);
    let mut unsafe_event = issue("url:https://private@h");
    unsafe_event["id"] = json!("jira:event:unsafe");
    push(&mut store, "jira", vec![unsafe_event], t("09:30"));
    assert!(refs(&store, URL).iter().all(|h| h.r#ref == r(&name)));
    let mut old = issue(A);
    old["url"] = json!("https://example.invalid/past");
    let mut recent = issue(A);
    recent["id"] = json!("jira:event:later");
    recent["occurred_at"] = json!("2026-12-15T09:30:00Z");
    push(&mut store, "jira", vec![old, recent], t("09:31"));
    assert!(refs(&store, "https://example.invalid/past").is_empty());
    let q = SearchQuery {
        text: A.into(),
        section: Some(Section::Refs),
        to: Some(ts("09:20")),
        ..Default::default()
    };
    assert!(
        store.search_query(&q).unwrap().refs[0]
            .workstream_link()
            .is_none()
    );
}
