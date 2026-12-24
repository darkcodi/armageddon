//! What the window says of events and of the answers to lookups.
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

/// The answer that an agent gets with these events.
fn answer(events: &[domain::Event]) -> String {
    let events: Vec<_> = events.iter().collect();
    let rows = crate::event::views(&events, 64 * 1024, 240 * 1024, true);
    json!({"events":rows}).to_string()
}
fn chat(text: &str) -> Harness {
    let mut s = state();
    for (id, author, text) in [(20, "Lead", "Looking"), (21, "Bridge", text)] {
        s.messages.push(Message {
            id,
            stream: 5,
            author: author.into(),
            text: text.into(),
            ..Default::default()
        });
    }
    Harness::new(s)
}

#[test]
fn a_long_answer_begins_in_plain_words_and_opens_from_its_start() {
    let long = "Fine by me.\n".repeat(400);
    let comment = |id| event(id, None, CHANGE, &long, dana());
    let text = answer(&(100..147).map(comment).collect::<Vec<_>>());
    assert!(text.len() > 200_000);
    let mut h = chat(&text);
    let closed = texts(&mut h);
    let brief = closed.iter().find(|t| t.starts_with(CHANGE));
    let lines: Vec<_> = brief.expect("no beginning").lines().collect();
    assert_eq!(lines.len(), 6, "{lines:#?}");
    assert!(lines[1].starts_with("Dana Kim  ·  Fine by me. Fine by me."));
    assert_eq!(lines[5], "… 43 more");
    assert!(closed.iter().all(|t| t.len() < 2000));

    // The chat was at its end. It must not jump to the end of this text.
    h.label("Bridge");
    for _ in 0..3 {
        let open = h.frame(vec![]);
        assert!(open.iter().any(|(t, _)| *t == text));
        let (_, at) = open.iter().find(|(t, _)| t == "Bridge").unwrap();
        assert!((0. ..700.).contains(&at.y), "{at}");
    }
    h.label("Bridge");
    assert_eq!(texts(&mut h), closed);
}

#[test]
fn answers_of_every_kind_begin_with_what_they_are_about() {
    let found = [
        event(11, Some("Refunds"), "PAY-57 Refunds", "Retry", dana()),
        event(12, Some("Merged"), "!121 Remove the old flag", "", dana()),
    ];
    let mut found: Value = serde_json::from_str(&answer(&found)).unwrap();
    found["events"][1]["subject"] = json!("gitlab:mr:pay/api!121");
    // A log line has no title and no item. Its bridge says only of which kind it is.
    let log = |id, text| {
        let mut line = event(id, Some("query.result"), "", text, json!({}));
        line.data.target["v1"]["kind"] = json!("query.result");
        line.data.target["v1"]["subject"] = json!(format!("splunk:event:{id}"));
        line
    };
    let logs = [log(11, "ERROR node proxy 502"), log(12, "ERROR timeout")];
    // A message is what its discussion is called. A short reply can be a part of that.
    let release = "#pay-team: Look, who takes the release? (pinned)";
    let mut messages = [
        event(11, None, release, "Look, who takes the release?", dana()),
        event(12, None, release, "ok", dana()),
    ];
    for (e, id) in messages.iter_mut().zip(["slack:msg:1", "slack:msg:2"]) {
        e.data.target["v1"]["id"] = json!(id);
        e.data.target["v1"]["subject"] = json!("slack:msg:1");
    }
    let title = json!({"result":{"ref":"jira:issue:PAY-42","title":"PAY-42 Refund rounding",
        "text":"Round half to even.","fields":{"status":"In Progress"}}});
    let files = json!({"result":{"head_sha":"a","base_sha":"b","files":[
        {"path":"src/client.rs","status":"modified","diff":"@@ -1 +1 @@"},
        {"path":"src/lib.rs","status":"added","diff":"@@ -1 +1 @@"}]}});
    let table = json!({"result":{"fields":["host"],"rows":[{"host":"web-1"},{"host":"web-2"}]}});
    let lines = "Found nothing.\n".repeat(200);
    let old = answer(&[event(11, None, CHANGE, &"Budget ".repeat(3000), dana())]);
    let (cut, _) = old.split_at(16_000);
    for (text, brief) in [
        (
            found.to_string().as_str(),
            "Dana Kim  ·  PAY-57 Refunds\nDana Kim  ·  Merged  ·  !121 Remove the old flag",
        ),
        (&answer(&logs), "ERROR node proxy 502\nERROR timeout"),
        (
            &answer(&messages),
            "Dana Kim  ·  #pay-team: Look, who takes the release? (pinned)\nDana Kim  ·  ok",
        ),
        (&title.to_string(), "PAY-42 Refund rounding"),
        (&files.to_string(), "src/client.rs\nsrc/lib.rs"),
        (
            &table.to_string(),
            "{\"host\":\"web-1\"}\n{\"host\":\"web-2\"}",
        ),
        ("{\"events\":[]}", "Nothing found"),
        // Text of other tools, and an answer as an older version saved it.
        (&lines, "Found nothing.\nFound nothing."),
        (cut, cut.split_at(20).0),
    ] {
        let mut h = chat(text);
        let closed = texts(&mut h);
        let shown = closed.iter().find(|t| t.starts_with(brief));
        assert!(shown.is_some_and(|t| t.len() < 1000), "{closed:#?}");
        h.label("Bridge");
        assert!(texts(&mut h).iter().any(|t| t == text));
    }
    // What says everything has nothing to open.
    let mut h = chat("Read failed · Not found");
    let before = texts(&mut h);
    h.label("Bridge");
    assert_eq!(texts(&mut h), before);
    assert!(before.contains(&"Read failed · Not found".into()));
}

/// Where each text that begins like this is drawn, once the chat has come to rest.
fn places(h: &mut Harness, text: &str) -> Vec<Pos2> {
    for _ in 0..3 {
        h.frame(vec![]);
    }
    let drawn = h.frame(vec![]).into_iter();
    drawn
        .filter(|(t, _)| t.starts_with(text))
        .map(|(_, at)| at)
        .collect()
}
fn place(h: &mut Harness, text: &str) -> f32 {
    let at = places(h, text);
    assert_eq!(at.len(), 1, "{text}");
    at[0].y
}
/// The message field covers the last 140 of the window.
fn in_view(h: &Harness, y: f32) -> bool {
    (69. ..h.size.y - 140.).contains(&y)
}
fn scroll(h: &mut Harness, by: f32) {
    let wheel = Event::MouseWheel {
        unit: MouseWheelUnit::Point,
        delta: vec2(0., by),
        phase: TouchPhase::Move,
        source: MouseWheelSource::Wheel,
        modifiers: Modifiers::NONE,
    };
    h.frame(vec![Event::PointerMoved(pos2(700., 400.)), wheel]);
    for _ in 0..30 {
        h.frame(vec![]);
    }
}
fn say(h: &mut Harness, author: &str, text: &str) {
    let id = h.state.messages.last().map_or(20, |m| m.id + 1);
    h.state.messages.push(Message {
        id,
        stream: 5,
        author: author.into(),
        text: text.into(),
        ..Default::default()
    });
}
fn assert_follows(h: &mut Harness) {
    for n in 0..4 {
        let text = format!("Reply {n}");
        say(h, "Lead", &format!("{text}\nwith\nseveral\nlines"));
        let at = place(h, &text);
        assert!(in_view(h, at), "{text} is at {at}");
    }
}
/// A chat at its end with some messages and then some long answers.
fn conversation(messages: usize, answers: usize) -> Harness {
    let comment = |id| event(id, None, CHANGE, &"Fine by me.\n".repeat(40), dana());
    let text = answer(&(100..147).map(comment).collect::<Vec<_>>());
    let mut h = Harness::new(state());
    for n in 0..messages {
        say(&mut h, "Lead", &format!("Message {n}"));
    }
    for _ in 0..answers {
        say(&mut h, "Bridge", &text);
    }
    assert_eq!(places(&mut h, "Bridge").len(), answers);
    h
}

#[test]
fn a_chat_follows_new_messages_again_after_an_answer_was_closed() {
    for messages in [0, 1, 40] {
        let mut h = conversation(messages, 1);
        let at = place(&mut h, "Bridge");
        for _ in 0..2 {
            h.label("Bridge");
            assert!((place(&mut h, "Bridge") - at).abs() < 2.);
            h.label("Bridge");
            assert_eq!(place(&mut h, "Bridge"), at);
        }
        assert_follows(&mut h);
    }
    // Also when all of it was read, and the way back up went too far.
    let mut h = conversation(40, 1);
    h.label("Bridge");
    scroll(&mut h, -2000.);
    scroll(&mut h, 2100.);
    h.label("Bridge");
    assert_follows(&mut h);
}

#[test]
fn a_reply_that_came_while_an_answer_was_open_is_in_view_once_it_is_closed() {
    let mut h = conversation(40, 1);
    let at = place(&mut h, "Bridge");
    h.label("Bridge");
    say(&mut h, "Lead", "It is about\nthe retry\nbudget");
    assert!((place(&mut h, "Bridge") - at).abs() < 2.);
    h.label("Bridge");
    for text in ["Bridge", "It is about"] {
        let at = place(&mut h, text);
        assert!(in_view(&h, at), "{text} is at {at}");
    }
    assert_follows(&mut h);

    // When more came than fits, reading goes on below the answer.
    let mut h = conversation(40, 1);
    h.label("Bridge");
    for n in 0..30 {
        say(&mut h, "Lead", &format!("Later {n}."));
    }
    h.label("Bridge");
    for text in ["Bridge", "Later 0."] {
        let at = place(&mut h, text);
        assert!(in_view(&h, at), "{text} is at {at}");
    }
}

#[test]
fn an_answer_opens_and_closes_in_its_place() {
    let mut h = conversation(40, 1);
    for n in 0..4 {
        say(&mut h, "Lead", &format!("Later {n}."));
    }
    scroll(&mut h, 200.);
    let at = place(&mut h, "Bridge");
    for _ in 0..4 {
        h.label("Bridge");
        assert_eq!(place(&mut h, "Bridge"), at);
    }
    say(&mut h, "Lead", "Reply");
    assert_eq!(place(&mut h, "Bridge"), at);

    // The first of two open answers doesn't give way to the end of the second.
    let mut h = conversation(40, 2);
    let click = |h: &mut Harness, n: usize| {
        let at = places(h, "Bridge")[n];
        assert!(in_view(h, at.y), "{at}");
        h.click(at);
        places(h, "Bridge")
    };
    let first = click(&mut h, 0)[0];
    scroll(&mut h, -1e6);
    click(&mut h, 1);
    scroll(&mut h, 1e6);
    let top = places(&mut h, "Bridge")[0];
    scroll(&mut h, first.y - top.y);
    for at in click(&mut h, 0) {
        assert!(in_view(&h, at.y), "{at}");
    }
    click(&mut h, 1);
    assert_follows(&mut h);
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
