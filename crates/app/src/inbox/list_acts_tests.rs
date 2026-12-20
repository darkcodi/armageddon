//! The Inbox's actions against a fake daemon: what each sends, what its answer does to the
//! list, and the cases where nothing may be sent.

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
    let (rig, cx) = live(change, setup, Duration::from_millis(250), cx);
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

/// The app's main window, live on the fake, with `backoff` between its tries to connect.
fn live(
    change: impl Fn(&mut Proposal) + Send + Sync + 'static,
    setup: impl FnOnce(&FakeDaemon),
    backoff: Duration,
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
        backoff: vec![backoff],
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
        assert!(
            self.fake.wait_for(method, n),
            "{method} ×{n}; had {:?}",
            self.fake
                .received()
                .iter()
                .map(|r| r.method.clone())
                .collect::<Vec<_>>()
        );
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

fn reply_hash(payload: &Value) -> Value {
    let fixture = cards();
    let base = fixture.api.proposals[0].action.as_ref().unwrap();
    json!(
        armageddon_proto::PayloadHash::of("message.reply", payload, base.preconditions.as_map())
            .unwrap()
    )
}

#[gpui::test]
fn a_broadcast_stays_in_view_while_scrolling_to_approve(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        id(1),
        |p| {
            if p.brief.id == id(1) {
                p.brief.about.as_mut().unwrap().display_name = Some("a".repeat(200));
                p.brief.place.as_mut().unwrap().label = "p".repeat(200);
                let detail = p.action.as_mut().unwrap();
                detail.payload["broadcast"] = json!(true);
                detail.payload["text"] = json!("A long raw reply.\n".repeat(70));
            }
        },
        |_| {},
        cx,
    );
    cx.simulate_resize(size(px(1024.), px(680.)));
    let card = rig.card(cx);
    card.update(cx, |c, cx| c.set_view(true, false, false, cx));
    cx.run_until_parked();
    let title = cx.debug_bounds("Reply in thread and channel").unwrap();
    let destination = cx.debug_bounds("reply-destination").unwrap();
    assert!(title.left() >= px(320.) && title.right() <= px(1024.) && title.top() >= px(0.));
    assert_eq!(title.size.height, px(28.));
    assert!(cx.debug_bounds("Thread + channel").is_some());
    let approve = format!("{}-approve", id(1)).leak();
    let start = cx.debug_bounds(approve).unwrap();
    assert!(start.top() > px(680.));
    cx.simulate_event(gpui::ScrollEvent {
        position: gpui::point(px(700.), px(420.)),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-3000.))),
        ..Default::default()
    });
    cx.run_until_parked();
    let button = cx.debug_bounds(approve).unwrap();
    assert!(
        button.bottom() <= px(680.) && button.top() > title.bottom(),
        "{button:?}"
    );
    assert_eq!(cx.debug_bounds("Reply in thread and channel"), Some(title));
    assert_eq!(cx.debug_bounds("reply-destination"), Some(destination));
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    rig.after("proposals.approve", 1, cx);
    let mut expected = cards().api.proposals[0]
        .action
        .as_ref()
        .unwrap()
        .payload
        .clone();
    expected["broadcast"] = json!(true);
    expected["text"] = json!("A long raw reply.\n".repeat(70));
    assert_eq!(
        rig.sent("proposals.approve")[0].params,
        json!({"id":id(1),"revision":1,"payload_hash":reply_hash(&expected)})
    );
}

fn draft_reply(p: &mut Proposal, original: bool, draft: bool) {
    if p.brief.id != id(1) {
        return;
    }
    let detail = p.action.as_mut().unwrap();
    detail.payload["broadcast"] = json!(original);
    let mut payload = detail.payload.clone();
    payload["broadcast"] = json!(draft);
    payload["text"] = json!("As drafted");
    detail.draft = Some(
        serde_json::from_value(json!({
            "base_revision":1,"payload":payload,"saved_at":"2026-12-15T11:20:00Z"
        }))
        .unwrap(),
    );
}

fn approve_reply_draft(broadcast: bool, edit: bool, cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        id(1),
        move |p| draft_reply(p, !broadcast, broadcast),
        |_| {},
        cx,
    );
    let mut row = rig.row(1, cx).unwrap();
    if let What::Action(a) = &mut row.what {
        a.gist["broadcast"] = json!(!broadcast);
    }
    rig.push_row(row, cx);
    let mut payload = cards().api.proposals[0]
        .action
        .as_ref()
        .unwrap()
        .payload
        .clone();
    payload["broadcast"] = json!(broadcast);
    payload["text"] = json!("As drafted");
    if edit {
        type_reply(&rig, cx);
        payload["text"] = json!(format!("As drafted{KEPT}"));
    }
    assert_eq!(cx.debug_bounds("Thread + channel").is_some(), broadcast);
    assert_eq!(
        cx.debug_bounds("Reply in thread and channel").is_some(),
        broadcast
    );
    if edit {
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        });
    } else {
        cx.simulate_keystrokes("a");
    }
    rig.after("proposals.edit_and_approve", 1, cx);
    assert!(rig.sent("proposals.approve").is_empty());
    assert_eq!(
        rig.sent("proposals.edit_and_approve")[0].params,
        json!({
            "id":id(1),"base_revision":1,"payload":payload,"payload_hash":reply_hash(&payload)
        })
    );
}

#[gpui::test]
fn a_broadcast_draft_is_shown_and_hashed_when_approved_with_a(cx: &mut TestAppContext) {
    approve_reply_draft(true, false, cx);
}

#[gpui::test]
fn an_edited_broadcast_draft_keeps_its_audience_and_target(cx: &mut TestAppContext) {
    approve_reply_draft(true, true, cx);
}

#[gpui::test]
fn a_thread_only_draft_replaces_a_broadcast_revision(cx: &mut TestAppContext) {
    approve_reply_draft(false, false, cx);
}

#[gpui::test]
fn a_broadcast_countdown_uses_the_committed_revision_instead_of_the_draft(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |p| draft_reply(p, true, false), |_| {}, cx);
    let mut row = rig.row(1, cx).unwrap();
    row.state = rig.row(5, cx).unwrap().state;
    if let What::Action(a) = &mut row.what {
        a.gist["broadcast"] = json!(true);
    }
    rig.push_row(row, cx);
    let card = rig.card(cx);
    assert!(card.read_with(cx, |c, cx| c.approval(cx).is_none()
        && c.draft().is_none()
        && c.edited_payload(cx).unwrap()["broadcast"] == true));
    assert!(cx.debug_bounds("Reply in thread and channel").is_some());
    cx.simulate_keystrokes("c");
    rig.after("proposals.cancel_countdown", 1, cx);
    assert_eq!(
        rig.sent("proposals.cancel_countdown")[0].params,
        json!({"id":id(1)})
    );
}

#[gpui::test]
fn a_new_broadcast_countdown_names_its_audience_while_detail_loads(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    rig.fake.silence("proposals.get");
    rig.hold.store(true, Ordering::SeqCst);
    let mut row = rig.row(1, cx).unwrap();
    row.state = rig.row(5, cx).unwrap().state;
    if let ProposalState::CountingDown { approval, .. } = &mut row.state {
        approval.revision = 2;
    }
    if let What::Action(a) = &mut row.what {
        a.revision = 2;
        a.gist = json!({"broadcast":true,"in":"slack:msg:C0123:1.2"});
        a.gist_cut = true;
    }
    assert_eq!(row_title(&row, &[]), "Thread + channel");
    let requests = rig.sent("proposals.get").len();
    rig.push_row(row.clone(), cx);
    assert!(cx.debug_bounds("Reply in thread and channel").is_some());
    assert_eq!(
        rig.card(cx)
            .read_with(cx, |c, _| c.reply_target().map(str::to_owned)),
        Some("slack:msg:C0123:1.2".to_owned())
    );
    assert!(
        rig.card(cx)
            .read_with(cx, |c, cx| c.outdated() && c.approval(cx).is_none())
    );
    assert!(rig.fake.wait_for("proposals.get", requests + 1));
    let request = rig.sent("proposals.get").pop().unwrap();
    let mut proposal = cards().api.proposals[0].clone();
    proposal.brief = row;
    proposal.action.as_mut().unwrap().payload = json!({
        "in":"slack:msg:C0123:1.2","text":"The committed reply","broadcast":true
    });
    rig.fake
        .send(&encode_line(&json!({"id":request.id,"result":proposal})).unwrap())
        .unwrap();
    let inbox = rig.inbox(cx);
    until(cx, &[Watched::Inbox(inbox)], |cx| {
        rig.card(cx).read_with(cx, |c, _| !c.outdated())
    });
    assert!(
        rig.card(cx)
            .read_with(cx, |c, cx| c.edited_payload(cx).unwrap()["text"]
                == "The committed reply"
                && c.reply_target() == Some("slack:msg:C0123:1.2"))
    );
    assert!(cx.debug_bounds("Reply in thread and channel").is_some());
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
    let at = crate::inbox::card::tomorrow_nine(cards().now, &TimeZone::system());
    assert_eq!(
        rig.sent("proposals.defer")[0].params,
        json!({"id": id(2), "until": {"on": "time", "at": armageddon_proto::Timestamp::from(at)}})
    );

    inbox.update(cx, |i, cx| i.select(id(4), cx));
    until(cx, &[], |cx| rig.card_ready(cx));
    more::click(cx, "prop_01JFP000000000000000000004-more");
    more::click(cx, "not-like-this");
    rig.after("proposals.feedback", 1, cx);
    assert_eq!(
        rig.sent("proposals.feedback")[0].params,
        json!({"id": id(4), "not_like_this": true})
    );

    click_row(7, cx);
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

/// A refusal uses the app's words and leaves the list alone.
#[gpui::test]
fn a_refusal_keeps_diagnostics_off_the_card_and_changes_no_row(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        id(3),
        |_| {},
        |fake| {
            fake.handle("proposals.reject", |request| {
                let no = ApiError::new(ApiErrorCode::Conflict, "diagnostic-canary");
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
        Some("This decision changed. Review it again.".to_owned())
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

#[gpui::test]
fn go_keys_in_an_edit_are_saved_verbatim_on_navigation(cx: &mut TestAppContext) {
    use crate::shell::Place;

    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("e");
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a"
    } else {
        "ctrl-a"
    });
    cx.simulate_keystrokes("shift-p l e a s e space t r y space a g a i n");
    assert_eq!(rig.shell.read_with(cx, |s, _| s.place()), Place::Inbox);
    let card = rig.card(cx);
    let edited = |cx: &mut VisualTestContext| {
        card.read_with(cx, |c, cx| c.edited_payload(cx).unwrap()["text"].clone())
    };
    assert_eq!(edited(cx), "Please try again");
    cx.simulate_keystrokes("space g i space g p space g v space g w space g");
    assert_eq!(edited(cx), "Please try again gi gp gv gw g");
    assert!(!cx.update(|w, _| w.has_pending_keystrokes()));
    cx.simulate_keystrokes("backspace a");
    assert_eq!(edited(cx), "Please try again gi gp gv gw a");
    assert!(rig.sent("proposals.save_draft").is_empty());
    assert!(rig.sent("proposals.approve").is_empty());
    assert!(rig.sent("proposals.edit_and_approve").is_empty());

    // The edit is still open, but the sidebar now has the keys.
    cx.update(|window, cx| rig.shell.read(cx).row_focus(0).focus(window, cx));
    assert!(card.read_with(cx, |c, _| c.editing()));
    cx.simulate_keystrokes("g a");
    assert_eq!(rig.shell.read_with(cx, |s, _| s.place()), Place::Agents);
    assert!(rig.fake.wait_for("proposals.save_draft", 1));
    let saves = rig.sent("proposals.save_draft");
    assert_eq!(saves.len(), 1);
    assert_eq!(saves[0].params["id"], json!(id(1)));
    assert_eq!(
        saves[0].params["payload"]["text"],
        "Please try again gi gp gv gw a"
    );
    cx.simulate_keystrokes("g i");
    assert_eq!(rig.shell.read_with(cx, |s, _| s.place()), Place::Inbox);
    cx.simulate_keystrokes("g p");
    assert_eq!(rig.shell.read_with(cx, |s, _| s.place()), Place::Pins);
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
    cx.simulate_keystrokes("shift-d");
    more::click(cx, "defer-replies");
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

/// Only the Slack reply waits for you, with either fresh or lagging sources.
fn one_reply(fake: &FakeDaemon, behind: bool) {
    fake.handle("subscribe", move |request| {
        if request.params["topic"] != "inbox" {
            return None;
        }
        let mut answer = golden("topics/inbox.json")["response"].clone();
        let snapshot = &mut answer["result"]["snapshot"];
        snapshot["rows"]
            .as_array_mut()
            .unwrap()
            .retain(|r| r["id"] == json!(id(1)));
        snapshot["asks"] = json!([]);
        snapshot["needs_you"] = json!(1);
        if !behind {
            snapshot["behind"] = json!([]);
        }
        answer["id"] = json!(request.id);
        Some((serde_json::from_value(answer).ok()?, Vec::new()))
    });
}

/// The last row approved, sent and gone: the Inbox says what is left at once, with no card.
#[gpui::test]
fn the_last_row_gone_shows_what_is_left_at_once(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |fake| one_reply(fake, true), cx);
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
    assert_eq!(inbox.read_with(cx, |i, cx| i.showing(cx)), Shows::Behind);
    assert!(inbox.read_with(cx, |i, _| i.card().is_none() && i.selected().is_none()));
}

/// QA's case: a card shown, then every row deferred elsewhere and pushed away. The empty
/// state shows at once, with no card.
#[gpui::test]
fn an_inbox_emptied_under_a_card_shows_its_empty_state(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(8), |_| {}, |_| {}, cx);
    for mut row in rig.rows(cx) {
        row.state = serde_json::from_value(
            json!({"state": "deferred", "until": {"on": "time", "at": "2026-12-16T09:00:00Z"}}),
        )
        .unwrap();
        row.needs_you = false;
        rig.push(json!({"change": "removed", "row": row}), cx);
    }
    // QA’s Inbox held no agent ask. An ask alone still keeps the Inbox open.
    let asks = cx.update(|_, cx| {
        Store::global(cx)
            .and_then(|s| s.read(cx).inbox().map(|i| i.asks.clone()))
            .unwrap_or_default()
    });
    for ask in asks {
        rig.push(json!({"change": "ask_removed", "ask": ask}), cx);
    }
    assert!(rig.rows(cx).is_empty());
    let inbox = rig.inbox(cx);
    assert_eq!(inbox.read_with(cx, |i, cx| i.showing(cx)), Shows::Behind);
    assert!(inbox.read_with(cx, |i, _| i.card().is_none() && i.selected().is_none()));
    assert!(cx.debug_bounds("inbox-rows").is_none(), "no list");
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

/// The daemon's drafts, as the fake keeps them: `save_draft` keeps one (unless refused, or held
/// until released), and `proposals.get` gives it back as the action's draft.
#[derive(Clone, Default)]
struct Drafts {
    kept: Arc<Mutex<HashMap<String, Value>>>,
    refuse: Arc<AtomicBool>,
    hold: Arc<AtomicBool>,
    held: Arc<Mutex<Vec<Request>>>,
    /// Gets held: each with the copy it would have been answered with when it was asked.
    hold_gets: Arc<AtomicBool>,
    held_gets: Arc<Mutex<Vec<(Request, Proposal)>>>,
}

const KEPT: &str = " - kept as a draft";

impl Drafts {
    fn serve(&self, fake: &FakeDaemon) {
        // A held save goes unanswered, never the golden answer.
        if self.hold.load(Ordering::SeqCst) {
            fake.silence("proposals.save_draft");
        }
        let proposals = cards().api.proposals;
        let drafts = self.clone();
        let briefs = proposals.clone();
        fake.handle("proposals.get", move |request| {
            let mut proposal = briefs
                .iter()
                .find(|p| p.brief.id.as_str() == request.params["id"])?
                .clone();
            let kept = drafts.kept.lock().unwrap();
            if let Some(draft) = kept.get(proposal.brief.id.as_str())
                && let Some(detail) = &mut proposal.action
            {
                detail.draft = Some(serde_json::from_value(draft.clone()).unwrap());
            }
            if drafts.hold_gets.load(Ordering::SeqCst) {
                drafts
                    .held_gets
                    .lock()
                    .unwrap()
                    .push((request.clone(), proposal));
                return None;
            }
            Some((Response::ok(request.id, &proposal).ok()?, Vec::new()))
        });
        let drafts = self.clone();
        fake.handle("proposals.save_draft", move |request| {
            if drafts.refuse.load(Ordering::SeqCst) {
                let no = ApiError::new(ApiErrorCode::Conflict, "the proposal changed under you");
                return Some((Response::error(request.id, no), Vec::new()));
            }
            if drafts.hold.load(Ordering::SeqCst) {
                drafts.held.lock().unwrap().push(request.clone());
                return None;
            }
            let brief = drafts.keep(request, &proposals);
            Some((Response::ok(request.id, &brief).ok()?, Vec::new()))
        });
    }

    /// Keeps the draft `request` saves; gives back its row.
    fn keep(&self, request: &Request, proposals: &[Proposal]) -> ProposalBrief {
        let id = request.params["id"].as_str().unwrap().to_owned();
        self.kept.lock().unwrap().insert(
            id.clone(),
            json!({"base_revision": request.params["base_revision"],
                "payload": request.params["payload"], "saved_at": "2026-12-15T11:22:00Z"}),
        );
        proposals
            .iter()
            .find(|p| p.brief.id.as_str() == id)
            .unwrap()
            .brief
            .clone()
    }

    /// From now, gets go unanswered until [`Drafts::release_gets`].
    fn hold_gets(&self, fake: &FakeDaemon) {
        self.hold_gets.store(true, Ordering::SeqCst);
        fake.silence("proposals.get");
    }

    /// The held gets answered now, each with the copy of when it was asked; gets answered at
    /// once again.
    fn release_gets(&self, fake: &FakeDaemon) {
        self.hold_gets.store(false, Ordering::SeqCst);
        fake.speak("proposals.get");
        for (request, proposal) in self.held_gets.lock().unwrap().drain(..) {
            let line = json!({"id": request.id, "result": proposal});
            fake.send(&encode_line(&line).unwrap()).unwrap();
        }
    }

    /// The held saves are kept and answered now.
    fn release(&self, fake: &FakeDaemon) {
        let proposals = cards().api.proposals;
        for request in self.held.lock().unwrap().drain(..) {
            let brief = self.keep(&request, &proposals);
            let line = json!({"id": request.id, "result": brief});
            fake.send(&encode_line(&line).unwrap()).unwrap();
        }
    }
}

/// The shown card's draft's text, if it has one.
fn draft_text(rig: &Rig, cx: &mut VisualTestContext) -> Option<String> {
    rig.card(cx).read_with(cx, |c, _| {
        c.draft()
            .and_then(|d| d.payload["text"].as_str().map(str::to_owned))
    })
}

fn type_reply(rig: &Rig, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes("e");
    cx.run_until_parked();
    cx.simulate_keystrokes("end");
    cx.simulate_input(KEPT);
    cx.run_until_parked();
    assert!(rig.card(cx).read_with(cx, |c, cx| {
        c.edited_payload(cx).unwrap()["text"]
            .as_str()
            .unwrap()
            .ends_with(KEPT)
    }));
}

/// E on row 1, `KEPT` typed at the end, then a click on row 2: the edit is saved as the draft.
fn edit_and_leave(rig: &Rig, cx: &mut VisualTestContext) {
    type_reply(rig, cx);
    click_row(2, cx);
    assert!(rig.fake.wait_for("proposals.save_draft", 1));
}

/// Waits for row `n`'s card to show.
fn shows(rig: &Rig, n: u8, cx: &mut VisualTestContext) {
    let inbox = rig.inbox(cx);
    until(cx, &[Watched::Inbox(inbox.clone())], |cx| {
        cx.update(|_, cx| {
            inbox
                .read(cx)
                .shown_card()
                .is_some_and(|c| c.read(cx).proposal().brief.id == id(n))
        })
    });
}

/// Whether row 1's last save has been answered.
fn saved(rig: &Rig, cx: &mut VisualTestContext) -> bool {
    rig.inbox(cx).read_with(cx, |i, _| {
        i.saving
            .get(&id(1))
            .is_some_and(|(_, s)| s.clone().now_or_never().is_some())
    })
}

/// QA's case: an edit left for another row, then the row opened again, shows the draft; E
/// opens on it, and A sends its text on its base revision.
#[gpui::test]
fn a_draft_left_shows_when_its_row_is_opened_again(cx: &mut TestAppContext) {
    let drafts = Drafts::default();
    let (rig, cx) = rig(id(1), |_| {}, |f| drafts.serve(f), cx);
    edit_and_leave(&rig, cx);
    shows(&rig, 2, cx);
    until(cx, &[], |cx| saved(&rig, cx));
    // The copy cached without the draft is gone: it never shows again.
    let cached = rig.inbox(cx).read_with(cx, |i, _| {
        i.cache.keys().filter(|(i, _)| *i == id(1)).count()
    });
    assert_eq!(cached, 0);
    click_row(1, cx);
    shows(&rig, 1, cx);
    let card = rig.card(cx);
    until(cx, &[Watched::Card(card)], |cx| {
        draft_text(&rig, cx).is_some()
    });
    assert!(draft_text(&rig, cx).unwrap().ends_with(KEPT));

    cx.simulate_keystrokes("e");
    cx.run_until_parked();
    let field = rig.card(cx).read_with(cx, |c, cx| c.edited_payload(cx));
    assert!(field.unwrap()["text"].as_str().unwrap().ends_with(KEPT));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    cx.simulate_keystrokes("a");
    rig.after("proposals.edit_and_approve", 1, cx);
    let sent = &rig.sent("proposals.edit_and_approve")[0].params;
    assert!(
        sent["payload"]["text"].as_str().unwrap().ends_with(KEPT),
        "{sent}"
    );
    assert_eq!(sent["base_revision"], 1);
    assert!(rig.sent("proposals.approve").is_empty());
}

/// Back on the row before its save is answered: the cached copy shows at once, no read of it
/// goes until the save is answered (the daemon answers calls in any order), and then the card
/// shows the draft.
#[gpui::test]
fn a_row_opened_while_its_draft_saves_reads_it_after(cx: &mut TestAppContext) {
    let drafts = Drafts::default();
    drafts.hold.store(true, Ordering::SeqCst);
    let (rig, cx) = rig(id(1), |_| {}, |f| drafts.serve(f), cx);
    edit_and_leave(&rig, cx);
    shows(&rig, 2, cx);
    let gets = |rig: &Rig| {
        rig.sent("proposals.get")
            .iter()
            .filter(|r| r.params["id"] == json!(id(1)))
            .count()
    };
    let before = gets(&rig);
    click_row(1, cx);
    shows(&rig, 1, cx);
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(150));
    cx.run_until_parked();
    assert_eq!(draft_text(&rig, cx), None, "the cached copy, at once");
    assert_eq!(gets(&rig), before, "no read before the save is answered");

    drafts.release(&rig.fake);
    let card = rig.card(cx);
    until(cx, &[Watched::Card(card)], |cx| {
        draft_text(&rig, cx).is_some_and(|t| t.ends_with(KEPT))
    });
    assert_eq!(gets(&rig), before + 1);
}

/// A refused save: the row opened again shows what the daemon has, and A approves it.
#[gpui::test]
fn a_refused_draft_leaves_the_original(cx: &mut TestAppContext) {
    let drafts = Drafts::default();
    drafts.refuse.store(true, Ordering::SeqCst);
    let (rig, cx) = rig(id(1), |_| {}, |f| drafts.serve(f), cx);
    edit_and_leave(&rig, cx);
    shows(&rig, 2, cx);
    until(cx, &[], |cx| saved(&rig, cx));
    click_row(1, cx);
    shows(&rig, 1, cx);
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(150));
    cx.run_until_parked();
    assert_eq!(draft_text(&rig, cx), None);
    cx.simulate_keystrokes("a");
    rig.after("proposals.approve", 1, cx);
    assert!(rig.sent("proposals.edit_and_approve").is_empty());
}

/// A draft saved elsewhere (armctl, another window) shows when its row is opened again.
#[gpui::test]
fn a_draft_saved_elsewhere_shows_when_its_row_is_opened_again(cx: &mut TestAppContext) {
    let drafts = Drafts::default();
    let (rig, cx) = rig(id(1), |_| {}, |f| drafts.serve(f), cx);
    rig.inbox(cx).update(cx, |i, cx| i.select(id(2), cx));
    shows(&rig, 2, cx);
    drafts.kept.lock().unwrap().insert(
        id(1).to_string(),
        json!({"base_revision": 1, "payload": {"text": "From armctl."},
            "saved_at": "2026-12-15T11:22:00Z"}),
    );
    click_row(1, cx);
    shows(&rig, 1, cx);
    let card = rig.card(cx);
    until(cx, &[Watched::Card(card)], |cx| {
        draft_text(&rig, cx).as_deref() == Some("From armctl.")
    });
}

fn cached(rig: &Rig, n: u8, cx: &mut VisualTestContext) -> usize {
    rig.inbox(cx).read_with(cx, |i, _| {
        i.cache.keys().filter(|(i, _)| *i == id(n)).count()
    })
}

fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    std::thread::sleep(Duration::from_millis(150));
    cx.run_until_parked();
}

/// A read asked before a draft was saved, answered after it (the daemon answers in any order),
/// has no draft: it isn't cached, and the row opened again isn't drawn from it. Leaving the
/// Inbox keeps the draft and leaves the card's check out.
#[gpui::test]
fn a_read_answered_after_a_newer_save_is_not_kept(cx: &mut TestAppContext) {
    let drafts = Drafts::default();
    let (rig, cx) = rig(id(1), |_| {}, |f| drafts.serve(f), cx);
    click_row(2, cx);
    shows(&rig, 2, cx);
    // Opened from the cache: its check's get is held, as it was asked (no draft).
    drafts.hold_gets(&rig.fake);
    click_row(1, cx);
    shows(&rig, 1, cx);
    assert!(rig.fake.wait_for("proposals.get", 1));
    settle(cx);
    let asked = drafts.held_gets.lock().unwrap().len();
    assert!(asked >= 1, "the check's get is out");
    // The save, answered first.
    cx.simulate_keystrokes("e");
    cx.run_until_parked();
    cx.simulate_keystrokes("end");
    cx.simulate_input(KEPT);
    cx.run_until_parked();
    let inbox = rig.inbox(cx);
    inbox.update(cx, |i, cx| i.set_shown(false, cx));
    assert!(rig.fake.wait_for("proposals.save_draft", 1));
    until(cx, &[], |cx| saved(&rig, cx));
    assert_eq!(cached(&rig, 1, cx), 0);
    // Then the get, with its copy from before the save.
    drafts.release_gets(&rig.fake);
    settle(cx);
    assert_eq!(
        cached(&rig, 1, cx),
        0,
        "no copy older than the draft is kept"
    );

    inbox.update(cx, |i, cx| i.set_shown(true, cx));
    click_row(2, cx);
    shows(&rig, 2, cx);
    drafts.hold_gets(&rig.fake);
    click_row(1, cx);
    settle(cx);
    let shown = rig.inbox(cx).read_with(cx, |i, cx| {
        i.shown_card()
            .map(|c| c.read(cx).proposal().brief.id.clone())
    });
    assert_ne!(shown, Some(id(1)), "not drawn from the old copy");
    drafts.release_gets(&rig.fake);
    shows(&rig, 1, cx);
    let card = rig.card(cx);
    until(cx, &[Watched::Card(card)], |cx| {
        draft_text(&rig, cx).is_some_and(|t| t.ends_with(KEPT))
    });
}

/// A draft saved elsewhere, read while you type in the card: the card isn't replaced, and
/// your words stay.
#[gpui::test]
fn a_check_never_replaces_a_card_being_edited(cx: &mut TestAppContext) {
    let drafts = Drafts::default();
    let (rig, cx) = rig(id(1), |_| {}, |f| drafts.serve(f), cx);
    click_row(2, cx);
    shows(&rig, 2, cx);
    drafts.kept.lock().unwrap().insert(
        id(1).to_string(),
        json!({"base_revision": 1, "payload": {"text": "From armctl."},
            "saved_at": "2026-12-15T11:22:00Z"}),
    );
    drafts.hold_gets(&rig.fake);
    click_row(1, cx);
    shows(&rig, 1, cx);
    let before = rig.card(cx);
    cx.simulate_keystrokes("e");
    cx.run_until_parked();
    cx.simulate_keystrokes("end");
    cx.simulate_input(" - mine");
    cx.run_until_parked();
    let typed = before.read_with(cx, |c, cx| c.edited_payload(cx));
    assert!(typed.is_some(), "editing");
    drafts.release_gets(&rig.fake);
    settle(cx);
    let after = rig.card(cx);
    assert_eq!(after.entity_id(), before.entity_id(), "the card stays");
    assert_eq!(after.read_with(cx, |c, cx| c.edited_payload(cx)), typed);
    assert!(after.read_with(cx, |c, _| c.editing()));
}

/// Clicks row `n`.
fn click_row(n: u8, cx: &mut VisualTestContext) {
    let at = cx
        .debug_bounds(format!("row-{}", id(n)).leak())
        .unwrap()
        .center();
    cx.simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
}

fn selected(rig: &Rig, cx: &mut VisualTestContext) -> Option<ProposalId> {
    rig.inbox(cx).read_with(cx, |i, _| i.selected().cloned())
}

/// A click on a row keeps the keys in the list, its card not yet read or cached: J goes on,
/// and R rejects the row clicked.
#[gpui::test]
fn a_click_on_a_row_keeps_the_keys_in_the_list(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    click_row(2, cx);
    shows(&rig, 2, cx);
    cx.simulate_keystrokes("j");
    assert_eq!(selected(&rig, cx), Some(id(3)));
    click_row(1, cx);
    shows(&rig, 1, cx);
    cx.simulate_keystrokes("j");
    assert_eq!(selected(&rig, cx), Some(id(2)));
    click_row(1, cx);
    shows(&rig, 1, cx);
    cx.simulate_keystrokes("r");
    rig.after("proposals.reject", 1, cx);
    assert_eq!(rig.sent("proposals.reject")[0].params, json!({"id": id(1)}));
}

/// Restore, a button that goes once pressed: the keys go to the list, and J goes on.
#[gpui::test]
fn a_button_that_goes_leaves_the_keys_with_the_list(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        id(1),
        |_| {},
        |f| {
            let proposals = cards().api.proposals;
            f.handle("proposals.restore", move |request| {
                let brief = proposals
                    .iter()
                    .find(|p| p.brief.id.as_str() == request.params["id"])?
                    .brief
                    .clone();
                Some((Response::ok(request.id, &brief).ok()?, Vec::new()))
            });
        },
        cx,
    );
    let mut row = rig.row(1, cx).unwrap();
    row.state = serde_json::from_value(
        json!({"state": "deferred", "until": {"on": "time", "at": "2026-12-16T09:00:00Z"}}),
    )
    .unwrap();
    row.needs_you = false;
    rig.push_row(row, cx);
    // A button takes the keys only by Tab: the card's, then Tab to Restore, its one button.
    cx.simulate_keystrokes("enter tab");
    let card = rig.card(cx);
    let on_restore = cx.update(|window, cx| {
        let held = window.focused(cx);
        held.is_some_and(|f| {
            f != card.focus_handle(cx) && card.focus_handle(cx).contains(&f, window)
        })
    });
    assert!(on_restore, "Restore holds the keys");
    // A button presses on Enter's release (Space shows the card's details).
    let enter = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: enter.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
    rig.after("proposals.restore", 1, cx);
    cx.run_until_parked();
    cx.simulate_keystrokes("j");
    assert_ne!(selected(&rig, cx), Some(id(1)), "J goes on");
}

/// The card with the keys, replaced by its row's newer revision: the new card has them, and
/// Esc gives them to the list.
#[gpui::test]
fn a_card_replaced_by_its_newer_revision_keeps_the_keys(cx: &mut TestAppContext) {
    let second = Arc::new(AtomicBool::new(false));
    let revised = second.clone();
    let (rig, cx) = rig(
        id(1),
        move |p| {
            if revised.load(Ordering::SeqCst)
                && p.brief.id == id(1)
                && let armageddon_proto::local_api::proposals::What::Action(a) = &mut p.brief.what
            {
                a.revision = 2;
            }
        },
        |_| {},
        cx,
    );
    second.store(true, Ordering::SeqCst);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let old = rig.card(cx);
    assert!(cx.update(|window, cx| old.focus_handle(cx).is_focused(window)));
    let mut row = rig.row(1, cx).unwrap();
    if let armageddon_proto::local_api::proposals::What::Action(a) = &mut row.what {
        a.revision = 2;
    }
    rig.push_row(row, cx);
    let inbox = rig.inbox(cx);
    until(cx, &[Watched::Inbox(inbox.clone())], |cx| {
        cx.update(|_, cx| {
            inbox
                .read(cx)
                .shown_card()
                .is_some_and(|c| c.entity_id() != old.entity_id())
        })
    });
    let new = rig.card(cx);
    assert!(cx.update(|window, cx| new.focus_handle(cx).is_focused(window)));
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(cx.update(|window, cx| inbox.read(cx).list_focus().is_focused(window)));
}

/// "Open settings" on a bridge's setup suggestion opens Settings at that bridge, whatever
/// the accept's answer, from the button and from A; a refusal shows on the card.
#[gpui::test]
fn open_settings_on_a_setup_suggestion_opens_its_bridge(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(8), |_| {}, |_| {}, cx);
    cx.update(|_, cx| crate::app::windows_for_tests(cx));
    let at = cx
        .debug_bounds(format!("{}-accept", id(8)).leak())
        .expect("Open settings")
        .center();
    cx.simulate_click(at, gpui::Modifiers::none());
    assert!(rig.fake.wait_for("suggestions.accept", 1));
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| crate::app::settings_page(cx)),
        Some(crate::settings_window::Page::Bridge(
            "confluence".parse().unwrap()
        ))
    );
}

/// A on the setup suggestion opens it too, and a refused accept still opens it and shows the
/// daemon's words on the card.
#[gpui::test]
fn a_on_a_setup_suggestion_opens_its_bridge_even_refused(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        id(8),
        |_| {},
        |f| {
            f.handle("suggestions.accept", |request| {
                let no = ApiError::new(ApiErrorCode::Conflict, "the bridge went away");
                Some((Response::error(request.id, no), Vec::new()))
            });
        },
        cx,
    );
    cx.update(|_, cx| crate::app::windows_for_tests(cx));
    cx.simulate_keystrokes("a");
    rig.after("suggestions.accept", 1, cx);
    assert_eq!(
        cx.update(|_, cx| crate::app::settings_page(cx)),
        Some(crate::settings_window::Page::Bridge(
            "confluence".parse().unwrap()
        ))
    );
    let refusal = rig
        .card(cx)
        .read_with(cx, |c, _| c.refusal().map(str::to_owned));
    assert_eq!(
        refusal.as_deref(),
        Some("This decision changed. Review it again.")
    );
}

/// Neither A nor an Accept already emitted by the button can reopen Settings after setup ends.
fn setup_stays_closed(rig: &Rig, cx: &mut VisualTestContext) {
    rig.fake.silence("suggestions.accept");
    cx.simulate_keystrokes("a");
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| crate::app::settings_page(cx)), None);
    rig.card(cx).update(cx, |_, cx| cx.emit(Act::Accept));
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| crate::app::settings_page(cx)), None);
    assert!(!rig.card(cx).read_with(cx, |c, _| c.busy()));
    assert!(rig.sent("suggestions.accept").is_empty());
}

#[gpui::test]
fn a_withdrawn_setup_stays_closed(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(8), |_| {}, |_| {}, cx);
    cx.update(|_, cx| crate::app::windows_for_tests(cx));
    withdraw(&rig, 8, cx);
    setup_stays_closed(&rig, cx);
}

#[gpui::test]
fn a_dismissed_setup_stays_closed(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(8), |_| {}, |_| {}, cx);
    cx.update(|_, cx| crate::app::windows_for_tests(cx));
    let mut row = rig.row(8, cx).unwrap();
    row.state = ProposalState::Dismissed {
        at: "2026-12-15T23:28:00Z".parse().unwrap(),
    };
    row.needs_you = false;
    rig.push(json!({"change":"removed","row":row}), cx);
    assert!(rig.card(cx).read_with(cx, |c, _| matches!(
        c.proposal().brief.state,
        ProposalState::Dismissed { .. }
    )));
    setup_stays_closed(&rig, cx);
}

#[gpui::test]
fn dismissing_a_pending_setup_leaves_settings_closed(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(8), |_| {}, |_| {}, cx);
    cx.update(|_, cx| crate::app::windows_for_tests(cx));
    cx.simulate_keystrokes("x");
    assert!(rig.fake.wait_for("proposals.dismiss", 1));
    assert_eq!(cx.update(|_, cx| crate::app::settings_page(cx)), None);
    assert!(rig.sent("suggestions.accept").is_empty());
}

#[gpui::test]
fn accept_does_nothing_on_a_pending_action(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    rig.fake.silence("suggestions.accept");
    rig.card(cx).update(cx, |_, cx| cx.emit(Act::Accept));
    cx.run_until_parked();
    assert!(!rig.card(cx).read_with(cx, |c, _| c.busy()));
    assert!(rig.sent("suggestions.accept").is_empty());
}

/// The Inbox's subscribe answered with no rows and no asks; `behind` kept or emptied.
fn empty_inbox(fake: &FakeDaemon, behind: bool) {
    fake.handle("subscribe", move |request| empty_answer(request, behind));
}

/// The Inbox's subscribe answered empty; anything else the golden answer.
fn empty_answer(request: &Request, behind: bool) -> Option<(Response, Vec<Vec<u8>>)> {
    {
        if request.params["topic"] != "inbox" {
            return None;
        }
        let mut answer = golden("topics/inbox.json")["response"].clone();
        let snapshot = &mut answer["result"]["snapshot"];
        snapshot["rows"] = json!([]);
        snapshot["asks"] = json!([]);
        snapshot["needs_you"] = json!(0);
        if !behind {
            snapshot["behind"] = json!([]);
        }
        answer["id"] = json!(request.id);
        Some((serde_json::from_value(answer).ok()?, Vec::new()))
    }
}

fn showing(rig: &Rig, cx: &mut VisualTestContext) -> Shows {
    rig.inbox(cx).read_with(cx, |i, cx| i.showing(cx))
}

/// An empty Inbox while the daemon isn't answering is Offline, never what it was: then, back
/// online, it is that again.
fn offline_then_back(behind: bool, was: Shows, cx: &mut TestAppContext) {
    let (rig, cx) = live(
        |_| {},
        |f| empty_inbox(f, behind),
        Duration::from_secs(1),
        cx,
    );
    until(cx, &[], |cx| showing(&rig, cx) == was);
    rig.fake.hang_up();
    until(cx, &[], |cx| showing(&rig, cx) == Shows::Offline);
    // The next try to connect.
    cx.executor().advance_clock(Duration::from_secs(1));
    until(cx, &[], |cx| showing(&rig, cx) == was);
}

#[gpui::test]
fn a_quiet_inbox_offline_reads_as_offline(cx: &mut TestAppContext) {
    offline_then_back(false, Shows::Quiet, cx);
}

#[gpui::test]
fn an_inbox_behind_offline_reads_as_offline(cx: &mut TestAppContext) {
    offline_then_back(true, Shows::Behind, cx);
}

/// While the quiet Inbox shows, it redraws as time passes, so "checked …" ages; away, it
/// doesn't.
#[gpui::test]
fn a_quiet_inbox_ages(cx: &mut TestAppContext) {
    let (rig, cx) = live(
        |_| {},
        |f| empty_inbox(f, false),
        Duration::from_secs(1),
        cx,
    );
    until(cx, &[], |cx| showing(&rig, cx) == Shows::Quiet);
    let inbox = rig.inbox(cx);
    assert!(inbox.read_with(cx, |i, _| i.aging()));
    let redrawn = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = redrawn.clone();
    let _watch = cx.update(|_, cx| {
        cx.observe(&inbox, move |_, _| {
            counted.fetch_add(1, Ordering::SeqCst);
        })
    });
    cx.executor().advance_clock(AGE);
    cx.run_until_parked();
    assert!(redrawn.load(Ordering::SeqCst) > 0, "redrawn as time passes");
    inbox.update(cx, |i, cx| i.set_shown(false, cx));
    until(cx, &[], |cx| !inbox.read_with(cx, |i, _| i.aging()));
}

/// An Inbox the daemon refused, then the daemon gone: Offline, never the refusal. Back, it
/// shows what the daemon then says.
#[gpui::test]
fn an_unreadable_inbox_offline_reads_as_offline(cx: &mut TestAppContext) {
    let refuse = Arc::new(AtomicBool::new(true));
    let refusing = refuse.clone();
    let (rig, cx) = live(
        |_| {},
        move |f| {
            f.handle("subscribe", move |request| {
                if request.params["topic"] == "inbox" && refusing.load(Ordering::SeqCst) {
                    let no = ApiError::new(ApiErrorCode::Forbidden, "the inbox is not yours");
                    return Some((Response::error(request.id, no), Vec::new()));
                }
                empty_answer(request, false)
            });
        },
        Duration::from_secs(1),
        cx,
    );
    until(cx, &[], |cx| {
        matches!(showing(&rig, cx), Shows::Unreadable(_))
    });
    assert_eq!(
        showing(&rig, cx),
        Shows::Unreadable("You don’t have permission to read the Inbox".into())
    );
    rig.fake.hang_up();
    until(cx, &[], |cx| showing(&rig, cx) == Shows::Offline);
    refuse.store(false, Ordering::SeqCst);
    cx.executor().advance_clock(Duration::from_secs(1));
    until(cx, &[], |cx| showing(&rig, cx) == Shows::Quiet);
}

fn withdraw_last_reply(behind: bool, cx: &mut TestAppContext) {
    let drafts = Drafts::default();
    drafts.refuse.store(true, Ordering::SeqCst);
    let (rig, cx) = rig(
        id(1),
        |_| {},
        |fake| {
            one_reply(fake, behind);
            drafts.serve(fake);
        },
        cx,
    );
    let inbox = rig.inbox(cx);
    let card = rig.card(cx);
    type_reply(&rig, cx);
    let gets = rig.sent("proposals.get").len();
    let mut row = rig.row(1, cx).unwrap();
    row.state = ProposalState::Withdrawn {
        bridge_change: None,
        at: "2026-12-15T23:28:00Z".parse().unwrap(),
    };
    row.needs_you = false;
    // A newer final revision must not start a read of the card we're dropping.
    if behind && let What::Action(a) = &mut row.what {
        a.revision += 1;
    }
    rig.push(json!({"change":"removed","row":row}), cx);
    cx.run_until_parked();
    assert_eq!(inbox.read_with(cx, |i, _| i.saves), 0, "started a save");
    assert!(rig.sent("proposals.save_draft").is_empty());
    assert!(card.read_with(cx, |c, _| !c.editing() && c.draft().is_none()));
    assert!(inbox.read_with(cx, |i, _| i.card().is_none()
        && i.selected().is_none()
        && i.fetching.is_none()));
    assert_eq!(rig.sent("proposals.get").len(), gets);
    assert_eq!(
        showing(&rig, cx),
        if behind { Shows::Behind } else { Shows::Quiet }
    );
    assert!(cx.debug_bounds("inbox-rows").is_none());
}

#[gpui::test]
fn withdrawing_the_last_edit_is_quiet_without_saving(cx: &mut TestAppContext) {
    withdraw_last_reply(false, cx);
}

#[gpui::test]
fn withdrawing_the_last_edit_shows_behind_without_saving(cx: &mut TestAppContext) {
    withdraw_last_reply(true, cx);
}

/// Past the snapshot bound is still pending. Keep the draft, without putting the row back.
fn evict_reply(last: bool, cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        id(1),
        |_| {},
        |fake| {
            if last {
                one_reply(fake, false);
            }
            Drafts::default().serve(fake);
        },
        cx,
    );
    type_reply(&rig, cx);
    let row = rig.row(1, cx).unwrap();
    assert!(row.needs_you);
    rig.push(json!({"change":"removed","row":row}), cx);
    let inbox = rig.inbox(cx);
    assert_eq!(inbox.read_with(cx, |i, _| i.saves), 1);
    until(cx, &[], |cx| saved(&rig, cx));
    let sent = rig.sent("proposals.save_draft");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].params["id"], json!(id(1)));
    assert!(
        sent[0].params["payload"]["text"]
            .as_str()
            .unwrap()
            .ends_with(KEPT)
    );
    assert!(rig.row(1, cx).is_none());
    assert_eq!(selected(&rig, cx), (!last).then(|| id(2)));
}

#[gpui::test]
fn evicting_a_pending_edit_saves_and_moves_to_the_next_row(cx: &mut TestAppContext) {
    evict_reply(false, cx);
}

#[gpui::test]
fn evicting_the_only_pending_edit_saves_and_leaves_the_list_empty(cx: &mut TestAppContext) {
    evict_reply(true, cx);
}

#[gpui::test]
fn closing_the_window_keeps_a_pending_edit(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    type_reply(&rig, cx);
    drop(rig.shell);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
    assert!(rig.fake.wait_for("proposals.save_draft", 1));
    let sent = rig
        .fake
        .received()
        .into_iter()
        .find(|r| r.method == "proposals.save_draft")
        .unwrap();
    assert_eq!(sent.params["id"], json!(id(1)));
    assert!(
        sent.params["payload"]["text"]
            .as_str()
            .unwrap()
            .ends_with(KEPT)
    );
}

/// The topic takes `n`'s row out of the Inbox, withdrawn at 23:28 (its bridge removed), and
/// waits until the card shown has it.
fn withdraw(rig: &Rig, n: u8, cx: &mut VisualTestContext) {
    let mut row = rig.row(n, cx).unwrap();
    row.state = ProposalState::Withdrawn {
        bridge_change: None,
        at: "2026-12-15T23:28:00Z".parse().unwrap(),
    };
    row.needs_you = false;
    rig.push(json!({"change": "removed", "row": row}), cx);
    let card = rig.card(cx);
    until(cx, &[Watched::Card(card.clone())], |cx| {
        cx.update(|_, cx| {
            matches!(
                card.read(cx).proposal().brief.state,
                ProposalState::Withdrawn { .. }
            )
        })
    });
    cx.run_until_parked();
}

fn state_words(rig: &Rig, cx: &mut VisualTestContext) -> Option<String> {
    let card = rig.card(cx);
    cx.update(|_, cx| card.read(cx).state_words(&jiff::tz::TimeZone::UTC, cx))
}

/// A card withdrawn while it shows says what happened, draws no Approve, and its keys act on
/// nothing; J goes on as usual (QA 618d953/01).
#[gpui::test]
fn a_card_withdrawn_while_open_says_so_and_offers_nothing(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(3), |_| {}, |_| {}, cx);
    for part in ["approve", "more"] {
        assert!(
            cx.debug_bounds(format!("{}-{part}", id(3)).leak())
                .is_some(),
            "{part} before"
        );
    }
    // ⋯'s Defer, open as it is withdrawn, closes with it.
    cx.simulate_keystrokes("shift-d");
    cx.run_until_parked();
    assert!(rig.card(cx).read_with(cx, |c, _| c.menu_open()));
    withdraw(&rig, 3, cx);
    assert!(rig.card(cx).read_with(cx, |c, _| !c.menu_open()));
    assert_eq!(
        state_words(&rig, cx).as_deref(),
        Some("Withdrawn at 23:28 · GitLab was removed")
    );
    assert!(
        cx.debug_bounds(format!("{}-approve", id(3)).leak())
            .is_none(),
        "no Approve"
    );
    assert!(
        cx.debug_bounds(format!("{}-more", id(3)).leak()).is_none(),
        "no ⋯"
    );
    let before = rig.fake.received().len();
    for keys in ["a", "e", "d", "shift-d", "r", "x"] {
        cx.simulate_keystrokes(keys);
        cx.run_until_parked();
    }
    let card = rig.card(cx);
    assert!(card.read_with(cx, |c, _| !c.editing() && !c.menu_open()));
    let sent: Vec<String> = rig.fake.received()[before..]
        .iter()
        .map(|r| r.method.clone())
        .collect();
    assert!(
        sent.iter().all(|m| !m.starts_with("proposals.")),
        "{sent:?}"
    );
    cx.simulate_keystrokes("j");
    cx.run_until_parked();
    let inbox = rig.inbox(cx);
    assert!(inbox.read_with(cx, |i, _| i.selected().is_some_and(|s| *s != id(3))));
}

/// A refusal goes once the state moves on. Slack's removal
/// withdraws the card, which says so instead.
#[gpui::test]
fn a_refusal_goes_once_the_card_is_withdrawn(cx: &mut TestAppContext) {
    let (rig, cx) = rig(
        id(1),
        |_| {},
        |fake| {
            fake.handle("proposals.approve", |request| {
                let no = serde_json::from_value(json!({
                    "code":"unavailable", "message":"diagnostic-canary", "bridge_change":"removing"
                }))
                .unwrap();
                Some((Response::error(request.id, no), Vec::new()))
            });
        },
        cx,
    );
    cx.simulate_keystrokes("a");
    rig.after("proposals.approve", 1, cx);
    assert_eq!(
        rig.card(cx)
            .read_with(cx, |c, _| c.refusal().map(str::to_owned)),
        Some("The bridge is being removed".to_owned())
    );
    withdraw(&rig, 1, cx);
    assert_eq!(
        rig.card(cx)
            .read_with(cx, |c, _| c.refusal().map(str::to_owned)),
        None
    );
    assert_eq!(
        state_words(&rig, cx).as_deref(),
        Some("Withdrawn at 23:28 · Slack was removed")
    );
}

/// A refusal that comes back after the state moved on is words for a state no longer shown:
/// it isn't drawn.
#[gpui::test]
fn a_refusal_after_the_withdrawal_is_not_shown(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |fake| fake.silence("proposals.approve"), cx);
    let card = rig.card(cx);
    cx.simulate_keystrokes("a");
    assert!(rig.fake.wait_for("proposals.approve", 1));
    cx.run_until_parked();
    assert!(
        card.read_with(cx, |c, _| c.busy()),
        "the approve is on its way"
    );
    withdraw(&rig, 1, cx);
    assert_eq!(rig.card(cx), card, "the same card");
    let request = rig.sent("proposals.approve")[0].id;
    let no = ApiError::new(ApiErrorCode::Conflict, "Slack is being removed");
    rig.fake
        .send(&encode_line(&Response::error(request, no)).unwrap())
        .unwrap();
    until(cx, &[Watched::Card(card.clone())], |cx| {
        cx.update(|_, cx| !card.read(cx).busy())
    });
    assert_eq!(
        card.read_with(cx, |c, _| c.refusal().map(str::to_owned)),
        None
    );
    assert_eq!(
        state_words(&rig, cx).as_deref(),
        Some("Withdrawn at 23:28 · Slack was removed")
    );
}

/// An edit open when the card is withdrawn ends, and no draft is saved: it could never be sent.
#[gpui::test]
fn an_edit_ends_with_no_draft_when_the_card_is_withdrawn(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(1), |_| {}, |_| {}, cx);
    cx.simulate_keystrokes("e");
    cx.run_until_parked();
    cx.simulate_input(" more");
    cx.run_until_parked();
    assert!(rig.card(cx).read_with(cx, |c, _| c.editing()));
    withdraw(&rig, 1, cx);
    assert!(rig.card(cx).read_with(cx, |c, _| !c.editing()));
    cx.simulate_keystrokes("escape");
    cx.simulate_keystrokes("j");
    cx.run_until_parked();
    assert!(rig.sent("proposals.save_draft").is_empty());
}

/// Clicking Re-check on a stale card calls `proposals.recheck` with the proposal's id.
#[gpui::test]
fn recheck_on_stale_card_calls_proposals_recheck(cx: &mut TestAppContext) {
    let target = id(1);
    let (rig, cx) = rig(
        target.clone(),
        |_| {},
        |fake| {
            let mut reply = cards().api.proposals[0].brief.clone();
            reply.id = id(1);
            reply.state = ProposalState::Pending;
            reply.recheck_count = 2;
            let body = serde_json::to_value(reply).unwrap();
            fake.handle("proposals.recheck", move |req| {
                Some((Response::ok(req.id, &body).unwrap(), Vec::new()))
            });
        },
        cx,
    );
    let mut stale_row = cards().api.proposals[0].brief.clone();
    stale_row.id = target.clone();
    stale_row.state = serde_json::from_value(json!({
        "state": "stale",
        "changed": "gitlab:mr:pay/api!118",
        "since": "2026-12-15T11:20:00Z"
    }))
    .unwrap();
    stale_row.recheck_count = 1;
    rig.push_row(stale_row, cx);
    cx.refresh().unwrap();

    let sel: &'static str = format!("{target}-act-0").leak();
    let button = cx.debug_bounds(sel).expect("Re-check button on stale card");
    cx.simulate_click(button.center(), gpui::Modifiers::none());
    until(cx, &[], |_| !rig.sent("proposals.recheck").is_empty());
    let sent = rig.sent("proposals.recheck");
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].params["id"], json!(target.as_str()));
}

/// A suggestion whose facts went away says it is no longer needed.
#[gpui::test]
fn a_withdrawn_suggestion_is_no_longer_needed(cx: &mut TestAppContext) {
    let (rig, cx) = rig(id(6), |_| {}, |_| {}, cx);
    withdraw(&rig, 6, cx);
    assert_eq!(
        state_words(&rig, cx).as_deref(),
        Some("No longer needed at 23:28")
    );
    assert!(
        cx.debug_bounds(format!("{}-accept", id(6)).leak())
            .is_none()
    );
}

#[path = "ask_tests.rs"]
mod asks;

#[path = "investigate_tests.rs"]
mod investigate;

#[path = "more_tests.rs"]
mod more;

#[path = "group_tests.rs"]
mod group;

#[path = "focus_tests.rs"]
mod focus;

#[path = "draft_tests.rs"]
mod drafts;
#[path = "../palette/tests.rs"]
mod palette;

#[path = "menu_tests.rs"]
mod menu;

#[path = "refresh_tests.rs"]
mod refresh;

#[path = "inline_tests.rs"]
mod inline;

#[path = "incident_tests.rs"]
mod incident;
