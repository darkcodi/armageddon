//! What GitLab refused, until the person has dealt with it.
use super::gitlab::{DANA, Lab, NEXT, asked, mr};
use super::reasons::push;
use super::*;
use crate::live::tests::notices::{press, proposals};

const MISSED: &str = "Didn’t go through";

fn lock(lab: &Arc<Mutex<Lab>>, locked: bool) {
    lab.lock().unwrap().locked = locked;
}
impl Rig {
    fn press(&mut self, id: Id, button: &str) {
        let command = press(&self.app.state, id, button);
        self.command(command);
    }
    fn missed(&self) -> (usize, bool) {
        let look = proposals(&self.app.state);
        (look.count(), !look.group(MISSED).is_empty())
    }
    /// It goes out, but the bridge doesn't say so in time. You look for yourself.
    fn unheard(&mut self, id: Id) {
        self.app.tick();
        loop {
            let update = self.rx.recv_timeout(Duration::from_secs(10)).unwrap();
            let last = matches!(&update, Update::Wire(m) if matches!(m.push, Push::Checked(_)));
            self.app.handle(update);
            if last {
                break;
            }
        }
        self.app.reconcile_bridges(now() + 200);
        self.press(id, "Verified sent");
    }
    /// The failed actions that a turn of the Lead starts with.
    fn told(&mut self, event: Id) -> Vec<Id> {
        let input = self.begin("Lead", event).input;
        let failed = input.proposals.iter();
        failed
            .filter(|p| p.status == Status::Failed)
            .map(|p| p.id)
            .collect()
    }
}

/// Nothing is stored of these merge requests, so the agent names them.
#[test]
fn a_comment_on_a_named_item_can_be_tried_again() {
    let (mut rig, lab, asked) = asked();
    lab.lock().unwrap().mrs.extend([mr(131), mr(132)]);
    let id = rig.app.state.connections[0].id;
    rig.command(Command::Policy(id, "object".into(), Policy::Always));
    let named = |iid: u64| format!("gitlab:mr:pay/api!{iid}");
    let draft = |rig: &mut Rig, iid: u64, body: &str| {
        let turn = rig.begin("Lead", asked);
        let look = json!({"params": {"item": named(iid)}, "why": "To be sure"});
        rig.call(&turn, vec![("bridge_read__*__object", look)]);
        let read = rig.app.state.proposals.last().unwrap().id;
        assert_eq!(rig.sent(read), Status::Sent, "{}", rig.card(read).note);
        let tasks = &rig.app.state.tasks;
        let next = tasks.iter().rfind(|t| t.bridge_reply.is_some());
        let turn = rig.start(next.unwrap().id);
        let call = json!({"payload": {"item": named(iid), "body": body}, "why_now": "Asked"});
        let said = rig.call(&turn, vec![("bridge_propose__*__change_comment", call)]);
        let card = rig.app.state.proposals.last().unwrap();
        assert!(card.item.is_some(), "{said:?}");
        card.id
    };
    let first = draft(&mut rig, 131, "Looks good");
    lock(&lab, true);
    assert_eq!(rig.approve(first), Status::Failed);
    let why = rig.card(first).note.clone();
    assert!(why.contains("GitLab refused the write"), "{why}");
    assert_eq!(rig.missed(), (1, true));
    assert_eq!(rig.told(asked), [first]);
    // The same words somewhere else have nothing to do with it.
    let other = draft(&mut rig, 132, "Looks good");
    assert!(rig.card(first).undelivered);
    rig.decide(other, false);

    rig.press(first, "Try again");
    assert_eq!(rig.sent(first), Status::Failed);
    assert_eq!(rig.missed(), (1, true));
    // Proposed again, only the new card can be sent.
    let second = draft(&mut rig, 131, "Looks good");
    assert_eq!(rig.missed(), (1, false));
    assert_eq!(rig.told(asked), [0; 0]);
    let again = press(&rig.app.state, first, "Try again");
    assert!(!rig.app.change(|s| s.command(again)));
    assert!(rig.app.state.notice.contains("was proposed again"));
    assert_eq!(rig.approve(second), Status::Failed);

    lock(&lab, false);
    rig.press(second, "Try again");
    assert_eq!(rig.sent(second), Status::Sent, "{}", rig.card(second).note);
    assert_eq!(rig.missed(), (0, false));
    let writes = &lab.lock().unwrap().writes;
    assert_eq!(writes.len(), 1);
    assert_eq!(
        (writes[0].0.as_str(), &writes[0].1["body"]),
        ("131/notes", &json!("Looks good"))
    );
}

#[test]
fn a_failure_that_you_put_aside_is_settled_for_the_lead_too() {
    let (mut rig, lab, asked) = asked();
    let card = rig.lead("change.comment", "Looks good", &[asked]);
    lock(&lab, true);
    assert_eq!(rig.approve(card), Status::Failed);
    assert_eq!(rig.told(asked), [card]);
    rig.press(card, "Put aside");
    assert_eq!(rig.missed(), (0, false));
    assert_eq!(rig.told(asked), [0; 0]);
}

/// The same words under another comment are another answer.
#[test]
fn the_same_answer_to_two_comments_is_sent_to_both() {
    let (mut rig, lab, asked) = asked();
    lab.lock().unwrap().note(DANA, 100, "And at the tests?");
    rig.scan();
    let tests = rig.event("change.commented", "tests");
    rig.link(&[tests]);
    let cards = [asked, tests].map(|event| rig.lead("change.comment", "I will", &[event]));
    lock(&lab, true);
    for card in cards {
        assert_eq!(rig.approve(card), Status::Failed);
    }
    assert_eq!(rig.told(asked), [cards[1], cards[0]]);
    lock(&lab, false);
    for (sent, card) in cards.into_iter().enumerate() {
        assert_eq!(rig.missed(), (2 - sent, true));
        rig.press(card, "Try again");
        assert_eq!(rig.sent(card), Status::Sent, "{}", rig.card(card).note);
    }
    let writes = &lab.lock().unwrap().writes;
    let threads: Vec<_> = writes.iter().map(|(path, _)| path.as_str()).collect();
    let both = ["118/discussions/901/notes", "118/discussions/902/notes"];
    assert_eq!(threads, both);
}

/// Said before, it isn't a repeat when it was drafted for the new commits.
#[test]
fn the_same_words_after_new_commits_can_be_tried_again() {
    let (mut rig, lab, _) = asked();
    let object = "gitlab:mr:pay/api!118";
    let events = &rig.app.state.events;
    let opened = events.iter().find(|e| e.data.key == object).unwrap().id;
    rig.link(&[opened]);
    let words = "I have run it, no problems";
    let before = rig.lead("change.comment", words, &[opened]);
    assert_eq!(rig.approve(before), Status::Sent);
    lab.lock().unwrap().push(1, NEXT);
    rig.scan();
    let commit = rig.event("change.updated", "New commits");
    rig.link(&[commit]);
    let first = rig.lead("change.comment", words, &[commit]);
    lock(&lab, true);
    assert_eq!(rig.approve(first), Status::Failed);
    let second = rig.lead("change.comment", words, &[commit]);
    assert_eq!(rig.approve(second), Status::Failed);
    lock(&lab, false);
    rig.press(first, "Try again");
    assert_eq!(rig.sent(first), Status::Sent, "{}", rig.card(first).note);
    assert_eq!(lab.lock().unwrap().writes.len(), 2);
    // Now the other one would repeat it.
    let again = press(&rig.app.state, second, "Try again");
    assert!(!rig.app.change(|s| s.command(again)));
    assert_eq!(rig.status(second), Status::Failed);
}

#[test]
fn what_you_confirmed_yourself_is_not_sent_by_another_card() {
    let (mut rig, lab, asked) = asked();
    lock(&lab, true);
    let cards = [(); 2].map(|()| {
        let card = rig.lead("change.comment", "Looks good", &[asked]);
        assert_eq!(rig.approve(card), Status::Failed);
        card
    });
    lock(&lab, false);
    rig.press(cards[0], "Try again");
    rig.unheard(cards[0]);
    let again = press(&rig.app.state, cards[1], "Try again");
    assert!(!rig.app.change(|s| s.command(again)));
    assert_eq!(rig.status(cards[1]), Status::Failed);
}

/// Said twice because you asked for it.
#[test]
fn a_repeat_that_you_asked_for_can_be_tried_again() {
    for unheard in [false, true] {
        let (mut rig, lab, asked) = asked();
        let first = rig.lead("change.comment", "Looks good", &[asked]);
        if unheard {
            rig.decide(first, true);
            rig.unheard(first);
        } else {
            assert_eq!(rig.approve(first), Status::Sent);
            // The version before this one didn't note when an answer came.
            assert!(rig.app.change(|s| {
                let p = s.proposals.iter_mut().find(|p| p.id == first).unwrap();
                p.payload["wire"]
                    .as_object_mut()
                    .unwrap()
                    .remove("answered");
                Ok(())
            }));
        }
        let stream = rig.stream;
        rig.command(Command::Send {
            stream,
            text: "Tell them again".into(),
            events: vec![],
        });
        let again = rig.lead("change.comment", "Looks good", &[asked]);
        assert_eq!(rig.card(again).note, "The same was already sent.");
        // The bridge confirms by now what you had seen before.
        rig.wait(|s| !s.proposal(first).unwrap().payload["wire"]["outcome"].is_null());
        lock(&lab, true);
        assert_eq!(rig.approve(again), Status::Failed);
        lock(&lab, false);
        rig.press(again, "Try again");
        assert_eq!(rig.sent(again), Status::Sent, "{}", rig.card(again).note);
        assert_eq!(rig.missed(), (0, false));
    }
}

/// The app no longer knows what it was written for, so nothing else would notice the commits.
#[test]
fn an_updated_bridge_does_not_carry_a_reworded_comment_over_to_new_commits() {
    let (mut rig, lab, asked) = asked();
    let card = rig.lead("change.comment", "Looks good", &[asked]);
    lock(&lab, true);
    assert_eq!(rig.approve(card), Status::Failed);
    let wire = rig.app.state.connections[0].wire.as_ref();
    let mut hello = json!(wire.unwrap().hello);
    for kind in hello["action_kinds"].as_array_mut().unwrap() {
        kind["label"] = json!("Write");
    }
    push(&mut rig, "/v1/hello", hello);
    lock(&lab, false);
    lab.lock().unwrap().push(1, NEXT);
    rig.scan();
    let revision = rig.card(card).revision;
    let body = "Looks good to me".into();
    let edit = Command::Edit {
        id: card,
        revision,
        body,
    };
    rig.command(edit);
    assert_eq!(
        rig.status(card),
        Status::Superseded,
        "{}",
        rig.card(card).target
    );
    assert_eq!(rig.reviews(), [[card]]);
    assert!(lab.lock().unwrap().writes.is_empty());
}
