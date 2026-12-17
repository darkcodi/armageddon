//! Only the linked ticket in the workstream the person selected.
use super::*;
use armageddon_proto::local_api::workstreams::{CreateWorkstream, Priority, WorkstreamLink};

const CHANGE: &str = "gitlab:mr:pay/api!123";
const TICKET: &str = "jira:issue:PAY-42";
const SHA: &str = "9f2e1b7c4d8a0e3f6b1c5d9a2e7f4b0c8d3a6e15";

fn opening() -> Value {
    json!({"id":CHANGE, "kind":"change.opened", "subject":CHANGE,
       "occurred_at": ts("08:05"),"scope":"project:pay/api","refs":[TICKET],
       "actor":{"id":"U0ZZZ","name":"zzz","is_me":true}})
}

fn pipeline() -> Value {
    json!({"kind":"pipeline.succeeded","id":"gitlab:pipeline:pay/api#5531",
       "subject":"gitlab:pipeline:pay/api#5531","scope":"project:pay/api",
       "occurred_at":ts("08:58"),"refs":[CHANGE],
       "fields":{"status":"success","ref":"fix/refund-rounding","sha":SHA}})
}

fn prepare() -> Store {
    let mut s = blank();
    for (id, account, name, scope, kinds) in [
        (
            "gitlab",
            "U0ZZZ",
            "zzz",
            "project:pay/api",
            json!([
                "change.opened",
                "change.updated",
                "change.closed",
                "pipeline.succeeded",
                "pipeline.failed"
            ]),
        ),
        (
            "jira",
            "557058:zed",
            "zed",
            "project:PAY",
            json!(["ticket.assigned", "ticket.transitioned"]),
        ),
    ] {
        s.insert_bridge(&Registration {
            id: bridge(id),
            name: id.into(),
            created_at: ts("08:00"),
            enabled: true,
            removing: false,
            mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
        })
        .unwrap();
        let mut h = json!(hello_with(id, world_kinds(id), &[(scope, name)]));
        h["event_kinds"] = kinds;
        if id == "jira" {
            h["action_kinds"][0]["preconditions"] = json!(["exists", "ticket_status"]);
        }
        h["request_kinds"] = json!([{"kind":"object"},{"kind":"test.ping"}]);
        h["account"] = json!({"id":account,"name":name});
        s.set_hello(&bridge(id), &serde_json::from_value(h).unwrap(), t("08:01"))
            .unwrap();
    }
    push(
        &mut s,
        "gitlab",
        vec![
            opening(),
            json!({"id":"gitlab:note:123","subject":CHANGE,"kind":"change.updated","scope":"project:pay/api","occurred_at":ts("08:20"),"fields":{"head_sha":SHA}}),
        ],
        t("08:21"),
    );
    push(
        &mut s,
        "jira",
        vec![
            json!({"id":"jira:changelog:PAY-42:40210","subject":TICKET,"kind":"ticket.assigned","scope":"project:PAY","occurred_at":ts("08:03"),"fields":{"assignee":"zed"}}),
        ],
        t("08:21"),
    );
    s
}

fn choose(s: &mut Store, key: &str) -> WorkstreamId {
    choose_at(s, key, "08:45")
}
fn choose_at(s: &mut Store, key: &str, time: &str) -> WorkstreamId {
    let links = [("gitlab", CHANGE), ("jira", TICKET)]
        .into_iter()
        .map(|(from, name)| {
            let bridge = bridge(from);
            let subject = crate::store::proposals::link_subject(s.connection(), &bridge, &r(name))
                .unwrap()
                .unwrap();
            WorkstreamLink {
                revision: subject.revision(s.connection(), &bridge).unwrap(),
                bridge,
                r#ref: r(name),
            }
        })
        .collect();
    s.create_workstream(
        &CreateWorkstream {
            key: key.try_into().unwrap(),
            title: "Refunds".into(),
            priority: Priority::Normal,
            goal: None,
            links,
        },
        t(time),
    )
    .unwrap()
    .0
    .id
}

fn report(s: &mut Store) -> i64 {
    push(s, "gitlab", vec![pipeline()], t("08:59"));
    crate::store::events::last_change(s.connection()).unwrap()
}

#[test]
fn move_uses_one_active_workstream_with_both_chosen_sources() {
    let mut s = prepare();
    let ws = choose(&mut s, "one");
    let seq = report(&mut s);
    let before = s.connection().total_changes();
    assert_eq!(
        s.linked_fix(seq).unwrap().map(|p| p.workstream),
        Some(ws.clone())
    );
    assert_eq!(s.connection().total_changes(), before);
    let second = choose(&mut s, "two");
    assert_eq!(s.linked_fix(seq).unwrap().map(|p| p.workstream), None);
    for (id, state) in [
        (second, WorkstreamState::Done),
        (ws.clone(), WorkstreamState::Archived),
    ] {
        s.set_workstream_state(&SetWorkstreamState { id, state }, t("09:00"))
            .unwrap();
        assert_eq!(
            s.linked_fix(seq).unwrap().map(|p| p.workstream),
            (state == WorkstreamState::Done).then(|| ws.clone())
        );
    }
}

#[test]
fn the_entire_thread_must_have_only_one_opening() {
    let mut s = prepare();
    choose(&mut s, "one");
    for batch in 0..2 {
        let notes = (0..64).map(|i| json!({
            "id":format!("gitlab:note:{batch}-{i}"), "subject":CHANGE, "kind":"change.updated",
            "scope":"project:pay/api", "occurred_at":ts("08:22")
        })).collect();
        push(&mut s, "gitlab", notes, t("08:55"));
    }
    let seq = report(&mut s);
    assert!(s.linked_fix(seq).unwrap().is_some());
    let mut other = opening();
    other["id"] = json!("gitlab:note:another-opening");
    other["occurred_at"] = json!(ts("08:23"));
    other["refs"] = json!(["jira:issue:PAY-43"]);
    push(&mut s, "gitlab", vec![other], t("09:00"));
    assert!(s.linked_fix(seq).unwrap().is_none());
}

#[test]
fn a_tied_or_newer_pipeline_on_the_same_change_stops_the_move() {
    for (when, target, current) in [
        ("08:57", CHANGE, true),
        ("08:58", CHANGE, false),
        ("08:59", CHANGE, false),
        ("08:59", "gitlab:mr:pay/api!124", true),
    ] {
        let mut s = prepare();
        choose(&mut s, "one");
        let seq = report(&mut s);
        let id = "gitlab:pipeline:pay/api#5532";
        push(
            &mut s,
            "gitlab",
            vec![json!({"kind":"pipeline.failed","id":id,
            "subject":id, "scope":"project:pay/api", "occurred_at":ts(when),
            "refs":[target], "fields":{"status":"failed","ref":"fix/refund-rounding","sha":SHA}})],
            t("09:01"),
        );
        assert_eq!(
            s.linked_fix(seq).unwrap().is_some(),
            current,
            "{when} {target}"
        );
    }
}

#[test]
fn a_second_active_pair_added_after_the_success_also_prevents_a_choice() {
    let mut s = prepare();
    choose(&mut s, "one");
    let seq = report(&mut s);
    choose_at(&mut s, "two", "09:01");
    assert!(s.linked_fix(seq).unwrap().is_none());
}

#[test]
fn a_mention_and_an_unbound_link_are_not_a_choice_of_registrations() {
    let mut s = prepare();
    let id = new_ws(&mut s, "via ref", &[TICKET], t("08:45"));
    let seq = report(&mut s);
    assert!(s.linked_fix(seq).unwrap().is_none());
    link(
        s.connection(),
        &id,
        &[r(CHANGE)],
        t("08:46"),
        &mut Executed::default(),
    )
    .unwrap();
    assert!(s.linked_fix(seq).unwrap().is_none());
    choose_at(&mut s, "too late", "09:00");
    assert!(s.linked_fix(seq).unwrap().is_none());
}

#[test]
fn a_different_head_or_a_known_merge_vetoes_the_read() {
    for (kind, fields) in [
        ("change.closed", json!({})),
        ("change.updated", json!({"state":"merged"})),
        (
            "change.updated",
            json!({"head_sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}),
        ),
    ] {
        let mut s = prepare();
        choose(&mut s, "one");
        let seq = report(&mut s);
        push(
            &mut s,
            "gitlab",
            vec![json!({"kind":kind,"id":"gitlab:note:more",
            "subject":CHANGE, "scope":"project:pay/api", "occurred_at":ts("08:59"),
            "fields":fields})],
            t("09:00"),
        );
        assert!(s.linked_fix(seq).unwrap().is_none(), "{kind}");
    }
}

#[test]
fn both_sources_must_still_be_enabled_and_exactly_the_ones_chosen() {
    for id in [bridge("gitlab"), bridge("jira")] {
        let mut s = prepare();
        choose(&mut s, "one");
        let seq = report(&mut s);
        s.set_bridge_enabled(&id, false, t("09:00")).unwrap();
        assert!(s.linked_fix(seq).unwrap().is_none());
        let mut registration = s
            .bridges()
            .unwrap()
            .into_iter()
            .find(|r| r.id == id)
            .unwrap();
        registration.enabled = true;
        let h = s
            .hellos()
            .unwrap()
            .into_iter()
            .find(|h| h.bridge == id)
            .unwrap();
        s.mark_bridge_removing(&id).unwrap();
        s.forget_bridge(&id, t("09:01")).unwrap();
        s.insert_bridge(&registration).unwrap();
        s.set_hello(&id, &h.hello, h.received_at).unwrap();
        assert!(s.linked_fix(seq).unwrap().is_none());
    }
}
mod intake;

mod reads;
