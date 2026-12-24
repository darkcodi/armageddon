use super::*;
use crate::domain::Delivery;

fn event(title: &str, v1: Value) -> Event {
    Event {
        data: Delivery {
            title: title.into(),
            scope: "reviews".into(),
            target: json!({"v1":v1}),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    }
}
/// Texts whose JSON is longer than they are, and one without a place to cut at.
fn texts() -> [String; 5] {
    [
        "let x = \"a\\b\";\n".repeat(100),
        "\u{1}\u{8}\u{c}\u{1f}\u{7f}\t\r".repeat(100),
        "Größe 你好 🙂\u{200b}\u{e0041} ".repeat(100),
        "x".repeat(1500),
        "One line\n".to_owned() + &"y".repeat(1500),
    ]
}

#[test]
fn a_size_is_the_length_of_the_json_for_an_agent() {
    let [a, b, c, ..] = texts();
    for v in [
        json!(null),
        json!([true, false, 0, -7, 1.5, 1e300, u64::MAX]),
        json!([]),
        json!({}),
        json!([[], {}, [{}], {"":""}]),
        json!({"a\n\"b":{"c":[a, b]},"ü":c}),
    ] {
        let json = armageddon_agents::prompt::data_json(&v).unwrap();
        assert_eq!(size(&v), json.len(), "{json}");
    }
}

#[test]
fn a_cut_text_is_a_beginning_that_fits_and_says_so() {
    for text in texts() {
        let whole = length(&text);
        assert_eq!(cut(&text, whole), None);
        for limit in 16..whole {
            let part = cut(&text, limit).expect("fits");
            assert!(length(&part) <= limit, "{limit}: {part:?}");
            assert!(text.starts_with(part.strip_suffix(CUT).unwrap()));
        }
    }
    // Half a line only where a whole one would leave out much more.
    let [code, .., word] = texts();
    assert!(cut(&code, 1000).unwrap().ends_with(&format!(";\n{CUT}")));
    assert!(cut(&word, 1000).unwrap().ends_with(&format!("y{CUT}")));
}

#[test]
fn a_value_fits_by_its_longest_texts_and_then_by_its_longest_list() {
    let [a, b, c, d, e] = texts();
    let mut v = json!({"title":"!7 Budget","texts":[a, b, c, d, e],"n":1});
    let whole = v.clone();
    assert_eq!(fit(&mut v, 1 << 20), (false, 0));
    assert_eq!(v, whole);
    assert_eq!(fit(&mut v, 4000), (true, 0));
    assert_eq!(v["title"], "!7 Budget");
    assert_eq!(v["texts"].as_array().unwrap().len(), 5);
    assert!((3000..=4000).contains(&size(&v)), "{}", size(&v));

    let mut v = json!({"rows":(0..500).map(|n| json!({"n":n})).collect::<Vec<_>>()});
    let (shortened, omitted) = fit(&mut v, 1000);
    let rows = v["rows"].as_array().unwrap();
    assert_eq!((shortened, omitted), (false, 500 - rows.len()));
    assert_eq!(rows[0], json!({"n":0}));
    assert!((900..=1000).contains(&size(&v)));

    // Neither texts nor lists.
    let keys = (0..500).map(|n| (format!("key {n}"), json!(n)));
    let mut v = Value::Object(keys.collect());
    assert_eq!(fit(&mut v, 1000), (true, 0));
    assert!(size(&v) <= 1000);
}

#[test]
fn a_title_names_the_item_once() {
    for (title, item, expected) in [
        ("!7 Budget", "!7 Budget", "!7 Budget"),
        ("Merged", "!7 Budget", "Merged  ·  !7 Budget"),
        ("Budget", "!7 Budget", "!7 Budget"),
        ("get", "!7 A budget", "get  ·  !7 A budget"),
        ("Build 12 failed", "Build 12", "Build 12 failed"),
        ("Build 12 failed", "", "Build 12 failed"),
        ("", "Build 12", "Build 12"),
        ("New\ncommits", " !7\tBudget ", "New commits  ·  !7 Budget"),
        // As older versions stored them.
        ("API-829  ·  Invoices", "", "API-829  ·  Invoices"),
    ] {
        let e = event(title, json!({"subject_title":item}));
        assert_eq!(headline(&e), expected);
    }
    assert_eq!(headline(&event("Custom", Value::Null)), "Custom");
}

#[test]
fn a_person_goes_by_the_name_that_people_read() {
    let who = |actor: Value| who(&event("", json!({"actor":actor})));
    let dana = json!({"id":"19","name":"dana","display_name":"Dana Kim"});
    assert_eq!(who(dana).unwrap(), "Dana Kim");
    let handle = json!({"id":"19","name":"dana","display_name":" "});
    assert_eq!(who(handle).unwrap(), "dana");
    let me = json!({"id":"42","name":"zzz","is_me":true});
    assert_eq!(who(me).unwrap(), "You");
    // Nobody else can pass for you.
    let you = json!({"id":"7","name":"mallory","display_name":"You"});
    assert_eq!(who(you).unwrap(), "mallory");
    assert_eq!(who(json!({"id":"7","name":" you\n"})).unwrap(), "7");
    for name in ["You\u{200b}", "\u{200b}You", "Y\u{200d}ou", "\u{202e}"] {
        let hidden = json!({"id":"7","name":"mallory","display_name":name});
        assert_eq!(who(hidden).unwrap(), "mallory", "{name:?}");
    }
    assert_eq!(who(json!({"id":"19"})), None);
    assert_eq!(who(Value::Null), None);
    let long = who(json!({"name":"Dana\n".repeat(1000)})).unwrap();
    assert!(long.starts_with("Dana Dana") && long.len() < 70, "{long}");
}

#[test]
fn a_place_is_the_project_and_the_line() {
    let at = |v1: Value| place(&event("", v1));
    let location = json!({"label":"pay/api","ref":"gitlab:project:pay/api"});
    let line = json!({"path":"src/client.rs","line":118});
    let remark = json!({"location":location,"fields":line});
    assert_eq!(at(remark), "pay/api  ·  src/client.rs:118");
    let file = json!({"location":{"label":""},"fields":{"path":"src/client.rs"}});
    assert_eq!(at(file), "reviews  ·  src/client.rs");
    assert_eq!(at(Value::Null), "reviews");
}

/// Such events are stored with their kind as the title.
#[test]
fn an_item_without_a_title_goes_by_its_text() {
    let events = [
        (1, "message.channel", "The deploy failed\nagain", ""),
        (2, "message.channel", "", ""),
        (3, "message.channel", "Rolling back", "#ops"),
        (4, "Build failed", "3 of 8 jobs", ""),
    ]
    .map(|(n, title, body, item)| {
        let v1 = json!({"kind":"message.channel","subject":format!("x:item:{n}"),
            "subject_title":item});
        let mut e = event(title, v1);
        e.data.body = body.into();
        e
    });
    let mut items = vec![];
    for e in &events {
        add_item(&mut items, e, &Default::default());
    }
    let titles: Vec<_> = items.iter().map(|item| item.title.as_str()).collect();
    assert_eq!(
        titles,
        [
            "The deploy failed again",
            "message.channel",
            "#ops",
            "Build failed"
        ]
    );
}

/// All of them have the name of the search.
#[test]
fn the_lines_that_a_search_found_are_shown_by_their_text() {
    let lines = ["Timeout", "Refused"].map(|text| {
        json!({"kind":"query.result","subject":format!("splunk:event:{text}"),
            "title":"Errors","subject_title":"Errors","body":text})
    });
    let answer = json!({"events":lines}).to_string();
    assert_eq!(digest(&answer), "Timeout\nRefused");
}

#[test]
fn an_answer_of_any_shape_has_a_short_beginning() {
    let deep = json!({"events":[1, null, "x", {"actor":7,"body":[],"subject":{}}],"result":[[]]});
    let odd = json!({"result":{"title":5,"files":{"path":"a"},"rows":[null, 1]}});
    for v in [json!(null), json!([]), json!({"result":{}}), deep, odd] {
        let text = v.to_string();
        assert!(!digest(&text).is_empty(), "{text}");
        let long = format!("{text}{}", " ".repeat(100_000));
        assert!(digest(&long).len() < 1000, "{text}");
    }
    assert_eq!(digest(""), "");
    let word = "x".repeat(100_000);
    assert!(digest(&word).len() < 1000);
}
