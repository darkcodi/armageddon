//! What the window says of events.
use super::*;
use serde_json::{Value, json};

const CHANGE: &str = "!118 Retry budget for the payment client";

/// An event as a bridge sends it, linked to the workstream. The title is the item's when it has
/// none of its own.
fn event(id: Id, title: Option<&str>, item: &str, body: &str, more: Value) -> domain::Event {
    let mut v1 = json!({"subject":"gitlab:mr:pay/api!118","subject_title":item,
        "location":{"label":"pay/api"}});
    v1.as_object_mut()
        .unwrap()
        .extend(more.as_object().unwrap().clone());
    domain::Event {
        id,
        links: vec![5],
        data: Delivery {
            title: title.unwrap_or(item).into(),
            body: body.into(),
            scope: "reviews".into(),
            target: json!({"v1":v1}),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}
fn dana() -> Value {
    json!({"actor":{"id":"19","name":"dana","display_name":"Dana Kim"}})
}
fn events() -> Vec<domain::Event> {
    let mut remark = dana();
    remark["fields"] = json!({"path":"src/client.rs","line":118,"resolved":false});
    let me = json!({"actor":{"id":"42","name":"zzz","is_me":true}});
    let error = "PAYMENTS-API-0F KeyError: 'amount'";
    let mut old = event(
        16,
        Some("API-829  ·  Invoices"),
        "",
        "16 exports failed.",
        json!({}),
    );
    old.data.target = Value::Null;
    vec![
        event(11, None, CHANGE, "nit: call it\n`budget`", remark),
        event(12, None, CHANGE, "Sure, looking now", me),
        event(13, Some("Merged"), "!121 Remove the old flag", "", dana()),
        event(14, Some("Regressed in api@1.4.2"), error, "", json!({})),
        event(15, Some("Refunds"), "PAY-57 Refunds", "Retry", dana()),
        old,
    ]
}
fn texts(h: &mut Harness) -> Vec<String> {
    h.frame(vec![]).into_iter().map(|(text, _)| text).collect()
}
fn assert_drawn(texts: &[String], expected: &[&str]) {
    for text in expected {
        assert!(texts.iter().any(|t| t == text), "no {text:?} in {texts:#?}");
    }
}

#[test]
fn events_say_who_did_what_to_which_item() {
    let mut s = state();
    s.events.extend(events());
    let mut h = Harness::new(s);
    for screen in [Events(None), Events(Some(5))] {
        h.live.go(screen);
        assert_drawn(
            &texts(&mut h),
            &[
                CHANGE,
                "Dana Kim  ·  nit: call it `budget`",
                "You  ·  Sure, looking now",
                "Merged  ·  !121 Remove the old flag",
                "Dana Kim",
                "Regressed in api@1.4.2  ·  PAYMENTS-API-0F KeyError: 'amount'",
                "PAY-57 Refunds",
                "Dana Kim  ·  Retry",
                // Events of older versions have no more than this.
                "API-829  ·  Invoices",
                "16 exports failed.",
            ],
        );
    }
    h.live.go(Events(None));
    h.label("Dana Kim  ·  nit: call it `budget`");
    let open = texts(&mut h);
    let open = open.iter().find(|t| t.contains("nit: call it\n`budget`"));
    let open = open.expect("not open");
    for part in [CHANGE, "Dana Kim", "pay/api", "src/client.rs:118"] {
        assert!(open.contains(part), "no {part} in {open}");
    }
}

#[test]
fn rows_in_chats_and_cards_name_the_person_and_the_item() {
    let mut s = state();
    s.events.extend(events());
    s.messages.push(Message {
        id: 21,
        stream: 5,
        author: "You".into(),
        text: "Have a look".into(),
        events: vec![11, 13, 14, 16],
        ..Default::default()
    });
    s.proposals.push(Proposal {
        id: 22,
        stream: 5,
        events: vec![12],
        change: Change::Action("change.comment".into()),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    assert_drawn(
        &texts(&mut h),
        &[
            &format!("#11   Dana Kim  ·  {CHANGE}"),
            "#13   Dana Kim  ·  Merged  ·  !121 Remove the old flag",
            "#14   Regressed in api@1.4.2  ·  PAYMENTS-API-0F KeyError: 'amount'",
            "#16   API-829  ·  Invoices",
        ],
    );
    h.label(&format!("#11   Dana Kim  ·  {CHANGE}"));
    let open = texts(&mut h);
    let open = open.iter().find(|t| t.contains("nit: call it\n`budget`"));
    assert!(open.expect("not open").contains("src/client.rs:118"));

    h.live.go(Review(22));
    let card = format!("#12   You  ·  {CHANGE}");
    assert_drawn(&texts(&mut h), &[&card]);

    h.live.go(Attach(5));
    let first = format!("#11   {CHANGE}");
    let choices = [&first, "Dana Kim  ·  nit: call it `budget`", "Dana Kim"];
    assert_drawn(&texts(&mut h), &choices);
}

#[test]
fn long_names_titles_and_texts_stay_short_in_a_row() {
    let word = "x".repeat(50_000);
    let words = "Fine by me.\n".repeat(5000);
    let mut s = state();
    for (id, long) in [(11, &word), (12, &words)] {
        let more = json!({"actor":{"display_name":long},"fields":{"path":long,"line":1}});
        s.events.push(event(id, Some(long), long, long, more));
    }
    s.messages.push(Message {
        id: 21,
        stream: 5,
        author: "You".into(),
        events: vec![11, 12],
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.size = vec2(960., 650.);
    for screen in [Chat(5), Events(None), Attach(5)] {
        h.live.go(screen);
        let drawn = texts(&mut h);
        assert!(drawn.iter().any(|t| t.contains("Fine by me.")));
        for text in drawn {
            assert!(
                text.len() < 1000,
                "{screen:?} lays out {} bytes",
                text.len()
            );
        }
    }
}

/// A lookup of a ticket with a long history brings a lot that is old. The news stays on top.
#[test]
fn what_an_agent_looked_up_is_listed_by_its_own_time() {
    let mut s = state();
    let mut row = |id: Id, at: i64, received: i64, looked_up: bool| {
        let mut e = event(id, None, CHANGE, "", json!({}));
        (e.data.at, e.received) = (at, received);
        e.data.target["requested"] = json!(looked_up);
        e.links.clear();
        s.events.push(e);
    };
    row(21, 900, 1000, false);
    row(22, 100, 1100, true);
    row(23, 950, 1100, true);
    row(24, 0, 1100, true);
    // A scan can bring old events too, and those are news.
    row(25, 200, 1050, false);
    let list = |s: &State| -> Vec<_> {
        let all = crate::live::events::newest(s, |e| e.id > 20);
        all.iter().map(|e| e.id).collect()
    };
    assert_eq!(list(&s), [24, 25, 21, 23, 22]);
    // In a workstream it counts from when it came.
    s.events.iter_mut().find(|e| e.id == 22).unwrap().links = vec![5];
    assert_eq!(list(&s), [24, 22, 25, 21, 23]);
    // What an import has brought stays where it was, also there.
    s.events.iter_mut().find(|e| e.id == 22).unwrap().imported = true;
    assert_eq!(list(&s), [24, 25, 21, 23, 22]);
}

/// Events 11, 10 and 9 from the top, of which only 11 is linked, and a second workstream.
fn bulk() -> Harness {
    let mut s = state();
    s.streams.push(Workspace {
        id: 6,
        name: "Payments".into(),
        ..Default::default()
    });
    for (id, revision, links) in [(9, 5, vec![]), (10, 2, vec![]), (11, 3, vec![5])] {
        s.events.push(domain::Event {
            id,
            revision,
            links,
            data: Delivery {
                title: format!("Sample {id}"),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });
    }
    let mut h = Harness::new(s);
    h.live.go(Events(None));
    h
}
/// Where the box at the start of the row with this text is.
fn tick_at(h: &mut Harness, text: &str) -> Pos2 {
    let labels = h.frame(vec![]);
    let (_, at) = labels.iter().find(|(t, _)| t == text).expect(text);
    // The page starts halfway between the sidebar and the edge, at its widest.
    pos2((1220. + 264. - 896.) / 2. + 21., at.y)
}
fn tick(h: &mut Harness, text: &str) {
    let at = tick_at(h, text);
    h.click(at);
}
/// What a popup shows over the page, rather than the same words in the sidebar.
fn choose(h: &mut Harness, name: &str) {
    let labels = h.frame(vec![]);
    let (_, at) = labels.iter().rev().find(|(t, _)| t == name).expect(name);
    h.click(*at);
}

#[test]
fn the_events_list_narrows_to_one_bridge() {
    let mut h = bulk();
    for (id, source, name) in [
        (1, Source::GitLab, "Web GitLab"),
        (2, Source::Slack, "Team Slack"),
    ] {
        h.state.connections.push(Connection {
            id,
            source,
            name: name.into(),
            ..Default::default()
        });
    }
    // 9 came through Slack, 10 through a bridge removed since, 11 through GitLab.
    for (id, connection, source) in [
        (9, 2, Source::Slack),
        (10, 3, Source::Jira),
        (11, 1, Source::GitLab),
    ] {
        let e = h.state.events.iter_mut().find(|e| e.id == id).unwrap();
        (e.connection, e.source) = (connection, source);
    }
    let samples = |h: &mut Harness| -> Vec<String> {
        let drawn = texts(h);
        drawn
            .into_iter()
            .filter(|t| t.starts_with("Sample"))
            .collect()
    };
    assert_eq!(samples(&mut h), ["Sample 11", "Sample 10", "Sample 9"]);
    tick(&mut h, "Sample 11");
    h.label("All bridges");
    assert_drawn(
        &texts(&mut h),
        &["Web GitLab", "Team Slack", "Jira (removed)"],
    );
    choose(&mut h, "Team Slack");
    assert_eq!(h.live.from, Some(2));
    assert_eq!(samples(&mut h), ["Sample 9"]);
    // What was picked among the others would act out of sight.
    assert!(!texts(&mut h).iter().any(|t| t.ends_with("selected")));
    h.label("Team Slack");
    choose(&mut h, "Jira (removed)");
    assert_eq!(samples(&mut h), ["Sample 10"]);
    // A workstream's own list narrows the same way, to the bridges of its events.
    h.live.go(Events(Some(5)));
    assert_eq!(h.live.from, None);
    h.label("All bridges");
    let drawn = texts(&mut h);
    assert_drawn(&drawn, &["Web GitLab"]);
    assert!(!drawn.iter().any(|t| t == "Team Slack"));
    choose(&mut h, "Web GitLab");
    assert_eq!(samples(&mut h), ["Sample 11"]);
    // Once nothing of the bridge is left, the way back is at hand.
    h.state.events.retain(|e| e.id != 11);
    assert_drawn(&texts(&mut h), &["No events from this bridge"]);
    h.label("All bridges");
    assert_eq!(h.live.from, None);
    assert_drawn(&texts(&mut h), &["No linked events"]);
}

#[test]
fn picked_events_link_to_one_workstream_together() {
    let mut h = bulk();
    assert!(!texts(&mut h).iter().any(|t| t.ends_with("selected")));
    tick(&mut h, "Sample 11");
    tick(&mut h, "Sample 9");
    assert_drawn(
        &texts(&mut h),
        &["2 events selected", "Send 1 unlinked to Sorting Hat"],
    );
    h.label("Link to workstream");
    choose(&mut h, "Payments");
    let Some(Command::LinkAll { events, stream: 6 }) = h.commands.last() else {
        panic!("no bulk link");
    };
    assert_eq!(events, &[(9, 5), (11, 3)]);
    // 11 is in Investigate already, so only 9 goes there.
    h.label("Link to workstream");
    choose(&mut h, "Investigate");
    let Some(Command::LinkAll { events, stream: 5 }) = h.commands.last() else {
        panic!("no bulk link");
    };
    assert_eq!(events, &[(9, 5)]);
    assert!(texts(&mut h).contains(&"2 events selected".to_owned()));
    // Once the coordinator has linked them, the selection has served.
    let e = h.state.events.iter_mut().find(|e| e.id == 9).unwrap();
    (e.revision, e.links) = (6, vec![5]);
    assert!(!texts(&mut h).iter().any(|t| t.ends_with("selected")));
}

#[test]
fn a_range_goes_back_to_the_sorting_hat_and_stays_picked_if_refused() {
    let mut h = bulk();
    tick(&mut h, "Sample 11");
    let at = tick_at(&mut h, "Sample 9");
    h.modifiers = Modifiers::SHIFT;
    h.click(at);
    h.modifiers = Modifiers::NONE;
    assert_drawn(
        &texts(&mut h),
        &["3 events selected", "Send 2 unlinked to Sorting Hat"],
    );
    h.label("Send 2 unlinked to Sorting Hat");
    let Some(Command::ResortAll { events }) = h.commands.last() else {
        panic!("no bulk resort");
    };
    assert_eq!(events, &[(9, 5), (10, 2)]);
    h.state.notice = "This item has changed. Review its latest version.".into();
    assert!(texts(&mut h).contains(&"3 events selected".to_owned()));
}

#[test]
fn the_header_box_picks_every_shown_event_and_escape_clears() {
    let mut h = bulk();
    let at = tick_at(&mut h, "Time");
    h.click(at);
    assert_drawn(&texts(&mut h), &["3 events selected"]);
    h.click(at);
    assert!(!texts(&mut h).iter().any(|t| t.ends_with("selected")));
    h.click(at);
    h.frame(vec![Event::Key {
        key: Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }]);
    assert!(!texts(&mut h).iter().any(|t| t.ends_with("selected")));
}

#[test]
fn picked_events_unlink_from_one_workstream_together() {
    let mut h = bulk();
    for id in [9, 10] {
        let e = h.state.events.iter_mut().find(|e| e.id == id).unwrap();
        e.links = vec![6];
    }
    h.state
        .events
        .iter_mut()
        .find(|e| e.id == 11)
        .unwrap()
        .links = vec![5, 6];
    for row in ["Sample 11", "Sample 10", "Sample 9"] {
        tick(&mut h, row);
    }
    // Only the workstreams that some of them are in.
    h.label("Unlink");
    let labels = texts(&mut h);
    choose(&mut h, "Investigate");
    let Some(Command::UnlinkAll { events, stream: 5 }) = h.commands.last() else {
        panic!("no bulk unlink in {labels:?}");
    };
    assert_eq!(events, &[(11, 3)]);
    h.label("Unlink");
    choose(&mut h, "Payments");
    let Some(Command::UnlinkAll { events, stream: 6 }) = h.commands.last() else {
        panic!("no bulk unlink");
    };
    assert_eq!(events, &[(9, 5), (10, 2), (11, 3)]);

    // In a workstream's own list, unlinking is all there is to do.
    h.live.go(Events(Some(6)));
    tick(&mut h, "Sample 10");
    tick(&mut h, "Sample 9");
    let drawn = texts(&mut h);
    assert_drawn(
        &drawn,
        &["2 events selected", "Unlink from this workstream"],
    );
    assert!(
        !drawn
            .iter()
            .any(|t| t == "Link to workstream" || t.contains("Sorting Hat "))
    );
    h.label("Unlink from this workstream");
    let Some(Command::UnlinkAll { events, stream: 6 }) = h.commands.last() else {
        panic!("no bulk unlink");
    };
    assert_eq!(events, &[(9, 5), (10, 2)]);
}
