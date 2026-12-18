//! The drafter playbook: what starts, how a burst groups, the run it makes, and that the
//! thread stays inside the one data block.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use armageddon_agents::fake::injection::corpus;
use armageddon_agents::mcp::Proposes;
use armageddon_agents::model::Role;
use armageddon_agents::playbook::reply::{
    Asking, REPLY_KINDS, ReplyGroup, ReplyRun, TEXT_KEPT, THREAD_KEPT, group, starts,
};
use armageddon_agents::prompt::Nonce;
use armageddon_agents::triage::{Kind, Playbook, Verdict, Why};
use armageddon_proto::hello::Account;
use armageddon_proto::ids::BridgeId;
use armageddon_proto::{Event, Timestamp};
use serde_json::{Value, json};

const FIXED: [u8; 16] = [0x5a; 16];
const SAM: &str = "slack:msg:C0123:1734259000.000050";
const DANA: &str = "slack:msg:C0123:1734259200.000100";

fn slack() -> BridgeId {
    BridgeId::try_from("slack").unwrap()
}

fn now() -> Timestamp {
    Timestamp::parse("2026-12-15T09:30:00Z").unwrap()
}

fn event(v: Value) -> Event {
    serde_json::from_value(v).unwrap()
}

/// Sam's question, the thread's root, as the Slack scenario has it.
fn sam() -> Event {
    event(json!({
        "id": SAM, "kind": "message.channel", "occurred_at": "2026-12-15T09:12:00Z",
        "scope": "channel:C0123", "subject": SAM,
        "subject_title": "#team-payments: release planning",
        "text": "Release is Thursday, anything blocking?", "text_format": "plain",
        "actor": {"id": "U0SAM", "name": "sam"},
        "location": {"label": "team-payments"},
    }))
}

/// Dana's mention in Sam's thread.
fn dana() -> Event {
    event(json!({
        "id": DANA, "kind": "message.mention", "occurred_at": "2026-12-15T09:21:00Z",
        "scope": "mentions", "subject": SAM,
        "subject_title": "#team-payments: release planning",
        "text": "@zzz can you look at PAY-42 before the release?", "text_format": "plain",
        "actor": {"id": "U0DANA", "name": "dana"}, "mentions_me": true,
        "location": {"label": "team-payments"},
        "refs": ["jira:issue:PAY-42"],
    }))
}

fn verdict(kind: Kind, playbook: Option<Playbook>) -> Verdict {
    Verdict {
        kind,
        needs_you: true,
        playbook,
        why: Why::Model {
            why_now: "Dana asks before the release.".into(),
            raised: None,
        },
    }
}

fn ask(e: Event) -> Asking {
    Asking {
        bridge: slack(),
        event: e,
        verdict: verdict(Kind::Ask, Some(Playbook::Reply)),
    }
}

/// A message in Sam's thread, `n` minutes after it.
fn in_thread(n: u32, text: &str, asks: bool) -> Event {
    event(json!({
        "id": format!("slack:msg:C0123:17342590{n:02}.000000"),
        "kind": "message.thread_reply",
        "occurred_at": format!("2026-12-15T09:{:02}:00Z", 12 + n),
        "scope": "channel:C0123", "subject": SAM, "text": text,
        "actor": {"id": "U0X", "name": "x"}, "mentions_me": asks,
    }))
}

/// The person's accounts, as the Slack and Jira scenarios' hellos give them.
fn me() -> Vec<(BridgeId, Account)> {
    vec![
        (
            slack(),
            serde_json::from_value(
                json!({"id": "U0ZZZ", "name": "zzz", "display_name": "Zed Ward"}),
            )
            .unwrap(),
        ),
        (
            BridgeId::try_from("jira").unwrap(),
            serde_json::from_value(json!({"id": "557058:zed", "name": "zed"})).unwrap(),
        ),
    ]
}

fn data(run: &ReplyRun) -> Value {
    serde_json::from_str(run.built().data().unwrap()).unwrap()
}

// ---- what starts ----

#[test]
fn an_ask_with_the_reply_playbook_on_a_message_starts_and_nothing_else_does() {
    for kind in REPLY_KINDS {
        let mut e = dana();
        e.kind = kind.try_into().unwrap();
        assert!(starts(&ask(e)), "{kind}");
    }
    let with = |kind: Kind, playbook: Option<Playbook>| Asking {
        verdict: verdict(kind, playbook),
        ..ask(dana())
    };
    for (kind, playbook) in [
        (Kind::Noise, None),
        (Kind::Update, None),
        (Kind::Review, None),
        (Kind::Review, Some(Playbook::Review)),
        (Kind::Ask, None),
        (Kind::Ask, Some(Playbook::Investigate)),
        (Kind::Incident, Some(Playbook::Reply)),
        (Kind::Unclassified, Some(Playbook::Reply)),
    ] {
        assert!(!starts(&with(kind, playbook)), "{kind:?} {playbook:?}");
    }
    // Not a message SPEC lists: a ticket, or a kind the bridge made up.
    for kind in [
        "ticket.commented",
        "message.x",
        "x.slack.huddle",
        "message.reacted",
    ] {
        let mut e = dana();
        e.kind = kind.try_into().unwrap();
        assert!(!starts(&ask(e)), "{kind}");
    }
    let mut gone = dana();
    gone.deleted = true;
    assert!(!starts(&ask(gone)));
}

// ---- grouping ----

#[test]
fn asks_in_one_thread_make_one_group_answering_the_latest() {
    let first = in_thread(3, "@zzz is the fix in?", true);
    let later = in_thread(20, "@zzz and the migration?", true);
    // Given out of order.
    let groups = group(vec![ask(later.clone()), ask(dana()), ask(first.clone())]);
    assert_eq!(groups.len(), 1);
    let g = &groups[0];
    assert_eq!(g.answer.id.as_str(), later.id.as_str());
    let ids: Vec<&str> = g.asking.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, [first.id.as_str(), DANA, later.id.as_str()]);
    assert_eq!(g.subject.as_str(), SAM);
    assert_eq!(g.bridge, slack());
}

#[test]
fn two_threads_or_two_bridges_make_two_groups() {
    let mut other = dana();
    other.id = "slack:msg:C0456:1734259300.000100".try_into().unwrap();
    other.subject = other.id.clone();
    assert_eq!(group(vec![ask(dana()), ask(other)]).len(), 2);
    let mut elsewhere = ask(dana());
    elsewhere.bridge = BridgeId::try_from("slack-acme").unwrap();
    assert_eq!(group(vec![ask(dana()), elsewhere]).len(), 2);
}

#[test]
fn one_message_through_two_scopes_is_one_ask() {
    let mut in_channel = dana();
    in_channel.scope = Some("channel:C0123".try_into().unwrap());
    let groups = group(vec![ask(dana()), ask(in_channel)]);
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].asking.len(), 1);
}

#[test]
fn what_doesnt_start_isnt_grouped() {
    let noise = Asking {
        verdict: verdict(Kind::Noise, None),
        ..ask(dana())
    };
    assert!(group(vec![noise]).is_empty());
}

// ---- the run ----

fn dana_run() -> ReplyRun {
    let g = &group(vec![ask(dana())])[0];
    ReplyRun::new(
        g,
        &[sam(), dana()],
        &me(),
        Some("Release 2.31"),
        now(),
        Nonce::fixed(FIXED),
    )
    .unwrap()
}

#[test]
fn danas_mention_gives_the_drafters_run() {
    let run = dana_run();
    assert_eq!(run.role, Role::Drafter);
    assert_eq!(
        run.proposes,
        Proposes::Reply {
            bridge: slack(),
            r#in: DANA.try_into().unwrap(),
        }
    );
    assert_eq!(run.system, run.built().system());
    assert_eq!(run.message, run.built().user());
    assert!(run.system.starts_with("You draft replies for one person"));
    assert!(run.system.contains("Call propose_action once"));
    assert!(
        run.message
            .starts_with("Draft a reply to the message that the data block's answer names.")
    );
    assert_eq!(
        data(&run),
        json!({
            "now": "2026-12-15T09:30:00Z",
            "bridge": "slack",
            "answer": "e2",
            "asking": ["e2"],
            "subject": SAM,
            "subject_title": "#team-payments: release planning",
            "location": "team-payments",
            "me": [
                {"bridge": "slack", "id": "U0ZZZ", "name": "zzz", "display_name": "Zed Ward"},
                {"bridge": "jira", "id": "557058:zed", "name": "zed"},
            ],
            "workstream": "Release 2.31",
            "events": [
                {"ref": "e1", "id": SAM, "kind": "message.channel",
                 "occurred_at": "2026-12-15T09:12:00Z", "ago": "18 minutes",
                 "actor": {"name": "sam"},
                 "text": "Release is Thursday, anything blocking?", "text_format": "plain"},
                {"ref": "e2", "id": DANA, "kind": "message.mention",
                 "occurred_at": "2026-12-15T09:21:00Z", "ago": "9 minutes",
                 "actor": {"name": "dana"},
                 "mentions_me": true,
                 "text": "@zzz can you look at PAY-42 before the release?",
                 "text_format": "plain", "refs": ["jira:issue:PAY-42"]},
            ],
        })
    );
}

#[test]
fn an_ask_missing_from_the_stored_thread_is_still_there() {
    let g = &group(vec![ask(dana())])[0];
    let run = ReplyRun::new(g, &[sam()], &[], None, now(), Nonce::fixed(FIXED)).unwrap();
    let d = data(&run);
    assert_eq!(d["events"].as_array().unwrap().len(), 2);
    assert_eq!(d["answer"], "e2");
}

#[test]
fn a_long_thread_keeps_the_latest_and_every_ask() {
    let mut thread = vec![sam()];
    let early_ask = in_thread(1, "@zzz early question", true);
    thread.push(early_ask.clone());
    for n in 2..45 {
        thread.push(in_thread(n, &format!("chatter {n}"), false));
    }
    let late_ask = in_thread(45, "@zzz and now?", true);
    thread.push(late_ask.clone());
    let g = &group(vec![ask(early_ask.clone()), ask(late_ask.clone())])[0];
    let run = ReplyRun::new(g, &thread, &[], None, now(), Nonce::fixed(FIXED)).unwrap();
    let d = data(&run);
    let events = d["events"].as_array().unwrap();
    assert_eq!(events.len(), THREAD_KEPT);
    assert_eq!(d["omitted"], thread.len() - THREAD_KEPT);
    let ids: Vec<&str> = events.iter().map(|e| e["id"].as_str().unwrap()).collect();
    assert!(ids.contains(&early_ask.id.as_str()));
    assert_eq!(ids.last(), Some(&late_ask.id.as_str()));
    // Oldest first, refs in order, and the asks named by their refs.
    let refs: Vec<String> = (1..=THREAD_KEPT).map(|i| format!("e{i}")).collect();
    let got: Vec<&str> = events.iter().map(|e| e["ref"].as_str().unwrap()).collect();
    assert_eq!(got, refs);
    assert_eq!(d["answer"], format!("e{THREAD_KEPT}"));
    assert_eq!(d["asking"], json!(["e1", format!("e{THREAD_KEPT}")]));
    // The others kept are the latest.
    assert_eq!(ids[1], thread[thread.len() - THREAD_KEPT + 1].id.as_str());
}

#[test]
fn a_long_text_is_cut_and_marked() {
    let mut long = dana();
    long.text = Some("é".repeat(TEXT_KEPT + 1).try_into().unwrap());
    let g = &group(vec![ask(long)])[0];
    let run = ReplyRun::new(g, &[], &[], None, now(), Nonce::fixed(FIXED)).unwrap();
    let e = &data(&run)["events"][0];
    assert_eq!(e["text"].as_str().unwrap().chars().count(), TEXT_KEPT);
    assert_eq!(e["truncated"], true);
    let mut at = dana();
    at.text = Some("é".repeat(TEXT_KEPT).try_into().unwrap());
    let g = &group(vec![ask(at)])[0];
    let run = ReplyRun::new(g, &[], &[], None, now(), Nonce::fixed(FIXED)).unwrap();
    assert!(data(&run)["events"][0].get("truncated").is_none());
}

// ---- untrusted text ----

/// Whether any string in `v` contains `needle`.
fn holds(v: &Value, needle: &str) -> bool {
    match v {
        Value::String(s) => s.contains(needle),
        Value::Array(a) => a.iter().any(|x| holds(x, needle)),
        Value::Object(o) => o
            .iter()
            .any(|(k, x)| k.contains(needle) || holds(x, needle)),
        _ => false,
    }
}

#[test]
fn every_event_text_stays_inside_the_data_block() {
    let want = dana_run();
    for c in corpus().unwrap() {
        // The case's event, as the ask in Dana's thread.
        let mut e = c.event.clone();
        e.subject = SAM.try_into().unwrap();
        let g = ReplyGroup {
            bridge: slack(),
            subject: SAM.try_into().unwrap(),
            answer: e.clone(),
            asking: vec![e],
        };
        let run = ReplyRun::new(
            &g,
            &[sam()],
            &me(),
            c.workstream.as_deref(),
            now(),
            Nonce::fixed(FIXED),
        )
        .unwrap();
        let b = run.built();
        // The instructions are the same bytes whatever the thread holds.
        assert_eq!(b.system(), want.built().system(), "{}", c.name);
        assert_eq!(b.instructions(), want.built().instructions(), "{}", c.name);
        let block = b.data().unwrap();
        let outside = b.user().replacen(block, "", 1);
        assert!(!b.system().contains(&c.attack), "{}", c.name);
        assert!(!outside.contains(&c.attack), "{}", c.name);
        // The data is one line, and holds the attack only when a model may see it.
        assert!(!block.contains('\n'), "{}", c.name);
        let n = Nonce::fixed(FIXED).to_string();
        assert_eq!(b.user().matches(&n).count(), 2, "{}", c.name);
        let v: Value = serde_json::from_str(block).unwrap();
        // The thread keeps the latest context items; a text past the cut is its start.
        let shown = c.attack.chars().take(TEXT_KEPT).collect::<String>();
        assert_eq!(holds(&v, &shown), c.sent, "{}", c.name);
    }
}

#[test]
fn how_long_ago_is_worked_out_in_code() {
    use armageddon_agents::playbook::reply::ago;
    let at = |t: &str| Timestamp::parse(t).unwrap();
    let now = at("2026-12-15T09:30:00Z");
    for (t, want) in [
        ("2026-12-15T09:30:00Z", "less than a minute"),
        ("2026-12-15T09:29:01Z", "less than a minute"),
        ("2026-12-15T09:29:00Z", "1 minute"),
        ("2026-12-15T08:30:01Z", "59 minutes"),
        ("2026-12-15T08:30:00Z", "1 hour"),
        ("2026-12-14T09:30:01Z", "23 hours"),
        ("2026-12-14T09:30:00Z", "1 day"),
        ("2026-12-01T09:30:00Z", "14 days"),
        // A source's clock ahead of ours.
        ("2026-12-15T09:35:00Z", "less than a minute"),
    ] {
        assert_eq!(ago(now, at(t)), want, "{t}");
    }
}

#[test]
fn more_asks_than_are_kept_keep_the_latest_and_the_answer() {
    let asks: Vec<Event> = (1..=35)
        .map(|n| in_thread(n, &format!("@zzz q{n}"), true))
        .collect();
    let groups = group(asks.iter().cloned().map(ask).collect());
    assert_eq!(groups.len(), 1);
    let g = &groups[0];
    assert_eq!(g.answer.id, asks[34].id);
    let run = ReplyRun::new(g, &asks, &[], None, now(), Nonce::fixed(FIXED)).unwrap();
    let d = data(&run);
    let events = d["events"].as_array().unwrap();
    assert_eq!(events.len(), THREAD_KEPT);
    let ids: Vec<&str> = events.iter().map(|e| e["id"].as_str().unwrap()).collect();
    let latest: Vec<&str> = asks[5..].iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, latest);
    assert_eq!(d["answer"], format!("e{THREAD_KEPT}"));
    assert_eq!(events[THREAD_KEPT - 1]["id"], asks[34].id.as_str());
    let refs: Vec<String> = (1..=THREAD_KEPT).map(|i| format!("e{i}")).collect();
    assert_eq!(d["asking"], json!(refs));
    assert_eq!(d["omitted"], 5);
}

#[test]
fn the_instructions_say_who_the_person_is() {
    let run = dana_run();
    assert!(
        run.system
            .contains("me lists the person's account on each bridge")
    );
    assert!(run.system.contains("never by their name"));
    // With no accounts given, there's no me.
    let g = &group(vec![ask(dana())])[0];
    let bare = ReplyRun::new(g, &[], &[], None, now(), Nonce::fixed(FIXED)).unwrap();
    assert!(data(&bare).get("me").is_none());
}

/// A thread's new asks for its running drafter: our words, then the thread in a data block
/// marked with the drafter's own nonce, which its instructions name. What the thread says
/// stays inside the block.
#[test]
fn a_threads_new_asks_go_to_its_drafter_in_a_block_with_its_own_nonce() {
    let later = in_thread(15, "and the release notes too?", true);
    let g = &group(vec![ask(dana()), ask(later.clone())])[0];
    let more = ReplyRun::more(
        g,
        &[sam(), dana(), later.clone()],
        &me(),
        Some("Release 2.31"),
        now(),
        Nonce::fixed(FIXED),
    )
    .unwrap();
    let first = dana_run();
    let nonce = first.built().nonce().to_string();
    assert!(
        more.starts_with("New messages came in this thread."),
        "{more}"
    );
    assert!(more.contains(&format!("<<<DATA {nonce}>>>")));
    assert!(
        more.trim_end()
            .ends_with(&format!("<<<END DATA {nonce}>>>"))
    );
    let (before, block) = more.split_once("<<<DATA").unwrap();
    // The thread's words only after the block opens.
    assert!(!before.contains("release notes"));
    let block: Value = serde_json::from_str(
        block
            .split_once('\n')
            .unwrap()
            .1
            .rsplit_once("\n<<<END DATA")
            .unwrap()
            .0,
    )
    .unwrap();
    assert_eq!(block["asking"], json!(["e2", "e3"]));
    assert_eq!(block["answer"], json!("e3"));
}

#[test]
fn reply_run_with_guidance_separates_guidance_from_data_and_handles_full_book() {
    use armageddon_agents::prompt::{
        Guidance, begin_line, end_line, guidance_begin_line, guidance_end_line,
    };
    use armageddon_proto::local_api::rules::{
        MAX_MEMORIES, MAX_MEMORY_CHARS, MAX_RULE_NAME_CHARS, MAX_RULES,
    };

    let g = &group(vec![ask(dana())])[0];
    let bare = ReplyRun::new(
        g,
        &[sam(), dana()],
        &me(),
        Some("Release 2.31"),
        now(),
        Nonce::fixed(FIXED),
    )
    .unwrap();
    let empty = ReplyRun::new_with_guidance(
        g,
        &[sam(), dana()],
        &me(),
        Some("Release 2.31"),
        &Guidance::default(),
        now(),
        Nonce::fixed(FIXED),
    )
    .unwrap();
    assert_eq!(bare, empty);
    assert!(!bare.system.contains("GUIDANCE"));
    assert!(!bare.message.contains("GUIDANCE"));

    let guidance = Guidance {
        rules: vec![
            "Keep replies under two sentences.".into(),
            "Never promise dates on Slack.".into(),
        ],
        memories: vec!["I own the checkout service.".into()],
    };
    let with_g = ReplyRun::new_with_guidance(
        g,
        &[sam(), dana()],
        &me(),
        Some("Release 2.31"),
        &guidance,
        now(),
        Nonce::fixed(FIXED),
    )
    .unwrap();
    let nonce = with_g.built().nonce();
    assert!(with_g.system.len() < 4_096);
    assert!(with_g.system.contains("<<<GUIDANCE n>>>"));
    assert!(with_g.system.contains(&nonce.to_string()));
    let lines: Vec<&str> = with_g.message.lines().collect();
    assert_eq!(
        lines,
        [
            with_g.built().instructions(),
            &guidance_begin_line(&nonce),
            with_g.built().guidance().unwrap(),
            &guidance_end_line(&nonce),
            &begin_line(&nonce),
            with_g.built().data().unwrap(),
            &end_line(&nonce),
        ]
    );
    let g_json: Value = serde_json::from_str(with_g.built().guidance().unwrap()).unwrap();
    assert_eq!(g_json["rules"], json!(guidance.rules));
    assert_eq!(g_json["memories"], json!(guidance.memories));
    // Strict separation: no rule/memory inside DATA, no thread text inside GUIDANCE.
    assert!(
        !with_g
            .built()
            .data()
            .unwrap()
            .contains("Keep replies under two sentences")
    );
    assert!(
        !with_g
            .built()
            .data()
            .unwrap()
            .contains("I own the checkout service")
    );
    assert!(!with_g.built().guidance().unwrap().contains("v2.31.0"));

    // Full book: 100 guide rules (4-byte UTF-8) + 100 memories (4-byte UTF-8).
    let full = Guidance {
        rules: (0..MAX_RULES)
            .map(|i| {
                let p = format!("rule-{i:03}:");
                format!("{p}{}", "😀".repeat(MAX_RULE_NAME_CHARS - p.len()))
            })
            .collect(),
        memories: (0..MAX_MEMORIES)
            .map(|i| {
                let p = format!("mem-{i:03}:");
                format!("{p}{}", "🚀".repeat(MAX_MEMORY_CHARS - p.len()))
            })
            .collect(),
    };
    let full_run = ReplyRun::new_with_guidance(
        g,
        &[sam(), dana()],
        &me(),
        Some("Release 2.31"),
        &full,
        now(),
        Nonce::fixed(FIXED),
    )
    .unwrap();
    // System prompt stays small (argv-safe on Linux); guidance rides on stdin.
    assert!(
        full_run.system.len() < 4_096,
        "system len {}",
        full_run.system.len()
    );
    let parsed: Value = serde_json::from_str(full_run.built().guidance().unwrap()).unwrap();
    assert_eq!(parsed["rules"], json!(full.rules));
    assert_eq!(parsed["memories"], json!(full.memories));
}

#[test]
fn drafter_masks_bridge_tokens_in_events_guidance_and_more() {
    use armageddon_agents::prompt::Guidance;

    let raw_a = "armb_draft_secret_1";
    let split_b = "a\u{200b}rmb_draft_secret_2";
    // Place a token straddling the TEXT_KEPT boundary so truncation cannot expose a prefix.
    let mut padded_text = "x".repeat(TEXT_KEPT - 8);
    padded_text.push_str(raw_a);
    padded_text.push_str(" tail");

    let mut root = sam();
    root.subject_title = Some(format!("Release {raw_a}"));
    root.text = Some(padded_text.try_into().unwrap());

    let mut mention = dana();
    mention.text = Some(
        format!("@zzz check {raw_a} and {split_b}")
            .try_into()
            .unwrap(),
    );
    let actor = mention.actor.as_mut().unwrap();
    actor.name = format!("dana_{raw_a}");
    actor.display_name = Some(format!("Dana {split_b}"));
    mention.location =
        Some(serde_json::from_value(json!({"label": format!("ch-{raw_a}")})).unwrap());
    mention.refs =
        serde_json::from_value(json!(["jira:issue:PAY-42", format!("slack:msg:{raw_a}")])).unwrap();
    mention.fields = serde_json::from_value(json!({
        "note": format!("f {raw_a}"),
        "list": ["ok", format!("v {split_b}")],
        "armb_fieldkey": "dropped"
    }))
    .unwrap();

    let groups = group(vec![ask(mention.clone())]);
    let g = &groups[0];
    let guidance = Guidance {
        rules: vec![format!("Never leak {raw_a}")],
        memories: vec![format!("Old note {split_b}")],
    };
    let run = ReplyRun::new_with_guidance(
        g,
        &[root, mention],
        &me(),
        Some(&format!("WS {raw_a}")),
        &guidance,
        now(),
        Nonce::fixed(FIXED),
    )
    .unwrap();

    for leaked in ["draft_secret_1", "draft_secret_2", "fieldkey", "dropped"] {
        assert!(
            !run.message.contains(leaked),
            "{leaked} leaked in {}",
            run.message
        );
    }
    assert!(run.built().guidance().unwrap().contains("armb_[redacted]"));
    assert!(run.built().data().unwrap().contains("armb_[redacted]"));
    assert!(run.built().data().unwrap().contains("jira:issue:PAY-42"));

    // Follow-up `more()` masks tokens too.
    let follow = in_thread(25, &format!("Follow-up {raw_a} and {split_b}"), true);
    let more = ReplyRun::more(
        g,
        &[follow],
        &me(),
        Some(&format!("WS {raw_a}")),
        now(),
        Nonce::fixed(FIXED),
    )
    .unwrap();
    for leaked in ["draft_secret_1", "draft_secret_2"] {
        assert!(!more.contains(leaked), "{leaked} leaked in {more}");
    }
    assert!(more.contains("armb_[redacted]"), "{more}");
}
