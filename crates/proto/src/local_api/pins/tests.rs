use serde_json::{Value, json};

use super::*;
use crate::local_api::bounds::MAX_PAGE_BYTES;
use crate::local_api::topics::{Snapshot, Subscribed, Topic};
use crate::local_api::wire::MAX_LINE;

const T: &str = "2026-12-15T11:12:00Z";

/// One of every block, as the `pins-blocks` frame has it.
fn every_block() -> Value {
    json!([
        {"block": "stat", "stats": [
            {"label": "p95 now", "value": "910", "unit": "ms", "note": "up from 420 ms"},
            {"label": "Decisions today", "value": "8", "note": "3 more than yesterday"}]},
        {"block": "progress", "bars": [
            {"label": "Tests passing", "done": 14, "total": 22, "state": "done"},
            {"label": "Pipeline #456", "done": 6, "total": 9, "unit": "jobs", "state": "working"}]},
        {"block": "pills", "pills": [
            {"label": "Slack", "glyph": "ok"},
            {"label": "GitLab", "glyph": "degraded", "note": "rate-limited"}]},
        {"block": "table", "columns": [
            {"label": "MR"}, {"label": "Pipeline"}, {"label": "Approvals", "align": "end"},
            {"label": "Waiting on", "sortable": true}],
         "sort": {"column": 3, "descending": true},
         "rows": [[{"lead": "!123", "text": "Refund rounding fix"},
                   {"text": "Passed", "glyph": "ok"}, {"text": "1 of 2"}, {"text": "Sam"}]]},
        {"block": "list", "marker": "glyph", "items": [
            {"glyph": "working", "text": "Coder on !120", "note": "8 min"}]},
        {"block": "chart", "style": "line", "unit": "ms",
         "points": [{"at": "2026-12-15T09:30:00Z", "value": 410},
                    {"at": "2026-12-15T11:20:00Z", "value": 910}],
         "threshold": 800, "marks": [{"at": "2026-12-15T10:58:00Z", "label": "v2.31.0"}]},
        {"block": "facts", "facts": [
            {"label": "Top endpoint", "value": "/payments/authorize", "mono": true}]},
        {"block": "text", "markdown": "Latency rose after **v2.31.0**.\n\n- Roll back v2.31.0"},
        {"block": "section", "title": "Queries run", "open": true,
         "lines": ["p95 by endpoint, last 2 h"]},
        {"block": "input", "id": "note", "placeholder": "Note to Investigator", "button": "Send"},
        {"block": "buttons", "id": "plan", "awaits": true, "buttons": [
            {"id": "changes", "label": "Ask for changes"},
            {"id": "approve", "label": "Approve", "primary": true}]},
        {"block": "choice", "id": "rounding", "question": "Round half-even or half-up?",
         "choices": ["Half-even", "Half-up"]},
        {"block": "checklist", "id": "today", "items": [
            {"id": "standup", "text": "Standup notes", "done": true},
            {"id": "review", "text": "Review pay/api!118", "note": "Reviewer done"}]},
        {"block": "flow", "boxes": ["checkout", "payments", "db pool"], "highlight": 1,
         "note": "/payments/authorize", "caption": "The request path behind the p95 rise"}
    ])
}

fn pin(blocks: Value) -> Value {
    let mut pin = json!({
        "id": "pin_01JFQ0000000000000000BILLQ", "kind": "agent", "title": "Billing: two questions",
        "by": {"by": "agent", "role": "coder", "session": "ses_01JFN000000000000000CODER1"},
        "version": 3, "updated_at": T, "blocks": blocks
    });
    let read: Pin = serde_json::from_value(pin.clone()).unwrap();
    if read.waiting() {
        pin["waits_on_you"] = json!(true);
    }
    pin
}

/// The blocks as two pins of seven: the display blocks, then those you answer.
fn halves() -> [Value; 2] {
    let all = every_block();
    let all = all.as_array().unwrap();
    [pin(json!(all[..7])), pin(json!(all[7..]))]
}

/// The pin with blocks the person answers: a field, buttons, a choice, a checklist.
fn answered_kinds() -> Value {
    halves()[1].clone()
}

fn problems(value: Value) -> Vec<String> {
    let pin: Pin = serde_json::from_value(value).unwrap();
    pin.check()
        .map_or_else(|p| p.into_iter().map(|p| p.path).collect(), |()| vec![])
}

fn set(mut value: Value, pointer: &str, to: Value) -> Value {
    let (parent, key) = pointer.rsplit_once('/').unwrap();
    match value.pointer_mut(parent).unwrap() {
        Value::Object(object) => {
            object.insert(key.to_owned(), to);
        }
        Value::Array(items) => {
            let n = key.parse::<usize>().unwrap();
            if n == items.len() {
                items.push(to);
            } else {
                items[n] = to;
            }
        }
        other => panic!("{pointer}: {other}"),
    }
    value
}

/// Every block reads, writes back as it came and is within its bounds.
#[test]
fn every_block_round_trips_and_is_valid() {
    let [shown, answered] = halves();
    for value in [shown.clone(), answered.clone()] {
        let read: Pin = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(serde_json::to_value(&read).unwrap(), value);
        assert_eq!(read.check(), Ok(()));
    }
    assert!(shown.get("waits_on_you").is_none());
    assert_eq!(
        answered["waits_on_you"], true,
        "a choice and awaiting buttons"
    );
}

/// Each bound is refused at its own path.
#[test]
fn each_bound_is_refused_at_its_path() {
    let long = |n: usize| json!("x".repeat(n));
    for (pointer, to, at) in [
        (
            "/blocks/0/stats/0/value",
            long(25),
            "blocks[0].stats[0].value",
        ),
        (
            "/blocks/0/stats/0/note",
            json!("a\u{202e}b"),
            "blocks[0].stats[0].note",
        ),
        ("/blocks/1/bars/0/done", json!(23), "blocks[1].bars[0].done"),
        (
            "/blocks/1/bars/1/total",
            json!(0),
            "blocks[1].bars[1].total",
        ),
        (
            "/blocks/2/pills/1/label",
            json!(" "),
            "blocks[2].pills[1].label",
        ),
        (
            "/blocks/2/pills/0/glyph",
            json!("sparkles"),
            "blocks[2].pills[0].glyph",
        ),
        (
            "/blocks/3/rows/0/1",
            json!({"text": long(201)}),
            "blocks[3].rows[0][1].text",
        ),
        (
            "/blocks/3/rows/0/0/lead",
            long(17),
            "blocks[3].rows[0][0].lead",
        ),
        ("/blocks/3/sort/column", json!(0), "blocks[3].sort.column"),
        (
            "/blocks/4/items/0/glyph",
            Value::Null,
            "blocks[4].items[0].glyph",
        ),
        (
            "/blocks/4/marker",
            json!("number"),
            "blocks[4].items[0].glyph",
        ),
        (
            "/blocks/5/points/1/at",
            json!("2026-12-15T09:00:00Z"),
            "blocks[5].points[1].at",
        ),
        ("/blocks/5/accent", json!(1), "blocks[5].accent"),
        (
            "/blocks/5/guide",
            json!([{"at": T, "value": 1}]),
            "blocks[5].guide",
        ),
        ("/blocks/6/facts", json!([]), "blocks[6].facts"),
        ("/blocks/8/lines", json!([]), "blocks[8].lines"),
        ("/blocks/9/button", long(25), "blocks[9].button"),
        (
            "/blocks/10/buttons/0/primary",
            json!(true),
            "blocks[10].buttons",
        ),
        (
            "/blocks/10/buttons/0/id",
            json!("approve"),
            "blocks[10].buttons[1].id",
        ),
        ("/blocks/11/choices", json!(["Only"]), "blocks[11].choices"),
        ("/blocks/11/chosen", json!(2), "blocks[11].chosen"),
        (
            "/blocks/12/items/1/id",
            json!("standup"),
            "blocks[12].items[1].id",
        ),
        ("/blocks/13/boxes/0", long(25), "blocks[13].boxes[0]"),
        ("/blocks/13/highlight", json!(3), "blocks[13].highlight"),
        (
            "/blocks/13/boxes",
            json!(["a", "b", "c", "d", "e", "f"]),
            "blocks[13].boxes",
        ),
        ("/blocks/12/id", json!("rounding"), "blocks[12].id"),
        (
            "/blocks/14",
            json!({"block": "image", "png": "AAAA"}),
            "blocks[14].block",
        ),
        ("/title", long(81), "title"),
    ] {
        // Blocks 7 on are the second pin's, from its own 0.
        let (half, pointer, at) = match pointer.strip_prefix("/blocks/") {
            Some(rest) => {
                let (n, tail) = rest.split_once('/').unwrap_or((rest, ""));
                let n: usize = n.parse().unwrap();
                if n < 7 {
                    (0, pointer.to_owned(), at.to_owned())
                } else {
                    let slash = if tail.is_empty() { "" } else { "/" };
                    (
                        1,
                        format!("/blocks/{}{slash}{tail}", n - 7),
                        at.replacen(&format!("blocks[{n}]"), &format!("blocks[{}]", n - 7), 1),
                    )
                }
            }
            None => (0, pointer.to_owned(), at.to_owned()),
        };
        let value = set(halves()[half].clone(), &pointer, to);
        assert_eq!(problems(value), [at.as_str()], "{pointer}");
    }
    // A flow's note sits under its highlighted box.
    let mut value = answered_kinds();
    value["blocks"][6]
        .as_object_mut()
        .unwrap()
        .remove("highlight");
    assert_eq!(problems(value), ["blocks[6].note"]);
    // A table row has a cell for each column.
    let value = set(
        halves()[0].clone(),
        "/blocks/3/rows/0",
        json!([{"text": "x"}]),
    );
    assert_eq!(problems(value), ["blocks[3].rows[0]"]);
    // At most 12 blocks.
    let many: Vec<Value> = (0..13)
        .map(|_| json!({"block": "text", "markdown": "x"}))
        .collect();
    assert_eq!(problems(pin(json!(many))), ["blocks"]);
}

/// A pin waits on you while a choice isn't made or awaiting buttons aren't pressed, and says
/// so as its blocks do.
#[test]
fn a_pin_waits_while_a_choice_or_an_awaited_press_is_open() {
    let blocks = every_block();
    let only = |n: usize| pin(json!([blocks[n].clone()]));
    for (n, waits) in [(9, false), (10, true), (11, true), (12, false)] {
        let read: Pin = serde_json::from_value(only(n)).unwrap();
        assert_eq!(read.waiting(), waits, "block {n}");
    }
    let answered = set(only(11), "/blocks/0/chosen", json!(0));
    assert_eq!(problems(answered.clone()), ["waits_on_you"]);
    let mut answered = answered;
    answered.as_object_mut().unwrap().remove("waits_on_you");
    assert_eq!(problems(answered), Vec::<String>::new());
    let not_awaited = set(only(10), "/blocks/0/awaits", json!(false));
    assert_eq!(problems(not_awaited), ["waits_on_you"]);
}

/// A resting pin omits `resting` when false, never waits on you, belongs only to an agent, and
/// refuses presses in memory without changing itself.
#[test]
fn a_resting_pin_never_waits_is_agent_only_and_refuses_presses() {
    let active = answered_kinds();
    assert!(active.get("resting").is_none());
    let mut resting = active.clone();
    resting["resting"] = json!(true);
    resting.as_object_mut().unwrap().remove("waits_on_you");
    let read: Pin = serde_json::from_value(resting.clone()).unwrap();
    assert!(read.resting);
    assert!(!read.waiting(), "a resting pin never waits on you");
    assert_eq!(read.check(), Ok(()));
    assert_eq!(serde_json::to_value(&read).unwrap(), resting);

    // Waiting while resting is refused at `waits_on_you`.
    let bad_wait = set(resting.clone(), "/waits_on_you", json!(true));
    assert_eq!(problems(bad_wait), ["waits_on_you"]);

    // Non-agent pins cannot rest.
    for (kind, by) in [
        ("today", json!({"by": "you"})),
        ("my_mrs", json!({"by": "bridge", "bridge": "gitlab"})),
    ] {
        let mut non_agent = resting.clone();
        non_agent["kind"] = json!(kind);
        non_agent["by"] = by;
        assert_eq!(problems(non_agent), ["resting"], "{kind}");
    }

    // Pressing a resting pin fails with `PressError::Resting` and leaves it untouched.
    let mut copy = read.clone();
    assert_eq!(
        copy.press(&press(
            3,
            "rounding",
            json!({"press": "choose", "index": 0}),
        )),
        Err(PressError::Resting)
    );
    assert_eq!(copy, read);
}

fn press(version: u32, block: &str, press: Value) -> PressPin {
    serde_json::from_value(
        json!({"pin": "pin_01JFQ0000000000000000BILLQ", "version": version,
        "block": block, "press": press}),
    )
    .unwrap()
}

/// A press is recorded on the version pressed: the pin's version rises, and it stops waiting
/// once nothing is left open.
#[test]
fn a_press_is_recorded_on_the_version_seen() {
    let mut read: Pin = serde_json::from_value(answered_kinds()).unwrap();
    read.press(&press(
        3,
        "rounding",
        json!({"press": "choose", "index": 0}),
    ))
    .unwrap();
    assert_eq!(read.version, 4);
    assert!(read.waits_on_you, "the plan's buttons still await");
    let Block::Choice(choice) = &read.blocks[4] else {
        panic!()
    };
    assert_eq!(choice.chosen, Some(0));
    // The version seen is gone: you pressed another pin.
    assert_eq!(
        read.press(&press(
            3,
            "plan",
            json!({"press": "button", "id": "approve"})
        )),
        Err(PressError::Conflict)
    );
    read.press(&press(
        4,
        "plan",
        json!({"press": "button", "id": "approve"}),
    ))
    .unwrap();
    assert!(!read.waits_on_you);
    assert_eq!(read.check(), Ok(()));
    // Change: choosing again is a press like any other.
    read.press(&press(
        5,
        "rounding",
        json!({"press": "choose", "index": 1}),
    ))
    .unwrap();
    read.press(&press(
        6,
        "today",
        json!({"press": "tick", "item": "review", "done": true}),
    ))
    .unwrap();
    read.press(&press(
        7,
        "note",
        json!({"press": "input", "text": "Check eu-west-1"}),
    ))
    .unwrap();
    assert_eq!(
        (read.version, read.updated_at.to_string()),
        (8, T.to_owned())
    );
    let Block::Checklist(list) = &read.blocks[5] else {
        panic!()
    };
    assert!(list.items[1].done);
}

#[test]
fn a_press_of_what_the_pin_lacks_is_refused_at_its_path() {
    let read: Pin = serde_json::from_value(answered_kinds()).unwrap();
    for (block, what, at) in [
        ("nowhere", json!({"press": "choose", "index": 0}), "block"),
        (
            "rounding",
            json!({"press": "choose", "index": 2}),
            "press.index",
        ),
        (
            "plan",
            json!({"press": "button", "id": "merge"}),
            "press.id",
        ),
        (
            "today",
            json!({"press": "tick", "item": "x", "done": true}),
            "press.item",
        ),
        (
            "rounding",
            json!({"press": "button", "id": "approve"}),
            "press.press",
        ),
        (
            "note",
            json!({"press": "choose", "index": 0}),
            "press.press",
        ),
    ] {
        let mut copy = read.clone();
        let Err(PressError::Invalid(problem)) = copy.press(&press(3, block, what)) else {
            panic!("{block}")
        };
        assert_eq!(problem.path, at, "{block}");
        assert_eq!(copy, read, "nothing recorded");
    }
    for text in ["", "  ", "two\nlines", &"x".repeat(MAX_INPUT_CHARS + 1)] {
        let params = press(3, "note", json!({"press": "input", "text": text}));
        assert_eq!(
            params.check().unwrap_err()[0].path,
            "press.text",
            "{text:?}"
        );
    }
}

/// An agent sets its pin's view, never the person's answers, and nothing it doesn't name.
#[test]
fn an_agent_sets_blocks_but_never_the_persons_answers() {
    let set_pin = |blocks: Value| -> Result<(), Vec<String>> {
        let input: SetPin = serde_json::from_value(json!({
            "key": "plan-test-proration", "title": "Plan: fix test_proration",
            "workstream": "ws_01JFW000000000000000000BMN", "blocks": blocks
        }))
        .unwrap();
        input
            .check()
            .map_err(|p| p.into_iter().map(|p| p.path).collect())
    };
    let blocks = answered_kinds()["blocks"].clone();
    assert_eq!(set_pin(blocks.clone()), Ok(()));
    let chosen = set(blocks.clone(), "/4/chosen", json!(0));
    assert_eq!(set_pin(chosen), Err(vec!["blocks[4].chosen".to_owned()]));
    let pressed = set(blocks, "/3/pressed", json!("approve"));
    assert_eq!(set_pin(pressed), Err(vec!["blocks[3].pressed".to_owned()]));
    assert!(set_pin(every_block()).is_err(), "14 blocks, over 12");
    for extra in [
        json!({"waits_on_you": true}),
        json!({"url": "https://x.test"}),
    ] {
        let mut input = json!({"key": "k", "title": "t", "blocks": every_block()});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        assert!(serde_json::from_value::<SetPin>(input).is_err());
    }
    for key in ["", "-flag", "a b", &"k".repeat(65)] {
        let input = json!({"key": key, "title": "t", "blocks": every_block()});
        assert!(serde_json::from_value::<SetPin>(input).is_err(), "{key:?}");
    }
}

/// A text block shows Markdown's emphasis, code and lists, and never a link, an image, HTML
/// or a heading.
#[test]
fn a_text_block_never_holds_a_link() {
    for good in [
        "Latency rose after **v2.31.0** reached production.",
        "- Roll back v2.31.0\n- Re-run the p95 search\n\n1. one\n2. `cargo test`",
        "p95 < 800 ms, *usually*",
        "https://gitlab.acme.dev is text, never a link",
    ] {
        assert_eq!(markdown_problem(good), None, "{good:?}");
    }
    for bad in [
        "[click](https://x.test)",
        "![chart](https://x.test/a.png)",
        "<https://x.test>",
        "<a href=\"x\">x</a>",
        "<!-- hidden -->",
        "# Heading",
        "see [x][1]",
        "[1]: https://x.test",
        "a\u{202e}b",
        "tab\there",
        " ",
    ] {
        assert!(markdown_problem(bad).is_some(), "{bad:?}");
    }
    assert!(markdown_problem(&"x".repeat(MAX_MARKDOWN_CHARS + 1)).is_some());
}

/// What a newer daemon sends is read: an unknown kind kept as it came, an unknown block or
/// glyph read as such and refused by the check.
#[test]
fn a_newer_kind_block_or_glyph_reads() {
    let mut value = pin(json!([
        {"block": "gauge", "value": 3},
        {"block": "pills", "pills": [{"label": "Slack", "glyph": "sparkles"}]}
    ]));
    value["kind"] = json!("calendar");
    let read: Pin = serde_json::from_value(value).unwrap();
    assert_eq!(read.kind, PinKind::Other("calendar".into()));
    assert_eq!(read.blocks[0], Block::Unknown);
    let paths: Vec<String> = read
        .check()
        .unwrap_err()
        .into_iter()
        .map(|p| p.path)
        .collect();
    assert_eq!(paths, ["blocks[0].block", "blocks[1].pills[0].glyph"]);
    for (kind, text) in [
        (PinKind::MyMrs, "my_mrs"),
        (PinKind::OnCall, "on_call"),
        (PinKind::Today, "today"),
    ] {
        assert_eq!(serde_json::to_value(&kind).unwrap(), json!(text));
    }
    // Sprint is gone (the person chose no Sprint pin): it reads as a kind this build doesn't
    // know, never as one of its own.
    assert_eq!(
        serde_json::from_value::<PinKind>(json!("sprint")).unwrap(),
        PinKind::Other("sprint".into())
    );
}

/// The largest list there can be is within a pin's bytes each, a page and a line: it is never
/// cut. A pin past its bytes is refused.
#[test]
fn the_largest_pin_list_is_never_cut() {
    let point = |n: usize| {
        json!({"at": format!("2026-12-{:02}T{:02}:{:02}:00Z", 1 + n / 1440,
        n / 60 % 24, n % 60), "value": 123_456.789})
    };
    let chart = json!({"block": "chart", "style": "line", "unit": "x".repeat(24),
        "points": (0..MAX_POINTS).map(point).collect::<Vec<_>>(),
        "guide": (0..MAX_POINTS).map(point).collect::<Vec<_>>()});
    let mut blocks = vec![chart];
    let filler = json!({"block": "text", "markdown": "x".repeat(MAX_MARKDOWN_CHARS)});
    while json_len(&blocks) + 6 * 1024 < MAX_PIN_BYTES && blocks.len() < MAX_BLOCKS {
        blocks.push(filler.clone());
    }
    let mut largest: Pin = serde_json::from_value(pin(json!(blocks))).unwrap();
    largest.title = "t".repeat(MAX_PIN_TITLE_CHARS);
    assert_eq!(largest.check(), Ok(()));
    assert!(json_len(&largest) > MAX_PIN_BYTES / 2);
    let list = PinList {
        pins: (0..MAX_PINS)
            .map(|n| {
                let mut pin = largest.clone();
                pin.id = format!("pin_01JFQ00000000000000000{n:04}")
                    .try_into()
                    .unwrap();
                pin
            })
            .collect(),
    };
    assert_eq!(list.check(), Ok(()));
    let subscribed = Subscribed::new(u64::MAX, &Snapshot::Pins(Box::new(list))).unwrap();
    assert!(json_len(&subscribed) < MAX_PAGE_BYTES.min(MAX_LINE));
    // Past its bytes, refused.
    let mut over = largest.clone();
    while json_len(&over) <= MAX_PIN_BYTES {
        over.blocks.push(Block::Text {
            markdown: "x".repeat(MAX_MARKDOWN_CHARS),
        });
    }
    let paths: Vec<String> = over
        .check()
        .unwrap_err()
        .into_iter()
        .map(|p| p.path)
        .collect();
    assert!(paths.contains(&"blocks".to_owned()), "{paths:?}");
}

#[test]
fn pins_is_a_topic() {
    assert_eq!("pins".parse::<Topic>().unwrap(), Topic::Pins);
    assert_eq!(Topic::Pins.to_string(), "pins");
    let change = PinsChange::Removed {
        id: "pin_01JFQ0000000000000000BILLQ".try_into().unwrap(),
    };
    assert_eq!(
        serde_json::to_value(&change).unwrap(),
        json!({"change": "removed", "id": "pin_01JFQ0000000000000000BILLQ"})
    );
}

/// `pin_set`'s schema, as a model sees it: every bound `check` holds, from the same constant.
#[test]
fn set_pins_schema_carries_the_bounds_check_holds() {
    let schema = schemars::generate::SchemaSettings::draft2020_12()
        .with(|s| s.inline_subschemas = true)
        .into_generator()
        .into_root_schema_for::<SetPin>()
        .to_value();
    let block = |kind: &str| -> Value {
        schema["properties"]["blocks"]["items"]["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["properties"]["block"]["const"] == kind)
            .unwrap_or_else(|| panic!("no {kind} block"))["properties"]
            .clone()
    };
    let text = |v: &Value, min: usize, max: usize, at: &str| {
        assert_eq!(
            (&v["minLength"], &v["maxLength"]),
            (&json!(min), &json!(max)),
            "{at}"
        );
    };
    let list = |v: &Value, min: Option<usize>, max: usize, at: &str| {
        assert_eq!(v["minItems"], min.map_or(Value::Null, |m| json!(m)), "{at}");
        assert_eq!(v["maxItems"], json!(max), "{at}");
    };
    let top = &schema["properties"];
    text(&top["title"], 1, MAX_PIN_TITLE_CHARS, "title");
    list(&top["blocks"], Some(1), MAX_BLOCKS, "blocks");

    let stat = block("stat");
    list(&stat["stats"], Some(1), MAX_STATS, "stats");
    let s = &stat["stats"]["items"]["properties"];
    text(&s["label"], 1, MAX_BLOCK_LABEL_CHARS, "stat.label");
    text(&s["value"], 1, MAX_STAT_CHARS, "stat.value");
    text(&s["unit"], 1, MAX_STAT_CHARS, "stat.unit");
    text(&s["note"], 1, MAX_STAT_NOTE_CHARS, "stat.note");

    let progress = block("progress");
    list(&progress["bars"], Some(1), MAX_BARS, "bars");
    let b = &progress["bars"]["items"]["properties"];
    for f in ["label", "start", "end"] {
        text(&b[f], 1, MAX_BLOCK_LABEL_CHARS, f);
    }
    text(&b["unit"], 1, MAX_STAT_CHARS, "bar.unit");
    assert_eq!(b["total"]["minimum"], json!(1));

    let pills = block("pills");
    list(&pills["pills"], Some(1), MAX_PILLS, "pills");
    let p = &pills["pills"]["items"]["properties"];
    text(&p["label"], 1, MAX_BLOCK_LABEL_CHARS, "pill.label");
    text(&p["note"], 1, MAX_BLOCK_LABEL_CHARS, "pill.note");

    let table = block("table");
    list(&table["columns"], Some(1), MAX_COLUMNS, "columns");
    let label = &table["columns"]["items"]["properties"]["label"];
    text(label, 1, MAX_BLOCK_LABEL_CHARS, "column.label");
    list(&table["rows"], None, MAX_ROWS, "rows");
    list(&table["rows"]["items"], Some(1), MAX_COLUMNS, "row");
    let cell = &table["rows"]["items"]["items"]["properties"];
    text(&cell["lead"], 1, MAX_LEAD_CHARS, "cell.lead");
    text(&cell["text"], 1, MAX_LINE_CHARS, "cell.text");

    let items = block("list");
    list(&items["items"], Some(1), MAX_ITEMS, "list.items");
    let i = &items["items"]["items"]["properties"];
    text(&i["text"], 1, MAX_LINE_CHARS, "list.text");
    text(&i["note"], 1, MAX_NOTE_CHARS, "list.note");

    let chart = block("chart");
    text(&chart["unit"], 1, MAX_STAT_CHARS, "chart.unit");
    list(&chart["points"], Some(2), MAX_POINTS, "points");
    list(&chart["guide"], None, MAX_POINTS, "guide");
    list(&chart["marks"], None, MAX_MARKS, "marks");
    let mark = &chart["marks"]["items"]["properties"]["label"];
    text(mark, 1, MAX_BLOCK_LABEL_CHARS, "mark.label");
    let caption = &chart["caption"]["properties"];
    text(&caption["start"], 1, MAX_NOTE_CHARS, "caption.start");
    text(&caption["end"], 1, MAX_NOTE_CHARS, "caption.end");

    let facts = block("facts");
    list(&facts["facts"], Some(1), MAX_FACTS, "facts");
    let f = &facts["facts"]["items"]["properties"];
    text(&f["label"], 1, MAX_BLOCK_LABEL_CHARS, "fact.label");
    text(&f["value"], 1, MAX_LINE_CHARS, "fact.value");

    text(
        &block("text")["markdown"],
        1,
        MAX_MARKDOWN_CHARS,
        "markdown",
    );

    let section = block("section");
    text(&section["title"], 1, MAX_QUESTION_CHARS, "section.title");
    list(&section["lines"], Some(1), MAX_ITEMS, "section.lines");
    text(
        &section["lines"]["items"],
        1,
        MAX_LINE_CHARS,
        "section.line",
    );

    let input = block("input");
    text(
        &input["placeholder"],
        1,
        MAX_PLACEHOLDER_CHARS,
        "placeholder",
    );
    text(&input["button"], 1, MAX_BUTTON_CHARS, "input.button");

    let buttons = block("buttons");
    list(&buttons["buttons"], Some(1), MAX_BUTTONS, "buttons");
    let button = &buttons["buttons"]["items"]["properties"]["label"];
    text(button, 1, MAX_BUTTON_CHARS, "button.label");

    let choice = block("choice");
    text(&choice["question"], 1, MAX_QUESTION_CHARS, "question");
    list(&choice["choices"], Some(2), MAX_CHOICES, "choices");
    text(&choice["choices"]["items"], 1, MAX_CHOICE_CHARS, "choice");

    let checklist = block("checklist");
    list(&checklist["items"], Some(1), MAX_ITEMS, "checklist.items");
    let c = &checklist["items"]["items"]["properties"];
    text(&c["text"], 1, MAX_LINE_CHARS, "check.text");
    text(&c["note"], 1, MAX_NOTE_CHARS, "check.note");

    let flow = block("flow");
    list(&flow["boxes"], Some(2), MAX_FLOW_BOXES, "boxes");
    text(&flow["boxes"]["items"], 1, MAX_FLOW_LABEL_CHARS, "box");
    text(&flow["note"], 1, MAX_FLOW_NOTE_CHARS, "flow.note");
    text(&flow["caption"], 1, MAX_CAPTION_CHARS, "flow.caption");

    let press = serde_json::to_value(schemars::schema_for!(Press)).unwrap();
    let input = press["oneOf"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["properties"]["press"]["const"] == "input")
        .unwrap();
    text(
        &input["properties"]["text"],
        1,
        MAX_INPUT_CHARS,
        "press.text",
    );
}
