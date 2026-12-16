//! The Inbox's actions against a fake daemon: what each sends, what its answer does to the
//! list, and the cases where nothing may be sent.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use armageddon_proto::local_api::proposals::{Proposal, ProposalBrief, ProposalState};
use armageddon_proto::local_api::wire::{ApiError, ApiErrorCode, Request, Response, encode_line};
use gpui::{Entity, TestAppContext, VisualTestContext, size};
use serde_json::{Value, json};

use super::*;
use crate::api::fake::FakeDaemon;
use crate::api::store::{Config, START_PATIENCE, StoreHandle};
use crate::shell::Shell;

fn cards() -> crate::fixture::Fixture {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
    crate::fixture::load(&dir.join("cards.json")).unwrap()
}

fn golden(path: &str) -> Value {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/local_api")
        .join(path);
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn id(n: u8) -> ProposalId {
    format!("prop_01JFP00000000000000000000{n}")
        .parse()
        .unwrap()
}

/// The app's main window, live on a fake daemon that answers `proposals.get` with
/// `cards.json`'s proposals (`change` applied), its Inbox shown and `select`'s card open.
struct Rig {
    shell: Entity<Shell>,
    fake: FakeDaemon,
    /// While set, `proposals.get` goes unanswered: the test answers it.
    hold: Arc<std::sync::atomic::AtomicBool>,
    _dir: tempfile::TempDir,
}

fn rig(
    select: ProposalId,
    change: impl Fn(&mut Proposal) + Send + Sync + 'static,
    setup: impl FnOnce(&FakeDaemon),
    cx: &mut TestAppContext,
) -> (Rig, &mut VisualTestContext) {
    let f = cards();
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let proposals = f.api.proposals.clone();
    let hold = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let held = hold.clone();
    fake.handle("proposals.get", move |request| {
        if held.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        let mut proposal = proposals
            .iter()
            .find(|p| p.brief.id.as_str() == request.params["id"])?
            .clone();
        change(&mut proposal);
        Some((Response::ok(request.id, &proposal).ok()?, Vec::new()))
    });
    setup(&fake);
    cx.executor().allow_parking();
    let config = Config {
        socket: Ok(dir.path().join("api.sock")),
        cache: None,
        backoff: vec![Duration::from_millis(250)],
        start_patience: START_PATIENCE,
        starter: Arc::new(|| Err(std::io::Error::other("no daemon here"))),
        binary: None,
    };
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        keys::bind(cx);
        cx.set_global(Clock::Fixed(f.now));
        let store = cx.new(|cx| Store::live(config, cx));
        cx.set_global(StoreHandle(store));
    });
    let mut shell = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let s = crate::app::main_shell(Default::default(), window, cx);
        shell = Some(s.clone());
        gpui_component::Root::new(s, window, cx)
    });
    cx.simulate_resize(size(px(1440.), px(900.)));
    let rig = Rig {
        shell: shell.unwrap(),
        fake,
        hold,
        _dir: dir,
    };
    let inbox = rig.inbox(cx);
    until(cx, &[], |cx| {
        cx.update(|_, cx| inbox.read(cx).card().is_some())
    });
    inbox.update(cx, |inbox, cx| inbox.select(select.clone(), cx));
    until(cx, &[], |cx| {
        cx.update(|_, cx| {
            inbox
                .read(cx)
                .shown_card()
                .is_some_and(|c| c.read(cx).proposal().brief.id == select)
        })
    });
    cx.update(|window, cx| window.focus(&inbox.read(cx).list_focus(), cx));
    (rig, cx)
}

impl Rig {
    fn inbox(&self, cx: &mut VisualTestContext) -> Entity<InboxView> {
        cx.update(|_, cx| self.shell.read(cx).inbox().clone())
    }

    fn card(&self, cx: &mut VisualTestContext) -> Entity<Card> {
        let inbox = self.inbox(cx);
        cx.update(|_, cx| inbox.read(cx).shown_card().unwrap())
    }

    fn row(&self, n: u8, cx: &mut VisualTestContext) -> Option<ProposalBrief> {
        cx.update(|_, cx| {
            Store::global(cx)?
                .read(cx)
                .inbox()?
                .rows
                .iter()
                .find(|r| r.id == id(n))
                .cloned()
        })
    }

    fn rows(&self, cx: &mut VisualTestContext) -> Vec<ProposalBrief> {
        cx.update(|_, cx| {
            Store::global(cx)
                .and_then(|s| s.read(cx).inbox().map(|i| i.rows.clone()))
                .unwrap_or_default()
        })
    }

    /// The requests of `method` the fake has had.
    fn sent(&self, method: &str) -> Vec<Request> {
        self.fake
            .received()
            .into_iter()
            .filter(|r| r.method == method)
            .collect()
    }

    /// Waits for the `n`th request of `method`, then for what its answer does.
    fn after(&self, method: &str, n: usize, cx: &mut VisualTestContext) {
        assert!(self.fake.wait_for(method, n), "{method} ×{n}");
        let card = self.card(cx);
        until(cx, &[Watched::Card(card)], |cx| {
            cx.update(|_, cx| !self.card_busy(cx))
        });
    }

    fn card_busy(&self, cx: &App) -> bool {
        self.shell
            .read(cx)
            .inbox()
            .read(cx)
            .shown_card()
            .is_some_and(|c| c.read(cx).busy())
    }
}

/// What a wait is woken by, besides the store.
enum Watched {
    Card(Entity<Card>),
    Inbox(Entity<InboxView>),
}

/// Runs the app's tasks until `done`, woken by the store and `also`, and at least every 20 ms.
fn until(
    cx: &mut VisualTestContext,
    also: &[Watched],
    done: impl Fn(&mut VisualTestContext) -> bool,
) {
    let (tx, rx) = flume::unbounded::<()>();
    let _watching: Vec<gpui::Subscription> = cx.update(|_, cx| {
        let mut subs = Vec::new();
        if let Some(store) = Store::global(cx) {
            let tx = tx.clone();
            subs.push(cx.observe(&store, move |_, _| {
                let _ = tx.send(());
            }));
        }
        for e in also {
            let tx = tx.clone();
            subs.push(match e {
                Watched::Card(c) => cx.observe(c, move |_, _| {
                    let _ = tx.send(());
                }),
                Watched::Inbox(i) => cx.observe(i, move |_, _| {
                    let _ = tx.send(());
                }),
            });
        }
        subs
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        assert!(!left.is_zero(), "never done");
        let _ = rx.recv_timeout(left.min(Duration::from_millis(20)));
    }
}

/// A golden method's request params.
fn asked(method: &str) -> Value {
    golden(&format!("methods/{method}.json"))["request"]["params"].clone()
}

/// A: `proposals.approve` with the revision shown and the hash the app computes of it, as the
/// local API's example; its answer replaces the row at once, before any push.
#[gpui::test]
fn approve_sends_the_revision_shown_and_its_answer_replaces_the_row(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("a");
    rig.after("proposals.approve", 1, cx);
    assert_eq!(
        rig.sent("proposals.approve")[0].params,
        asked("proposals.approve")
    );
    assert!(matches!(
        rig.row(1, cx).unwrap().state,
        ProposalState::Sending { .. }
    ));
}

/// A card showing a kept draft approves the draft's text (I1): `edit_and_approve` on the
/// draft's base revision.
#[gpui::test]
fn a_draft_shown_approves_its_text(cx: &mut TestAppContext) {
    let edited = asked("proposals.edit_and_approve");
    let payload = edited["payload"].clone();
    let (rig, cx) = rig(
        id(1),
        move |p| {
            if p.brief.id == id(1)
                && let Some(detail) = &mut p.action
            {
                detail.draft = Some(
                    serde_json::from_value(json!({
                        "base_revision": 1,
                        "payload": payload,
                        "saved_at": "2026-12-15T11:20:00Z",
                    }))
                    .unwrap(),
                );
            }
        },
        |_| {},
        cx,
    );
    assert!(rig.card(cx).read_with(cx, |c, _| c.draft().is_some()));
    cx.simulate_keystrokes("a");
    rig.after("proposals.edit_and_approve", 1, cx);
    assert!(rig.sent("proposals.approve").is_empty());
    assert_eq!(rig.sent("proposals.edit_and_approve")[0].params, edited);
}

/// R, X, D and C, ⋯'s Don't bring me things like this, Did it post? and a suggestion's main
/// button: each its method, with the row's id.
#[gpui::test]
fn each_action_calls_its_method_with_the_rows_id(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(3), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("r");
    rig.after("proposals.reject", 1, cx);
    assert_eq!(rig.sent("proposals.reject")[0].params, json!({"id": id(3)}));
    // The answer (rejected) takes the row out; the card stays, showing it.
    assert!(rig.row(3, cx).is_none());
    assert_eq!(
        rig.inbox(cx).read_with(cx, |i, _| i.selected().cloned()),
        Some(id(3)),
        "the selection stays"
    );
    assert!(matches!(
        rig.card(cx)
            .read_with(cx, |c, _| c.proposal().brief.state.clone()),
        ProposalState::Rejected { .. }
    ));
    cx.simulate_keystrokes("j");
    assert_eq!(
        rig.inbox(cx).read_with(cx, |i, _| i.selected().cloned()),
        Some(id(6)),
        "J goes on from where the row was"
    );
    until(cx, &[], |cx| rig.card_ready(cx));

    cx.simulate_keystrokes("x");
    rig.after("proposals.dismiss", 1, cx);
    assert_eq!(
        rig.sent("proposals.dismiss")[0].params,
        json!({"id": id(6)})
    );

    let inbox = rig.inbox(cx);
    inbox.update(cx, |i, cx| i.select(id(2), cx));
    until(cx, &[], |cx| rig.card_ready(cx));
    cx.simulate_keystrokes("d");
    rig.after("proposals.defer", 1, cx);
    let at = tomorrow_nine(cards().now, &TimeZone::system());
    assert_eq!(
        rig.sent("proposals.defer")[0].params,
        json!({"id": id(2), "until": {"on": "time", "at": armageddon_proto::Timestamp::from(at)}})
    );

    inbox.update(cx, |i, cx| i.select(id(4), cx));
    until(cx, &[], |cx| rig.card_ready(cx));
    rig.card(cx).update(cx, |_, cx| cx.emit(Act::NotLikeThis));
    rig.after("proposals.feedback", 1, cx);
    assert_eq!(
        rig.sent("proposals.feedback")[0].params,
        json!({"id": id(4), "not_like_this": true})
    );

    inbox.update(cx, |i, cx| i.select(id(7), cx));
    until(cx, &[], |cx| rig.card_ready(cx));
    // A on a suggestion accepts it: its main button.
    cx.simulate_keystrokes("a");
    rig.after("suggestions.accept", 1, cx);
    assert_eq!(
        rig.sent("suggestions.accept")[0].params,
        json!({"id": id(7)})
    );
    assert!(rig.sent("proposals.approve").is_empty());

    // The countdown's C, from the list, on the card counting down.
    inbox.update(cx, |i, cx| i.select(id(5), cx));
    until(cx, &[], |cx| rig.card_ready(cx));
    cx.simulate_keystrokes("c");
    rig.after("proposals.cancel_countdown", 1, cx);
    assert_eq!(
        rig.sent("proposals.cancel_countdown")[0].params,
        json!({"id": id(5)})
    );
    assert_eq!(rig.row(5, cx).unwrap().state, ProposalState::Pending);
}

/// Did it post?'s Yes: `proposals.answer_unknown`.
#[gpui::test]
fn did_it_post_answers_unknown(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let mut row = rig.row(1, cx).unwrap();
    row.state = serde_json::from_value(json!({
        "state": "unknown",
        "approval": {"by": "you", "at": "2026-12-15T11:20:00Z", "revision": 1,
                     "idempotency_key": "act_01JFK000000000000000000040",
                     "deadline": "2026-12-15T11:35:00Z"},
        "since": "2026-12-15T11:21:00Z"
    }))
    .unwrap();
    rig.push_row(row, cx);
    rig.card(cx)
        .update(cx, |_, cx| cx.emit(Act::AnswerUnknown(true)));
    rig.after("proposals.answer_unknown", 1, cx);
    assert_eq!(
        rig.sent("proposals.answer_unknown")[0].params,
        json!({"id": id(1), "posted": true})
    );
}

impl Rig {
    fn card_ready(&self, cx: &mut VisualTestContext) -> bool {
        let inbox = self.inbox(cx);
        cx.update(|_, cx| {
            let inbox = inbox.read(cx);
            inbox
                .shown_card()
                .is_some_and(|c| Some(&c.read(cx).proposal().brief.id) == inbox.selected())
        })
    }

    /// The daemon says `row` changed: an `inbox` push at the next seq.
    fn push_row(&self, row: ProposalBrief, cx: &mut VisualTestContext) {
        self.push(json!({"change": "row", "row": row}), cx);
    }

    fn push(&self, data: Value, cx: &mut VisualTestContext) {
        let topic = armageddon_proto::local_api::Topic::Inbox;
        let seq = cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .seq(&topic)
                .unwrap()
        });
        let line = json!({"topic": "inbox", "seq": seq + 1, "data": data});
        self.fake.send(&encode_line(&line).unwrap()).unwrap();
        until(cx, &[], |cx| {
            cx.update(|_, cx| {
                Store::global(cx).unwrap().read(cx).client().seq(&topic) == Some(seq + 1)
            })
        });
    }
}

/// The daemon refuses: its words show on the card, from a capital, and the list stays as it
/// was.
#[gpui::test]
fn a_refusal_shows_the_daemons_words_and_changes_no_row(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        id(3),
        |_| {},
        |fake| {
            fake.handle("proposals.reject", |request| {
                let no = ApiError::new(ApiErrorCode::Conflict, "the proposal changed under you");
                Some((Response::error(request.id, no), Vec::new()))
            });
        },
        cx,
    );
    let before = rig.rows(cx);
    cx.simulate_keystrokes("r");
    rig.after("proposals.reject", 1, cx);
    assert_eq!(
        rig.card(cx)
            .read_with(cx, |c, _| c.refusal().map(str::to_owned)),
        Some("The proposal changed under you".to_owned())
    );
    assert_eq!(rig.rows(cx), before);
}

/// Correction 1, one way: the approve's answer comes first and is put; the push after it
/// stands.
#[gpui::test]
fn an_answer_then_a_push_ends_as_the_push(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("a");
    rig.after("proposals.approve", 1, cx);
    assert!(matches!(
        rig.row(1, cx).unwrap().state,
        ProposalState::Sending { .. }
    ));
    let mut sent = rig.row(1, cx).unwrap();
    sent.state = serde_json::from_value(json!({
        "state": "sent",
        "approval": match &sent.state {
            ProposalState::Sending { approval, .. } => serde_json::to_value(approval).unwrap(),
            other => panic!("{other:?}"),
        },
        "at": "2026-12-15T11:24:02Z",
        "receipt": {"ref": "slack:msg:C0123:1734261840.000200"},
        "confirmed": "bridge"
    }))
    .unwrap();
    rig.push(json!({"change": "removed", "row": sent}), cx);
    assert!(rig.row(1, cx).is_none());
    assert!(matches!(
        rig.card(cx)
            .read_with(cx, |c, _| c.proposal().brief.state.clone()),
        ProposalState::Sent { .. }
    ));
}

/// Correction 1, the other way: a push for the row arrives after the call went and before its
/// answer. The answer is older than what the push said: it is dropped.
#[gpui::test]
fn a_push_before_the_answer_stands_and_the_answer_is_dropped(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(3), |_| {}, |fake| fake.silence("proposals.reject"), cx);
    cx.simulate_keystrokes("r");
    assert!(rig.fake.wait_for("proposals.reject", 1));
    // Meanwhile the daemon moved the row on: it is stale now.
    let mut stale = rig.row(3, cx).unwrap();
    stale.state = serde_json::from_value(json!({
        "state": "stale", "changed": "gitlab:mr:pay/api!118", "since": "2026-12-15T11:24:00Z"
    }))
    .unwrap();
    rig.push_row(stale.clone(), cx);
    // Then the reject's answer, made before that.
    let request = rig.sent("proposals.reject").remove(0);
    let answer = golden("methods/proposals.reject.json")["response"]["result"].clone();
    let line = json!({"id": request.id, "result": answer});
    rig.fake.send(&encode_line(&line).unwrap()).unwrap();
    let card = rig.card(cx);
    until(cx, &[Watched::Card(card)], |cx| {
        cx.update(|_, cx| !rig.card_busy(cx))
    });
    assert_eq!(rig.row(3, cx), Some(stale), "the push stands");
}

/// A newer revision under an open card: nothing approves until it shows, and then Approve
/// carries it.
#[gpui::test]
fn a_revision_changing_under_the_card_shows_before_anything_approves(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    rig.fake.silence("proposals.get");
    rig.hold.store(true, std::sync::atomic::Ordering::SeqCst);
    let mut row = rig.row(1, cx).unwrap();
    if let armageddon_proto::local_api::proposals::What::Action(a) = &mut row.what {
        a.revision = 2;
    }
    rig.push_row(row, cx);
    let card = rig.card(cx);
    assert!(card.read_with(cx, |c, _| c.outdated()));
    cx.simulate_keystrokes("a");
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert!(
        rig.sent("proposals.approve").is_empty(),
        "nothing approves revision 1"
    );

    // Revision 2 comes.
    let request = rig.sent("proposals.get").pop().unwrap();
    let mut proposal = cards().api.proposals[0].clone();
    if let armageddon_proto::local_api::proposals::What::Action(a) = &mut proposal.brief.what {
        a.revision = 2;
    }
    let line = json!({"id": request.id, "result": proposal});
    rig.fake.send(&encode_line(&line).unwrap()).unwrap();
    let inbox = rig.inbox(cx);
    until(cx, &[Watched::Inbox(inbox.clone())], |cx| {
        cx.update(|_, cx| {
            inbox
                .read(cx)
                .shown_card()
                .is_some_and(|c| c.read(cx).revision() == 2 && !c.read(cx).outdated())
        })
    });
    cx.simulate_keystrokes("a");
    rig.after("proposals.approve", 1, cx);
    let params = &rig.sent("proposals.approve")[0].params;
    assert_eq!(params["revision"], 2);
    assert_eq!(params["id"], json!(id(1)));
}

/// E, typing, then Esc: the edit is kept as a draft and saved; the letters typed never act.
#[gpui::test]
fn esc_from_an_edit_saves_the_draft_and_typing_never_acts(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("e");
    cx.run_until_parked();
    assert!(rig.card(cx).read_with(cx, |c, _| c.editing()));
    cx.simulate_keystrokes("end");
    cx.simulate_input(" a dxr");
    cx.run_until_parked();
    for method in [
        "proposals.approve",
        "proposals.defer",
        "proposals.reject",
        "proposals.dismiss",
    ] {
        assert!(rig.sent(method).is_empty(), "{method} from typing");
    }
    cx.simulate_keystrokes("escape");
    rig.after("proposals.save_draft", 1, cx);
    let saved = &rig.sent("proposals.save_draft")[0].params;
    assert_eq!(saved["id"], json!(id(1)));
    assert_eq!(saved["base_revision"], 1);
    assert!(
        saved["payload"]["text"]
            .as_str()
            .unwrap()
            .ends_with("end of day. a dxr"),
        "{saved}"
    );
    let card = rig.card(cx);
    assert!(card.read_with(cx, |c, _| !c.editing() && c.draft().is_some()));
}

/// Moving to another row while editing keeps the edit as a draft too.
#[gpui::test]
fn moving_away_from_an_edit_saves_the_draft(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("e");
    cx.simulate_input("Not yet.");
    let inbox = rig.inbox(cx);
    inbox.update(cx, |i, cx| i.select(id(2), cx));
    assert!(rig.fake.wait_for("proposals.save_draft", 1));
    assert_eq!(
        rig.sent("proposals.save_draft")[0].params["id"],
        json!(id(1))
    );
}

/// A row removed while it still needs you (past the snapshot's bound) leaves no card: the
/// selection goes to the row now in its place.
#[gpui::test]
fn a_removed_row_still_needing_you_keeps_no_card(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let row = rig.row(1, cx).unwrap();
    rig.push(json!({"change": "removed", "row": row}), cx);
    let inbox = rig.inbox(cx);
    let (selected, card) = inbox.read_with(cx, |i, cx| {
        (
            i.selected().cloned(),
            i.card().map(|c| c.read(cx).proposal().brief.id.clone()),
        )
    });
    assert_eq!(selected, Some(id(2)));
    assert_ne!(card, Some(id(1)));
}

/// A stale card approves nothing; Reject, from ⋯ or R, still goes.
#[gpui::test]
fn a_stale_card_approves_nothing_but_still_rejects(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let mut stale = rig.row(1, cx).unwrap();
    stale.state = serde_json::from_value(json!({
        "state": "stale", "changed": "slack:msg:C0123:1734259000.000050",
        "since": "2026-12-15T11:24:00Z"
    }))
    .unwrap();
    rig.push_row(stale, cx);
    let card = rig.card(cx);
    assert!(card.read_with(cx, |c, cx| c.approval(cx).is_none()));
    cx.simulate_keystrokes("a");
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert!(rig.sent("proposals.approve").is_empty());
    assert!(rig.sent("proposals.edit_and_approve").is_empty());
    cx.simulate_keystrokes("r");
    rig.after("proposals.reject", 1, cx);
    assert_eq!(rig.sent("proposals.reject")[0].params, json!({"id": id(1)}));
}

/// ⋯ › Defer › Until Dana replies: a watch for her reply in the thread, as the local API's
/// example.
#[gpui::test]
fn until_dana_replies_defers_on_her_reply(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let card = rig.card(cx);
    let until = card.read_with(cx, |c, _| {
        c.defer_choices(cards().now, &TimeZone::UTC)
            .into_iter()
            .find(|(label, _)| label == "Until Dana replies")
            .map(|(_, until)| until)
    });
    card.update(cx, |_, cx| {
        cx.emit(Act::Defer(until.expect("Until Dana replies")))
    });
    rig.after("proposals.defer", 1, cx);
    assert_eq!(
        rig.sent("proposals.defer")[0].params,
        asked("proposals.defer")
    );
}

/// A countdown row's Cancel stops that countdown, whichever card shows.
#[gpui::test]
fn a_rows_cancel_stops_its_countdown(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let inbox = rig.inbox(cx);
    inbox.update(cx, |i, cx| i.cancel_countdown(id(5), cx));
    rig.after("proposals.cancel_countdown", 1, cx);
    assert_eq!(
        rig.sent("proposals.cancel_countdown")[0].params,
        json!({"id": id(5)})
    );
    until(cx, &[], |cx| {
        rig.row(5, cx)
            .is_some_and(|r| r.state == ProposalState::Pending)
    });
    assert_eq!(
        inbox.read_with(cx, |i, _| i.selected().cloned()),
        Some(id(1))
    );
}

/// The last row approved, sent and gone: its card stays, showing Sent, beside the empty list;
/// once you leave the Inbox and come back, it says what is left.
#[gpui::test]
fn the_last_rows_card_stays_until_you_leave(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        id(1),
        |_| {},
        |fake| {
            fake.handle("subscribe", |request| {
                if request.params["topic"] != "inbox" {
                    return None;
                }
                let mut answer = golden("topics/inbox.json")["response"].clone();
                let snapshot = &mut answer["result"]["snapshot"];
                let rows = snapshot["rows"].as_array().unwrap().clone();
                snapshot["rows"] = json!(
                    rows.into_iter()
                        .filter(|r| r["id"] == json!(id(1)))
                        .collect::<Vec<_>>()
                );
                snapshot["asks"] = json!([]);
                snapshot["needs_you"] = json!(1);
                answer["id"] = json!(request.id);
                Some((serde_json::from_value(answer).ok()?, Vec::new()))
            });
        },
        cx,
    );
    assert_eq!(rig.rows(cx).len(), 1);
    cx.simulate_keystrokes("a");
    rig.after("proposals.approve", 1, cx);
    let mut sent = rig.row(1, cx).unwrap();
    sent.state = serde_json::from_value(json!({
        "state": "sent",
        "approval": match &sent.state {
            ProposalState::Sending { approval, .. } => serde_json::to_value(approval).unwrap(),
            other => panic!("{other:?}"),
        },
        "at": "2026-12-15T11:24:02Z",
        "receipt": {"ref": "slack:msg:C0123:1734261840.000200"},
        "confirmed": "bridge"
    }))
    .unwrap();
    rig.push(json!({"change": "removed", "row": sent}), cx);
    assert!(rig.rows(cx).is_empty());
    let inbox = rig.inbox(cx);
    assert_eq!(inbox.read_with(cx, |i, cx| i.showing(cx)), Shows::List);
    assert!(matches!(
        rig.card(cx)
            .read_with(cx, |c, _| c.proposal().brief.state.clone()),
        ProposalState::Sent { .. }
    ));
    inbox.update(cx, |i, cx| i.set_shown(false, cx));
    inbox.update(cx, |i, cx| i.set_shown(true, cx));
    assert_eq!(inbox.read_with(cx, |i, cx| i.showing(cx)), Shows::Behind);
}

/// Rejected, then the card's Restore: `proposals.restore`, and the row is back.
#[gpui::test]
fn restore_brings_a_rejected_row_back(cx: &mut TestAppContext) {
    let before = Arc::new(std::sync::Mutex::new(None::<ProposalBrief>));
    let kept = before.clone();
    let (rig, cx) = rig(
        id(3),
        |_| {},
        move |fake| {
            fake.handle("proposals.restore", move |request| {
                let row = kept.lock().unwrap().clone()?;
                Some((Response::ok(request.id, &row).ok()?, Vec::new()))
            });
        },
        cx,
    );
    *before.lock().unwrap() = rig.row(3, cx);
    cx.simulate_keystrokes("r");
    rig.after("proposals.reject", 1, cx);
    assert!(rig.row(3, cx).is_none());
    rig.card(cx).update(cx, |_, cx| cx.emit(Act::Restore));
    rig.after("proposals.restore", 1, cx);
    assert_eq!(
        rig.sent("proposals.restore")[0].params,
        json!({"id": id(3)})
    );
    assert_eq!(rig.row(3, cx).unwrap().state, ProposalState::Pending);
    assert_eq!(
        rig.card(cx)
            .read_with(cx, |c, _| c.proposal().brief.state.clone()),
        ProposalState::Pending
    );
}

/// Not sent: its Dismiss goes. An outcome not yet known can't be dismissed: Did it post? first.
#[gpui::test]
fn not_sent_dismisses_and_an_unknown_outcome_doesnt(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    let approval = json!({"by": "you", "at": "2026-12-15T11:20:00Z", "revision": 1,
        "idempotency_key": "act_01JFK000000000000000000040",
        "deadline": "2026-12-15T11:35:00Z"});
    let mut row = rig.row(1, cx).unwrap();
    row.state = serde_json::from_value(json!({
        "state": "unknown", "approval": approval, "since": "2026-12-15T11:21:00Z"
    }))
    .unwrap();
    rig.push_row(row.clone(), cx);
    cx.simulate_keystrokes("x");
    rig.card(cx).update(cx, |_, cx| cx.emit(Act::Dismiss));
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(100));
    cx.run_until_parked();
    assert!(
        rig.sent("proposals.dismiss").is_empty(),
        "an unknown outcome dismissed"
    );
    row.state = serde_json::from_value(json!({
        "state": "not_sent", "approval": approval, "at": "2026-12-15T11:24:00Z",
        "precondition": "not_replied_since", "by": "bridge",
        "changed_at": "2026-12-15T10:04:00Z"
    }))
    .unwrap();
    rig.push_row(row.clone(), cx);
    cx.simulate_keystrokes("x");
    rig.after("proposals.dismiss", 1, cx);
    assert_eq!(
        rig.sent("proposals.dismiss")[0].params,
        json!({"id": id(1)})
    );
    // A failed and an expired card have no button on their line, and X still dismisses them.
    for (n, state) in [
        (
            2,
            json!({"state": "failed", "approval": approval, "at": "2026-12-15T11:24:00Z",
            "error": {"code": "gone", "message": "the thread was archived"},
            "confirmed": "bridge"}),
        ),
        (
            3,
            json!({"state": "expired", "approval": approval, "at": "2026-12-15T11:35:00Z"}),
        ),
    ] {
        row.state = serde_json::from_value(state).unwrap();
        rig.push_row(row.clone(), cx);
        cx.simulate_keystrokes("x");
        rig.after("proposals.dismiss", n, cx);
    }
}
