//! Open work context for an event: live ("Now") and historical ("At that time" for Replay).

use std::collections::BTreeSet;

use armageddon_proto::local_api::bounds::MAX_GOAL_CHARS;
use armageddon_proto::local_api::ids::{ProposalId, SessionId, WorkstreamId};
use armageddon_proto::local_api::workstreams::WorkstreamState;
use armageddon_proto::text::cleaned;
use armageddon_proto::{BridgeId, Ref, Timestamp};
use rusqlite::{Connection, OptionalExtension, params};

use super::time::{from_ns, to_ns};
use super::{Store, StoreError};

const MAX_WORKSTREAMS: usize = 10;
const MAX_RUNS: usize = 10;
const MAX_PROPOSALS: usize = 10;

/// Summary of an open (or historically open) workstream related to an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenWorkstreamSummary {
    pub id: WorkstreamId,
    pub title: String,
    pub state: WorkstreamState,
    pub goal: String,
    pub latest_note: Option<String>,
}

/// Summary of an active (or historically active) agent run related to an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenRunSummary {
    pub id: SessionId,
    pub playbook: Option<String>,
    pub workstream: Option<WorkstreamId>,
    pub state: String,
    pub started_at: Timestamp,
}

/// Summary of an open (or historically open) proposal related to an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenProposalSummary {
    pub id: ProposalId,
    pub bridge: BridgeId,
    pub kind: String,
    pub state: String,
    pub summary: String,
    pub workstream: Option<WorkstreamId>,
}

/// Related open work for an event, either live (`at = None`) or as of a historical point in time
/// (`at = Some(ts)`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenWorkContext {
    pub workstreams: Vec<OpenWorkstreamSummary>,
    pub runs: Vec<OpenRunSummary>,
    pub proposals: Vec<OpenProposalSummary>,
}

fn read_ws_state(text: &str) -> Result<WorkstreamState, StoreError> {
    Ok(match text {
        "next" => WorkstreamState::Next,
        "doing" => WorkstreamState::Doing,
        "waiting" => WorkstreamState::Waiting,
        "done" => WorkstreamState::Done,
        "archived" => WorkstreamState::Archived,
        other => return Err(StoreError::decode("workstream state", other)),
    })
}

fn json_strings(values: &[String]) -> Result<String, StoreError> {
    serde_json::to_string(values).map_err(|e| StoreError::decode("json list", e))
}

fn latest_note(
    conn: &Connection,
    workstream_id: &WorkstreamId,
    at_ns: Option<i64>,
) -> Result<Option<String>, StoreError> {
    let note: Option<String> = match at_ns {
        None => conn
            .prepare_cached(
                "SELECT text FROM notes
                 WHERE workstream_id = ?1
                 ORDER BY at DESC, id DESC
                 LIMIT 1",
            )?
            .query_row([workstream_id.as_str()], |row| row.get(0))
            .optional()?,
        Some(ts) => conn
            .prepare_cached(
                "SELECT text FROM notes
                 WHERE workstream_id = ?1 AND at <= ?2
                 ORDER BY at DESC, id DESC
                 LIMIT 1",
            )?
            .query_row(params![workstream_id.as_str(), ts], |row| row.get(0))
            .optional()?,
    };
    Ok(note)
}

impl Store {
    /// Gathers workstreams, active runs, and open proposals connected to an event's `subject` and
    /// `refs`.
    ///
    /// - `at == None` ("Now"): currently open workstreams, active runs, and open proposals.
    /// - `at == Some(ts)` ("At that time" for Replay): reconstructs which workstreams, runs, and
    ///   proposals were open at `ts`.
    pub fn open_work_for_event(
        &self,
        bridge: &BridgeId,
        subject: &Ref,
        refs: &[Ref],
        at: Option<Timestamp>,
    ) -> Result<OpenWorkContext, StoreError> {
        let at_ns = match at {
            Some(ts) => Some(to_ns(ts).ok_or(StoreError::Clock(ts))?),
            None => None,
        };

        // Collect unique candidate refs (subject + refs) in deterministic order.
        let mut ref_set = BTreeSet::new();
        let mut candidate_refs = Vec::new();
        for r in std::iter::once(subject).chain(refs.iter()) {
            if ref_set.insert(r.as_str().to_owned()) {
                candidate_refs.push(r.as_str().to_owned());
            }
        }

        // Subject keys matched against `playbook_runs.subject_key` accept both raw refs and
        // `<bridge>:<ref>` keys.
        let mut subject_keys = candidate_refs.clone();
        for r in &candidate_refs {
            subject_keys.push(format!("{bridge}:{r}"));
        }

        let refs_json = json_strings(&candidate_refs)?;
        let keys_json = json_strings(&subject_keys)?;

        let tx = self.conn.unchecked_transaction()?;

        // 1. Find all workstream IDs linked to any candidate ref via `workstream_links` or
        //    `workstream_events`.
        let mut ws_candidates = BTreeSet::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT DISTINCT workstream_id FROM workstream_links
                 WHERE ref IN (SELECT value FROM json_each(?1))
                 UNION
                 SELECT DISTINCT we.workstream_id
                 FROM workstream_events we
                 JOIN events e ON e.bridge_id = we.bridge_id AND e.id = we.event_id
                 WHERE e.subject IN (SELECT value FROM json_each(?1))
                 UNION
                 SELECT DISTINCT we.workstream_id
                 FROM workstream_events we
                 JOIN events e ON e.bridge_id = we.bridge_id AND e.id = we.event_id
                 JOIN event_refs er ON er.event = e.rowid
                 WHERE er.ref IN (SELECT value FROM json_each(?1))",
            )?;
            let mut rows = stmt.query([&refs_json])?;
            while let Some(row) = rows.next()? {
                ws_candidates.insert(row.get::<_, String>(0)?);
            }
        }

        // 2. Filter workstreams by live or historical state, newest updated first.
        let mut workstreams = Vec::new();
        let mut matched_ws_ids = Vec::new();
        if !ws_candidates.is_empty() {
            let candidates_json =
                json_strings(&ws_candidates.into_iter().collect::<Vec<String>>())?;
            let mut stmt = match at_ns {
                None => tx.prepare_cached(
                    "SELECT id, title, state, goal
                     FROM workstreams
                     WHERE id IN (SELECT value FROM json_each(?1))
                       AND state NOT IN ('done', 'archived')
                     ORDER BY updated_at DESC, id DESC",
                )?,
                Some(_) => tx.prepare_cached(
                    "SELECT id, title, state, goal
                     FROM workstreams
                     WHERE id IN (SELECT value FROM json_each(?1))
                       AND created_at <= ?2
                       AND (state NOT IN ('done', 'archived') OR updated_at > ?2)
                     ORDER BY updated_at DESC, id DESC",
                )?,
            };
            let mut rows = match at_ns {
                None => stmt.query([&candidates_json])?,
                Some(ts) => stmt.query(params![&candidates_json, ts])?,
            };
            while let Some(row) = rows.next()? {
                let raw_id: String = row.get(0)?;
                let id = WorkstreamId::try_from(raw_id.clone())
                    .map_err(|e| StoreError::decode("workstream id", e))?;
                matched_ws_ids.push(raw_id);
                if workstreams.len() < MAX_WORKSTREAMS {
                    let title: String = row.get(1)?;
                    let state = read_ws_state(&row.get::<_, String>(2)?)?;
                    let goal: String = row.get::<_, Option<String>>(3)?.unwrap_or_default();
                    let note = latest_note(&tx, &id, at_ns)?;
                    workstreams.push(OpenWorkstreamSummary {
                        id,
                        title,
                        state,
                        goal,
                        latest_note: note,
                    });
                }
            }
        }

        let ws_json = json_strings(&matched_ws_ids)?;

        // 3. Active (or historically active) agent runs linked to matched workstreams or
        //    playbook runs with a matching subject_key.
        let mut runs = Vec::new();
        {
            let mut stmt = match at_ns {
                None => tx.prepare_cached(
                    "SELECT s.id, pb.name, s.workstream_id, s.state_name, s.started_at
                     FROM agent_sessions s
                     LEFT JOIN playbook_runs pr ON pr.session_id = s.id
                     LEFT JOIN playbooks pb ON pb.id = pr.playbook_id
                     WHERE s.state_name NOT IN ('done', 'stopped', 'failed')
                       AND (
                         (s.workstream_id IS NOT NULL
                           AND s.workstream_id IN (SELECT value FROM json_each(?1)))
                         OR (pr.subject_key IS NOT NULL
                           AND pr.subject_key IN (SELECT value FROM json_each(?2)))
                       )
                     ORDER BY s.started_at DESC, s.seq DESC
                     LIMIT ?3",
                )?,
                Some(_) => tx.prepare_cached(
                    "SELECT s.id, pb.name, s.workstream_id, s.state_name, s.started_at
                     FROM agent_sessions s
                     LEFT JOIN playbook_runs pr ON pr.session_id = s.id
                     LEFT JOIN playbooks pb ON pb.id = pr.playbook_id
                     WHERE s.started_at <= ?3
                       AND (s.ended_at IS NULL OR s.ended_at > ?3)
                       AND (
                         (s.workstream_id IS NOT NULL
                           AND s.workstream_id IN (SELECT value FROM json_each(?1)))
                         OR (pr.subject_key IS NOT NULL
                           AND pr.subject_key IN (SELECT value FROM json_each(?2)))
                       )
                     ORDER BY s.started_at DESC, s.seq DESC
                     LIMIT ?4",
                )?,
            };
            let limit = i64::try_from(MAX_RUNS).unwrap_or(10);
            let mut rows = match at_ns {
                None => stmt.query(params![&ws_json, &keys_json, limit])?,
                Some(ts) => stmt.query(params![&ws_json, &keys_json, ts, limit])?,
            };
            while let Some(row) = rows.next()? {
                let id = SessionId::try_from(row.get::<_, String>(0)?)
                    .map_err(|e| StoreError::decode("session id", e))?;
                let playbook: Option<String> = row.get(1)?;
                let workstream = row
                    .get::<_, Option<String>>(2)?
                    .map(WorkstreamId::try_from)
                    .transpose()
                    .map_err(|e| StoreError::decode("workstream id", e))?;
                let state: String = row.get(3)?;
                let started_at = from_ns(row.get(4)?);
                runs.push(OpenRunSummary {
                    id,
                    playbook,
                    workstream,
                    state,
                    started_at,
                });
            }
        }

        // 4. Open (or historically open) proposals linked to matched workstreams or targeting
        //    any candidate ref.
        let mut proposals = Vec::new();
        {
            let mut stmt = match at_ns {
                None => tx.prepare_cached(
                    "SELECT p.id, p.bridge_id, p.kind, p.state_name, p.why_now, p.workstream_id
                     FROM proposals p
                     WHERE p.bridge_id IS NOT NULL
                       AND p.kind IS NOT NULL
                       AND p.state_name IN ('pending', 'counting_down', 'sending', 'stale')
                       AND (
                         (p.workstream_id IS NOT NULL
                           AND p.workstream_id IN (SELECT value FROM json_each(?1)))
                         OR (p.target IS NOT NULL
                           AND p.target IN (SELECT value FROM json_each(?2)))
                       )
                     ORDER BY p.created_at DESC, p.seq DESC
                     LIMIT ?3",
                )?,
                Some(_) => tx.prepare_cached(
                    "SELECT p.id, p.bridge_id, p.kind, p.state_name, p.why_now, p.workstream_id
                     FROM proposals p
                     WHERE p.bridge_id IS NOT NULL
                       AND p.kind IS NOT NULL
                       AND p.created_at <= ?3
                       AND (p.state_name IN ('pending', 'counting_down', 'sending', 'stale')
                            OR p.state_at > ?3)
                       AND (
                         (p.workstream_id IS NOT NULL
                           AND p.workstream_id IN (SELECT value FROM json_each(?1)))
                         OR (p.target IS NOT NULL
                           AND p.target IN (SELECT value FROM json_each(?2)))
                       )
                     ORDER BY p.created_at DESC, p.seq DESC
                     LIMIT ?4",
                )?,
            };
            let limit = i64::try_from(MAX_PROPOSALS).unwrap_or(10);
            let mut rows = match at_ns {
                None => stmt.query(params![&ws_json, &refs_json, limit])?,
                Some(ts) => stmt.query(params![&ws_json, &refs_json, ts, limit])?,
            };
            while let Some(row) = rows.next()? {
                let id = ProposalId::try_from(row.get::<_, String>(0)?)
                    .map_err(|e| StoreError::decode("proposal id", e))?;
                let bridge = BridgeId::try_from(row.get::<_, String>(1)?)
                    .map_err(|e| StoreError::decode("bridge id", e))?;
                let kind: String = row.get(2)?;
                let state: String = row.get(3)?;
                let summary = row
                    .get::<_, Option<String>>(4)?
                    .map(|s| cleaned(&s, MAX_GOAL_CHARS))
                    .unwrap_or_default();
                let workstream = row
                    .get::<_, Option<String>>(5)?
                    .map(WorkstreamId::try_from)
                    .transpose()
                    .map_err(|e| StoreError::decode("workstream id", e))?;
                proposals.push(OpenProposalSummary {
                    id,
                    bridge,
                    kind,
                    state,
                    summary,
                    workstream,
                });
            }
        }

        tx.commit()?;
        Ok(OpenWorkContext {
            workstreams,
            runs,
            proposals,
        })
    }
}

#[cfg(test)]
mod tests {
    use armageddon_proto::local_api::agents::SessionState;
    use armageddon_proto::local_api::ids::ModelName;
    use armageddon_proto::local_api::playbooks::{
        CreatePlaybook, PlaybookAutonomy, PlaybookBudget,
    };
    use armageddon_proto::local_api::proposals::{AgentKind, SubagentCapability};
    use armageddon_proto::local_api::workstreams::{
        AddNote, CreateWorkstream, Priority, SetWorkstreamState, WorkstreamState,
    };
    use armageddon_proto::{BridgeId, LoopbackUrl, OpaqueId, Ref, Timestamp};
    use rusqlite::params;
    use serde_json::json;

    use super::*;
    use crate::store::time::to_ns;
    use crate::store::{Mode, Registration, SessionRecord, Store};

    fn ts(hm: &str) -> Timestamp {
        format!("2026-12-15T{hm}:00Z").parse().unwrap()
    }

    fn sid(n: u32) -> SessionId {
        SessionId::try_from(format!("ses_01JFW{n:021}").as_str()).unwrap()
    }

    fn insert_session(
        store: &mut Store,
        n: u32,
        workstream: Option<WorkstreamId>,
        started: &str,
        ended: Option<&str>,
    ) -> SessionId {
        let queued: SessionState = serde_json::from_value(json!({
            "state": "queued",
            "why": "at_once",
            "since": ts(started)
        }))
        .unwrap();
        let mut rec = SessionRecord {
            id: sid(n),
            kind: AgentKind::Subagent,
            capability: SubagentCapability::ReadOnly,
            workstream,
            parent_session: None,
            playbook: None,
            label: None,
            cwd: format!("/runs/{n}"),
            claude_session_id: format!("0193f000-0000-7000-8000-{n:012}"),
            model: ModelName::try_from("sonnet").unwrap(),
            state: queued,
            queued_turn: None,
            given_through: 0,
            pressed_through: 0,
            started_at: ts(started),
            ended_at: None,
            ran_ms: 0,
            running_since: None,
            cost_micros: None,
            host: "{}".into(),
        };
        store.save_session(&rec, ts(started)).unwrap();
        rec.state = serde_json::from_value(json!({"state": "working"})).unwrap();
        rec.running_since = Some(ts(started));
        store.save_session(&rec, ts(started)).unwrap();
        if let Some(ended) = ended {
            rec.state =
                serde_json::from_value(json!({"state": "done", "summary": "finished"})).unwrap();
            rec.ended_at = Some(ts(ended));
            rec.running_since = None;
            store.save_session(&rec, ts(ended)).unwrap();
        }
        rec.id
    }

    struct TestProposal<'a> {
        id: &'a str,
        bridge: &'a BridgeId,
        workstream: Option<&'a WorkstreamId>,
        target: Option<&'a str>,
        state_name: &'a str,
        created: &'a str,
        state_at: &'a str,
        why_now: &'a str,
    }

    fn insert_proposal(store: &Store, p: TestProposal<'_>) -> ProposalId {
        let state_json = match p.state_name {
            "pending" => r#"{"state":"pending"}"#,
            "dismissed" => r#"{"state":"dismissed"}"#,
            other => panic!("unexpected test state {other}"),
        };
        let needs_you = i64::from(p.state_name == "pending");
        let conn = store.connection();
        conn.execute("PRAGMA defer_foreign_keys = ON", []).unwrap();
        let tx = conn.unchecked_transaction().unwrap();
        tx.execute(
            "INSERT INTO proposals
               (id, workstream_id, created_at, why_now, bridge_id, kind, revision,
                state, state_name, state_at, needs_you, target)
             VALUES (?1, ?2, ?3, ?4, ?5, 'message.reply', 1, ?6, ?7, ?8, ?9, ?10)",
            params![
                p.id,
                p.workstream.map(|w| w.as_str()),
                to_ns(ts(p.created)).unwrap(),
                p.why_now,
                p.bridge.as_str(),
                state_json,
                p.state_name,
                to_ns(ts(p.state_at)).unwrap(),
                needs_you,
                p.target,
            ],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO revisions
               (proposal_id, n, payload, preconditions, payload_hash, packet, context, author, created_at)
             VALUES (?1, 1, '{}', '{}', 'sha256:0000000000000000000000000000000000000000000000000000000000000000', '{}', '{}', '{\"by\":\"you\"}', ?2)",
            params![p.id, to_ns(ts(p.created)).unwrap()],
        )
        .unwrap();
        tx.commit().unwrap();
        ProposalId::try_from(p.id).unwrap()
    }

    #[test]
    fn open_work_live_and_historical() {
        let mut store = Store::open_in_memory().unwrap();
        let bridge: BridgeId = "alpha".parse().unwrap();
        store
            .insert_bridge(&Registration {
                id: bridge.clone(),
                name: "Alpha".into(),
                created_at: ts("09:00"),
                enabled: true,
                removing: false,
                mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:19901").unwrap()),
            })
            .unwrap();

        let subject: Ref = "alpha:item:1".parse().unwrap();
        let extra_ref: Ref = "beta:ticket:99".parse().unwrap();

        let make_ws = |store: &mut Store, key: &str, title: &str, created: &str| {
            let (head, _) = store
                .create_workstream(
                    &CreateWorkstream {
                        key: OpaqueId::try_from(key).unwrap(),
                        title: title.into(),
                        goal: Some("Goal".into()),
                        priority: Priority::Normal,
                        links: vec![],
                        folders: vec![],
                    },
                    ts(created).as_jiff(),
                )
                .unwrap();
            store
                .connection()
                .execute(
                    "INSERT INTO workstream_links (workstream_id, ref, n) VALUES (?1, ?2, 0)",
                    params![head.id.as_str(), subject.as_str()],
                )
                .unwrap();
            head.id
        };

        // Workstreams linked to `subject`.
        let ws_open = make_ws(&mut store, "ws-key-1", "Open workstream", "10:00");
        store
            .add_note(
                &AddNote {
                    id: ws_open.clone(),
                    text: "Early note".into(),
                },
                ts("10:02").as_jiff(),
            )
            .unwrap();
        store
            .add_note(
                &AddNote {
                    id: ws_open.clone(),
                    text: "Later note".into(),
                },
                ts("10:20").as_jiff(),
            )
            .unwrap();

        let ws_closed = make_ws(&mut store, "ws-key-2", "Closed after ts", "10:00");
        store
            .set_workstream_state(
                &SetWorkstreamState {
                    id: ws_closed.clone(),
                    state: WorkstreamState::Done,
                },
                ts("10:15").as_jiff(),
            )
            .unwrap();

        let ws_future = make_ws(&mut store, "ws-key-3", "Created later", "10:25");

        // Playbook + runs.
        let pb = store
            .create_playbook(
                &CreatePlaybook {
                    name: "Follow up".into(),
                    enabled: true,
                    prompt: "When a message asks a question, draft a reply.".into(),
                    autonomy: PlaybookAutonomy::ProposeOnly,
                    model: Some(ModelName::try_from("sonnet").unwrap()),
                    budget: PlaybookBudget::default(),
                    preset: None,
                },
                ts("09:30"),
            )
            .unwrap();

        let ses_active = insert_session(&mut store, 1, Some(ws_open.clone()), "10:01", None);
        let ses_done_later = insert_session(&mut store, 2, None, "10:02", Some("10:16"));
        store
            .record_playbook_run(&ses_done_later, &pb.id, subject.as_str(), ts("10:02"))
            .unwrap();
        let ses_future = insert_session(&mut store, 3, Some(ws_open.clone()), "10:25", None);

        // Proposals.
        let prop_open = insert_proposal(
            &store,
            TestProposal {
                id: "prop_01JFW000000000000000000001",
                bridge: &bridge,
                workstream: Some(&ws_open),
                target: None,
                state_name: "pending",
                created: "10:03",
                state_at: "10:03",
                why_now: "Reply needed",
            },
        );
        let prop_decided_later = insert_proposal(
            &store,
            TestProposal {
                id: "prop_01JFW000000000000000000002",
                bridge: &bridge,
                workstream: None,
                target: Some(extra_ref.as_str()),
                state_name: "dismissed",
                created: "10:04",
                state_at: "10:17",
                why_now: "Update ticket",
            },
        );
        let prop_future = insert_proposal(
            &store,
            TestProposal {
                id: "prop_01JFW000000000000000000003",
                bridge: &bridge,
                workstream: None,
                target: Some(subject.as_str()),
                state_name: "pending",
                created: "10:26",
                state_at: "10:26",
                why_now: "Future draft",
            },
        );

        // 1. Live ("Now", at = None)
        let live = store
            .open_work_for_event(&bridge, &subject, std::slice::from_ref(&extra_ref), None)
            .unwrap();
        let live_ws: Vec<_> = live.workstreams.iter().map(|w| w.id.clone()).collect();
        assert_eq!(live_ws.len(), 2);
        assert!(live_ws.contains(&ws_open));
        assert!(live_ws.contains(&ws_future));
        assert!(!live_ws.contains(&ws_closed));
        let open_summary = live.workstreams.iter().find(|w| w.id == ws_open).unwrap();
        assert_eq!(open_summary.latest_note.as_deref(), Some("Later note"));

        let live_runs: Vec<_> = live.runs.iter().map(|r| r.id.clone()).collect();
        assert_eq!(live_runs, vec![ses_future.clone(), ses_active.clone()]);

        let live_props: Vec<_> = live.proposals.iter().map(|p| p.id.clone()).collect();
        assert_eq!(live_props, vec![prop_future.clone(), prop_open.clone()]);

        // 2. Historical ("At that time", at = Some(10:10))
        let hist = store
            .open_work_for_event(
                &bridge,
                &subject,
                std::slice::from_ref(&extra_ref),
                Some(ts("10:10")),
            )
            .unwrap();
        let hist_ws: Vec<_> = hist.workstreams.iter().map(|w| w.id.clone()).collect();
        assert_eq!(hist_ws.len(), 2);
        assert!(hist_ws.contains(&ws_open));
        assert!(hist_ws.contains(&ws_closed));
        assert!(!hist_ws.contains(&ws_future));
        let hist_open = hist.workstreams.iter().find(|w| w.id == ws_open).unwrap();
        assert_eq!(hist_open.latest_note.as_deref(), Some("Early note"));

        let hist_runs: Vec<_> = hist.runs.iter().map(|r| r.id.clone()).collect();
        assert_eq!(hist_runs, vec![ses_done_later.clone(), ses_active.clone()]);
        let pb_run = hist.runs.iter().find(|r| r.id == ses_done_later).unwrap();
        assert_eq!(pb_run.playbook.as_deref(), Some("Follow up"));

        let hist_props: Vec<_> = hist.proposals.iter().map(|p| p.id.clone()).collect();
        assert_eq!(
            hist_props,
            vec![prop_decided_later.clone(), prop_open.clone()]
        );
    }
}
