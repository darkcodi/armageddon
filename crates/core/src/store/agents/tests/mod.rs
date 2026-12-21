mod asks;
mod entries;
mod explain;
mod fetched;
mod ledger;
mod runs;
mod sessions;
mod settings;
mod wire;

use armageddon_proto::local_api::agents::asks::{AskBrief, AskWhat};
use armageddon_proto::local_api::agents::{SessionBrief, SessionState};
use armageddon_proto::local_api::ids::{AskId, ModelName, SessionId, WorkstreamId};
use armageddon_proto::local_api::proposals::{AgentKind, SubagentCapability};
use armageddon_proto::{BridgeId, Event, PerItem, Timestamp};
use rusqlite::params;
use serde_json::json;

use super::sessions::Name;
use super::{AgentsError, NewAsk, SessionRecord};
use crate::store::Store;

/// `2026-12-15T{hm}:00Z`.
pub(super) fn t(hm: &str) -> Timestamp {
    format!("2026-12-15T{hm}:00Z").parse().unwrap()
}

pub(super) fn j(hm: &str) -> jiff::Timestamp {
    t(hm).as_jiff()
}

/// The `n`th session id.
pub(super) fn sid(n: u32) -> SessionId {
    SessionId::try_from(format!("ses_01JFQ{n:021}").as_str()).unwrap()
}

/// A state of each name, as the host writes it at `at`.
pub(super) fn state(name: Name, at: &str) -> SessionState {
    let value = match name {
        Name::Queued => json!({"state": "queued", "why": "at_once", "since": t(at)}),
        Name::Working => json!({"state": "working"}),
        Name::NeedsYou => json!({"state": "needs_you", "ask": {
            "id": "ask_01JFQ000000000000ROUNDING1",
            "what": {"ask": "question", "question": "Round once on the total?"}}}),
        Name::Idle => json!({"state": "idle"}),
        Name::Live => json!({"state": "live", "since": t(at),
            "live": "live_01JFQ0000000000000000LIVE1"}),
        Name::Done => json!({"state": "done", "summary": "drafted the reply to Dana"}),
        Name::Failed => {
            json!({"state": "failed", "why": {"failure": "interrupted"}, "retry": true})
        }
        Name::Stopped => json!({"state": "stopped"}),
    };
    serde_json::from_value(value).unwrap()
}

/// A new session `n` of `kind`, queued at `at`.
pub(super) fn record(n: u32, kind: AgentKind, at: &str) -> SessionRecord {
    SessionRecord {
        id: sid(n),
        kind,
        capability: SubagentCapability::ReadOnly,
        workstream: None,
        parent_session: None,
        playbook: None,
        label: None,
        cwd: format!("/runs/{n}"),
        claude_session_id: format!("0193f000-0000-7000-8000-{n:012}"),
        model: ModelName::try_from("sonnet").unwrap(),
        state: state(Name::Queued, at),
        queued_turn: None,
        given_through: 0,
        pressed_through: 0,
        started_at: t(at),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        host: r#"{"first":"Draft the reply"}"#.into(),
    }
}

/// The `n`th ask of session `s`: its id from the session's.
pub(super) fn ask_id(s: &SessionId, n: u32) -> AskId {
    assert!(n < 10);
    let tail: String = s.as_str().chars().skip(10).collect();
    AskId::try_from(format!("ask_01JFQ{n}{tail}").as_str()).unwrap()
}

/// A question.
pub(super) fn question() -> AskWhat {
    serde_json::from_value(json!({"ask": "question",
        "question": "Round once on the total?",
        "choices": [{"title": "Round once"}, {"title": "Add a line"}]}))
    .unwrap()
}

/// A permission request for a Bash command; `rule`: it offers "Always allow".
pub(super) fn permission(command: &str, rule: bool) -> AskWhat {
    let mut what = json!({"ask": "permission", "tool": {"text": "Bash", "chars": 4},
        "call": {"call": "bash", "command": command}});
    if rule {
        what["always_allow"] = json!({"rule": "bash", "prefix": ["cargo", "test"]});
    }
    serde_json::from_value(what).unwrap()
}

/// The host's rule for `permission(_, true)`.
pub(super) const RULE: &str = r#"{"matcher":{"bash":["cargo","test"]}}"#;

/// The `n`th ask of `r`, asking `what` at `at`, keyed `k{n}`.
pub(super) fn new_ask(r: &SessionRecord, n: u32, what: AskWhat, at: &str) -> NewAsk {
    let rule = match &what {
        AskWhat::Permission(p) => p.always_allow.as_ref().map(|_| RULE.to_owned()),
        AskWhat::Question(_) => None,
    };
    NewAsk {
        id: ask_id(&r.id, n),
        session: r.id.clone(),
        key: format!("k{n}"),
        what,
        rule,
        asked_at: t(at),
        by_rule: false,
    }
}

/// `r` needing you for `ask`, its brief as the session keeps it (fit).
pub(super) fn needing(r: &SessionRecord, ask: &NewAsk) -> SessionRecord {
    let mut r = r.clone();
    let mut brief = AskBrief {
        id: ask.id.clone(),
        what: ask.what.clone(),
    };
    brief.fit();
    r.state = SessionState::NeedsYou {
        ask: Box::new(brief),
    };
    r.ended_at = None;
    r.running_since = None;
    r
}

/// `r` moved to `name` at `at`, its end and running time as the host sets them. Needing you,
/// it names its first ask, a question.
pub(super) fn moved(r: &SessionRecord, name: Name, at: &str) -> SessionRecord {
    if name == Name::NeedsYou {
        return needing(r, &new_ask(r, 1, question(), at));
    }
    let mut r = r.clone();
    r.state = state(name, at);
    r.ended_at = matches!(name, Name::Done | Name::Failed | Name::Stopped).then(|| t(at));
    r.running_since = matches!(name, Name::Working).then(|| t(at));
    r
}

/// Moves the stored session to `name` at `at`.
pub(super) fn go(
    store: &mut Store,
    r: &mut SessionRecord,
    name: Name,
    at: &str,
) -> Result<SessionBrief, AgentsError> {
    let next = moved(r, name, at);
    let first = ask_id(&r.id, 1);
    let out = if name == Name::NeedsYou && store.ask_row(&first).unwrap().is_none() {
        // A run to ask in, unless one is under way.
        let _ = store.start_run(&r.id, &format!("run-{}-{at}", r.id), t(at));
        store
            .ask(&new_ask(r, 1, question(), at), Some(&next))?
            .session
            .unwrap()
    } else {
        store.save_session(&next, t(at))?.brief
    };
    *r = next;
    Ok(out)
}

/// A workstream titled `title` in `state`.
pub(super) fn workstream(store: &Store, n: u32, title: &str, state: &str) -> WorkstreamId {
    let id = WorkstreamId::try_from(format!("ws_01JFQ{n:021}").as_str()).unwrap();
    store
        .connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, ?2, ?3, 0, 0)",
            params![id.as_str(), title, state],
        )
        .unwrap();
    id
}

/// Slack, registered, with `n` messages from `first`, one a minute from 09:00; answers their
/// seqs.
#[cfg(any())]
pub(super) fn messages(store: &mut Store, first: u32, n: u32) -> Vec<i64> {
    let slack = BridgeId::try_from("slack").unwrap();
    if !store.bridges().unwrap().iter().any(|b| b.id == slack) {
        store
            .insert_bridge(&Registration {
                id: slack.clone(),
                name: "slack".into(),
                created_at: t("08:00"),
                enabled: true,
                removing: false,
                mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
            })
            .unwrap();
        let hello = serde_json::from_value(json!({
            "protocol": "1.0", "bridge": {"name": "slack", "version": "1"},
            "base_url": "http://127.0.0.1:47900", "system": "slack", "state": "ok",
            "scopes": [{"id": "c", "label": "c", "kind": "channel"}],
            "event_kinds": [], "action_kinds": [], "request_kinds": [{"kind": "test.ping"}]
        }))
        .unwrap();
        store.set_hello(&slack, &hello, j("08:00")).unwrap();
    }
    let batch: Vec<PerItem<Event>> = (first..first + n)
        .map(|i| {
            serde_json::from_value(json!({
                "id": format!("slack:msg:c:{i}"), "kind": "message.channel",
                "occurred_at": format!("2026-12-15T09:{:02}:00Z", i % 60),
                "scope": "c", "subject": format!("slack:msg:c:{i}"), "text": format!("message {i}")
            }))
            .unwrap()
        })
        .collect();
    let (response, _) = store.ingest_events(&slack, &batch, j("10:00")).unwrap();
    assert!(response.rejected.is_empty(), "{:?}", response.rejected);
    (first..first + n)
        .map(|i| {
            store
                .connection()
                .query_row(
                    "SELECT rowid FROM events WHERE id = ?1",
                    [format!("slack:msg:c:{i}")],
                    |row| row.get(0),
                )
                .unwrap()
        })
        .collect()
}

/// The plan of `sql`: its steps.
pub(super) fn plan(store: &Store, sql: &str, params: &[&dyn rusqlite::ToSql]) -> Vec<String> {
    let mut stmt = store
        .connection()
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    stmt.query_map(params, |r| r.get(3))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}
