use armageddon_proto::local_api::agents::transcript::{
    Entry, EntryWhat, GetTranscript, MAX_WORDS_CHARS, Outcome, SESSION_ENTRIES, ToolCall,
};
use armageddon_proto::local_api::ids::Cursor;

use super::*;
use crate::store::MAX_ENTRIES;

fn words(text: &str) -> EntryWhat {
    EntryWhat::Words { text: text.into() }
}

fn ns(entries: &[Entry]) -> Vec<u64> {
    entries.iter().map(|e| e.n).collect()
}

fn page(
    store: &Store,
    session: &SessionId,
    before: Option<&str>,
    limit: u32,
) -> Result<armageddon_proto::local_api::agents::transcript::TranscriptPage, AgentsError> {
    store.transcript(&GetTranscript {
        session: session.clone(),
        before: before.map(|b| Cursor::try_from(b).unwrap()),
        limit: Some(limit),
    })
}

fn session(store: &mut Store) -> SessionId {
    let r = record(1, AgentKind::Subagent, "09:00");
    store.save_session(&r, t("12:00")).unwrap();
    r.id
}

/// Entries are numbered from 1; one replaced by its `n` keeps when it began.
#[test]
fn an_entry_is_appended_then_replaced_in_place() {
    let mut store = Store::open_in_memory().unwrap();
    let s = session(&mut store);
    assert_eq!(
        store.append_entry(&s, t("09:01"), &words("Look")).unwrap(),
        1
    );
    let run = EntryWhat::Tool {
        call: ToolCall::Bash {
            command: "cargo test -p billing".into(),
        },
        outcome: None,
        took_ms: None,
    };
    assert_eq!(store.append_entry(&s, t("09:02"), &run).unwrap(), 2);
    let ran = EntryWhat::Tool {
        call: ToolCall::Bash {
            command: "cargo test -p billing".into(),
        },
        outcome: Some(Outcome::default()),
        took_ms: Some(4_000),
    };
    let replaced = store.replace_entry(&s, 2, &ran).unwrap();
    assert_eq!(
        replaced,
        Entry {
            n: 2,
            at: t("09:02"),
            what: ran.clone()
        }
    );
    store.replace_entry(&s, 1, &words("Looking")).unwrap();
    let got = store.agent_session(&s).unwrap().unwrap();
    assert_eq!(
        got.entries,
        vec![
            replaced,
            Entry {
                n: 1,
                at: t("09:01"),
                what: words("Looking")
            }
        ]
    );
    assert_eq!(got.next, None);
    assert!(matches!(
        store.replace_entry(&s, 3, &words("x")),
        Err(AgentsError::NotFound("entry"))
    ));
    assert!(matches!(
        store.replace_entry(&s, u64::MAX, &words("x")),
        Err(AgentsError::NotFound("entry"))
    ));
    assert!(matches!(
        store.append_entry(&sid(9), t("09:03"), &words("x")),
        Err(AgentsError::NotFound("session"))
    ));
    // The database keeps its place and time.
    for set in ["at = 1", "n = 9", "session_seq = 9"] {
        let err = store
            .connection()
            .execute(&format!("UPDATE agent_entries SET {set}"), [])
            .unwrap_err();
        assert!(err.to_string().contains("when it began"), "{set}: {err}");
    }
}

/// An entry is kept within proto's bounds, as stored and as `replace_entry` answers it, not
/// only as a page fits it on the way out.
#[test]
fn an_entry_is_kept_within_its_bounds() {
    let mut store = Store::open_in_memory().unwrap();
    let s = session(&mut store);
    let long = "x".repeat(MAX_WORDS_CHARS + 10);
    store.append_entry(&s, t("09:01"), &words(&long)).unwrap();
    store.append_entry(&s, t("09:02"), &words("short")).unwrap();
    let replaced = store.replace_entry(&s, 2, &words(&long)).unwrap();
    // As proto cuts it: within its bound, "…" included.
    let mut fit = Entry {
        n: 1,
        at: t("09:01"),
        what: words(&long),
    };
    fit.fit();
    let EntryWhat::Words { text } = &fit.what else {
        panic!()
    };
    assert_eq!(text.chars().count(), MAX_WORDS_CHARS);
    assert!(text.ends_with('…'));
    assert_eq!(replaced.what, fit.what);
    let stored: Vec<String> = store
        .connection()
        .prepare("SELECT entry FROM agent_entries ORDER BY n")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(stored.len(), 2);
    for json in stored {
        let what: EntryWhat = serde_json::from_str(&json).unwrap();
        assert_eq!(what, fit.what);
    }
}

/// Pages from the newest, each before the last, to the first; a cursor this store didn't
/// give is refused, and an unknown session isn't found.
#[test]
fn the_transcript_pages_from_the_newest() {
    let mut store = Store::open_in_memory().unwrap();
    let s = session(&mut store);
    for i in 0..120 {
        store
            .append_entry(&s, t("09:01"), &words(&format!("{i}")))
            .unwrap();
    }
    let head = store.agent_session(&s).unwrap().unwrap();
    assert_eq!(ns(&head.entries), (71..=120).rev().collect::<Vec<u64>>());
    assert_eq!(
        head.entries.len(),
        usize::try_from(SESSION_ENTRIES).unwrap()
    );
    let mut seen = ns(&head.entries);
    let mut next = head.next.map(|c| c.as_str().to_owned());
    while let Some(before) = next {
        let p = page(&store, &s, Some(&before), 40).unwrap();
        seen.extend(ns(&p.entries));
        next = p.next.map(|c| c.as_str().to_owned());
    }
    assert_eq!(seen, (1..=120).rev().collect::<Vec<u64>>());
    let first = page(&store, &s, None, 10).unwrap();
    assert_eq!(ns(&first.entries), (111..=120).rev().collect::<Vec<u64>>());
    assert_eq!(first.next.unwrap().as_str(), "111");
    for bad in ["x", "0", "121", "-1"] {
        assert!(
            matches!(
                page(&store, &s, Some(bad), 10),
                Err(AgentsError::Invalid { path: "before", .. })
            ),
            "{bad}"
        );
    }
    assert!(matches!(
        page(&store, &sid(9), None, 10),
        Err(AgentsError::NotFound("session"))
    ));
    assert_eq!(store.agent_session(&sid(9)).unwrap(), None);
}

/// Past [`MAX_ENTRIES`] kept, the oldest go, one for each one more: the oldest kept `n` says
/// how many went, and a dropped one is no longer found.
#[test]
fn a_session_keeps_its_newest_entries() {
    let mut store = Store::open_in_memory().unwrap();
    let s = session(&mut store);
    let over = 3;
    for i in 0..MAX_ENTRIES + over {
        store
            .append_entry(&s, t("09:01"), &words(&format!("{i}")))
            .unwrap();
    }
    let kept: (i64, i64, i64) = store
        .connection()
        .query_row(
            "SELECT count(*), min(n), max(n) FROM agent_entries",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let max = i64::try_from(MAX_ENTRIES).unwrap();
    let over_i = i64::try_from(over).unwrap();
    assert_eq!(kept, (max, over_i + 1, max + over_i));
    let stored = store.agent_session_record(&s).unwrap().unwrap();
    assert_eq!(
        (stored.entries_n, stored.entries_dropped),
        (MAX_ENTRIES + over, over)
    );
    assert!(matches!(
        store.replace_entry(&s, over, &words("x")),
        Err(AgentsError::NotFound("entry"))
    ));
    store.replace_entry(&s, over + 1, &words("x")).unwrap();
    let last = page(&store, &s, Some(&format!("{}", over + 3)), 10).unwrap();
    assert_eq!(ns(&last.entries), vec![over + 2, over + 1]);
    assert_eq!(last.next, None);
}
