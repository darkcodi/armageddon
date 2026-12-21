//! Focused unit tests for agent state wording, concurrent `Sessions.open`, and transcript formatting.

use super::*;
use armageddon_proto::local_api::agents::{SessionChange, SessionState, transcript::EntryWhat};

#[test]
fn every_session_state_has_its_own_words_and_glyph() {
    use words::{Glyph::*, Tone};
    let states: Vec<SessionState> =
        serde_json::from_value(fixtures::read("objects/agent-states.json")).unwrap();
    let rows = [
        (Paused, "Queued", Tone::Muted, "Waiting for a slot"),
        (Paused, "Queued", Tone::Muted, "Daily budget reached"),
        (Spinner, "Working", Tone::Accent, "running"),
        (Spinner, "Working", Tone::Accent, ""),
        (
            Dot,
            "Needs you",
            Tone::Needs,
            "wants to run a Splunk search",
        ),
        (
            Dot,
            "Needs you",
            Tone::Needs,
            "Round once on the invoice total, or keep rounding each line and add a correction line?",
        ),
        (Hollow, "Idle", Tone::Muted, ""),
        (Live, "Live", Tone::Muted, ""),
        (Done, "Done", Tone::Muted, "1 finding, 2 nitpicks held back"),
        (Done, "Done", Tone::Muted, ""),
        (
            Failed,
            "Failed",
            Tone::Failed,
            "the build broke after a rebase",
        ),
        (Failed, "Failed", Tone::Failed, "Run budget reached"),
        (Failed, "Failed", Tone::Failed, "Exited with status 1"),
        (Failed, "Failed", Tone::Failed, "Stopped by signal 9"),
        (
            Failed,
            "Failed",
            Tone::Failed,
            "Lost the connection to tools",
        ),
        (
            Failed,
            "Failed",
            Tone::Failed,
            "Armageddon stopped during the run",
        ),
        (Hollow, "Stopped by you", Tone::Muted, ""),
    ];
    assert_eq!(states.len(), rows.len());
    for (s, want) in states.iter().zip(rows) {
        let actual = words::status(s);
        assert_eq!(
            (
                actual.glyph,
                actual.word,
                actual.tone,
                actual.detail.as_str()
            ),
            want
        );
        assert_eq!(actual.tone == Tone::Needs, s.needs_you());
    }
    assert_eq!(
        words::status(&states[2]).code.as_deref(),
        Some("cargo test -p billing")
    );
}

#[test]
fn replacement_and_older_pages_preserve_the_reading_order() {
    let mut data = data::Sessions::default();
    let mut s = fixtures::investigator();
    let id = s.head.id.clone();
    let older = s.entries.split_off(3);
    let mut changed = s.entries[1].clone();
    changed.what = EntryWhat::Words {
        text: "replaced".into(),
    };
    data.session_snapshot(&id, Some(s));
    data.push(
        &id,
        SessionChange::Entry {
            entry: Box::new(changed.clone()),
        },
    );
    data.older(
        &id,
        armageddon_proto::local_api::agents::transcript::TranscriptPage {
            entries: older,
            next: None,
        },
    );
    let entries = &data.open_session(&id).unwrap().entries;
    assert_eq!(
        entries.iter().map(|e| e.n).collect::<Vec<_>>(),
        (1..=8).collect::<Vec<_>>()
    );
    assert_eq!(entries[6], changed);
}

#[test]
fn lead_and_subagent_sessions_coexist_simultaneously() {
    let mut data = data::Sessions::default();
    let lead = fixtures::investigator();
    let lead_id = lead.head.id.clone();
    let (sub, _) = fixtures::coder();
    let sub_id = sub.head.id.clone();
    assert_ne!(lead_id, sub_id);

    data.session_snapshot(&lead_id, Some(lead));
    data.session_snapshot(&sub_id, Some(sub));

    assert!(data.open_session(&lead_id).is_some());
    assert!(data.open_session(&sub_id).is_some());

    data.session_snapshot(&sub_id, None);
    assert!(data.open_session(&lead_id).is_some());
    assert!(data.open_session(&sub_id).is_none());
}

#[test]
fn only_backticks_style_words_and_invisible_controls_are_spelled_out() {
    use crate::inbox::markdown::Block;
    let blocks =
        transcript::paragraphs("<img> **bold** [click](file://x) \u{202e}\u{1b}\n\n`code`!");
    assert_eq!(blocks.len(), 2);
    let Block::Text(first) = &blocks[0] else {
        panic!()
    };
    assert_eq!(
        first[0].text,
        "<img> **bold** [click](file://x) \\u{202e}\\u{1b}"
    );
    assert_eq!(first[0].look, Default::default());
    let Block::Text(second) = &blocks[1] else {
        panic!()
    };
    assert!(second.iter().any(|p| p.look.code && p.text == "code"));
}
