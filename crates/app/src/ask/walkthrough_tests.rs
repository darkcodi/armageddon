use super::*;

const REVIEW: &str = "prop_01JFP000000000000000000003";
const INVESTIGATE: &str = "agents.investigate";

pub(super) fn review(r: &Rig, cx: &mut VisualTestContext) {
    let inbox = r.shell.read_with(cx, |s, _| s.inbox.clone());
    inbox.update(cx, |i, cx| i.select(REVIEW.parse().unwrap(), cx));
    let focus = inbox.read_with(cx, |i, _| i.list_focus());
    cx.update(|w, cx| focus.focus(w, cx));
    wait(cx, |cx| {
        r.shell.read_with(cx, |s, cx| {
            matches!(
                s.ask_context(cx).map(|c|c.selection),
                Some(AskSelection::Proposal{id,revision:1}) if id.as_str()==REVIEW
            )
        })
    });
}

fn walkthrough_answer(f: &FakeDaemon) {
    session(f, "idle");
    f.handle("subscribe", move |r| {
        (r.params["topic"]==TOPIC).then(|| {
            let entries = [entry(11,"words","界🔎abcde"),entry(9,"you","Walk me through")];
            (Response::ok(r.id,&json!({"topic":TOPIC,"seq":10,"snapshot":{"head":head("idle"),"entries":entries}})).unwrap(),vec![])
        })
    });
    details(
        f,
        json!([
            {"detail":"walkthrough","n":9,"proposal":REVIEW,"revision":1},
            {"detail":"answer","n":11,"question_n":9,"steps":[
                {"kind":"mr_changes","start":0,"end":2},{"kind":"before_and_after","start":2,"end":3},
                {"kind":"problem","start":3,"end":4},{"kind":"discovery","start":4,"end":5},{"kind":"why_post","start":5,"end":7}
            ]}
        ]),
    );
    f.silence(INVESTIGATE);
}

#[gpui::test]
fn w_uses_the_reviewed_revision_and_singleton_once(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        f.silence(ASK)
    });
    review(&r, cx);
    key(cx, "w", true);
    assert!(r.requests(LOOKUP).is_empty());
    key(cx, "w", false);
    assert!(cx.debug_bounds("ask-panel").is_some());
    wait(cx, |_| !r.requests(ASK).is_empty());
    key(cx, "w", true);
    let calls = r.requests(ASK);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params["expected_session"], ID);
    assert_eq!(
        calls[0].params["turn"],
        json!({"turn":"walkthrough","proposal":REVIEW,"revision":1})
    );
    assert!(r.requests(INVESTIGATE).is_empty());
    assert!(r.requests("proposals.approve").is_empty());
}

#[gpui::test]
fn menu_starts_the_first_turn_and_accepts_only_the_stored_you(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        walkthrough_answer(f);
        empty(f);
        f.answer_with(
            ASK,
            Response::ok(
                0,
                &json!({"session":ID,"entry":entry(9,"you","Walk me through")}),
            )
            .unwrap(),
        )
    });
    review(&r, cx);
    click(cx, "prop_01JFP000000000000000000003-more");
    click(cx, "walkthrough");
    wait(cx, |cx| cx.debug_bounds("walk-body-11-0").is_some());
    let calls = r.requests(ASK);
    assert_eq!(calls.len(), 1);
    assert!(calls[0].params.get("expected_session").is_none());
    assert!(r.panel(cx, |p, _| p.pending.is_none()));
    assert!(r.requests(INVESTIGATE).is_empty());
}

#[gpui::test]
fn the_answer_expands_only_its_steps_and_investigation_is_explicit(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, walkthrough_answer);
    review(&r, cx);
    r.start(cx);
    wait(cx, |cx| r.panel(cx, |p, _| p.read.details.len() == 2));
    click(cx, "walk-step-11-4");
    assert!(cx.debug_bounds("walk-body-11-4").is_some());
    assert!(cx.debug_bounds("walk-body-11-0").is_none());
    assert!(r.requests(INVESTIGATE).is_empty());
    click(cx, "walk-investigate-11");
    wait(cx, |_| !r.requests(INVESTIGATE).is_empty());
    let calls = r.requests(INVESTIGATE);
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].params, json!({"on":{"on":"proposal","id":REVIEW}}));
    assert!(r.requests(ASK).is_empty());
    assert!(r.requests("proposals.approve").is_empty());
}

#[gpui::test]
fn g_w_editor_text_and_a_held_menu_key_never_start_a_turn(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, empty);
    review(&r, cx);
    cx.simulate_keystrokes("g w");
    cx.run_until_parked();
    assert_eq!(r.shell.read_with(cx, |s, _| s.place()), Place::Workstreams);
    cx.simulate_keystrokes("g i");
    review(&r, cx);
    click(cx, "prop_01JFP000000000000000000003-more");
    key(cx, "tab", false);
    key(cx, "enter", true);
    assert!(cx.debug_bounds("walkthrough").is_some());
    key(cx, "escape", false);
    click(cx, "row-prop_01JFP000000000000000000001");
    wait(cx, |cx| {
        cx.debug_bounds("prop_01JFP000000000000000000001-more")
            .is_some()
    });
    cx.simulate_keystrokes("e w");
    cx.run_until_parked();
    assert!(r.shell.read_with(cx, |s, cx| {
        s.inbox.read(cx).card().unwrap().read(cx).editing()
    }));
    assert!(r.requests(LOOKUP).is_empty());
    assert!(r.requests(ASK).is_empty());
    assert!(r.requests(INVESTIGATE).is_empty());
}

#[gpui::test]
fn a_question_in_progress_is_never_traded_for_a_walkthrough(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, empty);
    review(&r, cx);
    r.start(cx);
    r.type_question(cx);
    click(cx, "ask-clear");
    key(cx, PERIOD, false);
    review(&r, cx);
    key(cx, "w", false);
    assert!(
        r.panel(cx, |p, cx| p.input.read(cx).value() == "What changed?"
            && p.chip.is_none()
            && p.walk.is_none())
    );
    assert!(r.requests(ASK).is_empty());
}

#[gpui::test]
fn delayed_discovery_needs_the_same_visit_and_an_untouched_composer(cx: &mut TestAppContext) {
    for change in ["return", "close", "type", "clear"] {
        let (r, cx) = rig(cx, |f| f.silence(LOOKUP));
        review(&r, cx);
        key(cx, "w", false);
        wait(cx, |_| !r.requests(LOOKUP).is_empty());
        match change {
            "return" => {
                click(cx, "row-prop_01JFP000000000000000000001");
                review(&r, cx);
            }
            "close" => key(cx, PERIOD, false),
            "type" => r.type_question(cx),
            _ => click(cx, "ask-clear"),
        }
        r.send(json!({"id":r.requests(LOOKUP)[0].id,"result":{}}));
        wait(cx, |cx| r.panel(cx, |p, _| !p.open || p.read.discovered));
        assert!(r.panel(cx, |p, _| p.walk.is_none()), "{change}");
        assert!(r.requests(ASK).is_empty(), "{change}");
    }
}

#[gpui::test]
fn wrong_receipt_keeps_the_exact_walkthrough_and_start_fresh(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        f.answer_with(
            ASK,
            Response::ok(0, &json!({"session":ID,"entry":entry(15,"you","Other")})).unwrap(),
        )
    });
    review(&r, cx);
    key(cx, "w", false);
    wait(cx, |cx| cx.debug_bounds("ask-discard").is_some());
    key(cx, PERIOD, false);
    review(&r, cx);
    key(cx, "w", false);
    wait(cx, |cx| r.panel(cx, |p, cx| p.read.current(cx).is_some()));
    assert_eq!(r.requests(ASK).len(), 1);
    click(cx, "ask-submit");
    wait(cx, |cx| {
        r.requests(ASK).len() == 2 && cx.debug_bounds("ask-discard").is_some()
    });
    assert_eq!(r.requests(ASK)[0].params, r.requests(ASK)[1].params);
    click(cx, "ask-discard");
    key(cx, "enter", false);
    assert!(r.panel(cx, |p, cx| p.pending.is_none()
        && p.input.read(cx).value().is_empty()));
    assert_eq!(r.requests(ASK).len(), 2);
}

#[gpui::test]
fn a_new_visit_cannot_rearm_a_previous_investigation_button(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, walkthrough_answer);
    review(&r, cx);
    r.start(cx);
    wait(cx, |cx| cx.debug_bounds("walk-investigate-11").is_some());
    click(cx, "row-prop_01JFP000000000000000000001");
    review(&r, cx);
    assert!(cx.debug_bounds("walk-investigate-11").is_none());
    assert!(r.requests(INVESTIGATE).is_empty());
}

#[gpui::test]
fn narrow_follow_up_uses_the_same_session_and_selection(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        walkthrough_answer(f);
        f.silence(ASK)
    });
    review(&r, cx);
    cx.simulate_resize(size(px(1024.), px(680.)));
    r.start(cx);
    wait(cx, |cx| cx.debug_bounds("walk-investigate-11").is_some());
    assert!(
        cx.debug_bounds("walk-investigate-11").unwrap().bottom()
            < cx.debug_bounds("ask-submit").unwrap().top()
    );
    r.type_question(cx);
    assert!(cx.debug_bounds("walk-investigate-11").is_none());
    key(cx, "enter", false);
    wait(cx, |_| !r.requests(ASK).is_empty());
    let calls = r.requests(ASK);
    assert_eq!(calls.len(), 1);
    let q: Ask = serde_json::from_value(calls[0].params.clone()).unwrap();
    assert_eq!(q.expected_session.unwrap().as_str(), ID);
    assert_eq!(
        q.turn,
        AskTurn::Question {
            text: "What changed?".into(),
            selection: AskSelection::Proposal {
                id: REVIEW.parse().unwrap(),
                revision: 1
            }
        }
    );
    assert!(r.requests(INVESTIGATE).is_empty());
}

#[test]
fn scalar_offsets_precede_escaping() {
    let step = WalkthroughStep {
        kind: StepKind::Evidence,
        start: 1,
        end: 4,
    };
    assert_eq!(
        super::super::walkthrough::step_words("🦀界\u{202e}✓end", &step),
        "界\\u{202e}✓"
    );
}

#[gpui::test]
fn older_question_must_match_the_answer_before_the_steps_appear(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        session(f, "idle");
        f.handle("subscribe", |r| {
            let page = json!({"head":head("idle"),"entries":[entry(11,"words","The answer")],"next":"older"});
            (r.params["topic"] == TOPIC).then(|| (
                Response::ok(r.id,&json!({"topic":TOPIC,"seq":10,"snapshot":page})).unwrap(),vec![]
            ))
        });
        f.silence("agents.transcript");
        details(
            f,
            json!([{
                "detail":"answer","n":11,"question_n":4,
                "steps":[{"kind":"summary","start":0,"end":3},{"kind":"reason","start":4,"end":10}]
            }]),
        );
    });
    r.start(cx);
    wait(cx, |cx| {
        r.panel(cx, |p, _| p.read.details.contains_key(&11))
    });
    assert!(cx.debug_bounds("walk-step-11-0").is_none());
    details(
        &r.fake,
        json!([{"detail":"walkthrough","n":4,"proposal":REVIEW,"revision":2}]),
    );
    click(cx, "ask-older");
    wait(cx, |_| !r.requests("agents.transcript").is_empty());
    let id = r.requests("agents.transcript")[0].id;
    r.send(json!({"id":id,"result":{"entries":[entry(4,"you","Walk me through")]}}));
    wait(cx, |cx| cx.debug_bounds("walk-step-11-1").is_some());
    assert!(cx.debug_bounds("walk-investigate-11").is_none());
    r.fake.silence(DETAILS);
    r.send(
        json!({"topic":TOPIC,"seq":11,"data":{"change":"entry","entry":entry(11,"words","new")}}),
    );
    wait(cx, |cx| cx.debug_bounds("walk-step-11-1").is_none());
    assert!(r.requests(INVESTIGATE).is_empty());
}

#[gpui::test]
fn a_different_revision_cannot_offer_investigation(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, |f| {
        walkthrough_answer(f);
        details(
            f,
            json!([
               {"detail":"walkthrough","n":9,"proposal":REVIEW,"revision":2},
               {"detail":"answer","n":11,"question_n":9,"steps":[{"kind":"summary","start":0,"end":2}]}
            ]),
        );
    });
    review(&r, cx);
    r.start(cx);
    wait(cx, |cx| cx.debug_bounds("walk-step-11-0").is_some());
    assert!(cx.debug_bounds("walk-investigate-11").is_none());
    assert!(r.requests(INVESTIGATE).is_empty());
}

#[gpui::test]
fn no_walkthrough_on_a_read_only_socket_or_an_old_daemon(cx: &mut TestAppContext) {
    for legacy in [false, true] {
        let (r, cx) = rig(cx, |f| {
            if legacy {
                f.answer_with(
                    LOOKUP,
                    Response::error(0, ApiError::new(ApiErrorCode::UnknownMethod, "old")),
                )
            } else {
                f.set_hello(
                    Response::ok(
                        1,
                        &json!({"daemon_version":"0.9.0","api_version":1,"capabilities":["read"]}),
                    )
                    .unwrap(),
                )
            }
        });
        review(&r, cx);
        key(cx, "w", false);
        if legacy {
            wait(cx, |cx| r.panel(cx, |p, _| p.read.error.is_some()));
            assert!(r.panel(cx, |p, _| p.walk.is_none()));
        } else {
            assert!(r.requests(LOOKUP).is_empty());
            click(cx, "prop_01JFP000000000000000000003-more");
            assert!(cx.debug_bounds("walkthrough").is_none());
        }
        assert!(r.requests(ASK).is_empty());
    }
}

#[gpui::test]
fn an_investigation_reply_cannot_take_a_follow_up(cx: &mut TestAppContext) {
    let (r, cx) = rig(cx, walkthrough_answer);
    review(&r, cx);
    r.start(cx);
    wait(cx, |cx| cx.debug_bounds("walk-investigate-11").is_some());
    click(cx, "walk-investigate-11");
    wait(cx, |_| !r.requests(INVESTIGATE).is_empty());
    let focus = r.panel(cx, |p, cx| p.input.focus_handle(cx));
    cx.update(|w, cx| focus.focus(w, cx));
    cx.run_until_parked();
    r.type_question(cx);
    let mut investigator = head("idle");
    investigator["role"] = json!("investigator");
    investigator["id"] = json!("ses_01JFN0000000000INVESTIGAT1");
    r.send(json!({"id":r.requests(INVESTIGATE)[0].id,"result":investigator}));
    wait(cx, |cx| {
        cx.update(|_, cx| Store::global(cx).unwrap().read(cx).investigating.is_none())
    });
    assert!(r.panel(cx, |p, cx| p.open
        && p.input.read(cx).value() == "What changed?"));
    assert!(r.requests("agents.get").is_empty());
    assert!(r.requests(ASK).is_empty());
}
