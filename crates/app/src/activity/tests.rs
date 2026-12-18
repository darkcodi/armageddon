use super::fixtures::{page, posted, read};
use super::*;
use crate::{
    api::{
        fake::FakeDaemon,
        store::{Config, StoreHandle},
    },
    clock::Clock,
    keys,
};
use armageddon_proto::local_api::{
    proposals::{Proposal, ProposalState, What},
    wire::{Request, Response, encode_line},
};
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, size};
use serde_json::{Value, json};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

fn attempt() -> ActivityItem {
    page().items.remove(3)
}

fn historical() -> Proposal {
    let p = posted();
    let mut raw = json!(p);
    raw["brief"]["what"]["revision"] = json!(2);
    raw["brief"]["what"]["gist"] = json!({"in":"slack:msg:other","text":"New body"});
    raw["brief"]["place"]["label"] = json!("#another-channel");
    raw["action"]["payload"] = raw["brief"]["what"]["gist"].clone();
    raw["action"]["draft"] = json!({"base_revision":2,"payload":{"text":"Private draft"},"saved_at":"2026-12-16T11:18:00Z"});
    let mut p: Proposal = serde_json::from_value(raw).unwrap();
    let hash = p.payload_hash().unwrap().unwrap();
    let d = p.action.as_mut().unwrap();
    d.payload_hash = hash;
    let mut r = d.revisions[0].clone();
    r.revision = 2;
    r.payload = d.payload.clone();
    r.payload_hash = hash;
    d.revisions.insert(0, r);
    p
}

#[test]
fn only_the_approved_revision_and_matching_thread_are_shown() {
    let h = detail::history(&attempt(), historical()).unwrap();
    let d = h.proposal.action.unwrap();
    assert_eq!(d.payload, posted().action.unwrap().payload);
    assert!(d.draft.is_none());
    assert!(h.proposal.brief.place.is_none() && h.proposal.brief.about.is_none());
    assert_eq!(h.destination.as_deref(), Some("#team-payments"));
    assert_eq!(h.author.as_deref(), Some("Drafted by Drafter"));
    assert_eq!(h.posted_by.unwrap().name, "zzz");
    assert_eq!(
        h.answer.unwrap().text.unwrap().as_str(),
        "Rebased, green now, thanks"
    );
    assert_eq!(d.context.events.len(), 1);
}

#[test]
fn missing_history_contradiction_or_hash_mismatch_has_no_preview() {
    let mut p = historical();
    p.action.as_mut().unwrap().revisions.pop();
    assert!(detail::history(&attempt(), p).is_none());
    let mut p = historical();
    p.action.as_mut().unwrap().revisions[1].payload["text"] = json!("different");
    assert!(detail::history(&attempt(), p).is_none());
    let mut p = posted();
    p.action.as_mut().unwrap().revisions[0].payload["text"] = json!("different");
    assert!(detail::history(&attempt(), p).is_none());
    let mut p = posted();
    let d = p.action.as_mut().unwrap();
    d.payload["text"] = json!("different");
    d.revisions[0].payload = d.payload.clone();
    assert!(detail::history(&attempt(), p).is_none());
}

#[test]
fn retargets_and_changed_sources_never_borrow_another_thread() {
    let mut p = posted();
    p.action.as_mut().unwrap().context.events[0].bridge = "other".parse().unwrap();
    let h = detail::history(&attempt(), p).unwrap();
    assert!(h.answer.is_none() && h.posted_by.is_none());
    assert!(h.proposal.action.unwrap().context.events.is_empty());
    assert!(h.destination.unwrap().starts_with("slack:msg:"));
    let mut p = posted();
    p.action.as_mut().unwrap().context.events[2].event.subject = "slack:msg:other".parse().unwrap();
    assert!(detail::history(&attempt(), p).unwrap().answer.is_none());
    let mut p = posted();
    if let What::Action(a) = &mut p.brief.what {
        a.bridge = "other".parse().unwrap();
    }
    assert!(detail::history(&attempt(), p).is_none());
}

struct Rig {
    view: Entity<Activity>,
    fake: FakeDaemon,
    _dir: tempfile::TempDir,
}

fn wait(cx: &mut VisualTestContext, done: impl Fn(&mut VisualTestContext) -> bool) {
    let (tx, rx) = flume::unbounded();
    let _watch = cx.update(|_, cx| {
        cx.observe(&Store::global(cx).unwrap(), move |_, _| {
            let _ = tx.send(());
        })
    });
    let until = Instant::now() + Duration::from_secs(6);
    loop {
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < until, "Activity did not settle");
        let _ = rx.recv_timeout(Duration::from_millis(20));
    }
}

fn rig(cx: &mut TestAppContext, setup: impl FnOnce(&FakeDaemon)) -> (Rig, &mut VisualTestContext) {
    from_inbox(cx, setup, |_, _| {})
}

fn from_inbox(
    cx: &mut TestAppContext,
    setup: impl FnOnce(&FakeDaemon),
    before: impl FnOnce(&FakeDaemon, &mut VisualTestContext),
) -> (Rig, &mut VisualTestContext) {
    let dir = tempfile::tempdir().unwrap();
    let fake = FakeDaemon::serve(&dir.path().join("api.sock")).unwrap();
    let p = historical();
    fake.handle("proposals.get", move |r| {
        if r.params["id"] != p.brief.id.as_str() {
            return None;
        }
        Some((Response::ok(r.id, &p).ok()?, vec![]))
    });
    setup(&fake);
    let config = Config {
        socket: Ok(fake.path().to_owned()),
        cache: None,
        backoff: vec![Duration::from_secs(1)],
        start_patience: Duration::from_secs(10),
        starter: Arc::new(|| Err(std::io::Error::other("fixture"))),
        binary: None,
    };
    cx.executor().allow_parking();
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::init(cx).unwrap();
        keys::bind(cx);
        cx.set_global(Clock::Fixed("2026-12-15T11:24:00Z".parse().unwrap()));
        let store = cx.new(|cx| Store::live(config, cx));
        cx.set_global(StoreHandle(store));
    });
    let mut root = None;
    let (_, cx) = cx.add_window_view(|w, cx| {
        let shell = crate::app::main_shell(Default::default(), w, cx);
        root = Some(shell.clone());
        gpui_component::Root::new(shell, w, cx)
    });
    cx.simulate_resize(size(px(1440.), px(900.)));
    wait(cx, |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).inbox().is_some())
    });
    before(&fake, cx);
    cx.simulate_keystrokes("g v");
    let view = root.unwrap().read_with(cx, |s, _| s.activity().unwrap());
    wait(cx, |cx| view.read_with(cx, |a, _| a.online));
    (
        Rig {
            view,
            fake,
            _dir: dir,
        },
        cx,
    )
}

impl Rig {
    fn requests(&self, method: &str) -> Vec<Request> {
        self.fake
            .received()
            .into_iter()
            .filter(|r| r.method == method)
            .collect()
    }
    fn send(&self, msg: Value) {
        self.fake.send(&encode_line(&msg).unwrap()).unwrap();
    }
    fn select_post(&self, cx: &mut VisualTestContext) {
        cx.simulate_keystrokes("j down j");
        wait(cx, |cx| {
            self.view
                .read_with(cx, |a, _| matches!(a.detail, Some(Ok(_))))
        });
        assert_eq!(
            self.view.read_with(cx, |a, _| a.selected.clone()),
            Some(attempt().id)
        );
    }
}

fn click(cx: &mut VisualTestContext, label: &'static str) {
    let b = cx
        .debug_bounds(label)
        .unwrap_or_else(|| panic!("missing {label}"));
    cx.simulate_click(b.center(), Default::default());
    cx.run_until_parked();
}

#[gpui::test]
fn keyboard_only_to_the_posted_revision_and_back_never_writes(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    cx.simulate_resize(size(px(1024.), px(680.)));
    r.select_post(cx);
    assert!(cx.debug_bounds("activity-link").is_some());
    cx.simulate_keystrokes("enter");
    assert!(cx.update(|w, cx| r.view.read(cx).detail_focus.is_focused(w)));
    cx.simulate_keystrokes("a e d r x i escape a e d r x i");
    assert!(cx.update(|w, cx| r.view.read(cx).focus.is_focused(w)));
    let body = r.view.read_with(cx, |a, _| {
        a.detail
            .as_ref()
            .unwrap()
            .as_ref()
            .unwrap()
            .proposal
            .action
            .as_ref()
            .unwrap()
            .payload
            .clone()
    });
    assert_eq!(body, posted().action.unwrap().payload);
    cx.simulate_keystrokes("up k");
    assert_eq!(
        r.view.read_with(cx, |a, _| a.selected.clone()),
        Some(page().items[1].id.clone())
    );
    assert!(r.fake.received().iter().all(|r| matches!(
        r.method.as_str(),
        "hello" | "subscribe" | "unsubscribe" | "proposals.get" | "activity.list"
    )));
}

#[gpui::test]
fn source_changes_in_place_without_stealing_the_selection(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    r.select_post(cx);
    let mut push = read("topics/activity.json")["pushes"][1].take();
    push["seq"] = json!(3301);
    r.send(push);
    wait(cx, |cx| r.view.read_with(cx, |a, _| a.serial >= 2));
    r.view.read_with(cx, |a, cx| {
        assert_eq!(a.page.items.len(), 10);
        assert_eq!(a.selected, Some(attempt().id));
        assert_eq!(
            words::line(&a.page.items[1], Clock::current(cx)).state,
            "Recovered"
        );
    });
}

#[gpui::test]
fn offline_keeps_the_selected_history_read_only(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    r.select_post(cx);
    r.fake.hang_up();
    wait(cx, |cx| r.view.read_with(cx, |a, _| !a.online));
    assert!(r.view.read_with(cx, |a, _| matches!(a.detail, Some(Ok(_)))));
    assert!(cx.debug_bounds("activity-filter").is_none());
    cx.simulate_keystrokes("k j a");
    assert!(r.view.read_with(cx, |a, _| a.detail.is_none()));
    cx.executor().advance_clock(Duration::from_secs(1));
    wait(cx, |cx| {
        r.view
            .read_with(cx, |a, _| a.online && matches!(a.detail, Some(Ok(_))))
    });
    assert_eq!(
        r.view.read_with(cx, |a, _| a.selected.clone()),
        Some(attempt().id)
    );
}

fn snapshot(fake: &FakeDaemon, page: ActivityPage) {
    fake.handle("subscribe", move |r| {
        if r.params["topic"] != "activity" {
            return None;
        }
        Some((
            Response::ok(
                r.id,
                &json!({"topic":"activity","seq":3300,"snapshot":page}),
            )
            .ok()?,
            vec![],
        ))
    });
}

fn retry() -> ActivityItem {
    let mut row = json!(attempt());
    row["id"] = json!("actv_01JFA000000000000000000099");
    let mut approval = row["item"]["proposal"]["state"]["approval"].take();
    approval["idempotency_key"] = json!("act_01JFK000000000000000000099");
    row["item"]["proposal"]["state"] =
        json!({"state":"failed","approval":approval,"at":"2026-12-15T10:41:11Z","confirmed":"you"});
    row["item"]["answered"] = Value::Null;
    serde_json::from_value(row).unwrap()
}

#[gpui::test]
fn same_revision_different_keys_keep_independent_outcomes(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        snapshot(
            f,
            ActivityPage {
                items: vec![retry(), attempt()],
                next: None,
            },
        )
    });
    wait(cx, |cx| cx.debug_bounds("activity-title").is_some());
    assert!(cx.debug_bounds("activity-link").is_none());
    cx.simulate_keystrokes("j");
    wait(cx, |cx| cx.debug_bounds("activity-link").is_some());
    let mut change = json!(retry());
    let approval = change["item"]["proposal"]["state"]["approval"].take();
    change["item"]["proposal"]["state"] =
        json!({"state":"unknown","approval":approval,"since":"2026-12-15T10:41:00Z"});
    r.send(json!({"topic":"activity","seq":3301,"data":change}));
    wait(cx, |cx| {
        r.view
            .read_with(cx, |a, _| a.serial == 2 && matches!(a.detail, Some(Ok(_))))
    });
    r.view.read_with(cx, |a, _| {
        assert_eq!(a.current(), Some(&attempt()));
        assert_eq!(a.page.items.len(), 2);
        assert_eq!(
            words::line(&a.page.items[0], jiff::Timestamp::UNIX_EPOCH).state,
            "Outcome unknown"
        );
    });
    cx.simulate_keystrokes("k");
    wait(cx, |cx| {
        r.view.read_with(cx, |a, _| matches!(a.detail, Some(Ok(_))))
    });
    assert!(cx.debug_bounds("activity-link").is_none());
    r.view.read_with(cx, |a, _| {
        let h = a.detail.as_ref().unwrap().as_ref().unwrap();
        assert!(matches!(
            h.proposal.brief.state,
            ProposalState::Unknown { .. }
        ));
        assert!(h.answer.is_none() && h.posted_by.is_none());
    });
}

fn filter(cx: &mut VisualTestContext, i: usize) {
    click(cx, "activity-filter");
    click(cx, format!("activity-filter-{i}").leak());
}

#[gpui::test]
fn each_filter_and_archived_flag_go_to_the_daemon(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with("activity.list", Response::ok(0, &data::empty()).unwrap())
    });
    for (i, expected) in [
        json!({"filter":"as_you"}),
        json!({"filter":"agents"}),
        json!({"filter":"bridges"}),
        json!({"filter":"rules"}),
        json!({"filter":"rules","archived":true}),
        json!({"archived":true}),
    ]
    .iter()
    .enumerate()
    {
        filter(cx, (i + 1) % 6);
        wait(cx, |cx| r.view.read_with(cx, |a, _| !a.paging));
        assert_eq!(r.requests("activity.list")[i].params, *expected);
        assert!(
            r.view
                .read_with(cx, |a, _| a.selected.is_none() && a.detail.is_none())
        );
    }
}

#[gpui::test]
fn older_pages_append_once_and_keep_the_selection(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        snapshot(
            f,
            ActivityPage {
                items: vec![attempt()],
                next: page().next,
            },
        );
        f.silence("activity.list");
    });
    cx.simulate_keystrokes("down down");
    assert!(r.fake.wait_for("activity.list", 1));
    r.send(json!({"id":r.requests("activity.list")[0].id,"result":{"items":[attempt(),retry()]}}));
    wait(cx, |cx| {
        r.view.read_with(cx, |a, _| a.page.items.len() == 2)
    });
    let calls = r.requests("activity.list");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params, json!({"before":"actv-page-2"}));
    assert_eq!(
        r.view.read_with(cx, |a, _| a.selected.clone()),
        Some(attempt().id)
    );
    cx.simulate_keystrokes("j");
    assert_eq!(
        r.view.read_with(cx, |a, _| a.selected.clone()),
        Some(retry().id)
    );
}

#[gpui::test]
fn an_older_filter_answer_never_overwrites_the_new_one(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| f.silence("activity.list"));
    filter(cx, 1);
    assert!(r.fake.wait_for("activity.list", 1));
    filter(cx, 3);
    assert!(r.fake.wait_for("activity.list", 2));
    let req = r.requests("activity.list");
    let source = &page().items[1];
    r.send(json!({"id":req[1].id,"result":{"items":[source]}}));
    wait(cx, |cx| r.view.read_with(cx, |a, _| !a.paging));
    r.send(json!({"id":req[0].id,"result":{"items":[attempt()]}}));
    // Drain the older reply on the same socket without invalidating it
    // through a second guard (a new Activity sequence).
    r.send(read("topics/inbox.json")["pushes"][0].take());
    wait(cx, |cx| {
        cx.update(|_, cx| {
            Store::global(cx)
                .unwrap()
                .read(cx)
                .client()
                .seq(&Topic::Inbox)
                == Some(5121)
        })
    });
    assert_eq!(
        r.view.read_with(cx, |a, _| a.selected.clone()),
        Some(source.id.clone())
    );
}

#[gpui::test]
fn a_late_read_cannot_replace_the_next_attempt(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        snapshot(
            f,
            ActivityPage {
                items: vec![retry(), attempt()],
                next: None,
            },
        );
        f.handle("proposals.get", |_| None);
        f.silence("proposals.get");
    });
    let requests = || {
        r.requests("proposals.get")
            .into_iter()
            .filter(|r| r.params["id"] == posted().brief.id.as_str())
            .collect::<Vec<_>>()
    };
    wait(cx, |_| requests().len() == 1);
    cx.simulate_keystrokes("j");
    wait(cx, |_| requests().len() == 2);
    let calls = requests();
    r.send(json!({"id":calls[1].id,"result":posted()}));
    wait(cx, |cx| {
        r.view.read_with(cx, |a, _| matches!(a.detail, Some(Ok(_))))
    });
    r.send(json!({"id":calls[0].id,"error":{"code":"not_found","message":"gone"}}));
    r.send(json!({"topic":"activity","seq":3301,"data":retry()}));
    wait(cx, |cx| r.view.read_with(cx, |a, _| a.serial == 2));
    r.view.read_with(cx, |a, _| {
        assert_eq!(a.selected, Some(attempt().id));
        assert!(matches!(a.detail, Some(Ok(_))));
    });
}

#[gpui::test]
fn lag_replaces_the_list_and_drops_the_archived_selection(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |_| {});
    r.select_post(cx);
    let mut fresh = page();
    fresh.items.remove(3);
    fresh.next = None;
    let next = fresh.items[3].id.clone();
    snapshot(&r.fake, fresh);
    r.send(json!({"topic":"lagged","data":{"topic":"activity","missed":1031}}));
    wait(cx, |cx| r.view.read_with(cx, |a, _| a.serial >= 2));
    r.view.read_with(cx, |a, _| {
        assert_eq!(a.selected, Some(next));
        assert!(a.detail.is_none());
    });
}

#[gpui::test]
fn a_new_id_is_placed_in_daemon_order_and_keeps_the_selection(cx: &mut TestAppContext) {
    let mut fresh = page();
    fresh.items.insert(0, retry());
    fresh.next = None;
    let (r, cx) = rig(cx, |f| {
        f.answer_with("activity.list", Response::ok(0, &fresh).unwrap())
    });
    r.select_post(cx);
    r.send(json!({"topic":"activity","seq":3301,"data":retry()}));
    wait(cx, |cx| {
        r.view.read_with(cx, |a, _| a.page.items.len() == 11)
    });
    r.view.read_with(cx, |a, _| {
        assert_eq!(a.page, fresh);
        assert_eq!(a.current(), Some(&attempt()));
    });
}

#[gpui::test]
fn the_reviewed_draft_is_the_reply_shown_as_posted(cx: &mut TestAppContext) {
    let edit = read("methods/proposals.edit_and_approve.json");
    let expected = &edit["request"]["params"];
    let (r, cx) = from_inbox(
        cx,
        |fake| {
            let mut inbox = read("topics/inbox.json")["response"]["result"].take();
            let rows = &mut inbox["snapshot"];
            rows["rows"] =
                json!([read("methods/proposals.get.json")["response"]["result"]["brief"]]);
            rows["asks"] = json!([]);
            rows["needs_you"] = json!(1);
            fake.handle("subscribe", move |r| {
                if r.params["topic"] != "inbox" {
                    return None;
                }
                Some((Response::ok(r.id, &inbox).ok()?, vec![]))
            });
        },
        |fake, cx| {
            wait(cx, |cx| {
                cx.debug_bounds("prop_01JFP000000000000000000001-approve")
                    .is_some()
            });
            cx.simulate_keystrokes("a");
            assert!(fake.wait_for("proposals.edit_and_approve", 1));
            let approval = fake
                .received()
                .into_iter()
                .find(|r| r.method == "proposals.edit_and_approve")
                .unwrap();
            assert_eq!(approval.params, *expected);
            let mut sent = edit["response"]["result"].clone();
            sent["state"] = json!({"state":"sent","approval":sent["state"]["approval"],
            "at":"2026-12-15T11:24:01Z","confirmed":"bridge","receipt":{"ref":"slack:msg:C0123:1734259201.000200"}});
            let mut detail = read("methods/proposals.get.json")["response"]["result"].take();
            detail["brief"] = sent.clone();
            let d = &mut detail["action"];
            d["draft"] = Value::Null;
            d["payload"] = approval.params["payload"].clone();
            d["payload_hash"] = approval.params["payload_hash"].clone();
            d["revisions"] = json!([{"revision":2,"payload":d["payload"],"payload_hash":d["payload_hash"],
            "preconditions":d["preconditions"],"at":"2026-12-15T11:24:00Z","by":{"by":"you"}},d["revisions"][0]]);
            fake.answer_with("proposals.get", Response::ok(0, &detail).unwrap());
            let mut row = json!(attempt());
            row["at"] = sent["state"]["at"].clone();
            row["item"] = json!({"type":"action","proposal":sent});
            snapshot(
                fake,
                ActivityPage {
                    items: vec![serde_json::from_value(row).unwrap()],
                    next: None,
                },
            );
        },
    );
    wait(cx, |cx| r.view.read_with(cx, |a, _| a.detail.is_some()));
    r.view.read_with(cx, |a, _| {
        let h = a.detail.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(h.author.as_deref(), Some("Written by you"));
        assert!(matches!(h.proposal.brief.state, ProposalState::Sent { .. }));
        let d = h.proposal.action.as_ref().unwrap();
        assert_eq!(d.payload, expected["payload"]);
        assert_eq!(json!(d.payload_hash), expected["payload_hash"]);
        assert!(d.draft.is_none());
        assert!(h.posted_by.is_none() && h.answer.is_none());
    });
    cx.simulate_keystrokes("a enter a");
    assert_eq!(r.requests("proposals.edit_and_approve").len(), 1);
    assert!(r.requests("proposals.approve").is_empty());
}

#[gpui::test]
fn an_archive_reselection_refreshes_the_outcome(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |fake| {
        fake.answer_with(
            "activity.list",
            Response::ok(
                0,
                &ActivityPage {
                    items: vec![attempt()],
                    next: None,
                },
            )
            .unwrap(),
        )
    });
    filter(cx, 5);
    wait(cx, |cx| cx.debug_bounds("activity-link").is_some());
    let mut changed = retry();
    changed.id = attempt().id;
    r.fake.answer_with(
        "activity.list",
        Response::ok(
            0,
            &ActivityPage {
                items: vec![changed.clone()],
                next: None,
            },
        )
        .unwrap(),
    );
    click(cx, "activity-actv_01JFA000000000000000000006");
    wait(cx, |cx| {
        r.view.read_with(cx, |a, _| a.current() == Some(&changed))
    });
    assert!(cx.debug_bounds("activity-link").is_none());
    assert_eq!(
        r.requests("activity.list")[1].params,
        json!({"archived":true})
    );
}

#[gpui::test]
fn a_push_during_an_older_page_read_supersedes_the_page(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |fake| {
        snapshot(
            fake,
            ActivityPage {
                items: vec![retry()],
                next: page().next,
            },
        );
        fake.silence("activity.list");
    });
    cx.simulate_keystrokes("j");
    assert!(r.fake.wait_for("activity.list", 1));
    r.send(json!({"topic":"activity","seq":3301,"data":attempt()}));
    wait(cx, |cx| r.view.read_with(cx, |a, _| a.serial == 2));
    r.send(json!({"id":r.requests("activity.list")[0].id,"result":{"items":[page().items[1]]}}));
    wait(cx, |_| r.requests("activity.list").len() == 2);
    let current = &r.requests("activity.list")[1];
    assert_eq!(current.params, json!({}));
    r.send(json!({"id":current.id,"result":{"items":[attempt(),retry()]}}));
    wait(cx, |cx| r.view.read_with(cx, |a, _| !a.paging));
    r.view.read_with(cx, |a, _| {
        assert_eq!(a.page.items, vec![attempt(), retry()]);
        assert_eq!(a.current(), Some(&retry()));
    });
}

#[test]
fn edited_context_user_confirmation_and_ambiguous_answers_are_not_receipts() {
    let mut p = posted();
    p.action.as_mut().unwrap().context.events[0].revised_at =
        "2026-12-15T10:59:00Z".parse().unwrap();
    let history = detail::history(&attempt(), p).unwrap();
    assert!(history.proposal.action.unwrap().context.events.is_empty());
    assert!(history.posted_by.is_none() && history.answer.is_none());
    let mut p = posted();
    let events = &mut p.action.as_mut().unwrap().context.events;
    events.push(events[2].clone());
    assert!(detail::history(&attempt(), p).unwrap().answer.is_none());
    let mut row = json!(attempt());
    row["item"]["proposal"]["state"]["confirmed"] = json!("you");
    let row = serde_json::from_value(row).unwrap();
    assert!(detail::link(&row).is_none());
    assert!(detail::history(&row, posted()).unwrap().posted_by.is_none());
}

#[test]
fn an_unwatched_source_did_not_recover() {
    let mut row = read("topics/activity.json")["pushes"][1]["data"].take();
    row["item"]["unwatched"] = json!(true);
    assert_eq!(
        words::line(
            &serde_json::from_value(row).unwrap(),
            jiff::Timestamp::UNIX_EPOCH
        )
        .state,
        "No longer watched"
    );
}

fn enter(cx: &mut VisualTestContext) {
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

#[gpui::test]
fn keyboard_can_filter_without_touching_the_mouse(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with("activity.list", Response::ok(0, &data::empty()).unwrap())
    });
    cx.simulate_keystrokes("shift-tab");
    assert!(cx.update(|w, cx| r.view.read(cx).filter_focus.is_focused(w)));
    enter(cx);
    assert!(cx.debug_bounds("activity-filter-1").is_some());
    // Open, the menu has the focus on its first item.
    cx.simulate_keystrokes("tab");
    enter(cx);
    wait(cx, |cx| r.view.read_with(cx, |a, _| !a.paging));
    assert_eq!(
        r.view.read_with(cx, |a, _| a.query.filter),
        ActivityFilter::AsYou
    );
    assert_eq!(
        r.requests("activity.list")[0].params,
        json!({"filter":"as_you"})
    );
}

#[gpui::test]
fn an_insertion_can_move_the_selected_item_to_the_next_page(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |fake| {
        snapshot(
            fake,
            ActivityPage {
                items: vec![attempt()],
                next: page().next,
            },
        );
        fake.handle("activity.list", |r| {
            let p = if r.params["before"].is_null() {
                ActivityPage {
                    items: vec![retry()],
                    next: page().next,
                }
            } else {
                ActivityPage {
                    items: vec![attempt()],
                    next: None,
                }
            };
            Some((Response::ok(r.id, &p).ok()?, vec![]))
        });
    });
    r.send(json!({"topic":"activity","seq":3301,"data":retry()}));
    wait(cx, |cx| {
        r.view.read_with(cx, |a, _| a.serial == 2 && !a.paging)
    });
    r.view.read_with(cx, |a, _| {
        assert_eq!(a.current(), Some(&attempt()));
        assert_eq!(a.page.items, vec![retry(), attempt()]);
    });
}

#[gpui::test]
fn a_long_detail_scrolls_by_keyboard_and_the_next_starts_at_the_top(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |fake| {
        let mut event = json!(page().items[0]);
        event["item"]["event"]["event"]["text"] = json!("word ".repeat(1800));
        snapshot(
            fake,
            ActivityPage {
                items: vec![serde_json::from_value(event).unwrap(), attempt()],
                next: None,
            },
        );
    });
    cx.simulate_resize(size(px(1024.), px(680.)));
    cx.simulate_keystrokes("enter pagedown");
    assert!(r.view.read_with(cx, |a, _| a.scroll.offset().y < px(0.)));
    cx.simulate_keystrokes("escape j");
    assert_eq!(r.view.read_with(cx, |a, _| a.scroll.offset().y), px(0.));
}

#[gpui::test]
fn a_missing_detail_says_so_and_the_list_is_still_usable(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |fake| {
        fake.handle("proposals.get", |r| {
            Some((Response::ok(r.id, &posted()).ok()?, vec![]))
        });
        snapshot(
            fake,
            ActivityPage {
                items: vec![page().items[8].clone(), attempt()],
                next: None,
            },
        );
    });
    wait(cx, |cx| r.view.read_with(cx, |a, _| a.detail.is_some()));
    assert!(r.view.read_with(cx, |a, _| matches!(
        a.detail,
        Some(Err("The approved version isn’t available"))
    )));
    cx.simulate_keystrokes("j");
    wait(cx, |cx| {
        r.view.read_with(cx, |a, _| matches!(a.detail, Some(Ok(_))))
    });
}

fn move_pay(cx: &mut TestAppContext, guarded: bool, sent: bool) -> (Rig, &mut VisualTestContext) {
    let (page, p) = fixtures::transition(guarded, sent);
    let (r, cx) = rig(cx, |fake| {
        snapshot(fake, page);
        fake.handle("proposals.get", move |r| {
            (r.params["id"] == p.brief.id.as_str())
                .then(|| (Response::ok(r.id, &p).unwrap(), vec![]))
        });
    });
    cx.simulate_resize(size(px(1024.), px(680.)));
    wait(cx, |cx| {
        r.view.read_with(cx, |a, _| matches!(a.detail, Some(Ok(_))))
    });
    cx.simulate_keystrokes("enter");
    assert!(cx.update(|w, cx| r.view.read(cx).detail_focus.is_focused(w)));
    (r, cx)
}

#[gpui::test]
fn transition_shows_the_approved_guard_at_minimum_width(cx: &mut TestAppContext) {
    let (r, cx) = move_pay(cx, true, true);
    let to = cx.debug_bounds("transition-In Review").unwrap();
    let from = cx
        .debug_bounds("transition-In Progress")
        .expect("missing approved prior status");
    assert!(from.right() + px(16.) <= to.left() && to.right() <= px(1024.));
    assert!(cx.debug_bounds("transition-Done").is_none());
    cx.simulate_keystrokes("a e d r x escape");
    let reads = r.requests("proposals.get");
    assert_eq!(
        reads
            .iter()
            .filter(|r| r.params["id"] == "prop_01JFP000000000000000000002")
            .count(),
        1
    );
    assert!(r.fake.received().iter().all(|req| matches!(
        req.method.as_str(),
        "hello" | "subscribe" | "unsubscribe" | "proposals.get" | "activity.list"
    )));
}

#[gpui::test]
fn transition_without_a_guard_has_no_leading_arrow(cx: &mut TestAppContext) {
    let (_r, cx) = move_pay(cx, false, true);
    let to = cx.debug_bounds("transition-In Review").unwrap();
    let row = cx.debug_bounds("transition-row").unwrap();
    assert_eq!(to.left(), row.left(), "orphan arrow before the only status");
    assert!(cx.debug_bounds("transition-Done").is_none());
}

#[gpui::test]
fn transition_not_sent_keeps_the_attempt_separate_from_the_outcome(cx: &mut TestAppContext) {
    let (_r, cx) = move_pay(cx, true, false);
    let result = cx
        .debug_bounds("activity-result-Not sent · ticket status changed")
        .unwrap();
    let from = cx.debug_bounds("transition-In Progress").unwrap();
    let to = cx.debug_bounds("transition-In Review").unwrap();
    assert!(from.right() < to.left() && to.bottom() < result.top());
    assert!(cx.debug_bounds("transition-Blocked").is_none());
    assert!(cx.debug_bounds("transition-Done").is_none());
    assert!(cx.debug_bounds("activity-link").is_none());
}

#[test]
fn transition_uses_only_the_approved_revisions_guard() {
    let (page, mut p) = fixtures::transition(true, false);
    let row = &page.items[0];
    if let What::Action(a) = &mut p.brief.what {
        a.revision = 2;
    }
    let d = p.action.as_mut().unwrap();
    d.preconditions = serde_json::from_value(json!({"ticket_status":"Reopened"})).unwrap();
    d.payload["to_status"] = json!("Done");
    d.payload_hash = armageddon_proto::PayloadHash::of(
        "ticket.transition",
        &d.payload,
        d.preconditions.as_map(),
    )
    .unwrap();
    let mut newer = d.revisions[0].clone();
    newer.revision = 2;
    newer.payload = d.payload.clone();
    newer.preconditions = d.preconditions.clone();
    newer.payload_hash = d.payload_hash;
    d.revisions.insert(0, newer);
    let h = detail::history(row, p.clone()).unwrap();
    let approved = h.proposal.action.unwrap();
    assert_eq!(approved.payload["to_status"], "In Review");
    assert_eq!(
        approved
            .preconditions
            .ticket_status()
            .unwrap()
            .unwrap()
            .as_str(),
        "In Progress"
    );
    assert!(approved.context.objects.is_empty());
    let d = p.action.as_mut().unwrap();
    d.revisions[1].preconditions = d.preconditions.clone();
    assert!(
        detail::history(row, p).is_none(),
        "guard no longer matches the hash"
    );
}

fn push_item(p: &Proposal) -> ActivityItem {
    let mut item = json!(page().items[3]);
    item["item"] = json!({"type":"action","proposal":p.brief});
    serde_json::from_value(item).unwrap()
}

#[test]
fn a_push_says_pushed_and_a_branch_that_moved() {
    let pushes = crate::inbox::push::tests::pushes();
    let (sent, not_sent) = (&pushes[2], &pushes[3]);
    let at = |t: &armageddon_proto::Timestamp| t.as_jiff().strftime("%H:%M").to_string();
    let settled = |p: &Proposal| words::settled(&p.brief.what, &p.brief.state, at);
    assert_eq!(settled(sent).as_deref(), Some("Pushed at 11:31"));
    assert_eq!(
        settled(not_sent).as_deref(),
        Some("Not sent · the branch moved")
    );
    assert_eq!(
        words::line(&push_item(sent), "2026-12-15T11:40:00Z".parse().unwrap()).title,
        "Branch pushed"
    );
    // The remote's confirmation, and one this build doesn't know, read as the bridge's.
    for (confirmed, want) in [
        ("remote", "Sent at 10:41"),
        ("mirror", "Sent at 10:41"),
        ("you", "Sent at 10:41 · confirmed by you"),
    ] {
        let mut p = json!(posted());
        p["brief"]["state"]["confirmed"] = json!(confirmed);
        let p: Proposal = serde_json::from_value(p).unwrap();
        assert_eq!(settled(&p).as_deref(), Some(want), "{confirmed}");
    }
    let mut p = json!(sent);
    p["brief"]["state"] = json!({"state":"failed","approval":p["brief"]["state"]["approval"],
        "at":"2026-12-15T11:31:03Z","confirmed":"you"});
    let p: Proposal = serde_json::from_value(p).unwrap();
    assert_eq!(
        settled(&p).as_deref(),
        Some("Not pushed · confirmed by you")
    );
}

/// The diff is read from the commit the current revision names, so history keeps it only for
/// that revision.
#[test]
fn history_keeps_a_push_diff_only_for_the_revision_approved() {
    let sent = crate::inbox::push::tests::pushes()[2].clone();
    let h = detail::history(&push_item(&sent), sent.clone()).unwrap();
    assert!(h.proposal.action.unwrap().context.push.is_some());
    let mut later = json!(sent);
    later["brief"]["what"]["revision"] = json!(2);
    let r = later["action"]["revisions"][0].clone();
    let mut r2 = r.clone();
    r2["revision"] = json!(2);
    later["action"]["revisions"] = json!([r2, r]);
    let later: Proposal = serde_json::from_value(later).unwrap();
    let h = detail::history(&push_item(&sent), later).unwrap();
    assert!(h.proposal.action.unwrap().context.push.is_none());
}

/// Which of the filter menu's items has the focus.
fn menu_at(r: &Rig, cx: &mut VisualTestContext) -> Option<usize> {
    let items = r.view.read_with(cx, |a, _| a.menu_items.clone());
    cx.update(|w, _| items.iter().position(|h| h.is_focused(w)))
}

#[gpui::test]
fn the_filter_menu_takes_arrows_and_escape_returns_to_its_button(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        f.answer_with("activity.list", Response::ok(0, &data::empty()).unwrap())
    });
    cx.simulate_keystrokes("shift-tab");
    enter(cx);
    assert_eq!(menu_at(&r, cx), Some(0));
    let last = super::list::MENU_ITEMS - 1;
    for (key, at) in [
        ("down", 1),
        ("end", last),
        ("down", 0),
        ("up", last),
        ("home", 0),
    ] {
        cx.simulate_keystrokes(key);
        assert_eq!(menu_at(&r, cx), Some(at), "after {key}");
    }
    assert!(r.requests("activity.list").is_empty());
    cx.simulate_keystrokes("escape");
    assert!(cx.debug_bounds("activity-filter-1").is_none());
    assert!(cx.update(|w, cx| r.view.read(cx).filter_focus.is_focused(w)));
    // Escape again, with no menu: back to the rows, as before.
    cx.simulate_keystrokes("escape");
    assert!(cx.update(|w, cx| r.view.read(cx).focus.is_focused(w)));
}

/// A rule's item says each count it has, in order: hidden, held for you, shown again.
#[test]
fn a_rules_item_says_what_it_held_for_you() {
    let words = |counts: serde_json::Value| {
        let mut item = json!(page().items[3]);
        let mut rule = json!({"type": "rule",
            "rule": {"id": "rule_01JFR000000000000000OPSASK", "name": "Ask before moving OPS tickets"}});
        rule.as_object_mut()
            .unwrap()
            .extend(counts.as_object().unwrap().clone());
        item["item"] = rule;
        let line = words::line(
            &serde_json::from_value(item).unwrap(),
            "2026-12-15T11:40:00Z".parse().unwrap(),
        );
        (line.title, line.state)
    };
    assert_eq!(
        words(json!({"held": 1})),
        ("Rule applied".to_owned(), "1 held for you".to_owned())
    );
    assert_eq!(
        words(json!({"hidden": 2, "held": 1, "shown": 3})).1,
        "2 hidden · 1 held for you · 3 shown again"
    );
    assert_eq!(words(json!({"hidden": 2})).1, "2 hidden");
    assert_eq!(words(json!({"shown": 3})).1, "3 shown again");
}

#[test]
fn a_send_your_rule_stopped_says_so() {
    let item = attempt();
    let armageddon_proto::local_api::activity::Happened::Action { proposal, .. } = &item.item
    else {
        panic!("an action")
    };
    let state = ProposalState::NotSent {
        approval: words::approval(&proposal.state).unwrap().clone(),
        at: "2026-12-15T11:24:00Z".parse().unwrap(),
        precondition: armageddon_proto::vocab::RULE.try_into().unwrap(),
        found: Some("Never post in #random".to_owned()),
        by: armageddon_proto::local_api::proposals::CheckedBy::Daemon,
        changed_at: None,
    };
    assert_eq!(
        words::settled(&proposal.what, &state, |_| String::new()).as_deref(),
        Some("Not sent · your rule")
    );
}

#[test]
fn unknown_reason_shows_in_settled_detail_and_not_the_compact_row() {
    let mut item = json!(attempt());
    let approval = item["item"]["proposal"]["state"]["approval"].take();
    item["item"]["proposal"]["what"]["kind"] = json!("git.push");
    item["item"]["proposal"]["state"] = json!({
        "state": "unknown",
        "approval": approval,
        "since": "2026-12-15T11:31:03Z",
        "reason": "Permission denied (publickey)\u{202e}",
    });
    let row: ActivityItem = serde_json::from_value(item.clone()).unwrap();
    // Compact row stays minimal.
    let line = words::line(&row, jiff::Timestamp::UNIX_EPOCH);
    assert_eq!(line.title, "Push · Outcome unknown");
    assert_eq!(line.state, "Outcome unknown");
    // Detail settled line carries the sanitized reason.
    let Happened::Action { proposal, .. } = &row.item else {
        panic!("an action")
    };
    assert_eq!(
        words::settled(&proposal.what, &proposal.state, |_| String::new()).as_deref(),
        Some("Outcome unknown · Permission denied (publickey)\\u{202e}")
    );
    // Blank or None reason falls back to None (detail uses "Outcome unknown").
    for blank in [Value::Null, json!("   ")] {
        let mut without = item.clone();
        without["item"]["proposal"]["state"]["reason"] = blank;
        let row: ActivityItem = serde_json::from_value(without).unwrap();
        let Happened::Action { proposal, .. } = &row.item else {
            panic!("an action")
        };
        assert_eq!(
            words::settled(&proposal.what, &proposal.state, |_| String::new()),
            None
        );
    }
}

#[gpui::test]
fn activity_detail_draws_lost_push_reason_while_list_stays_minimal(cx: &mut TestAppContext) {
    let mut item = json!(attempt());
    let approval = item["item"]["proposal"]["state"]["approval"].take();
    item["item"]["proposal"]["state"] = json!({
        "state": "unknown",
        "approval": approval,
        "since": "2026-12-15T11:31:03Z",
        "reason": "Permission denied (publickey)",
    });
    let row: ActivityItem = serde_json::from_value(item).unwrap();
    let (r, cx) = rig(cx, |f| {
        snapshot(
            f,
            ActivityPage {
                items: vec![row.clone()],
                next: None,
            },
        )
    });
    wait(cx, |cx| {
        cx.debug_bounds("activity-result-Outcome unknown · Permission denied (publickey)")
            .is_some()
    });
    r.view.read_with(cx, |a, _| {
        assert_eq!(
            words::line(&a.page.items[0], jiff::Timestamp::UNIX_EPOCH).state,
            "Outcome unknown"
        );
    });
}
