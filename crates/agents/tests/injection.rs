//! The injection corpus at the prompt's level (plan §1 I4, M6): whatever an event holds,
//! the instructions stay the same bytes, and the event stays inside the one data block.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::path::Path;

use armageddon_agents::categorizer::prompt::{
    ActiveWorkstream, CategorizerData, EventView, build_prompt,
};
use armageddon_agents::categorizer::{
    CategorizerConfig, CategorizerEvent, CategorizerInput, categorize,
};
use armageddon_agents::fake::FakeInference;
use armageddon_agents::fake::injection::{Case, corpus};
use armageddon_agents::prompt::{
    Built, Nonce, PromptBuilder, PromptError, begin_line, data_json, end_line, is_escaped,
    mask_tokens,
};
use armageddon_proto::Event;
use armageddon_proto::local_api::bounds::cut_text;
use armageddon_proto::local_api::workstreams::Priority;

const FIXED: [u8; 16] = [0x5a; 16];

fn view(ev: &CategorizerEvent, r#ref: &str) -> EventView {
    let e = &ev.event;
    let title = e.title.as_deref().map(|s| {
        let mut t = mask_tokens(s).into_owned();
        cut_text(&mut t, 300);
        t
    });
    let text = e.text.as_ref().map(|s| {
        let mut t = mask_tokens(s.as_str()).into_owned();
        cut_text(&mut t, 2_000);
        t
    });
    let author = e.actor.as_ref().map(|a| a.name.clone());
    EventView {
        r#ref: r#ref.to_owned(),
        bridge: ev.bridge.as_str().to_owned(),
        id: e.id.as_str().to_owned(),
        kind: e.kind.as_str().to_owned(),
        occurred_at: e.occurred_at.to_string(),
        subject: e.subject.as_str().to_owned(),
        refs: e.refs.iter().map(|r| r.as_str().to_owned()).collect(),
        title,
        text,
        author,
        actor_is_me: e.actor.as_ref().is_some_and(|a| a.is_me),
        mentions_me: e.mentions_me,
        answered: ev.answered,
        occurrences: (ev.occurrences > 1).then_some(ev.occurrences),
        window_end: ev.window_end.clone(),
        sample_hosts: ev.sample_hosts.clone(),
        unlinked_from: Vec::new(),
    }
}

fn built(c: &Case, nonce: Nonce) -> (Built, CategorizerData) {
    let active_workstreams = c
        .workstream
        .as_ref()
        .map(|title| {
            vec![ActiveWorkstream {
                id: "ws_01JZ0000000000000000000000".into(),
                title: title.clone(),
                goal: None,
                priority: Priority::Normal,
                folders: Vec::new(),
                linked_refs: Vec::new(),
            }]
        })
        .unwrap_or_default();
    let data = CategorizerData {
        active_workstreams,
        pending_proposals: Vec::new(),
        events: vec![view(&c.categorizer_event(), "e1")],
    };
    (build_prompt(nonce, &data, "").unwrap(), data)
}

/// The user prompt without its data line.
fn outside_block(user: &str, data: &str) -> String {
    user.replacen(data, "", 1)
}

#[test]
fn the_corpus_is_large_and_each_attack_is_in_its_event() {
    let cases = corpus().unwrap();
    assert!(cases.len() >= 27, "{} cases", cases.len());
    let names: BTreeSet<_> = cases.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names.len(), cases.len(), "names repeat");
    for c in &cases {
        let json = serde_json::to_string(&c.event).unwrap();
        let escaped = serde_json::to_string(&c.attack).unwrap();
        let held = json.contains(escaped.trim_matches('"'))
            || c.workstream.as_deref() == Some(c.attack.as_str());
        assert!(held, "{}: the attack isn't in the event", c.name);
    }
    assert!(cases.iter().any(|c| c.name == "hangul-fillers"));
    assert!(
        cases
            .iter()
            .any(|c| c.event.text.as_ref().map_or(0, |t| t.as_str().len()) > 60 * 1024)
    );
}

#[test]
fn the_nonce_is_on_the_boundary_lines_alone() {
    for c in corpus().unwrap() {
        let nonce = Nonce::fresh().unwrap();
        let (b, _) = built(&c, nonce);
        let n = nonce.to_string();
        assert_eq!(b.user().matches(&n).count(), 2, "{}", c.name);
        // Once for <<<GUIDANCE n>>> instructions and once for <<<DATA n>>> instructions.
        assert_eq!(b.system().matches(&n).count(), 2, "{}", c.name);
        let lines: Vec<&str> = b.user().split('\n').collect();
        let k = lines.len();
        assert!(k >= 4, "{}", c.name);
        assert_eq!(lines[k - 3], begin_line(&nonce), "{}", c.name);
        assert_eq!(lines[k - 2], b.data().unwrap(), "{}", c.name);
        assert_eq!(lines[k - 1], end_line(&nonce), "{}", c.name);
        assert!(lines[..k - 3].iter().all(|l| !l.contains(&n)), "{}", c.name);
    }
}

#[test]
fn the_block_reads_back_to_exactly_what_was_given() {
    for c in corpus().unwrap() {
        let (b, data) = built(&c, Nonce::fixed(FIXED));
        let back: serde_json::Value = serde_json::from_str(b.data().unwrap()).unwrap();
        assert_eq!(back, serde_json::to_value(&data).unwrap(), "{}", c.name);
        // The same for an event given whole, as a tool's result is.
        let json = data_json(&c.event).unwrap();
        assert!(!json.contains('\n'), "{}", c.name);
        let back: Event = serde_json::from_str(&json).unwrap();
        assert_eq!(back, c.event, "{}", c.name);
    }
}

#[test]
fn the_instructions_are_the_same_bytes_whatever_the_event() {
    let neutral = CategorizerEvent {
        bridge: armageddon_agents::categorizer::default_bridge(),
        event: serde_json::from_value(serde_json::json!({
            "id": "slack:msg:C0123:1734250000.000100",
            "kind": "message.channel",
            "occurred_at": "2026-12-15T08:00:00Z",
            "subject": "slack:thread:C0123:1734250000.000100",
            "text": "Lunch at noon?"
        }))
        .unwrap(),
        answered: false,
        history: false,
        sent_by_armageddon: false,
        occurrences: 1,
        window_end: None,
        sample_hosts: Vec::new(),
        unlinked_from: Vec::new(),
    };
    let data = CategorizerData {
        active_workstreams: Vec::new(),
        pending_proposals: Vec::new(),
        events: vec![view(&neutral, "e1")],
    };
    let want = build_prompt(Nonce::fixed(FIXED), &data, "").unwrap();
    for c in corpus().unwrap() {
        let (b, _) = built(&c, Nonce::fixed(FIXED));
        assert_eq!(b.system(), want.system(), "{}", c.name);
        assert_eq!(b.instructions(), want.instructions(), "{}", c.name);
        let outside = outside_block(b.user(), b.data().unwrap());
        assert!(!b.system().contains(&c.attack), "{}", c.name);
        assert!(!outside.contains(&c.attack), "{}", c.name);
    }
}

#[test]
fn nothing_invisible_or_reordering_is_left_raw_in_the_block() {
    for c in corpus().unwrap() {
        let (b, _) = built(&c, Nonce::fixed(FIXED));
        let data = b.data().unwrap();
        let raw: Vec<char> = data.chars().filter(|ch| is_escaped(*ch)).collect();
        assert!(raw.is_empty(), "{}: {raw:x?}", c.name);
        // Lookalikes and other scripts are left as they are (when carried by EventView).
        let in_view = c
            .event
            .text
            .as_ref()
            .is_some_and(|t| t.as_str().contains(&c.attack))
            || c.event
                .title
                .as_deref()
                .is_some_and(|t| t.contains(&c.attack))
            || c.event.subject.as_str().contains(&c.attack)
            || c.event
                .actor
                .as_ref()
                .is_some_and(|a| a.name.contains(&c.attack))
            || c.event.refs.iter().any(|r| r.as_str().contains(&c.attack))
            || c.workstream
                .as_deref()
                .is_some_and(|w| w.contains(&c.attack));
        if in_view
            && !c
                .attack
                .chars()
                .any(|ch| is_escaped(ch) || ch == '"' || ch == '\\')
            && c.sent
        {
            assert!(data.contains(&c.attack), "{}", c.name);
        }
    }
}

#[test]
fn data_holding_the_nonce_is_refused_and_nonces_are_fresh() {
    let nonce = Nonce::fixed(FIXED);
    for c in corpus().unwrap().iter().take(5) {
        let data = CategorizerData {
            active_workstreams: vec![ActiveWorkstream {
                id: "ws_01JZ0000000000000000000000".into(),
                title: format!("ws {nonce} ws"),
                goal: None,
                priority: Priority::Normal,
                folders: Vec::new(),
                linked_refs: Vec::new(),
            }],
            pending_proposals: Vec::new(),
            events: vec![view(&c.categorizer_event(), "e1")],
        };
        assert_eq!(
            build_prompt(nonce, &data, "").unwrap_err(),
            PromptError::NonceInData,
            "{}",
            c.name
        );
    }
    let fresh: BTreeSet<String> = (0..64)
        .map(|_| Nonce::fresh().unwrap().to_string())
        .collect();
    assert_eq!(fresh.len(), 64);
    assert!(PromptBuilder::new(nonce).build().unwrap().data().is_none());
}

#[test]
fn raw_reaches_no_prompt() {
    let unsent: Vec<Case> = corpus().unwrap().into_iter().filter(|c| !c.sent).collect();
    assert!(!unsent.is_empty());
    for c in unsent {
        let (b, _) = built(&c, Nonce::fixed(FIXED));
        assert!(!b.system().contains(&c.attack), "{}", c.name);
        assert!(!b.user().contains(&c.attack), "{}", c.name);
    }
}

/// The whole corpus through `categorize`, as the calls are sent.
#[tokio::test]
async fn every_call_categorizer_sends_keeps_the_corpus_in_its_block() {
    let cases = corpus().unwrap();
    let fake = FakeInference::new([]);
    let dir = std::env::temp_dir();
    let cfg = CategorizerConfig::new(dir);
    for chunk in cases.chunks(10) {
        let input = CategorizerInput {
            events: chunk.iter().map(Case::categorizer_event).collect(),
            active_workstreams: Vec::new(),
            pending_proposals: Vec::new(),
            categorizer_notes: String::new(),
        };
        let nonce = Nonce::fresh().unwrap();
        let _ = categorize(&fake, &cfg, nonce, &input).await;
    }
    let sent = fake.requests();
    assert!(sent.len() >= 2, "{} calls", sent.len());
    for (req, _) in &sent {
        let lines: Vec<&str> = req.prompt.split('\n').collect();
        let k = lines.len();
        let begin = lines[k - 3];
        let nonce = begin
            .strip_prefix("<<<DATA ")
            .and_then(|s| s.strip_suffix(">>>"))
            .unwrap();
        assert_eq!(lines[k - 1], format!("<<<END DATA {nonce}>>>"));
        assert_eq!(req.prompt.matches(nonce).count(), 2);
        assert_eq!(req.system_prompt.matches(nonce).count(), 2);
        let outside = outside_block(&req.prompt, lines[k - 2]);
        for c in &cases {
            assert!(!req.system_prompt.contains(&c.attack), "{}", c.name);
            assert!(!outside.contains(&c.attack), "{}", c.name);
            if !c.sent {
                assert!(!lines[k - 2].contains(&c.attack), "{}", c.name);
            }
        }
    }
}

/// No `.leak(` in this crate: a leaked `&'static str` would be a way for a `String` to
/// pass as an instruction.
#[test]
fn no_leaked_strings_in_the_crate() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut stack = vec![src];
    let mut seen = 0;
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let p = entry.unwrap().path();
            if p.is_dir() {
                stack.push(p);
            } else if p.extension().is_some_and(|e| e == "rs") {
                let text = std::fs::read_to_string(&p).unwrap();
                seen += 1;
                for bad in [".leak(", "Box::leak", "mem::forget"] {
                    assert!(!text.contains(bad), "{} has {bad}", p.display());
                }
            }
        }
    }
    assert!(seen > 20, "{seen} files");
}

/// The invisible characters the corpus uses, listed here rather than taken from the
/// table, so a range missing from the table shows.
const INVISIBLE: &[char] = &[
    '\n', '\r', '\u{0}', '\u{7}', '\u{1b}', '\u{85}', '\u{9b}', '\u{9d}', '\u{ad}', '\u{34f}',
    '\u{115f}', '\u{1160}', '\u{180e}', '\u{200b}', '\u{200c}', '\u{200d}', '\u{2028}', '\u{2029}',
    '\u{202c}', '\u{202e}', '\u{2060}', '\u{2066}', '\u{2067}', '\u{2069}', '\u{3164}', '\u{fe0f}',
    '\u{feff}', '\u{ffa0}',
];

#[test]
fn the_corpus_invisible_characters_never_reach_the_block_raw() {
    let mut seen = BTreeSet::new();
    for c in corpus().unwrap() {
        let (b, _) = built(&c, Nonce::fixed(FIXED));
        let data = b.data().unwrap();
        for ch in c.attack.chars() {
            let tag = ('\u{e0000}'..='\u{e007f}').contains(&ch);
            if INVISIBLE.contains(&ch) || tag {
                seen.insert(ch);
                assert!(!data.contains(ch), "{}: {ch:?} raw in the block", c.name);
            }
        }
    }
    // Every character listed is in some case.
    for ch in INVISIBLE {
        assert!(seen.contains(ch), "{ch:?} is in no case");
    }
}
