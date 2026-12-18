use std::fmt::Debug;

use super::*;
use armageddon_proto::local_api::pins::{
    Button, Buttons, CheckItem, Checklist, Choice, MAX_PIN_BYTES,
};

fn t(hm: &str) -> jiff::Timestamp {
    format!("2026-12-17T{hm}:00Z").parse().unwrap()
}

fn ses(n: u32) -> SessionId {
    SessionId::try_from(format!("ses_{n:026}").as_str()).unwrap()
}

fn bid(s: &str) -> BlockId {
    BlockId::try_from(s).unwrap()
}

const WS: &str = "ws_00000000000000000000000001";

fn store() -> Store {
    let s = Store::open_in_memory().unwrap();
    s.connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'PAY-42 Refund rounding', 'doing', 0, 0)",
            [WS],
        )
        .unwrap();
    s
}

/// Session `n`, working, in `role`.
fn session(s: &Store, n: u32, role: &str) {
    s.connection()
        .execute(
            "INSERT INTO agent_sessions (id, role, cwd, claude, model, state, state_name,
               started_at, ran_ms, host)
             VALUES (?1, ?2, '', ?1, '', '{\"state\":\"working\"}', 'working', 0, 0, '{}')",
            params![ses(n).as_str(), role],
        )
        .unwrap();
}

fn end(s: &Store, n: u32) {
    s.connection()
        .execute(
            "UPDATE agent_sessions SET state='{\"state\":\"done\"}', state_name='done',
               ended_at=1 WHERE id=?1",
            [ses(n).as_str()],
        )
        .unwrap();
}

/// Queued again, as a message to an ended session does.
fn again(s: &Store, n: u32) {
    s.connection()
        .execute(
            "UPDATE agent_sessions SET state='{\"state\":\"queued\"}', state_name='queued',
               ended_at=NULL WHERE id=?1",
            [ses(n).as_str()],
        )
        .unwrap();
}

fn text(s: &str) -> Block {
    Block::Text {
        markdown: s.to_owned(),
    }
}

fn choice(id: &str, question: &str, choices: &[&str]) -> Block {
    Block::Choice(Choice {
        id: bid(id),
        question: question.to_owned(),
        choices: choices.iter().map(|&c| c.to_owned()).collect(),
        chosen: None,
    })
}

fn buttons(id: &str, labels: &[&str]) -> Block {
    Block::Buttons(Buttons {
        id: bid(id),
        buttons: labels
            .iter()
            .enumerate()
            .map(|(n, &label)| Button {
                id: bid(&format!("b{n}")),
                label: label.to_owned(),
                primary: false,
                icon: None,
            })
            .collect(),
        awaits: true,
        pressed: None,
    })
}

fn checklist(id: &str, items: &[(&str, bool)]) -> Block {
    Block::Checklist(Checklist {
        id: bid(id),
        items: items
            .iter()
            .map(|&(item, done)| CheckItem {
                id: bid(item),
                text: item.to_owned(),
                done,
                note: None,
            })
            .collect(),
    })
}

fn input(id: &str) -> Block {
    Block::Input {
        id: bid(id),
        placeholder: "Note".to_owned(),
        button: "Send".to_owned(),
    }
}

fn pin_set(key: &str, blocks: Vec<Block>) -> SetPin {
    SetPin {
        key: bid(key),
        title: "Plan: fix test_proration".to_owned(),
        workstream: None,
        wide: false,
        until: None,
        blocks,
    }
}

fn set(s: &mut Store, n: u32, set: &SetPin, at: &str) -> Pin {
    let out = s.set_pin(&ses(n), set, t(at)).unwrap();
    let Some(PinsChange::Changed { pin }) = out.changes.last() else {
        panic!("{out:?}")
    };
    assert_eq!(pin.id, out.pin);
    *pin.clone()
}

fn press(s: &mut Store, pin: &Pin, block: &str, what: Press) -> Result<PinPress, CallError> {
    s.press_pin(
        &PressPin {
            pin: pin.id.clone(),
            version: pin.version,
            block: bid(block),
            press: what,
        },
        t("12:00"),
    )
}

fn pressed(s: &mut Store, pin: &Pin, block: &str, what: Press) -> Pin {
    let PinsChange::Changed { pin } = press(s, pin, block, what).unwrap().change else {
        panic!()
    };
    *pin
}

fn listed(s: &Store) -> Vec<Pin> {
    let list = s.pins().unwrap();
    list.check().unwrap();
    list.pins
}

#[track_caller]
fn refused<T: Debug>(r: Result<T, CallError>, code: ApiErrorCode, path: Option<&str>) {
    match r {
        Err(CallError::Refused(e)) => {
            assert_eq!(e.code, code, "{e:?}");
            assert_eq!(e.details.path.as_deref(), path, "{e:?}");
        }
        other => panic!("{other:?}"),
    }
}

fn shown_count(s: &Store) -> i64 {
    s.connection()
        .query_row("SELECT count(*) FROM pins WHERE gone IS NULL", [], |r| {
            r.get(0)
        })
        .unwrap()
}

#[test]
fn a_set_makes_the_pin_or_its_next_version_in_the_order_first_set() {
    let mut s = store();
    session(&s, 1, "coder");
    let mut a = pin_set("plan", vec![text("Step one")]);
    a.workstream = Some(WS.parse().unwrap());
    let first = set(&mut s, 1, &a, "10:00");
    assert_eq!((first.version, first.kind.clone()), (1, PinKind::Agent));
    assert_eq!(
        first.by,
        PinBy::Agent {
            role: AgentRole::Coder,
            session: ses(1)
        }
    );
    assert_eq!(
        first.workstream.as_ref().map(|w| w.title.as_str()),
        Some("PAY-42 Refund rounding")
    );
    set(&mut s, 1, &pin_set("notes", vec![text("Notes")]), "10:01");
    // A rename shows on the next set: the title is as it was set.
    s.connection()
        .execute("UPDATE workstreams SET title='Renamed'", [])
        .unwrap();
    assert_eq!(
        listed(&s)[0].workstream.as_ref().map(|w| w.title.as_str()),
        Some("PAY-42 Refund rounding")
    );
    let again = set(&mut s, 1, &a, "10:05");
    assert_eq!((again.id.clone(), again.version), (first.id.clone(), 2));
    assert_eq!(again.updated_at, Timestamp::from(t("10:05")));
    assert_eq!(
        again.workstream.map(|w| w.title),
        Some("Renamed".to_owned())
    );
    let list = listed(&s);
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[0].id, first.id, "it keeps its place");
    assert_eq!(s.pins_of_session(&ses(1)).unwrap().len(), 2);
    assert!(s.pins_of_session(&ses(2)).unwrap().is_empty());
}

#[test]
fn a_set_that_keeps_the_question_or_the_buttons_keeps_your_answer() {
    let mut s = store();
    session(&s, 1, "coder");
    let q = || {
        choice(
            "round",
            "Round half-even or half-up?",
            &["Half-even", "Half-up"],
        )
    };
    let row = || buttons("plan", &["Ask for changes", "Approve"]);
    let pin = set(&mut s, 1, &pin_set("p", vec![q(), row()]), "10:00");
    assert!(pin.waits_on_you);
    let pin = pressed(&mut s, &pin, "round", Press::Choose { index: 1 });
    let pin = pressed(&mut s, &pin, "plan", Press::Button { id: bid("b1") });
    assert!(!pin.waits_on_you);
    let kept = set(&mut s, 1, &pin_set("p", vec![q(), row()]), "10:05");
    assert_eq!(kept.blocks, pin.blocks);
    assert!(!kept.waits_on_you);
    // A changed question, choices or buttons ask again.
    for blocks in [
        vec![
            choice("round", "Round half-up?", &["Half-even", "Half-up"]),
            row(),
        ],
        vec![
            choice("round", "Round half-even or half-up?", &["Half-even", "Up"]),
            row(),
        ],
        vec![q(), buttons("plan", &["Ask for changes", "Ship it"])],
    ] {
        let pin = set(&mut s, 1, &pin_set("p", vec![q(), row()]), "10:06");
        let pin = pressed(&mut s, &pin, "round", Press::Choose { index: 1 });
        let pin = pressed(&mut s, &pin, "plan", Press::Button { id: bid("b1") });
        assert!(!pin.waits_on_you);
        let asked = set(&mut s, 1, &pin_set("p", blocks.clone()), "10:07");
        assert!(asked.waits_on_you, "{blocks:?}");
        let answers = asked
            .blocks
            .iter()
            .filter(|b| match b {
                Block::Choice(c) => c.chosen.is_some(),
                Block::Buttons(r) => r.pressed.is_some(),
                _ => false,
            })
            .count();
        assert_eq!(
            answers, 1,
            "only the unchanged one keeps its answer: {blocks:?}"
        );
    }
    // An agent never sends one.
    let mut theirs = q();
    if let Block::Choice(c) = &mut theirs {
        c.chosen = Some(0);
    }
    refused(
        s.set_pin(&ses(1), &pin_set("p", vec![theirs]), t("10:08")),
        ApiErrorCode::InvalidParams,
        Some("blocks[0].chosen"),
    );
}

#[test]
fn your_tick_wins_over_the_next_set_and_the_set_after_may_change_it() {
    let mut s = store();
    session(&s, 1, "coder");
    // A second list with an item of the same id: a tick is its own block's.
    let list = |a, b| {
        pin_set(
            "today",
            vec![
                checklist("todo", &[("a", a), ("b", b)]),
                checklist("later", &[("a", false)]),
            ],
        )
    };
    let done = |p: &Pin| {
        p.blocks
            .iter()
            .flat_map(|b| match b {
                Block::Checklist(l) => l.items.iter().map(|i| i.done).collect::<Vec<_>>(),
                _ => panic!(),
            })
            .collect::<Vec<_>>()
    };
    let pin = set(&mut s, 1, &list(false, true), "10:00");
    let pin = pressed(
        &mut s,
        &pin,
        "todo",
        Press::Tick {
            item: bid("a"),
            done: true,
        },
    );
    pressed(
        &mut s,
        &pin,
        "todo",
        Press::Tick {
            item: bid("b"),
            done: false,
        },
    );
    // The agent hadn't heard: its set keeps both ticks.
    let pin = set(&mut s, 1, &list(false, true), "10:01");
    assert_eq!(done(&pin), [true, false, false]);
    // It had now: the set after is its own.
    let pin = set(&mut s, 1, &list(false, true), "10:02");
    assert_eq!(done(&pin), [false, true, false]);
}

#[test]
fn a_set_is_refused_with_words_the_agent_can_act_on() {
    let mut s = store();
    session(&s, 1, "coder");
    session(&s, 2, "coder");
    for key in ["a", "b", "c", "d"] {
        set(&mut s, 1, &pin_set(key, vec![text(key)]), "10:00");
    }
    refused(
        s.set_pin(&ses(1), &pin_set("e", vec![text("e")]), t("10:01")),
        ApiErrorCode::InvalidParams,
        Some("key"),
    );
    // One of its four again is fine.
    set(&mut s, 1, &pin_set("a", vec![text("a2")]), "10:01");
    let mut late = pin_set("late", vec![text("x")]);
    late.until = Some(Timestamp::from(t("10:00")));
    refused(
        s.set_pin(&ses(2), &late, t("10:00")),
        ApiErrorCode::InvalidParams,
        Some("until"),
    );
    refused(
        s.set_pin(&ses(9), &pin_set("x", vec![text("x")]), t("10:00")),
        ApiErrorCode::NotFound,
        None,
    );
    let mut nowhere = pin_set("x", vec![text("x")]);
    nowhere.workstream = Some("ws_00000000000000000000000009".parse().unwrap());
    refused(
        s.set_pin(&ses(2), &nowhere, t("10:00")),
        ApiErrorCode::NotFound,
        None,
    );
    end(&s, 2);
    refused(
        s.set_pin(&ses(2), &pin_set("x", vec![text("x")]), t("10:00")),
        ApiErrorCode::Unavailable,
        None,
    );
    assert_eq!(shown_count(&s), 4);
}

#[test]
fn a_pin_you_unpinned_leaves_and_is_never_set_again() {
    let mut s = store();
    session(&s, 1, "coder");
    let pin = set(&mut s, 1, &pin_set("p", vec![text("x")]), "10:00");
    assert_eq!(
        s.unpin_pin(
            &UnpinPin {
                pin: pin.id.clone()
            },
            t("10:01")
        )
        .unwrap(),
        PinsChange::Removed { id: pin.id.clone() }
    );
    assert!(listed(&s).is_empty());
    refused(
        s.unpin_pin(
            &UnpinPin {
                pin: pin.id.clone(),
            },
            t("10:02"),
        ),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        press(&mut s, &pin, "x", Press::Choose { index: 0 }),
        ApiErrorCode::NotFound,
        None,
    );
    refused(
        s.set_pin(&ses(1), &pin_set("p", vec![text("x")]), t("10:03")),
        ApiErrorCode::InvalidParams,
        Some("key"),
    );
    // It no longer takes room.
    for key in ["a", "b", "c", "d"] {
        set(&mut s, 1, &pin_set(key, vec![text(key)]), "10:04");
    }
}

/// What a restart reads: every owner's kept presses, oldest first, a page after a seq.
#[test]
fn pending_presses_reads_every_owners_presses_in_order_a_page_at_a_time() {
    let mut s = store();
    session(&s, 1, "investigator");
    session(&s, 2, "investigator");
    let one = set(&mut s, 1, &pin_set("p", vec![input("note")]), "10:00");
    let two = set(&mut s, 2, &pin_set("p", vec![input("note")]), "10:00");
    let words = |w: &str| Press::Input { text: w.to_owned() };
    let one = pressed(&mut s, &one, "note", words("a"));
    pressed(&mut s, &two, "note", words("b"));
    pressed(&mut s, &one, "note", words("c"));
    let owed = s.pending_presses(0, 10).unwrap();
    let seen: Vec<_> = owed
        .iter()
        .map(|o| (o.session.clone(), o.press.pressed.press.clone()))
        .collect();
    assert_eq!(
        seen,
        [
            (ses(1), words("a")),
            (ses(2), words("b")),
            (ses(1), words("c"))
        ]
    );
    assert_eq!(owed[0].press, s.presses_for(&ses(1)).unwrap()[0]);
    assert_eq!(owed[1].press.pin, two.id);
    // A page, then the page after it.
    let first = s.pending_presses(0, 2).unwrap();
    assert_eq!(first, owed[..2]);
    assert_eq!(s.pending_presses(first[1].press.seq, 2).unwrap(), owed[2..]);
    // A press told is no longer read.
    assert!(s.press_delivered(owed[1].press.seq).unwrap());
    assert_eq!(
        s.pending_presses(0, 10).unwrap(),
        [owed[0].clone(), owed[2].clone()]
    );
}

#[test]
fn a_press_is_the_next_version_kept_for_the_owner_until_told() {
    let mut s = store();
    session(&s, 1, "investigator");
    let blocks = vec![
        choice("q", "Which?", &["One", "Two"]),
        buttons("row", &["Retry"]),
        checklist("todo", &[("a", false)]),
        input("note"),
        text("No press"),
    ];
    let pin = set(&mut s, 1, &pin_set("p", blocks), "10:00");
    let presses = [
        ("q", Press::Choose { index: 1 }),
        ("row", Press::Button { id: bid("b0") }),
        (
            "todo",
            Press::Tick {
                item: bid("a"),
                done: true,
            },
        ),
        (
            "note",
            Press::Input {
                text: "Check the pool".to_owned(),
            },
        ),
    ];
    let mut now = pin.clone();
    for (n, (block, what)) in presses.iter().enumerate() {
        let out = press(&mut s, &now, block, what.clone()).unwrap();
        let PinsChange::Changed { pin: next } = out.change else {
            panic!()
        };
        assert_eq!(next.version, now.version + 1);
        assert_eq!(next.updated_at, pin.updated_at, "a press leaves it");
        assert_eq!(
            out.told,
            Some(PinTold {
                owner: ses(1),
                pressed: PinPressed {
                    key: bid("p"),
                    version: now.version,
                    block: bid(block),
                    press: what.clone(),
                    at: Timestamp::from(t("12:00")),
                },
            })
        );
        assert_eq!(listed(&s)[0], *next);
        now = *next;
        assert_eq!(s.presses_for(&ses(1)).unwrap().len(), n + 1);
    }
    assert!(!now.waits_on_you);
    let kept = s.presses_for(&ses(1)).unwrap();
    assert_eq!(
        kept.iter().map(|p| p.pressed.version).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    assert!(kept.iter().all(|p| p.pin == pin.id));
    assert!(s.press_delivered(kept[0].seq).unwrap());
    assert!(!s.press_delivered(kept[0].seq).unwrap());
    assert_eq!(s.presses_for(&ses(1)).unwrap().len(), 3);
    assert!(s.presses_for(&ses(2)).unwrap().is_empty());
    // At the version you saw, and only what the pin has.
    refused(
        press(&mut s, &pin, "q", Press::Choose { index: 0 }),
        ApiErrorCode::Conflict,
        None,
    );
    for (block, what, path) in [
        ("nope", Press::Choose { index: 0 }, "block"),
        ("q", Press::Choose { index: 2 }, "press.index"),
        ("row", Press::Button { id: bid("b9") }, "press.id"),
        (
            "todo",
            Press::Tick {
                item: bid("z"),
                done: true,
            },
            "press.item",
        ),
        ("q", Press::Button { id: bid("b0") }, "press.press"),
        (
            "note",
            Press::Input {
                text: String::new(),
            },
            "press.text",
        ),
    ] {
        refused(
            press(&mut s, &now, block, what),
            ApiErrorCode::InvalidParams,
            Some(path),
        );
    }
    refused(
        s.press_pin(
            &PressPin {
                pin: "pin_00000000000000000000000009".parse().unwrap(),
                version: 1,
                block: bid("q"),
                press: Press::Choose { index: 0 },
            },
            t("12:00"),
        ),
        ApiErrorCode::NotFound,
        None,
    );
    assert_eq!(listed(&s)[0], now, "nothing refused was written");
}

/// A built-in pin of `blocks`, by you, as the daemon will make one: no session, no key.
fn builtin(s: &Store, blocks: &[Block]) -> Pin {
    s.connection()
        .execute(
            "INSERT INTO pins (id, kind, by, title, wide, version, updated_at, blocks)
             VALUES (?1, 'today', '{\"by\":\"you\"}', 'Today', 0, 1, 0, ?2)",
            params![PIN, serde_json::to_string(blocks).unwrap()],
        )
        .unwrap();
    listed(s).pop().unwrap()
}

fn kept_presses(s: &Store) -> i64 {
    s.connection()
        .query_row("SELECT count(*) FROM pin_presses", [], |r| r.get(0))
        .unwrap()
}

/// A pin no agent owns takes your ticks, each its next version and yours alone: nothing is
/// kept for anyone, and its own refusals hold as for any pin.
#[test]
fn a_pin_no_agent_owns_takes_your_ticks_and_tells_no_one() {
    let mut s = store();
    let pin = builtin(
        &s,
        &[checklist("today", &[("dana", false), ("ops-7", false)])],
    );
    assert_eq!(pin.by, PinBy::You);
    let tick = |item: &str, done| Press::Tick {
        item: bid(item),
        done,
    };
    let out = press(&mut s, &pin, "today", tick("dana", true)).unwrap();
    assert_eq!(out.told, None);
    let PinsChange::Changed { pin: ticked } = out.change else {
        panic!()
    };
    assert_eq!(ticked.version, 2);
    let Block::Checklist(list) = &ticked.blocks[0] else {
        panic!()
    };
    assert_eq!(
        list.items.iter().map(|i| i.done).collect::<Vec<_>>(),
        [true, false]
    );
    assert_eq!(listed(&s)[0], *ticked);
    assert_eq!(kept_presses(&s), 0, "no one to tell");

    let unticked = pressed(&mut s, &ticked, "today", tick("dana", false));
    assert_eq!(unticked.version, 3);
    refused(
        press(&mut s, &ticked, "today", tick("ops-7", true)),
        ApiErrorCode::Conflict,
        None,
    );
    refused(
        press(&mut s, &unticked, "today", tick("nobody", true)),
        ApiErrorCode::InvalidParams,
        Some("press.item"),
    );
    assert_eq!(listed(&s)[0], unticked, "nothing refused was written");
    assert_eq!(kept_presses(&s), 0);
}

/// Any other press on a pin no agent owns is refused at `press`, in words: nothing would read
/// it. Before its version or its block is looked at, since none of them could make it go.
#[test]
fn a_pin_no_agent_owns_takes_no_answers() {
    let mut s = store();
    let pin = builtin(
        &s,
        &[
            choice("q", "Which?", &["One", "Two"]),
            buttons("row", &["Retry"]),
            input("note"),
            checklist("today", &[("dana", false)]),
        ],
    );
    let mut stale = pin.clone();
    stale.version = 9;
    for (block, what) in [
        ("q", Press::Choose { index: 0 }),
        ("row", Press::Button { id: bid("b0") }),
        (
            "note",
            Press::Input {
                text: "Check the pool".to_owned(),
            },
        ),
    ] {
        for at in [&pin, &stale] {
            let e = press(&mut s, at, block, what.clone()).unwrap_err();
            let CallError::Refused(e) = &e else {
                panic!("{e:?}")
            };
            assert_eq!(e.message, "This pin takes no answers.", "{block}");
            refused(
                press(&mut s, at, block, what.clone()),
                ApiErrorCode::InvalidParams,
                Some("press"),
            );
        }
    }
    assert_eq!(listed(&s)[0], pin, "nothing was written");
    assert_eq!(kept_presses(&s), 0);
}

#[test]
fn a_pin_whose_owner_ended_takes_no_press_until_it_is_queued_again() {
    let mut s = store();
    session(&s, 1, "investigator");
    let pin = set(
        &mut s,
        1,
        &pin_set("p", vec![choice("q", "Which?", &["A", "B"])]),
        "10:00",
    );
    assert!(!pin.resting);
    assert!(pin.waits_on_you);
    end(&s, 1);
    refused(
        press(&mut s, &pin, "q", Press::Choose { index: 0 }),
        ApiErrorCode::Unavailable,
        None,
    );
    let mut expected_resting = pin.clone();
    expected_resting.resting = true;
    expected_resting.waits_on_you = false;
    assert_eq!(listed(&s), [expected_resting], "it stays, resting");
    assert!(s.presses_for(&ses(1)).unwrap().is_empty());
    again(&s, 1);
    assert_eq!(listed(&s), std::slice::from_ref(&pin), "back to waiting");
    press(&mut s, &pin, "q", Press::Choose { index: 0 }).unwrap();
}

#[test]
fn a_pin_leaves_at_its_until_and_a_set_brings_it_back() {
    let mut s = store();
    session(&s, 1, "investigator");
    let mut until = pin_set("p", vec![text("x")]);
    until.until = Some(Timestamp::from(t("11:00")));
    let pin = set(&mut s, 1, &until, "10:00");
    assert_eq!(s.next_wake().unwrap(), Some(Timestamp::from(t("11:00"))));
    assert!(s.wake(t("10:59")).unwrap().pins.is_empty());
    assert_eq!(
        s.wake(t("11:00")).unwrap().pins,
        [PinsChange::Removed { id: pin.id.clone() }]
    );
    assert!(listed(&s).is_empty());
    assert_eq!(s.next_wake().unwrap(), None);
    until.until = Some(Timestamp::from(t("12:00")));
    let back = set(&mut s, 1, &until, "11:30");
    assert_eq!((back.id, back.version), (pin.id, 2));
    // A store started after its until removes it at once.
    assert_eq!(s.resume(t("12:00")).unwrap().pins.len(), 1);
}

#[test]
fn a_set_that_needs_room_evicts_the_resting_pin_set_longest_ago() {
    let mut s = store();
    for n in 1..=8 {
        session(&s, n, "assistant");
    }
    for n in 1..=7 {
        for key in ["a", "b", "c", "d"] {
            set(
                &mut s,
                n,
                &pin_set(key, vec![text(key)]),
                &format!("10:{n:02}"),
            );
        }
    }
    assert_eq!(shown_count(&s), i64::try_from(AGENT_ROOM).unwrap());
    // Nothing rests: the page is full.
    refused(
        s.set_pin(&ses(8), &pin_set("a", vec![text("a")]), t("11:00")),
        ApiErrorCode::Unavailable,
        None,
    );
    // Sessions 3 and 2 end; 2's pins were set longer ago, its "a" first.
    let oldest = listed(&s)
        .into_iter()
        .find(|p| {
            p.by == PinBy::Agent {
                role: AgentRole::Assistant,
                session: ses(2),
            }
        })
        .unwrap();
    end(&s, 3);
    end(&s, 2);
    let out = s
        .set_pin(&ses(8), &pin_set("a", vec![text("a")]), t("11:01"))
        .unwrap();
    assert_eq!(out.changes.len(), 2, "{out:?}");
    assert_eq!(
        out.changes[0],
        PinsChange::Removed {
            id: oldest.id.clone()
        }
    );
    assert_eq!(shown_count(&s), i64::try_from(AGENT_ROOM).unwrap());
    let gone: String = s
        .connection()
        .query_row(
            "SELECT gone FROM pins WHERE id=?1",
            [oldest.id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(gone, "evicted");
    // Unlike your unpin, an evicted key is set again once its session is back, given room.
    again(&s, 2);
    s.unpin_pin(&UnpinPin { pin: out.pin }, t("11:02")).unwrap();
    let back = set(&mut s, 2, &pin_set("a", vec![text("a")]), "11:03");
    assert_eq!((back.id, back.version), (oldest.id, 2));
}

#[test]
fn a_pin_that_fits_only_unanswered_is_refused() {
    let mut s = store();
    session(&s, 1, "assistant");
    let items: Vec<String> = (0..30).map(|n| format!("item{n:02}")).collect();
    let make = |pad: usize| {
        // Five of the largest blocks, at three bytes a character, and a pad to find the edge.
        let mut blocks: Vec<Block> = (0..5).map(|_| text(&"€".repeat(4000))).collect();
        blocks.push(text(&"y".repeat(pad.max(1))));
        blocks.push(choice(
            "q",
            "Which?",
            &["One", "Two", "Three", "Four", "Five", "Six"],
        ));
        blocks.push(buttons("row", &["Retry", "Approve"]));
        blocks.push(checklist(
            "todo",
            &items
                .iter()
                .map(|i| (i.as_str(), false))
                .collect::<Vec<_>>(),
        ));
        pin_set("big", blocks)
    };
    let fits = |s: &mut Store, pad| s.set_pin(&ses(1), &make(pad), t("10:00")).is_ok();
    // The largest pad that sets.
    let (mut lo, mut hi) = (1usize, 4000usize);
    assert!(fits(&mut s, lo) && !fits(&mut s, hi));
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if fits(&mut s, mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let mut pin = set(&mut s, 1, &make(lo), "10:00");
    // The one byte more would have fit as it came, unanswered.
    let mut over = pin.clone();
    over.blocks = make(hi).blocks;
    over.version = 1;
    over.check().unwrap();
    // Every item ticked, the pin is still within its bounds.
    for item in &items {
        pin = pressed(
            &mut s,
            &pin,
            "todo",
            Press::Tick {
                item: bid(item),
                done: true,
            },
        );
    }
    pin = pressed(&mut s, &pin, "q", Press::Choose { index: 5 });
    pin = pressed(&mut s, &pin, "row", Press::Button { id: bid("b1") });
    pin.check().unwrap();
    assert!(serde_json::to_vec(&pin).unwrap().len() <= MAX_PIN_BYTES);
    listed(&s);
}

// ---------------------------------------------------------------------------------------------
// The schema's own rules (V48), each by plain SQL.

const PIN: &str = "pin_00000000000000000000000001";

/// Pin `n` of session `session` (none: a built-in, My MRs of bridge `b{n}`, by it).
fn raw(c: &Connection, n: u32, session: Option<u32>) -> rusqlite::Result<usize> {
    let bridge = session.is_none().then(|| format!("b{n}"));
    c.execute(
        "INSERT INTO pins (id, kind, session, key, by, bridge_id, title, wide, version,
          updated_at, blocks)
         VALUES (?1, ?2, ?3, ?4, iif(?5 IS NULL, NULL, json_object('by','bridge','bridge',?5)),
          ?5, 'Pin', 0, 1, 0, '[]')",
        params![
            format!("pin_{n:026}"),
            if session.is_some() { "agent" } else { "my_mrs" },
            session.map(|s| ses(s).as_str().to_owned()),
            session.map(|_| format!("k{n}")),
            bridge,
        ],
    )
}

fn sql(c: &Connection, statement: &str) -> rusqlite::Result<usize> {
    c.execute(statement, [])
}

#[track_caller]
fn aborts(r: rusqlite::Result<usize>, why: &str) {
    let e = r.unwrap_err().to_string();
    assert!(e.contains(why), "{e}");
}

#[track_caller]
fn takes(r: rusqlite::Result<usize>) {
    assert_eq!(r.unwrap(), 1);
}

const CHECK: &str = "CHECK constraint failed";

#[test]
fn what_a_pin_is_never_changes_and_it_is_kept() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "coder");
    takes(raw(c, 1, Some(1)));
    for column in ["seq", "id", "kind", "session", "key", "by"] {
        aborts(
            sql(c, &format!("UPDATE pins SET {column}={column}")),
            "a pin is what it was made as",
        );
    }
    aborts(sql(c, "DELETE FROM pins"), "a pin is kept");
}

#[test]
fn a_pin_changes_only_by_its_next_version() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "coder");
    takes(raw(c, 1, Some(1)));
    c.execute(
        "INSERT INTO workstreams (id, title, state, created_at, updated_at)
         VALUES ('ws_00000000000000000000000002', 'Another', 'doing', 0, 0)",
        [],
    )
    .unwrap();
    let why = "a pin changes only by its next version";
    aborts(sql(c, "UPDATE pins SET version=3"), why);
    takes(sql(c, "UPDATE pins SET version=2"));
    aborts(sql(c, "UPDATE pins SET version=1"), why);
    for change in [
        "title='Other'",
        &format!("workstream_id='{WS}', workstream='t'"),
        "workstream='u'",
        "workstream_id='ws_00000000000000000000000002'",
        "bridge_id='gitlab'",
        "wide=1",
        "until=5",
        "blocks='[{}]'",
        "ticked='[{}]'",
        "updated_at=5",
    ] {
        aborts(sql(c, &format!("UPDATE pins SET {change}")), why);
        takes(sql(
            c,
            &format!("UPDATE pins SET {change}, version=version+1"),
        ));
    }
    // A field's words raise it with nothing shown changing.
    takes(sql(c, "UPDATE pins SET version=version+1"));
    // Leaving the page empties it with no new version.
    takes(sql(
        c,
        "UPDATE pins SET gone='expired', gone_at=1, blocks='[]', ticked='[]'",
    ));
}

#[test]
fn a_pin_that_left_comes_back_only_by_a_set_unless_you_unpinned_it() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "coder");
    let why = "a pin that left comes back only by a set";
    for (n, gone) in [(1, "expired"), (2, "evicted")] {
        takes(raw(c, n, Some(1)));
        let at = format!("WHERE id='pin_{n:026}'");
        takes(sql(
            c,
            &format!("UPDATE pins SET gone='{gone}', gone_at=1 {at}"),
        ));
        aborts(
            sql(c, &format!("UPDATE pins SET gone='unpinned' {at}")),
            why,
        );
        aborts(
            sql(c, &format!("UPDATE pins SET gone=NULL, gone_at=NULL {at}")),
            why,
        );
        aborts(sql(c, &format!("UPDATE pins SET title='x' {at}")), why);
        // Nor does it change while gone, even as a next version.
        aborts(
            sql(
                c,
                &format!("UPDATE pins SET title='x', version=version+1 {at}"),
            ),
            why,
        );
        takes(sql(
            c,
            &format!("UPDATE pins SET gone=NULL, gone_at=NULL, version=version+1 {at}"),
        ));
    }
    takes(raw(c, 3, Some(1)));
    let at = "WHERE id='pin_00000000000000000000000003'";
    takes(sql(
        c,
        &format!("UPDATE pins SET gone='unpinned', gone_at=1 {at}"),
    ));
    aborts(
        sql(
            c,
            &format!("UPDATE pins SET gone=NULL, gone_at=NULL, version=version+1 {at}"),
        ),
        why,
    );
    aborts(sql(c, &format!("UPDATE pins SET gone_at=2 {at}")), why);
}

#[test]
fn an_owner_that_ended_neither_sets_nor_takes_a_press() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "coder");
    takes(raw(c, 1, Some(1)));
    end(&s, 1);
    let why = "its owner has ended";
    aborts(sql(c, "UPDATE pins SET version=version+1"), why);
    aborts(raw(c, 2, Some(1)), why);
    // Leaving the page is not a version.
    takes(sql(c, "UPDATE pins SET gone='evicted', gone_at=1"));
    again(&s, 1);
    takes(raw(c, 2, Some(1)));
}

/// An agent's pin may name another bridge with its next version; a built-in keeps its own (V51).
#[test]
fn only_a_built_in_keeps_its_bridge() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "coder");
    takes(raw(c, 1, Some(1)));
    takes(raw(c, 2, None));
    takes(sql(
        c,
        "UPDATE pins SET bridge_id='gitlab', version=2 WHERE seq=1",
    ));
    aborts(
        sql(
            c,
            "UPDATE pins SET bridge_id='gitlab', version=2 WHERE seq=2",
        ),
        "a pin is what it was made as",
    );
}

#[test]
fn room_is_four_a_session_twenty_eight_for_agents_and_thirty_two_in_all() {
    let s = store();
    let c = s.connection();
    let why = "no room for this pin";
    for n in 1..=9 {
        session(&s, n, "assistant");
    }
    // A pin of session 9 and a built-in, both gone, to come back later.
    takes(raw(c, 40, Some(9)));
    takes(raw(c, 41, None));
    for seq in [1, 2] {
        takes(sql(
            c,
            &format!("UPDATE pins SET gone='expired', gone_at=1 WHERE seq={seq}"),
        ));
    }
    for n in 1..=4 {
        takes(raw(c, n, Some(1)));
    }
    aborts(raw(c, 5, Some(1)), why);
    // Back after it left needs room too.
    takes(sql(
        c,
        "UPDATE pins SET gone='expired', gone_at=1 WHERE key='k4'",
    ));
    takes(raw(c, 5, Some(1)));
    aborts(
        sql(
            c,
            "UPDATE pins SET gone=NULL, gone_at=NULL, version=2 WHERE key='k4'",
        ),
        why,
    );
    for n in 6..=29 {
        takes(raw(c, n, Some(n.div_ceil(4))));
    }
    // 28 agents' pins: a 29th is refused even in a session with room, new or back.
    aborts(raw(c, 30, Some(8)), why);
    let back = |n: u32| {
        sql(
            c,
            &format!(
                "UPDATE pins SET gone=NULL, gone_at=NULL, version=version+1
                 WHERE id='pin_{n:026}'"
            ),
        )
    };
    aborts(back(40), why);
    for n in 31..=34 {
        takes(raw(c, n, None));
    }
    aborts(raw(c, 35, None), why);
    aborts(back(41), why);
    assert_eq!(shown_count(&s), i64::try_from(MAX_PINS).unwrap());
}

#[test]
fn a_press_is_kept_for_its_pins_owner_as_it_was() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "coder");
    session(&s, 2, "coder");
    takes(raw(c, 1, Some(1)));
    let insert = |session: u32| {
        c.execute(
            "INSERT INTO pin_presses (pin_id, session, version, pressed) VALUES (?1, ?2, 1, '{}')",
            params![PIN, ses(session).as_str()],
        )
    };
    aborts(insert(2), "a press is told to its pin's owner");
    takes(insert(1));
    aborts(insert(1), "UNIQUE");
    aborts(
        sql(c, "UPDATE pin_presses SET version=2"),
        "a press is what it was",
    );
    takes(sql(c, "DELETE FROM pin_presses"));
}

#[test]
fn a_pin_row_holds_together() {
    let s = store();
    let c = s.connection();
    session(&s, 1, "coder");
    let me = format!("'{}'", ses(1).as_str());
    // A built-in's row, by you: each case changes some of it.
    let insert = |changes: &[(&str, &str)]| {
        let mut row = vec![
            ("id", format!("'{PIN}'")),
            ("kind", "'today'".to_owned()),
            ("session", "NULL".to_owned()),
            ("key", "NULL".to_owned()),
            ("by", "'{\"by\":\"you\"}'".to_owned()),
            ("title", "'Pin'".to_owned()),
            ("workstream_id", "NULL".to_owned()),
            ("workstream", "NULL".to_owned()),
            ("wide", "0".to_owned()),
            ("version", "1".to_owned()),
            ("updated_at", "0".to_owned()),
            ("blocks", "'[]'".to_owned()),
            ("ticked", "'[]'".to_owned()),
            ("gone", "NULL".to_owned()),
            ("gone_at", "NULL".to_owned()),
        ];
        for (column, value) in changes {
            row.iter_mut().find(|r| r.0 == *column).unwrap().1 = (*value).to_owned();
        }
        let (columns, values): (Vec<&str>, Vec<String>) = row.into_iter().unzip();
        sql(
            c,
            &format!(
                "INSERT INTO pins ({}) VALUES ({})",
                columns.join(", "),
                values.join(", ")
            ),
        )
    };
    for changes in [
        // An agent's pin has its session and its key, and no byline; another's, the reverse.
        vec![
            ("kind", "'agent'"),
            ("session", me.as_str()),
            ("by", "NULL"),
        ],
        vec![
            ("kind", "'agent'"),
            ("session", me.as_str()),
            ("key", "'k'"),
        ],
        vec![("key", "'k'")],
        vec![("session", me.as_str()), ("key", "'k'"), ("by", "NULL")],
        vec![("by", "NULL")],
        vec![("by", "'not json'")],
        // A workstream by id and title together.
        vec![("workstream_id", &format!("'{WS}'"))],
        vec![("workstream", "'Title'")],
        // Gone with its time, for one of its reasons.
        vec![("gone", "'expired'")],
        vec![("gone_at", "1")],
        vec![("gone", "'hidden'"), ("gone_at", "1")],
        vec![("wide", "2")],
        vec![("version", "0")],
        vec![("version", "4294967296")],
        vec![("blocks", "'not json'")],
        vec![("blocks", "json_array(printf('%.65536c', 'x'))")],
        vec![("ticked", "'not json'")],
    ] {
        aborts(insert(&changes), CHECK);
    }
    // An agent's kind with no session is no built-in (V51).
    aborts(
        insert(&[("kind", "'agent'")]),
        "a built-in pin is Today by you or My MRs by its bridge",
    );
    takes(insert(&[
        ("kind", "'agent'"),
        ("session", me.as_str()),
        ("key", "'k'"),
        ("by", "NULL"),
        ("workstream_id", &format!("'{WS}'")),
        ("workstream", "'Title'"),
        ("version", "4294967295"),
        ("blocks", "json_array(printf('%.65530c', 'x'))"),
    ]));
}

// ---------------------------------------------------------------------------------------------
// The built-in pins (V51), and a promise kept.

use crate::store::{Mode, Registration, time::to_ns};
use armageddon_proto::LoopbackUrl;
use armageddon_proto::local_api::workstreams::{AddCommitment, GetWorkstream};

fn bridge(s: &mut Store, id: &str) {
    s.insert_bridge(&Registration {
        id: BridgeId::try_from(id).unwrap(),
        name: id.to_owned(),
        created_at: Timestamp::from(t("09:00")),
        enabled: true,
        removing: false,
        mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
    })
    .unwrap();
}

fn built_of(kind: BuiltinKind, blocks: Vec<Block>) -> BuiltinPin {
    BuiltinPin {
        kind,
        title: "Today".to_owned(),
        wide: false,
        blocks,
    }
}

fn set_builtin(s: &mut Store, kind: BuiltinKind, blocks: Vec<Block>, at: &str) -> Vec<PinsChange> {
    s.set_builtin_pin(&built_of(kind, blocks), t(at))
        .unwrap()
        .unwrap()
}

fn one<T: Debug>(changes: Vec<T>) -> T {
    assert_eq!(changes.len(), 1, "{changes:?}");
    changes.into_iter().next().unwrap()
}

#[test]
fn today_is_set_keeps_your_tick_and_comes_back_after_its_rest() {
    let mut s = store();
    let first = one(set_builtin(
        &mut s,
        BuiltinKind::Today,
        vec![checklist("today", &[("a", false), ("b", false)])],
        "09:00",
    ));
    let PinsChange::Changed { pin } = first else {
        panic!()
    };
    assert_eq!(
        (pin.kind.clone(), pin.by.clone()),
        (PinKind::Today, PinBy::You)
    );
    assert_eq!(pin.version, 1);
    // Your tick is kept across the set, as an agent's pin keeps it.
    let ticked = pressed(
        &mut s,
        &pin,
        "today",
        Press::Tick {
            item: bid("a"),
            done: true,
        },
    );
    assert_eq!(ticked.version, 2);
    let second = one(set_builtin(
        &mut s,
        BuiltinKind::Today,
        vec![checklist("today", &[("a", false), ("b", false)])],
        "09:30",
    ));
    let PinsChange::Changed { pin } = second else {
        panic!()
    };
    assert_eq!(pin.version, 3);
    assert_eq!(
        pin.blocks[0],
        Block::Checklist(Checklist {
            id: bid("today"),
            items: vec![
                CheckItem {
                    id: bid("a"),
                    text: "a".into(),
                    done: true,
                    note: None
                },
                CheckItem {
                    id: bid("b"),
                    text: "b".into(),
                    done: false,
                    note: None
                },
            ],
        })
    );
    // Its rest leaves, and it comes back as its own next version.
    let removed = s.rest_builtin_pin(&BuiltinKind::Today, t("10:00")).unwrap();
    assert_eq!(removed, Some(PinsChange::Removed { id: pin.id.clone() }));
    assert_eq!(
        s.rest_builtin_pin(&BuiltinKind::Today, t("10:01")).unwrap(),
        None
    );
    let third = one(set_builtin(
        &mut s,
        BuiltinKind::Today,
        vec![text("later")],
        "10:02",
    ));
    let PinsChange::Changed { pin } = third else {
        panic!()
    };
    assert_eq!(pin.version, 4, "its own next version, not a new pin");
}

#[test]
fn my_mrs_is_one_row_each_and_only_a_registered_bridge_s() {
    let mut s = store();
    bridge(&mut s, "gitlab");
    bridge(&mut s, "jira");
    let gitlab = set_builtin(
        &mut s,
        BuiltinKind::MyMrs(BridgeId::try_from("gitlab").unwrap()),
        vec![text("gitlab")],
        "09:00",
    );
    let PinsChange::Changed { pin } = one(gitlab) else {
        panic!()
    };
    assert_eq!(
        (pin.kind, &pin.by, &pin.bridge),
        (
            PinKind::MyMrs,
            &PinBy::Bridge {
                bridge: BridgeId::try_from("gitlab").unwrap()
            },
            &Some(BridgeId::try_from("gitlab").unwrap())
        )
    );
    // A second bridge's is its own pin; the same bridge's is its next version.
    set_builtin(
        &mut s,
        BuiltinKind::MyMrs(BridgeId::try_from("jira").unwrap()),
        vec![text("jira")],
        "09:01",
    );
    let again = one(set_builtin(
        &mut s,
        BuiltinKind::MyMrs(BridgeId::try_from("gitlab").unwrap()),
        vec![text("gitlab 2")],
        "09:02",
    ));
    let PinsChange::Changed { pin } = again else {
        panic!()
    };
    assert_eq!(pin.version, 2);
    assert_eq!(s.pins().unwrap().pins.len(), 2);
    // A My MRs for a bridge that isn't registered is refused, nothing written.
    let gone = s
        .set_builtin_pin(
            &built_of(
                BuiltinKind::MyMrs(BridgeId::try_from("slack").unwrap()),
                vec![text("slack")],
            ),
            t("09:03"),
        )
        .unwrap_err();
    assert!(gone.to_string().contains("No such bridge"), "{gone}");
    assert_eq!(s.pins().unwrap().pins.len(), 2);
}

#[test]
fn an_unpinned_built_in_is_never_set_again_and_a_full_page_evicts_what_rests() {
    let mut s = store();
    let today = set_builtin_ret(&mut s, "09:00");
    s.unpin_pin(
        &UnpinPin {
            pin: today.id.clone(),
        },
        t("09:01"),
    )
    .unwrap();
    let none = s
        .set_builtin_pin(
            &built_of(BuiltinKind::Today, vec![text("again")]),
            t("09:02"),
        )
        .unwrap();
    assert_eq!(none, None, "never set again");
    // Room: 28 agent pins, seven sessions of four, fill the page to its 32 with built-ins.
    for n in 0..7 {
        session(&s, n, "coder");
    }
    for n in 0..7 {
        for k in 0..4 {
            set(
                &mut s,
                n,
                &pin_set(&format!("k{n}-{k}"), vec![text("t")]),
                "09:10",
            );
        }
    }
    let resting = s.pins().unwrap().pins[0].id.clone();
    for k in 0..3 {
        bridge(&mut s, &format!("b{k}"));
        set_builtin(
            &mut s,
            BuiltinKind::MyMrs(BridgeId::try_from(format!("b{k}").as_str()).unwrap()),
            vec![text("m")],
            "09:20",
        );
    }
    // 31 shown, one place left: the last built-in takes it, and the page is full.
    bridge(&mut s, "b3");
    set_builtin(
        &mut s,
        BuiltinKind::MyMrs(BridgeId::try_from("b3").unwrap()),
        vec![text("m")],
        "09:21",
    );
    assert_eq!(s.pins().unwrap().pins.len(), 32);
    // A page full with nothing resting: nothing written, the builder logs it once.
    bridge(&mut s, "last");
    let none = s
        .set_builtin_pin(
            &built_of(
                BuiltinKind::MyMrs(BridgeId::try_from("last").unwrap()),
                vec![text("m")],
            ),
            t("09:22"),
        )
        .unwrap();
    assert_eq!(none, None);
    assert_eq!(s.pins().unwrap().pins.len(), 32);
    // End a session, so its pins rest: the set evicts the resting pin set longest ago.
    end(&s, 0);
    bridge(&mut s, "late");
    let my = set_builtin(
        &mut s,
        BuiltinKind::MyMrs(BridgeId::try_from("late").unwrap()),
        vec![text("m")],
        "09:23",
    );
    assert_eq!(my.len(), 2, "{my:?}");
    let PinsChange::Removed { id: evicted } = my[0].clone() else {
        panic!()
    };
    let PinsChange::Changed { pin: _ } = my[1].clone() else {
        panic!()
    };
    assert_eq!(evicted, resting, "the resting pin set longest ago");
    assert_eq!(s.pins().unwrap().pins.len(), 32);
}

/// Today, set and returned as the pin it made.
fn set_builtin_ret(s: &mut Store, at: &str) -> Pin {
    let first = one(set_builtin(
        &mut *s,
        BuiltinKind::Today,
        vec![text("t")],
        at,
    ));
    let PinsChange::Changed { pin } = first else {
        panic!()
    };
    *pin
}

#[test]
fn a_built_in_past_its_bounds_is_refused_and_nothing_is_written() {
    let mut s = store();
    let gone = s
        .set_builtin_pin(
            &built_of(BuiltinKind::Today, vec![text(&"x".repeat(4_001))]),
            t("09:00"),
        )
        .unwrap_err();
    assert!(gone.to_string().contains("blocks"), "{gone}");
    assert_eq!(s.pins().unwrap().pins.len(), 0);
}

#[test]
fn a_bridge_s_built_ins_leave_with_it_and_only_its() {
    let mut s = store();
    bridge(&mut s, "gitlab");
    bridge(&mut s, "jira");
    set_builtin(&mut s, BuiltinKind::Today, vec![text("today")], "09:00");
    set_builtin(
        &mut s,
        BuiltinKind::MyMrs(BridgeId::try_from("gitlab").unwrap()),
        vec![text("gitlab")],
        "09:01",
    );
    set_builtin(
        &mut s,
        BuiltinKind::MyMrs(BridgeId::try_from("jira").unwrap()),
        vec![text("jira")],
        "09:02",
    );
    let jira = shown_pin_of(&s, "jira");
    let gitlab = shown_pin_of(&s, "gitlab");
    let out = s
        .forget_bridge(&BridgeId::try_from("gitlab").unwrap(), t("09:03"))
        .unwrap();
    assert_eq!(
        out.pins,
        [PinsChange::Removed {
            id: gitlab.id.clone()
        }]
    );
    // Only its own: Today and the other bridge's stay, and its row rests, so a re-registered
    // bridge's set comes back as its own next version.
    let pins = s.pins().unwrap();
    assert_eq!(pins.pins.len(), 2);
    assert!(pins.pins.iter().any(|p| p.id == jira.id));
    let count = |sql: &str| {
        s.connection()
            .query_row(sql, [], |r| r.get::<_, i64>(0))
            .unwrap()
    };
    assert_eq!(
        count("SELECT count(*) FROM pins WHERE bridge_id = 'gitlab'"),
        1
    );
    bridge(&mut s, "gitlab");
    let back = one(set_builtin(
        &mut s,
        BuiltinKind::MyMrs(BridgeId::try_from("gitlab").unwrap()),
        vec![text("gitlab 2")],
        "09:04",
    ));
    let PinsChange::Changed { pin } = back else {
        panic!()
    };
    assert_eq!(pin.version, 2);
}

fn shown_pin_of(s: &Store, bridge: &str) -> Pin {
    s.pins()
        .unwrap()
        .pins
        .iter()
        .find(|p| p.bridge.as_ref().is_some_and(|b| b.as_str() == bridge))
        .cloned()
        .unwrap()
}

#[test]
fn a_tick_on_today_keeps_the_promise_it_names_and_an_untick_owes_it_again() {
    let mut s = store();
    let ws: WorkstreamId = WS.parse().unwrap();
    let owed = promise(&mut s, "Chase Priya on OPS-7", "2026-12-16");
    let other = promise(&mut s, "Reply to Dana about PAY-42", "2026-12-17");
    let not_a_promise = bid("standup");
    let item = |id: &BlockId, text: &str| CheckItem {
        id: id.clone(),
        text: text.to_owned(),
        done: false,
        note: None,
    };
    let list = || {
        Block::Checklist(Checklist {
            id: bid("today"),
            items: vec![
                item(&BlockId::try_from(owed.id.as_str()).unwrap(), &owed.text),
                item(&BlockId::try_from(other.id.as_str()).unwrap(), &other.text),
                item(&not_a_promise, "Standup notes"),
            ],
        })
    };
    let first = one(set_builtin(
        &mut s,
        BuiltinKind::Today,
        vec![list()],
        "09:02",
    ));
    let PinsChange::Changed { pin } = first else {
        panic!()
    };
    // The tick keeps the promise it names.
    let next = pressed(
        &mut s,
        &pin,
        "today",
        Press::Tick {
            item: BlockId::try_from(owed.id.as_str()).unwrap(),
            done: true,
        },
    );
    assert_eq!(done(&s, &owed), Some(Timestamp::from(t("12:00"))));
    assert_eq!(done(&s, &other), None);
    // The workstream is marked, so its view and the briefing read again.
    assert_eq!(one_row(&s, "SELECT count(*) FROM commitment_marks"), 1);
    // The view leaves the kept promise out, and the still-owed one in.
    let view = s.workstream(&GetWorkstream { id: ws.clone() }).unwrap();
    assert!(view.commitments.iter().all(|c| c.id != owed.id));
    assert!(view.commitments.iter().any(|c| c.id == other.id));
    // A tick on an item that is no commitment ticks the pin alone.
    let again = pressed(
        &mut s,
        &next,
        "today",
        Press::Tick {
            item: not_a_promise,
            done: true,
        },
    );
    assert_eq!(again.version, next.version + 1);
    assert_eq!(one_row(&s, "SELECT count(*) FROM commitment_marks"), 1);
    // The untick owes it again.
    pressed(
        &mut s,
        &again,
        "today",
        Press::Tick {
            item: BlockId::try_from(owed.id.as_str()).unwrap(),
            done: false,
        },
    );
    assert_eq!(done(&s, &owed), None);
    let view = s.workstream(&GetWorkstream { id: ws }).unwrap();
    assert!(view.commitments.iter().any(|c| c.id == owed.id));
}

fn promise(s: &mut Store, text: &str, due: &str) -> Commitment {
    s.add_commitment(
        &AddCommitment {
            workstream: WS.parse().unwrap(),
            to: None,
            text: text.to_owned(),
            due: if due.is_empty() {
                None
            } else {
                Some(due.parse().unwrap())
            },
        },
        t("09:00"),
    )
    .unwrap()
}

fn done(s: &Store, c: &Commitment) -> Option<Timestamp> {
    let ns: Option<i64> = s
        .connection()
        .query_row(
            "SELECT done_at FROM commitments WHERE id = ?1",
            [c.id.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    ns.map(from_ns)
}

/// 2026-12-16T10:00:00Z, a tick the day before.
fn kept_yesterday_at() -> jiff::Timestamp {
    "2026-12-16T10:00:00Z".parse().unwrap()
}

fn one_row(s: &Store, sql: &str) -> i64 {
    s.connection().query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn todays_promises_are_owed_today_and_kept_today_only() {
    let mut s = store();
    let overdue = promise(&mut s, "Chase Priya on OPS-7", "2026-12-15");
    let due = promise(&mut s, "Reply to Dana about PAY-42", "2026-12-17");
    promise(&mut s, "Book the review", "2026-12-18");
    promise(&mut s, "Something undated", "");
    let kept_today = promise(&mut s, "Merge !123", "2026-12-16");
    let kept_yesterday = promise(&mut s, "Old tick", "2026-12-16");
    s.connection()
        .execute(
            "UPDATE commitments SET done_at = ?1 WHERE id = ?2",
            params![
                to_ns(Timestamp::from(t("12:00"))).unwrap(),
                kept_today.id.as_str()
            ],
        )
        .unwrap();
    s.connection()
        .execute(
            "UPDATE commitments SET done_at = ?1 WHERE id = ?2",
            params![
                to_ns(Timestamp::from(kept_yesterday_at())).unwrap(),
                kept_yesterday.id.as_str()
            ],
        )
        .unwrap();
    let out = s
        .todays_promises(
            "2026-12-17".parse().unwrap(),
            "2026-12-17T00:00:00Z".parse().unwrap(),
        )
        .unwrap();
    let ids: Vec<&CommitmentId> = out.iter().map(|p| &p.commitment.id).collect();
    assert_eq!(
        ids,
        [&overdue.id, &kept_today.id, &due.id],
        "in the briefing's order"
    );
    assert!(out[1].kept);
    assert_eq!(
        out.iter().map(|p| p.kept).collect::<Vec<_>>(),
        [false, true, false]
    );
    assert_eq!(out[0].commitment.text, "Chase Priya on OPS-7");
}

/// Every My MRs query uses its index with no full-table SCAN: `events_by_thread` for the
/// bridge's `change.*` events (with no temp B-tree sort), `event_refs` for its latest
/// `pipeline.*` event, and `coder_intake_by_change` for a live Coder job.
#[test]
fn my_mrs_queries_never_scan_and_use_the_bridge_indexes() {
    let s = store();
    let explain = |sql: &str, params: &[&str]| -> Vec<String> {
        let mut stmt = s
            .connection()
            .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap();
        stmt.query_map(rusqlite::params_from_iter(params), |r| r.get(3))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };
    let hello = explain(MY_MRS_HELLO, &["gitlab"]);
    let changes = explain(MY_MRS_CHANGES, &["gitlab"]);
    let pipeline = explain(MY_MRS_PIPELINE, &["gitlab:mr:pay/api!123", "gitlab"]);
    let coder = explain(MY_MRS_CODER, &["gitlab", "gitlab:mr:pay/api!123"]);
    for (name, plan) in [
        ("hello", &hello),
        ("changes", &changes),
        ("pipeline", &pipeline),
        ("coder", &coder),
    ] {
        assert!(!plan.is_empty(), "{name}");
        for step in plan {
            assert!(!step.contains("SCAN"), "{name}: {plan:?}");
        }
    }
    assert!(
        changes.iter().any(|s| s.contains("events_by_thread")),
        "{changes:?}"
    );
    assert!(
        !changes.iter().any(|s| s.contains("USE TEMP B-TREE")),
        "{changes:?}"
    );
    assert!(
        pipeline
            .first()
            .is_some_and(|s| s.contains("SEARCH r USING PRIMARY KEY (ref=?)")),
        "{pipeline:?}"
    );
    assert!(
        coder.iter().any(|s| s.contains("coder_intake_by_change")),
        "{coder:?}"
    );
}

#[test]
fn my_mrs_source_scopes_to_change_bridges_and_current_registration() {
    use armageddon_proto::{Event, Hello, PerItem};
    use serde_json::json;

    let mut s = store();
    let gl = BridgeId::try_from("gitlab").unwrap();
    let slack = BridgeId::try_from("slack").unwrap();
    bridge(&mut s, "gitlab");
    bridge(&mut s, "slack");

    // No hello yet.
    assert!(s.my_mrs_source(&gl).unwrap().is_none());

    // A bridge without `change.*` in `event_kinds` returns None.
    let slack_hello: Hello = serde_json::from_value(json!({
        "protocol": "1.0",
        "bridge": {"name": "Slack", "version": "1.0.0"},
        "system": "slack",
        "base_url": "http://127.0.0.1:1",
        "state": "ok",
        "account": {"id": "U0ZZZ", "name": "zzz"},
        "scopes": [{"id": "channel:C1", "label": "#pay", "kind": "channel"}],
        "event_kinds": ["message.channel"],
        "action_kinds": [],
        "request_kinds": [],
    }))
    .unwrap();
    s.set_hello(&slack, &slack_hello, t("08:00")).unwrap();
    assert!(s.my_mrs_source(&slack).unwrap().is_none());

    // GitLab hello with `change.*`.
    let gl_hello = |account_id: &str| -> Hello {
        serde_json::from_value(json!({
            "protocol": "1.0",
            "bridge": {"name": "GitLab", "version": "1.0.0"},
            "system": "gitlab",
            "base_url": "http://127.0.0.1:2",
            "state": "ok",
            "account": {"id": account_id, "name": "zzz"},
            "scopes": [{"id": "project:pay/api", "label": "pay/api", "kind": "project"}],
            "event_kinds": ["change.opened", "change.updated", "pipeline.succeeded", "pipeline.failed"],
            "action_kinds": [],
            "request_kinds": [],
        }))
        .unwrap()
    };
    s.set_hello(&gl, &gl_hello("U0ZZZ"), t("08:00")).unwrap();

    let ev = |v: serde_json::Value| PerItem::Valid(serde_json::from_value::<Event>(v).unwrap());
    s.ingest_events(
        &gl,
        &[
            ev(json!({
                "id": "gitlab:mr:pay/api!123",
                "kind": "change.opened",
                "occurred_at": "2026-12-17T08:10:00Z",
                "scope": "project:pay/api",
                "subject": "gitlab:mr:pay/api!123",
                "title": "!123 Fix refund rounding",
                "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
            })),
            ev(json!({
                "id": "gitlab:pipeline:pay/api#1",
                "kind": "pipeline.failed",
                "occurred_at": "2026-12-17T08:12:00Z",
                "scope": "project:pay/api",
                "subject": "gitlab:pipeline:pay/api#1",
                "refs": ["gitlab:mr:pay/api!123"],
                "fields": {"status": "failed"},
            })),
            ev(json!({
                "id": "gitlab:pipeline:pay/api#2",
                "kind": "pipeline.succeeded",
                "occurred_at": "2026-12-17T08:15:00Z",
                "scope": "project:pay/api",
                "subject": "gitlab:pipeline:pay/api#2",
                "refs": ["gitlab:mr:pay/api!123"],
                "fields": {"status": "success"},
            })),
        ],
        t("08:16"),
    )
    .unwrap();

    let src = s.my_mrs_source(&gl).unwrap().unwrap();
    assert_eq!(src.account.as_ref().unwrap().id.as_str(), "U0ZZZ");
    assert_eq!(src.changes.len(), 1);
    let mr: Ref = "gitlab:mr:pay/api!123".try_into().unwrap();
    assert_eq!(
        src.pipelines.get(&mr).unwrap().id.as_str(),
        "gitlab:pipeline:pay/api#2",
        "latest pipeline wins"
    );
    assert!(src.coder_active.is_empty());

    // Changing the bridge's account rotates `link_source`, hiding the previous account's events.
    s.set_hello(&gl, &gl_hello("U0OTHER"), t("08:20")).unwrap();
    let after = s.my_mrs_source(&gl).unwrap().unwrap();
    assert!(after.changes.is_empty());
    assert!(after.pipelines.is_empty());
}

/// Ending a session through `save_session` / `end_run` emits `PinsChange::Changed` with
/// `resting: true, waits_on_you: false` at the same version, clears its untold `pin_presses`
/// without touching other sessions, and resuming wakes the pin back up live.
#[test]
fn ending_and_resuming_a_session_rests_its_pins_and_clears_untold_presses() {
    use crate::store::agents::{MayPropose, RunOutcome, SessionRecord};
    use armageddon_proto::local_api::ModelName;
    use armageddon_proto::local_api::agents::{Held, SessionState};

    let mut s = store();
    let rec = |n: u32, state: SessionState, ended_at: Option<Timestamp>| SessionRecord {
        id: ses(n),
        role: AgentRole::Investigator,
        workstream: None,
        thread: None,
        proposes: MayPropose::Any,
        cwd: format!("/runs/{n}"),
        claude: format!("0193f000-0000-7000-8000-{n:012}"),
        model: ModelName::try_from("sonnet").unwrap(),
        state,
        started_at: Timestamp::from(t("09:00")),
        ended_at,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        host: "{}".into(),
    };

    let s1_queued = s
        .save_session(
            &rec(
                1,
                SessionState::Queued {
                    why: Held::AtOnce,
                    since: Timestamp::from(t("09:00")),
                },
                None,
            ),
            Timestamp::from(t("09:00")),
        )
        .unwrap();
    assert!(s1_queued.pins.is_empty());
    s.save_session(
        &rec(
            2,
            SessionState::Queued {
                why: Held::AtOnce,
                since: Timestamp::from(t("09:00")),
            },
            None,
        ),
        Timestamp::from(t("09:00")),
    )
    .unwrap();

    // Set an awaiting pin on session 1 and another on session 2, plus a built-in pin.
    let p1 = set(
        &mut s,
        1,
        &pin_set(
            "p1",
            vec![choice("q", "Which?", &["A", "B"]), input("note")],
        ),
        "09:05",
    );
    let p2 = set(&mut s, 2, &pin_set("p2", vec![input("note")]), "09:05");
    let _built = builtin(&s, &[checklist("today", &[("a", false)])]);

    // Press the input block on both so `p1` still waits on its choice and both sessions owe a press.
    let p1 = pressed(
        &mut s,
        &p1,
        "note",
        Press::Input {
            text: "one".to_owned(),
        },
    );
    assert!(p1.waits_on_you);
    pressed(
        &mut s,
        &p2,
        "note",
        Press::Input {
            text: "two".to_owned(),
        },
    );
    let seq1 = s.presses_for(&ses(1)).unwrap()[0].seq;
    let seq2 = s.presses_for(&ses(2)).unwrap()[0].seq;
    assert!(s.press_still_owed(seq1).unwrap());
    assert!(s.press_still_owed(seq2).unwrap());

    // Moving between active states emits no pin changes and keeps untold presses.
    let s1_working = s
        .save_session(
            &rec(1, SessionState::Working { doing: None }, None),
            Timestamp::from(t("09:06")),
        )
        .unwrap();
    assert!(s1_working.pins.is_empty());
    assert!(s.press_still_owed(seq1).unwrap());

    // Start and end a run on session 1, ending the session in the same transaction.
    s.start_run(&ses(1), "run-1", Timestamp::from(t("09:06")))
        .unwrap();
    let done = rec(
        1,
        SessionState::Done {
            summary: Some("Finished.".into()),
        },
        Some(Timestamp::from(t("09:10"))),
    );
    let ended = s
        .end_run(
            &ses(1),
            RunOutcome::Rested,
            Timestamp::from(t("09:10")),
            Some(&done),
        )
        .unwrap();

    let mut want_resting = p1.clone();
    want_resting.resting = true;
    want_resting.waits_on_you = false;
    assert_eq!(
        ended.pins,
        [PinsChange::Changed {
            pin: Box::new(want_resting.clone()),
        }]
    );
    assert_eq!(want_resting.version, p1.version, "version stays unchanged");

    // Session 1's untold press was deleted; session 2's is untouched.
    assert!(s.presses_for(&ses(1)).unwrap().is_empty());
    assert!(!s.press_still_owed(seq1).unwrap());
    assert!(s.press_still_owed(seq2).unwrap());
    assert_eq!(s.presses_for(&ses(2)).unwrap().len(), 1);

    // Pressing the resting pin returns `unavailable` with the expected message.
    let err = press(&mut s, &want_resting, "q", Press::Choose { index: 0 }).unwrap_err();
    let CallError::Refused(refused_err) = err else {
        panic!("{err:?}");
    };
    assert_eq!(refused_err.code, ApiErrorCode::Unavailable);
    assert_eq!(
        refused_err.message,
        "Its agent has finished: nobody would read the answer."
    );

    // Resuming session 1 (`Done -> Queued`) wakes its pin back up live at the same version.
    let resumed = s
        .save_session(
            &rec(
                1,
                SessionState::Queued {
                    why: Held::AtOnce,
                    since: Timestamp::from(t("09:12")),
                },
                None,
            ),
            Timestamp::from(t("09:12")),
        )
        .unwrap();
    assert_eq!(
        resumed.pins,
        [PinsChange::Changed {
            pin: Box::new(p1.clone()),
        }]
    );
    let all = listed(&s);
    assert_eq!(
        all.iter().find(|p| p.id == p1.id).unwrap(),
        &p1,
        "session 1 pin woke back up"
    );
    assert!(!all.iter().find(|p| p.id == p2.id).unwrap().resting);
    assert!(
        !all.iter()
            .find(|p| p.kind == PinKind::Today)
            .unwrap()
            .resting,
        "built-in pin never rests"
    );
    press(&mut s, &p1, "q", Press::Choose { index: 0 }).unwrap();
}

/// A non-waiting pin that fits active (`waits_on_you: false`) but would exceed `MAX_PIN_BYTES`
/// once `"resting":true` (+15 bytes) is serialized is refused by `set_pin`.
#[test]
fn a_pin_that_fits_only_active_and_not_resting_is_refused() {
    let mut s = store();
    session(&s, 1, "assistant");
    let make = |pad: usize| {
        // Five 12 KiB blocks plus a 3 KiB block and a pad within MAX_MARKDOWN_CHARS (4000)
        // to find the exact MAX_PIN_BYTES boundary with no waiting blocks.
        let mut blocks: Vec<Block> = (0..5).map(|_| text(&"€".repeat(4000))).collect();
        blocks.push(text(&"€".repeat(1000)));
        blocks.push(text(&"y".repeat(pad.max(1))));
        pin_set("big-nonwaiting", blocks)
    };
    let fits = |s: &mut Store, pad| s.set_pin(&ses(1), &make(pad), t("10:00")).is_ok();
    let (mut lo, mut hi) = (1usize, 4000usize);
    assert!(fits(&mut s, lo) && !fits(&mut s, hi));
    while hi - lo > 1 {
        let mid = (lo + hi) / 2;
        if fits(&mut s, mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let pin = set(&mut s, 1, &make(lo), "10:00");
    assert!(!pin.waits_on_you);
    // One byte more fits when active (even at max version), yet exceeds MAX_PIN_BYTES once
    // `resting: true` is added.
    let mut over = pin.clone();
    over.blocks = make(hi).blocks;
    over.version = u32::MAX;
    assert!(
        over.check().is_ok(),
        "active form fits at pad={hi}: {} bytes",
        serde_json::to_vec(&over).unwrap().len()
    );
    over.resting = true;
    assert!(
        serde_json::to_vec(&over).unwrap().len() > MAX_PIN_BYTES,
        "resting form exceeds MAX_PIN_BYTES"
    );
    assert!(over.check().is_err());

    // The accepted pin still validates and lists cleanly once its session ends.
    end(&s, 1);
    let shown = listed(&s);
    assert_eq!(shown.len(), 1);
    assert!(shown[0].resting);
    assert!(serde_json::to_vec(&shown[0]).unwrap().len() <= MAX_PIN_BYTES);
}
