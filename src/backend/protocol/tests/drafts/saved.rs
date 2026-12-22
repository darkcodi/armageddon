//! Cards that waited while the app was updated. The version before saved a hash of the payload and
//! its conditions, but not the commit or status that the draft was written for.
use super::gitlab::{HEAD, NEXT};
use super::reasons::{Desk, desk, push};
use super::*;

/// A card for the first event that cites the others, as that version saved it. Then the new version
/// starts, and the bridge says hello again.
fn saved(rig: &mut Rig, desk: &Arc<Mutex<Desk>>, kind: &str, hash: &str) -> Id {
    let c = &rig.app.state.connections[0];
    let events = &rig.app.state.events;
    let evidence: Vec<_> = events
        .iter()
        .map(|e| json!([e.id, e.revision, c.id, c.revision, c.account]))
        .collect();
    let draft = Proposal {
        stream: rig.stream,
        events: events.iter().map(|e| e.id).collect(),
        change: Change::Action(kind.into()),
        body: "Yes".into(),
        base: c.revision,
        payload: json!({"binding": {"hash": hash, "evidence": evidence}}),
        ..Default::default()
    };
    let mut id = 0;
    assert!(rig.app.change(|s| {
        id = s.propose(draft);
        s.recover();
        Ok(())
    }));
    let hello = desk.lock().unwrap().hello.clone();
    push(rig, "/v1/hello", hello);
    assert_eq!(rig.status(id), Status::Pending, "{}", rig.card(id).note);
    id
}

/// The first thing that the bridge is asked after the approval.
fn approved(rig: &mut Rig, desk: &Arc<Mutex<Desk>>, card: Id) -> (String, Value) {
    rig.decide(card, true);
    assert_eq!(rig.status(card), Status::Sending, "{}", rig.card(card).note);
    rig.app.tick();
    rig.wait(|_| !desk.lock().unwrap().seen.is_empty());
    let (path, asked) = desk.lock().unwrap().seen[0].clone();
    (path, asked["preconditions"].clone())
}

/// The same event with another detail.
fn refresh(rig: &mut Rig, at: usize, field: &str, value: &str) {
    let mut event = rig.app.state.events[at].data.target["v1"].clone();
    event["fields"][field] = json!(value);
    push(rig, "/v1/events", json!({"events": [event]}));
}

#[test]
fn a_reply_no_longer_wants_a_quiet_thread() {
    let checks = [
        "slack.exists",
        "slack.not_replied_since",
        "slack.thread_quiet_since",
    ];
    let event = json!({"id": "slack:msg:C0PAY00001:1767348000.000200", "kind": "message.channel",
        "subject": "slack:msg:C0PAY00001:1767344400.000100", "occurred_at": "2026-01-02T10:00:00Z",
        "text": "Can you?"});
    let (mut rig, desk) = desk(Source::Slack, "message.reply", &checks, vec![event]);
    // As version 984aef8f computed it, with the condition for a quiet thread.
    let hash = "58771c56f38bc6657177a6c9068c725106d6bb85c99abcf5d3407b10a168b4ba";
    let reply = saved(&mut rig, &desk, "message.reply", hash);
    let other = saved(&mut rig, &desk, "message.reply", hash);
    // After the hello, which would outdate it already.
    assert!(rig.app.change(|s| {
        let p = s.proposals.iter_mut().find(|p| p.id == other).unwrap();
        p.payload["binding"]["hash"] = json!("0".repeat(64));
        Ok(())
    }));
    let (path, sent) = approved(&mut rig, &desk, reply);
    let names: Vec<_> = sent.as_object().unwrap().keys().collect();
    assert_eq!(path, "/v1/actions");
    assert_eq!(names, ["slack.exists", "slack.not_replied_since"]);
    // A card that isn't what it was stays here.
    assert_eq!(rig.approve(other), Status::Superseded);
    assert_eq!(desk.lock().unwrap().seen.len(), 1);
}

fn merge_request() -> (Rig, Arc<Mutex<Desk>>, Id) {
    let checks = ["gitlab.exists", "gitlab.head_sha"];
    let event = json!({"id": "gitlab:note:pay/api!118:901", "kind": "change.commented",
        "subject": "gitlab:mr:pay/api!118", "occurred_at": "2026-01-02T10:00:00Z",
        "text": "Can you look?", "fields": {"head_sha": HEAD}});
    let (mut rig, desk) = desk(Source::GitLab, "change.comment", &checks, vec![event]);
    let hash = "ba390db0824fcb301883aa144c248e3765714a3a947179aef792bde369af096d";
    let comment = saved(&mut rig, &desk, "change.comment", hash);
    (rig, desk, comment)
}

#[test]
fn a_comment_goes_out_for_the_commit_it_was_written_for() {
    let (mut rig, desk, comment) = merge_request();
    let (path, sent) = approved(&mut rig, &desk, comment);
    assert_eq!(path, "/v1/actions");
    assert_eq!(sent["gitlab.head_sha"]["sha"], HEAD);
}

#[test]
fn a_commit_after_the_update_outdates_it() {
    let (mut rig, desk, comment) = merge_request();
    refresh(&mut rig, 0, "head_sha", NEXT);
    assert_eq!(rig.status(comment), Status::Superseded);
    assert_eq!(rig.reviews(), [[comment]]);
    assert!(desk.lock().unwrap().seen.is_empty());
}

#[test]
fn a_cited_ticket_counts_as_it_was_at_the_update() {
    let events = [42, 43].map(|n| {
        json!({"id": format!("jira:comment:{n}"), "kind": "ticket.commented",
            "subject": format!("jira:issue:PAY-{n}"), "occurred_at": "2026-01-02T10:00:00Z",
            "text": "Can you check?", "fields": {"status": "In Progress"}})
    });
    let checks = ["jira.exists", "jira.ticket_status"];
    let (mut rig, desk) = desk(Source::Jira, "ticket.comment", &checks, events.into());
    let ticket = "jira:issue:PAY-42";
    let wanted = json!({"jira.exists": {"ticket": ticket, "exists": true},
        "jira.ticket_status": {"ticket": ticket, "status": "In Progress"}});
    let payload = json!({"ticket": ticket, "text": "Yes"});
    let hash = p::PayloadHash::of("ticket.comment", &payload, wanted.as_object().unwrap());
    let hash = json!(hash.unwrap());
    let comment = saved(&mut rig, &desk, "ticket.comment", hash.as_str().unwrap());
    refresh(&mut rig, 1, "status", "Done");
    let (path, asked) = approved(&mut rig, &desk, comment);
    assert_eq!(path, "/v1/check");
    assert_eq!(
        asked["jira.ticket_status"],
        json!({"ticket": "jira:issue:PAY-43", "status": "In Progress"})
    );
}
