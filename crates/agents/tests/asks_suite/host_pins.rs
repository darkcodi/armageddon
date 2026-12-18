//! The person's presses on a session's pins (M9-pins-tool): each told to the session once by
//! its seq, kept by the session's task in the store before it answers. In the run under way as
//! its next message, held while a question waits, and at rest the turn it runs again with; a
//! session that has ended takes none.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use super::world::*;
use armageddon_agents::host::PinTold;
use armageddon_agents::mcp::result::DATA_NOTE;
use armageddon_proto::local_api::pins::{BlockId, PinPressed, Press};

const PRESSED: &str = "The person pressed a button on your pin \"deploy\".";

/// The person pressed "approve" on the session's pin "deploy", told as `seq`. The pin has gone
/// from the page, so its key names it.
fn pressed(seq: i64) -> PinTold {
    PinTold {
        seq,
        pin: None,
        pressed: PinPressed {
            key: BlockId::try_from("deploy").unwrap(),
            version: 1,
            block: BlockId::try_from("plan").unwrap(),
            press: Press::Button {
                id: BlockId::try_from("approve").unwrap(),
            },
            at: "2026-12-17T10:00:00Z".parse().unwrap(),
        },
    }
}

/// A run that waits at `g`, then ends its turn.
fn waits(g: &Gate) -> Script {
    turns(vec![vec![Step::Gate(g.clone())]])
}

/// A run whose one turn ends at once.
fn replies() -> Script {
    turns(vec![vec![result("thanks")]])
}

#[tokio::test]
async fn a_press_at_rest_runs_the_session_again_once_and_a_press_given_changes_nothing() {
    let g = Gate::default();
    let x = world(vec![waits(&g), replies()]).await;
    let id = x.start().await;
    g.open();
    assert_eq!(x.at_rest(&id).await.state, SessionState::Idle);
    w(x.host.pin_pressed(&id, pressed(5))).await.unwrap();
    let r = x.at_rest(&id).await;
    assert_eq!(r.state, SessionState::Idle);
    assert_eq!(r.pressed_through, Some(5));
    let sent = x.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].starts_with(PRESSED), "{}", sent[1]);
    assert!(sent[1].contains(DATA_NOTE), "{}", sent[1]);
    assert!(sent[1].contains(r#""press":"button""#), "{}", sent[1]);
    // Told again, as after a restart, or an older one: nothing changes.
    let writes = x.store.log().len();
    for seq in [5, 4] {
        w(x.host.pin_pressed(&id, pressed(seq))).await.unwrap();
    }
    x.no_tasks().await;
    assert_eq!(x.store.log().len(), writes);
    assert_eq!(x.launcher.launched().len(), 2);
    assert_eq!(x.sent().len(), 2);
}

#[tokio::test]
async fn a_press_during_the_run_is_its_next_message_kept_before_it_is_sent() {
    let (g1, g2) = (Gate::default(), Gate::default());
    let x = world(vec![turns(vec![
        vec![Step::Gate(g1.clone())],
        vec![Step::Gate(g2.clone()), result("thanks")],
    ])])
    .await;
    let id = x.start().await;
    x.launched(0).await;
    let pressing = {
        let (host, id) = (x.host.clone(), id.clone());
        tokio::spawn(async move { host.pin_pressed(&id, pressed(3)).await })
    };
    // The record says it was given before its process takes it, once its turn has ended.
    x.waits_for("the press kept", || {
        x.store.record(&id).unwrap().pressed_through == Some(3)
    })
    .await;
    assert_eq!(x.sent().len(), 1);
    g1.open();
    w(pressing).await.unwrap().unwrap();
    g2.open();
    let r = x.at_rest(&id).await;
    assert_eq!(r.state, SessionState::Idle);
    let sent = x.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[1].starts_with(PRESSED), "{}", sent[1]);
    assert_eq!(x.launcher.launched().len(), 1);
}

#[tokio::test]
async fn a_press_while_a_question_waits_goes_with_your_answer() {
    let g = Gate::default();
    let x = world(vec![waits(&g), replies()]).await;
    let id = x.start().await;
    x.ask_user(0, "Which total?", &[]).await.unwrap();
    let ask = x.needs_you_for_question(&id).await;
    g.open();
    x.waits_for("the run to end", || {
        x.store.runs().iter().all(|r| r.ended_at.is_some())
    })
    .await;
    x.no_tasks().await;
    w(x.host.pin_pressed(&id, pressed(2))).await.unwrap();
    let r = x.store.record(&id).unwrap();
    assert!(matches!(&r.state, SessionState::NeedsYou { ask: a } if a.id == ask));
    assert_eq!(r.pressed_through, Some(2));
    assert!(r.queued_turn.unwrap().text.starts_with(PRESSED));
    assert_eq!(x.launcher.launched().len(), 1);
    x.answer_question(&ask, words("Exact")).await.unwrap();
    x.at_rest(&id).await;
    let sent = x.sent();
    assert_eq!(sent.len(), 2, "{sent:?}");
    let (press, answer) = sent[1]
        .split_once(&format!("\n\n{QUESTION_ANSWERED}"))
        .unwrap();
    assert!(press.starts_with(PRESSED), "{press}");
    assert!(answer.contains("Exact"));
}

#[tokio::test]
async fn a_session_that_has_ended_takes_no_press() {
    let x = world(vec![turns(vec![vec![Step::Hang]])]).await;
    let id = x.start().await;
    x.launched(0).await;
    w(x.host.stop(&id)).await.unwrap();
    let r = x.at_rest(&id).await;
    assert_eq!(r.state, SessionState::Stopped);
    let writes = x.store.log().len();
    assert_eq!(
        w(x.host.pin_pressed(&id, pressed(1))).await,
        Err(HostError::Ended)
    );
    x.no_tasks().await;
    assert_eq!(x.store.log().len(), writes);
    assert_eq!(x.store.record(&id).unwrap().pressed_through, None);
    assert_eq!(x.launcher.launched().len(), 1);
}
