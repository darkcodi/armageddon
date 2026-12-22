//! Cards that waited while an earlier build had the workspace open. It knows neither the item nor
//! the comment that a text is for, and binds it to the first event.
use super::reasons::{desk, push};
use super::*;

/// A card that cites the event, or answers it. The person edits it in build 71cf5fca, which binds
/// the text to `there`, and comes back. Nobody can approve what the card doesn't say.
fn edited_there(source: Source, kind: &'static str, event: Value, aim: Value, there: Value) {
    let (mut rig, desk) = desk(source, kind, &[], vec![event]);
    let event = rig.app.state.events[0].clone();
    let mut args = rig.action(kind, "It is out", &[event.id]).1;
    args["payload"] = json!({"body": "It is out", "depends_on": [event.id]});
    for (key, value) in aim.as_object().unwrap() {
        args["payload"][key] = value.clone();
    }
    let turn = rig.begin("Lead", event.id);
    let said = rig.call(&turn, vec![("propose_action", args)]);
    let card = rig.app.state.proposals.last().expect(&said[0]).clone();
    assert_eq!(
        (&card.status, &card.events),
        (&Status::Pending, &vec![event.id])
    );

    let hash = p::PayloadHash::of(kind, &there, &serde_json::Map::new()).unwrap();
    let mut row = json!(card);
    for field in ["item", "reply", "outside", "unlinked"] {
        row.as_object_mut().unwrap().remove(field);
    }
    row["body"] = there["text"].clone();
    row["revision"] = json!(card.revision + 1);
    let evidence = &card.payload["binding"]["evidence"];
    row["payload"]["binding"] = json!({"hash": hash, "evidence": evidence});
    assert!(rig.app.change(|s| {
        let i = s.proposals.iter().position(|p| p.id == card.id).unwrap();
        s.proposals[i] = serde_json::from_value(row).unwrap();
        s.recover();
        Ok(())
    }));
    let hello = desk.lock().unwrap().hello.clone();
    push(&mut rig, "/v1/hello", hello);
    let p = rig.card(card.id).clone();
    assert_eq!(p.status, Status::Superseded, "{kind}");
    assert_eq!((p.item, p.reply), (card.item, card.reply), "{kind}");
}

#[test]
fn a_message_to_a_channel_doesnt_go_to_the_one_it_cites() {
    let id = "slack:msg:C0PAY00001:1767344400.000100";
    edited_there(
        Source::Slack,
        "message.send",
        json!({"id": id, "kind": "message.channel", "subject": id, "occurred_at": ago(60),
            "text": "Is it out?", "location": {"ref": "slack:channel:C0PAY00001", "label": "#pay"}}),
        json!({"item": "slack:channel:C0OPS00001"}),
        json!({"to": "slack:channel:C0PAY00001", "text": "It is out now"}),
    );
}

#[test]
fn an_answer_to_a_comment_doesnt_leave_its_thread() {
    let mr = "gitlab:mr:pay/api!118";
    edited_there(
        Source::GitLab,
        "change.comment",
        json!({"id": "gitlab:note:pay/api!118:901", "kind": "change.commented", "subject": mr,
            "occurred_at": ago(60), "text": "Is it out?", "fields": {"head_sha": gitlab::HEAD}}),
        json!({"item": mr, "in_reply_to": "gitlab:note:pay/api!118:901"}),
        json!({"change": mr, "text": "It is out now"}),
    );
}
