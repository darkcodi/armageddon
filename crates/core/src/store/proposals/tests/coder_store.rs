//! The Coder's jobs (V47): one observed failure, its claim, each phase a crash can leave, and
//! the checkout's retirement. The binding is opaque JSON here: the daemon's tests check the
//! agents' own.
use super::*;
use crate::store::agents::{LedgerCharge, LedgerReservation, MayPropose, SessionRecord};
use crate::store::events::last_change;
use crate::store::{
    AcquireId, CoderClaim, CoderClaimed, CoderDraft, CoderEditor, CoderFix, CoderKey, CoderMade,
    CoderObserved, CoderOutcome, CoderPhase, CoderProposed, CoderPushJob, CoderSettled,
    CoderSnapshot, CoderStep, NewRequest, PushDraft, ResultCheck, SettleDone, TriageWrite,
};
use armageddon_proto::local_api::agents::coder::{
    ApplyCoderProject, CoderProjectChange, GetCoderProjects,
};
use armageddon_proto::local_api::agents::settings::PutAgentSettings;
use armageddon_proto::local_api::agents::{Failure, Held, SessionState};
use armageddon_proto::local_api::proposals::AgentRole;
use armageddon_proto::local_api::proposals::StateName;
use armageddon_proto::local_api::workstreams::Line;
use armageddon_proto::local_api::{CoderMappingId, SessionId, WorkstreamId};
use armageddon_proto::{RequestOutcome, Timestamp};
use rusqlite::params;
use std::time::Duration;

const PROJECT: &str = "gitlab:project:pay/api";
const CHANGE: &str = "gitlab:mr:pay/api!120";
const PIPELINE: &str = "gitlab:pipeline:pay/api#5531";
const ACCOUNT: &str = "user-42";
const WS: &str = "ws_01JFN00000000000000000000A";
const SESSION: &str = "ses_01JFN00000000000000000000A";
const CLAUDE: &str = "0b9c1c66-8f3a-4a52-9d1e-2b7f0f6d1a01";
const HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn declaration() -> Value {
    let mut h = json!(hello_with(
        "gitlab",
        world_kinds("gitlab"),
        &[("project:pay/api", "pay/api")]
    ));
    h["scopes"][0]["kind"] = json!("project");
    h["account"] = json!({"id":ACCOUNT,"name":"Me"});
    h["event_kinds"] = json!(["pipeline.failed", "change.updated"]);
    h["request_kinds"] = json!([{"kind":"object"},{"kind":"change.diff"}]);
    h
}

fn enable(s: &mut Store) -> CoderMappingId {
    let h: Hello = serde_json::from_value(declaration()).unwrap();
    s.set_hello(&bridge("gitlab"), &h, t("11:00")).unwrap();
    let view = s
        .coder_projects(&GetCoderProjects {
            bridge: bridge("gitlab"),
        })
        .unwrap();
    let op = ApplyCoderProject {
        bridge: bridge("gitlab"),
        revision: view.revision,
        change: CoderProjectChange::EnableLocalFixes {
            project: PROJECT.parse().unwrap(),
            account: ACCOUNT.parse().unwrap(),
            directory: "/private/local/api.git".to_owned().try_into().unwrap(),
        },
    };
    s.apply_coder_project(&op, Some([7; 32]), t("11:00"))
        .unwrap()
        .projects[0]
        .id
        .clone()
}

fn disable(s: &mut Store, at: &str) {
    let view = s
        .coder_projects(&GetCoderProjects {
            bridge: bridge("gitlab"),
        })
        .unwrap();
    let p = &view.projects[0];
    let op = ApplyCoderProject {
        bridge: bridge("gitlab"),
        revision: view.revision.clone(),
        change: CoderProjectChange::DisableLocalFixes {
            project: p.project.clone(),
            id: p.id.clone(),
        },
    };
    s.apply_coder_project(&op, None, t(at)).unwrap();
}

fn coder_off(s: &mut Store) {
    let mut settings = s.agent_settings().unwrap();
    for r in &mut settings.roles {
        if r.role == AgentRole::Coder {
            r.at_once = 0;
        }
    }
    s.put_agent_settings(&PutAgentSettings { settings })
        .unwrap();
}

fn coder_on(s: &mut Store) {
    let mut settings = s.agent_settings().unwrap();
    for r in &mut settings.roles {
        if r.role == AgentRole::Coder {
            r.at_once = 1;
        }
    }
    s.put_agent_settings(&PutAgentSettings { settings })
        .unwrap();
}

fn model(s: &Store) -> armageddon_proto::local_api::ids::ModelName {
    s.agent_settings()
        .unwrap()
        .roles
        .into_iter()
        .find(|r| r.role == AgentRole::Coder)
        .unwrap()
        .model
}

fn read(s: &mut Store, at: &str, subject: &str) -> armageddon_proto::RequestId {
    let q = NewRequest {
        id: crate::ids::request_id(t(at)).unwrap(),
        bridge: bridge("gitlab"),
        kind: "object".parse().unwrap(),
        params: serde_json::from_value(json!({"ref":subject})).unwrap(),
        deadline: t("11:30").into(),
    };
    s.new_request(&q, t(at)).unwrap();
    s.request_sent(&q.id, t(at)).unwrap();
    let outcome: RequestOutcome = serde_json::from_value(json!({"request_id":q.id,
        "status":"completed","at":Timestamp::from(t(at)),
        "result":{"ref":subject,"fields":{"head_sha":HEAD}}}))
    .unwrap();
    s.record_outcome(&q.bridge, &outcome, &ResultCheck::Valid, t(at))
        .unwrap();
    q.id
}

struct World {
    s: Store,
    coder: CoderMappingId,
    key: CoderKey,
}

/// A failed pipeline on a coder project, its two reads made, the Coder on.
fn world() -> World {
    let mut s = super::world();
    let coder = enable(&mut s);
    coder_on(&mut s);
    s.connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'Fix !120', 'doing', 0, 0)",
            [WS],
        )
        .unwrap();
    let event = json!({"kind":"pipeline.failed","id":PIPELINE,"subject":PIPELINE,
        "scope":"project:pay/api","occurred_at":Timestamp::from(t("11:01")),"refs":[CHANGE],
        "fields":{"status":"failed","ref":"fix/rounding","sha":HEAD,
            "failed_jobs":["test_proration"]}});
    super::results::push(&mut s, "gitlab", vec![event], t("11:01"));
    let generation = u64::try_from(last_change(s.connection()).unwrap()).unwrap();
    let change_read = read(&mut s, "11:02", CHANGE);
    let pipeline_read = read(&mut s, "11:03", PIPELINE);
    let registration: [u8; 16] = s
        .connection()
        .query_row("SELECT registration FROM coder_projects", [], |r| r.get(0))
        .unwrap();
    s.coder_observed(&CoderObserved {
        generation,
        bridge: bridge("gitlab"),
        registration,
        coder: coder.clone(),
        workstream: WS.parse().unwrap(),
        change: CHANGE.parse().unwrap(),
        pipeline: PIPELINE.parse().unwrap(),
        head: HEAD.parse().unwrap(),
        failed: "test_proration".into(),
        observed_at: t("11:04").into(),
        change_read,
        pipeline_read,
    })
    .unwrap();
    World {
        s,
        coder,
        key: CoderKey {
            bridge: bridge("gitlab"),
            registration,
            pipeline: PIPELINE.parse().unwrap(),
            change: CHANGE.parse().unwrap(),
            generation,
        },
    }
}

fn binding(session: &str) -> String {
    json!({"candidate":{"bridge":"gitlab","pipeline":PIPELINE,"change":CHANGE},
        "setup":{"session":session,"workstream":WS}})
    .to_string()
}

fn record(s: &Store, at: jiff::Timestamp) -> SessionRecord {
    SessionRecord {
        id: SESSION.parse().unwrap(),
        role: AgentRole::Coder,
        workstream: Some(WS.parse().unwrap()),
        thread: None,
        proposes: MayPropose::Any,
        cwd: "coder".into(),
        claude: CLAUDE.into(),
        model: model(s),
        state: SessionState::Queued {
            why: Held::AtOnce,
            since: at.into(),
        },
        started_at: at.into(),
        ended_at: None,
        ran_ms: 0,
        running_since: None,
        cost_micros: None,
        host: "{}".into(),
    }
}

fn claim_at(w: &mut World, key: &CoderKey, at: &str) -> CoderClaimed {
    let r = record(&w.s, t(at));
    w.s.claim_coder(key, &SESSION.parse().unwrap(), CLAUDE, t(at).into(), |f| {
        assert_eq!(f.workstream.as_str(), WS);
        assert_eq!(f.consent.id, w.coder);
        assert_eq!(f.trigger.event.subject.as_str(), PIPELINE);
        assert_eq!(f.change.call.params["ref"], CHANGE);
        assert_eq!(f.pipeline.call.params["ref"], PIPELINE);
        Ok(Some(CoderMade {
            binding: binding(SESSION),
            record: r,
        }))
    })
    .unwrap()
}

fn claimed(w: &mut World) -> CoderClaim {
    let key = w.key.clone();
    let CoderClaimed::New { claim, .. } = claim_at(w, &key, "11:05") else {
        panic!("a new claim")
    };
    claim
}

fn state(s: &Store) -> SessionState {
    s.session_brief(&SESSION.parse().unwrap())
        .unwrap()
        .unwrap()
        .state
}

fn column(s: &Store, sql: &str) -> Option<String> {
    s.connection().query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Claimed, creating and prepared, as the worker leaves them.
fn prepared(w: &mut World) -> CoderClaim {
    let c = claimed(w);
    let at = t("11:06").into();
    assert!(
        w.s.coder_checkpoint(&c, CoderSnapshot::Creating(b"owner".to_vec()), at)
            .unwrap()
    );
    assert!(
        w.s.coder_checkpoint(&c, CoderSnapshot::Prepared(b"receipt".to_vec()), at)
            .unwrap()
    );
    c
}

fn reserve(s: &mut Store, run: &str, most: Option<u64>) {
    s.ledger_reserve(&LedgerReservation {
        run: run.into(),
        role: AgentRole::Coder,
        most,
        at: t("11:07").into(),
        session: Some(CLAUDE.into()),
    })
    .unwrap();
}

fn started(w: &mut World) -> CoderClaim {
    let c = prepared(w);
    reserve(&mut w.s, "run-1", None);
    let (r, _) =
        w.s.begin_coder(&c, "run-1", None, t("11:07").into())
            .unwrap()
            .unwrap();
    assert_eq!((r.run.as_str(), r.role), ("run-1", AgentRole::Coder));
    c
}

fn charge(s: &mut Store) {
    s.ledger_charge(
        "run-1",
        &LedgerCharge {
            usd: 10_000,
            at: t("11:09").into(),
            failed: false,
            session_total: None,
            estimated: false,
        },
    )
    .unwrap();
}

fn finish(w: &mut World, c: &CoderClaim, outcome: CoderOutcome) {
    let result = (outcome == CoderOutcome::Unverified).then(|| r#"{"assessment":"edits"}"#.into());
    let run = (column(&w.s, "SELECT run FROM coder_jobs")).clone();
    w.s.finish_coder(c, run.as_deref(), t("11:10").into(), |_, _| {
        (outcome, result, None)
    })
    .unwrap()
    .unwrap();
}

fn phase(w: &World) -> CoderPhase {
    let kept = w.s.coder_kept(None, 8).unwrap();
    assert_eq!(kept.len(), 1);
    kept[0].phase
}

#[test]
fn a_failure_is_claimed_once_and_its_first_owner_answers_every_later_claim() {
    let mut w = world();
    assert!(w.s.coder_existing(&w.key).unwrap().is_none());
    let c = claimed(&mut w);
    assert_eq!(c.binding, binding(SESSION));
    assert!(w.s.coder_session(&SESSION.parse().unwrap()).unwrap());
    let key = w.key.clone();
    let again = claim_at(&mut w, &key, "11:06");
    assert!(matches!(again, CoderClaimed::Existing(ref o) if *o == c));
    assert_eq!(w.s.coder_existing(&w.key).unwrap(), Some(c.clone()));
    // Another key of the same failure is refused, never its owner.
    let mut other = w.key.clone();
    other.change = "gitlab:mr:pay/api!121".parse().unwrap();
    assert!(matches!(
        claim_at(&mut w, &other, "11:06"),
        CoderClaimed::Refused
    ));
    assert!(w.s.coder_existing(&other).unwrap().is_none());
    assert_eq!(
        state(&w.s),
        SessionState::Queued {
            why: Held::AtOnce,
            since: t("11:05").into()
        }
    );
    assert_eq!(count(&w.s, "coder_jobs"), 1);
}

#[test]
fn a_claim_is_refused_once_the_failure_may_no_longer_be_fixed() {
    type Case = (&'static str, fn(&mut Store));
    let cases: &[Case] = &[
        ("disabled", |s| disable(s, "11:04")),
        ("coder off", |s| {
            let mut settings = s.agent_settings().unwrap();
            for r in &mut settings.roles {
                r.at_once = 0;
            }
            s.put_agent_settings(&PutAgentSettings { settings })
                .unwrap();
        }),
        ("workstream done", |s| {
            s.connection()
                .execute("UPDATE workstreams SET state='done'", [])
                .unwrap();
        }),
        ("selects nothing", |_| {}),
    ];
    for (name, case) in cases {
        let mut w = world();
        case(&mut w.s);
        let r = record(&w.s, t("11:05"));
        let key = w.key.clone();
        let made =
            w.s.claim_coder(
                &key,
                &SESSION.parse().unwrap(),
                CLAUDE,
                t("11:05").into(),
                |_| {
                    Ok((*name != "selects nothing").then(|| CoderMade {
                        binding: binding(SESSION),
                        record: r,
                    }))
                },
            )
            .unwrap();
        assert!(matches!(made, CoderClaimed::Refused), "{name}");
        assert_eq!(count(&w.s, "coder_jobs"), 0, "{name}");
        assert_eq!(count(&w.s, "agent_sessions"), 0, "{name}");
    }
    // The disabled consent became the failure's stale cause.
    let mut w = world();
    disable(&mut w.s, "11:04");
    let key = w.key.clone();
    assert!(matches!(
        claim_at(&mut w, &key, "11:05"),
        CoderClaimed::Refused
    ));
    assert_eq!(
        column(&w.s, "SELECT stale_why FROM coder_intake").as_deref(),
        Some("disabled")
    );
    assert_eq!(count(&w.s, "coder_invalidations"), 0);
}

#[test]
fn a_claim_keeps_only_a_record_and_binding_of_this_session_and_failure() {
    type Change = (&'static str, fn(&mut SessionRecord, &mut String));
    let changes: &[Change] = &[
        ("role", |r, _| r.role = AgentRole::Reviewer),
        ("cwd", |r, _| r.cwd = "/data/checkout".into()),
        ("thread", |r, _| r.thread = Some("t".into())),
        ("workstream", |r, _| r.workstream = None),
        ("claude", |r, _| r.claude = "another".into()),
        ("running", |r, _| r.running_since = Some(r.started_at)),
        ("binding session", |_, b| {
            *b = binding("ses_01JFN00000000000000000000B")
        }),
        ("binding change", |_, b| {
            *b = b.replace(CHANGE, "gitlab:mr:pay/api!121")
        }),
    ];
    for (name, change) in changes {
        let mut w = world();
        let mut r = record(&w.s, t("11:05"));
        let mut b = binding(SESSION);
        change(&mut r, &mut b);
        let key = w.key.clone();
        let made = w.s.claim_coder(
            &key,
            &SESSION.parse().unwrap(),
            CLAUDE,
            t("11:05").into(),
            |_| {
                Ok(Some(CoderMade {
                    binding: b,
                    record: r,
                }))
            },
        );
        assert!(made.is_err(), "{name}");
        assert_eq!(count(&w.s, "coder_jobs"), 0, "{name}");
    }
}

#[test]
fn each_phase_moves_forward_only_for_the_whole_claim() {
    let mut w = world();
    let c = claimed(&mut w);
    let at: Timestamp = t("11:06").into();
    // Prepared before creating, or a different claim, writes nothing.
    assert!(
        !w.s.coder_checkpoint(&c, CoderSnapshot::Prepared(b"r".to_vec()), at)
            .unwrap()
    );
    let mut other = c.clone();
    other.binding = binding(SESSION).replace("ws_", "ws_x");
    assert!(
        w.s.coder_checkpoint(&other, CoderSnapshot::Creating(b"o".to_vec()), at)
            .is_err()
    );
    assert!(w.s.coder_fresh(&c, at).unwrap().is_none());
    assert!(
        w.s.coder_checkpoint(&c, CoderSnapshot::Creating(b"owner".to_vec()), at)
            .unwrap()
    );
    assert!(
        !w.s.coder_checkpoint(&c, CoderSnapshot::Creating(b"o2".to_vec()), at)
            .unwrap()
    );
    assert!(
        w.s.coder_checkpoint(&c, CoderSnapshot::Prepared(b"receipt".to_vec()), at)
            .unwrap()
    );
    let f = w.s.coder_fresh(&c, at).unwrap().unwrap();
    assert_eq!(f.consent.id, w.coder);
    // Begin needs the session's own open Coder reservation at its budget.
    for (run, most, session) in [
        ("other", None, CLAUDE),
        ("run-2", Some(5), CLAUDE),
        ("run-3", None, "someone-else"),
    ] {
        w.s.ledger_reserve(&LedgerReservation {
            run: run.into(),
            role: AgentRole::Coder,
            most,
            at: t("11:07").into(),
            session: Some(session.into()),
        })
        .unwrap();
        let tried = if run == "other" { "missing" } else { run };
        assert!(
            w.s.begin_coder(&c, tried, None, at).unwrap().is_none(),
            "{run}"
        );
    }
    reserve(&mut w.s, "run-1", None);
    assert!(w.s.begin_coder(&c, "run-1", None, at).unwrap().is_some());
    assert!(w.s.begin_coder(&c, "run-1", None, at).unwrap().is_none());
    assert_eq!(state(&w.s), SessionState::Working { doing: None });
    assert_eq!(phase(&w), CoderPhase::Open { started: true });
    // The editor is written once, and only for this run.
    let e = CoderEditor {
        boot: [3; 16],
        pid: 4242,
        started: 99,
    };
    assert!(!w.s.coder_spawned(&c, "run-2", e).unwrap());
    assert!(w.s.coder_spawned(&c, "run-1", e).unwrap());
    assert!(!w.s.coder_spawned(&c, "run-1", e).unwrap());
    assert_eq!(w.s.coder_kept(None, 1).unwrap()[0].editor, Some(e));
}

#[test]
fn an_unverified_fix_needs_its_run_charged_and_keeps_its_result() {
    let mut w = world();
    let c = started(&mut w);
    let r = Some(r#"{"assessment":"edits"}"#.to_owned());
    let early = w.s.finish_coder(
        &c,
        Some("run-1"),
        t("11:10").into(),
        |current, cancelled| {
            assert!(current && !cancelled);
            (CoderOutcome::Unverified, r.clone(), None)
        },
    );
    assert!(early.is_err());
    assert!(
        w.s.finish_coder(&c, None, t("11:10").into(), |_, _| panic!(
            "decided without its run"
        ))
        .is_err()
    );
    charge(&mut w.s);
    finish(&mut w, &c, CoderOutcome::Unverified);
    assert_eq!(
        column(&w.s, "SELECT result FROM coder_jobs").as_deref(),
        Some(r#"{"assessment":"edits"}"#)
    );
    assert_eq!(state(&w.s), SessionState::Done { summary: None });
    assert_eq!(phase(&w), CoderPhase::Finished { uncertain: false });
    // A second finish finds it ended.
    let again =
        w.s.finish_coder(&c, Some("run-1"), t("11:11").into(), |_, _| {
            (CoderOutcome::Failed, None, None)
        });
    assert!(again.unwrap().is_none());
}

#[test]
fn each_end_is_the_sessions_end_in_words_the_person_reads() {
    for (outcome, end) in [
        (
            CoderOutcome::SandboxUnavailable,
            SessionState::Failed {
                why: Failure::Error {
                    text: "The Coder needs Claude Code's sandbox: bubblewrap and socat on Linux."
                        .into(),
                },
                retry: false,
            },
        ),
        (CoderOutcome::Stopped, SessionState::Stopped),
        (
            CoderOutcome::UncertainExit,
            SessionState::Failed {
                why: Failure::Interrupted,
                retry: false,
            },
        ),
    ] {
        let mut w = world();
        let c = started(&mut w);
        finish(&mut w, &c, outcome);
        assert_eq!(state(&w.s), end, "{outcome:?}");
        assert_eq!(
            phase(&w),
            CoderPhase::Finished {
                uncertain: outcome.uncertain()
            }
        );
    }
}

#[test]
fn a_cancel_or_a_stale_failure_is_what_finish_decides_from() {
    let mut w = world();
    let c = prepared(&mut w);
    w.s.cancel_coder(&c).unwrap();
    w.s.cancel_coder(&c).unwrap();
    assert!(w.s.coder_fresh(&c, t("11:07").into()).unwrap().is_none());
    reserve(&mut w.s, "run-1", None);
    assert!(
        w.s.begin_coder(&c, "run-1", None, t("11:07").into())
            .unwrap()
            .is_none()
    );
    w.s.finish_coder(&c, None, t("11:08").into(), |current, cancelled| {
        assert!(current && cancelled);
        (CoderOutcome::Stopped, None, None)
    })
    .unwrap()
    .unwrap();

    let mut w = world();
    let c = started(&mut w);
    disable(&mut w.s, "11:08");
    assert!(w.s.coder_fresh(&c, t("11:09").into()).unwrap().is_none());
    w.s.finish_coder(
        &c,
        Some("run-1"),
        t("11:10").into(),
        |current, cancelled| {
            assert!(!current && !cancelled);
            (CoderOutcome::Stale, None, None)
        },
    )
    .unwrap()
    .unwrap();
    // A cancel after the end changes nothing.
    w.s.cancel_coder(&c).unwrap();
    assert_eq!(
        column(&w.s, "SELECT cast(cancelled AS TEXT) FROM coder_jobs").as_deref(),
        Some("0")
    );
}

#[test]
fn a_restart_finds_each_phase_a_crash_can_leave() {
    // Claimed, creating and prepared never began: interrupted.
    for step in 0..3 {
        let mut w = world();
        let c = claimed(&mut w);
        let at: Timestamp = t("11:06").into();
        if step > 0 {
            w.s.coder_checkpoint(&c, CoderSnapshot::Creating(b"owner".to_vec()), at)
                .unwrap();
        }
        if step > 1 {
            w.s.coder_checkpoint(&c, CoderSnapshot::Prepared(b"receipt".to_vec()), at)
                .unwrap();
        }
        let kept = w.s.coder_kept(None, 8).unwrap();
        assert_eq!(kept[0].phase, CoderPhase::Open { started: false }, "{step}");
        assert_eq!(
            kept[0].snapshot,
            match step {
                0 => None,
                1 => Some(CoderSnapshot::Creating(b"owner".to_vec())),
                _ => Some(CoderSnapshot::Prepared(b"receipt".to_vec())),
            }
        );
        assert!(w.s.settle_coder(&c, None, at).unwrap().is_none(), "{step}");
        assert!(w.s.interrupt_coder(&c, at).unwrap().is_some(), "{step}");
        assert!(w.s.interrupt_coder(&c, at).unwrap().is_none(), "{step}");
        assert_eq!(
            column(&w.s, "SELECT outcome FROM coder_jobs").as_deref(),
            Some("interrupted")
        );
        assert_eq!(phase(&w), CoderPhase::Finished { uncertain: false });
    }
    // Started: never interrupted, settled once its editor is proven gone.
    let mut w = world();
    let c = started(&mut w);
    let at: Timestamp = t("11:08").into();
    assert!(w.s.interrupt_coder(&c, at).unwrap().is_none());
    assert!(w.s.settle_coder(&c, Some("run-2"), at).unwrap().is_none());
    assert!(matches!(
        w.s.settle_coder(&c, Some("run-1"), at).unwrap(),
        Some(Some(_))
    ));
    assert_eq!(
        column(&w.s, "SELECT outcome FROM coder_jobs").as_deref(),
        Some("interrupted")
    );
    assert!(w.s.settle_coder(&c, Some("run-1"), at).unwrap().is_none());
    // Finished uncertain: settled, its outcome kept, then certain.
    let mut w = world();
    let c = started(&mut w);
    finish(&mut w, &c, CoderOutcome::UncertainExit);
    assert_eq!(phase(&w), CoderPhase::Finished { uncertain: true });
    assert!(!w.s.retire_coder(&c, t("23:59"), Duration::ZERO).unwrap().0);
    assert!(matches!(
        w.s.settle_coder(&c, Some("run-1"), at).unwrap(),
        Some(None)
    ));
    assert_eq!(phase(&w), CoderPhase::Finished { uncertain: false });
    assert_eq!(
        column(&w.s, "SELECT outcome FROM coder_jobs").as_deref(),
        Some("uncertain_exit")
    );
    assert!(w.s.settle_coder(&c, Some("run-1"), at).unwrap().is_none());
}

#[test]
fn a_restart_leaves_a_coders_run_and_session_to_the_coder() {
    let mut w = world();
    started(&mut w);
    assert_eq!(w.s.interrupt_runs().unwrap().runs, 0);
    assert!(w.s.open_agent_sessions().unwrap().is_empty());
    assert!(w.s.run_of(&format!("{SESSION}/run-1")).unwrap().is_none());
}

#[test]
fn kept_pages_by_session_and_drops_what_was_cleaned() {
    let mut w = world();
    let c = started(&mut w);
    assert_eq!(w.s.coder_kept(Some(&c.session), 8).unwrap(), vec![]);
    assert_eq!(w.s.coder_kept(None, 0).unwrap(), vec![]);
    let kept = &w.s.coder_kept(None, 8).unwrap()[0];
    assert_eq!(
        (&kept.claim, kept.run.as_deref(), kept.commit),
        (&c, Some("run-1"), false)
    );
    finish(&mut w, &c, CoderOutcome::Failed);
    assert!(w.s.coder_cleaned(&c).is_err());
    assert!(w.s.retire_coder(&c, t("11:11"), Duration::ZERO).unwrap().0);
    assert_eq!(phase(&w), CoderPhase::Cleanup);
    w.s.coder_cleaned(&c).unwrap();
    w.s.coder_cleaned(&c).unwrap();
    assert!(w.s.coder_kept(None, 8).unwrap().is_empty());
    assert!(w.s.retire_coder(&c, t("11:12"), Duration::ZERO).unwrap().0);
}

/// A push's task and its read find the job by its session, before and after its checkout
/// is cleaned, and nothing for another session.
#[test]
fn a_push_finds_its_job_by_session_even_once_cleaned() {
    let mut w = world();
    let c = started(&mut w);
    let other: SessionId = "ses_01JFN00000000000000000000Z".parse().unwrap();
    assert_eq!(w.s.coder_push_job(&other).unwrap(), None);
    let open = w.s.coder_push_job(&c.session).unwrap().unwrap();
    let kept = w.s.coder_kept(None, 8).unwrap().remove(0);
    let Some(CoderSnapshot::Prepared(receipt)) = kept.snapshot else {
        panic!("a started job has its receipt");
    };
    assert_eq!(
        open,
        CoderPushJob {
            claim: c.clone(),
            receipt: Some(receipt),
            directory: kept.directory,
            cleaned: false,
        }
    );
    assert!(open.directory.is_some());
    finish(&mut w, &c, CoderOutcome::Failed);
    assert!(w.s.retire_coder(&c, t("11:11"), Duration::ZERO).unwrap().0);
    w.s.coder_cleaned(&c).unwrap();
    assert!(w.s.coder_kept(None, 8).unwrap().is_empty());
    let cleaned = w.s.coder_push_job(&c.session).unwrap().unwrap();
    assert_eq!(
        cleaned,
        CoderPushJob {
            cleaned: true,
            ..open
        }
    );
}

/// The push of the job's own fix.
fn parts() -> CoderDraft {
    CoderDraft {
        payload: serde_json::from_value(json!({
            "remote": "ssh://git@gitlab.example/pay/api.git", "branch": "fix/rounding",
            "new": "b".repeat(40), "project": PROJECT, "change": CHANGE, "base": HEAD,
            "author": {"name": "Ana", "email": "ana@example.dev"},
            "committer": {"name": "Ana", "email": "ana@example.dev"},
            "message": "Fix test_proration for !120\n"}))
        .unwrap(),
        push: serde_json::from_value(json!({"files": [{"path": "src/proration.rs",
            "status": "modified", "old_mode": "regular", "new_mode": "regular",
            "hunks": [{"lines": [{"old": 42, "text": "a"}, {"new": 42, "text": "b"}]}]}]}))
        .unwrap(),
        packet: serde_json::from_value(json!({"why_now": "The fix for !120's failed pipeline.",
            "provenance": {"by": "agent", "role": "coder", "session": SESSION},
            "prepared_at": "2026-12-15T11:10:00Z"}))
        .unwrap(),
        pipeline: PIPELINE.parse().unwrap(),
        evidence_at: t("11:03").into(),
    }
}

fn try_propose(w: &mut World) -> Result<ProposalId, CallError> {
    let d = parts();
    let draft = PushDraft {
        bridge: bridge("gitlab"),
        coder: w.coder.clone(),
        session: SessionId::try_from(SESSION).unwrap(),
        workstream: WorkstreamId::try_from(WS).unwrap(),
        payload: d.payload,
        push: d.push,
        packet: d.packet,
        pipeline: d.pipeline,
        evidence_at: d.evidence_at,
    };
    w.s.propose_push(&draft, t("11:10")).map(|(id, _)| id)
}

fn propose(w: &mut World) -> ProposalId {
    try_propose(w).unwrap()
}

#[test]
fn a_pending_push_keeps_its_checkout_until_retain_and_then_goes_stale_with_it() {
    let mut w = world();
    let c = started(&mut w);
    charge(&mut w.s);
    finish(&mut w, &c, CoderOutcome::Unverified);
    let push = propose(&mut w);
    assert!(w.s.coder_kept(None, 1).unwrap()[0].commit);
    let day = Duration::from_secs(86_400);
    let (retired, out) = w.s.retire_coder(&c, t("11:12"), day).unwrap();
    assert!(!retired && out.stale.is_empty());
    assert_eq!(get(&w.s, &push).brief.state.name(), StateName::Pending);
    let (retired, out) =
        w.s.retire_coder(&c, t("11:12"), Duration::from_secs(60))
            .unwrap();
    assert!(retired);
    assert_eq!(out.stale, std::slice::from_ref(&push));
    assert_eq!(get(&w.s, &push).brief.state.name(), StateName::Stale);
    assert_eq!(phase(&w), CoderPhase::Cleanup);
}

#[test]
fn only_a_finished_unverified_fix_can_be_pushed() {
    let mut w = world();
    let c = started(&mut w);
    let words = "Only a finished local fix can be pushed.";
    assert_eq!(refused(try_propose(&mut w)).message, words);
    finish(&mut w, &c, CoderOutcome::Failed);
    assert_eq!(refused(try_propose(&mut w)).message, words);
    assert_eq!(count(&w.s, "pushes"), 0);
}

#[test]
fn a_queued_or_working_coder_is_its_workstreams_line_until_it_ends() {
    let mut w = world();
    let ws: WorkstreamId = WS.parse().unwrap();
    let line =
        |s: &Store| crate::store::proposals::workstreams::line::line(s.connection(), &ws).unwrap();
    assert_eq!(line(&w.s), None);
    let fixing = Some(Line::Fixing {
        role: AgentRole::Coder,
        failed: "test_proration".into(),
    });
    let c = claimed(&mut w);
    assert_eq!(line(&w.s), fixing);
    reserve(&mut w.s, "run-1", None);
    let at: Timestamp = t("11:06").into();
    w.s.coder_checkpoint(&c, CoderSnapshot::Creating(b"o".to_vec()), at)
        .unwrap();
    w.s.coder_checkpoint(&c, CoderSnapshot::Prepared(b"r".to_vec()), at)
        .unwrap();
    w.s.begin_coder(&c, "run-1", None, at).unwrap().unwrap();
    assert_eq!(line(&w.s), fixing);
    finish(&mut w, &c, CoderOutcome::Failed);
    assert_eq!(line(&w.s), None);
}

/// A finished Unverified job, its result naming its fix as the daemon would.
fn unverified(w: &mut World) -> CoderClaim {
    let c = started(w);
    charge(&mut w.s);
    finish(w, &c, CoderOutcome::Unverified);
    c
}

/// [`parts`], changed by `change`.
fn with(change: impl FnOnce(&mut CoderDraft)) -> CoderDraft {
    let mut d = parts();
    change(&mut d);
    d
}

fn draft_of(w: &mut World, c: &CoderClaim, d: &CoderDraft, fix: CoderFix) -> CoderProposed {
    let (proposed, _) =
        w.s.propose_coder_push(
            c,
            d,
            |result| {
                assert_eq!(result, r#"{"assessment":"edits"}"#);
                fix
            },
            t("11:11"),
        )
        .unwrap();
    proposed
}

#[test]
fn a_ready_fix_is_proposed_once_and_the_same_card_answers_again() {
    let mut w = world();
    let c = unverified(&mut w);
    assert!(!w.s.coder_kept(None, 1).unwrap()[0].drafted);
    let CoderProposed::Card(card) = draft_of(&mut w, &c, &parts(), CoderFix::Ready) else {
        panic!("a card")
    };
    assert_eq!(
        column(&w.s, "SELECT draft FROM coder_jobs").as_deref(),
        Some(card.as_str())
    );
    // Again, even with another draft and the fix no longer ready: the same card, nothing new.
    assert_eq!(
        draft_of(
            &mut w,
            &c,
            &with(|d| d.payload.message = "Other\n".into()),
            CoderFix::Unready
        ),
        CoderProposed::Card(card)
    );
    assert_eq!(count(&w.s, "pushes"), 1);
    let kept = &w.s.coder_kept(None, 1).unwrap()[0];
    assert!(kept.drafted && kept.commit);
    assert_eq!(kept.directory.as_deref(), Some("/private/local/api.git"));
}

#[test]
fn a_refused_push_is_kept_with_its_words_and_is_final() {
    let mut w = world();
    let c = unverified(&mut w);
    // propose_push itself refuses it.
    let empty = with(|d| d.payload.message = String::new());
    let CoderProposed::Refused(words) = draft_of(&mut w, &c, &empty, CoderFix::Ready) else {
        panic!("a refusal")
    };
    assert!(words.contains("message"), "{words}");
    assert_eq!(
        column(&w.s, "SELECT draft_refused FROM coder_jobs"),
        Some(words.clone())
    );
    assert_eq!(count(&w.s, "proposals WHERE kind='git.push'"), 0);
    // A good draft later gets the same refusal: nothing is proposed.
    assert_eq!(
        draft_of(&mut w, &c, &parts(), CoderFix::Ready),
        CoderProposed::Refused(words)
    );
    assert_eq!(count(&w.s, "pushes"), 0);
    assert!(w.s.coder_kept(None, 1).unwrap()[0].drafted);
}

#[test]
fn only_a_finished_current_unverified_job_with_a_ready_fix_is_drafted() {
    // Started, not finished.
    let mut w = world();
    let c = started(&mut w);
    assert_eq!(
        draft_of(&mut w, &c, &parts(), CoderFix::Ready),
        CoderProposed::Gone
    );
    // Finished otherwise.
    finish(&mut w, &c, CoderOutcome::Failed);
    assert_eq!(
        draft_of(&mut w, &c, &parts(), CoderFix::Ready),
        CoderProposed::Gone
    );
    // Unverified, but its fix isn't ready.
    let mut w = world();
    let c = unverified(&mut w);
    assert_eq!(
        draft_of(&mut w, &c, &parts(), CoderFix::Unready),
        CoderProposed::Gone
    );
    // Unverified, ready, but its failure went stale.
    disable(&mut w.s, "11:10");
    assert_eq!(
        draft_of(&mut w, &c, &parts(), CoderFix::Ready),
        CoderProposed::Gone
    );
    // Retired: the checkout is going.
    let mut w = world();
    let c = unverified(&mut w);
    assert!(w.s.retire_coder(&c, t("11:11"), Duration::ZERO).unwrap().0);
    assert_eq!(
        draft_of(&mut w, &c, &parts(), CoderFix::Ready),
        CoderProposed::Gone
    );
    assert_eq!(count(&w.s, "pushes"), 0);
    assert_eq!(column(&w.s, "SELECT draft_refused FROM coder_jobs"), None);
}

/// A draft for another failure than the job's, or not the fix it recorded, is refused for
/// good, in words, and no card is made.
#[test]
fn a_draft_that_isnt_the_jobs_own_fix_is_refused_for_good() {
    let mismatch = "The fix's push doesn't match its merge request.";
    let differs = "The push isn't the fix this job made.";
    type Case = (&'static str, fn(&mut CoderDraft), CoderFix, &'static str);
    let cases: [Case; 5] = [
        (
            "project",
            |d| d.payload.project = "gitlab:project:pay/web".parse().unwrap(),
            CoderFix::Ready,
            mismatch,
        ),
        (
            "change",
            |d| d.payload.change = "gitlab:mr:pay/api!121".parse().unwrap(),
            CoderFix::Ready,
            mismatch,
        ),
        (
            "pipeline",
            |d| d.pipeline = "gitlab:pipeline:pay/api#5532".parse().unwrap(),
            CoderFix::Ready,
            mismatch,
        ),
        (
            "base",
            |d| d.payload.base = "c".repeat(40).parse().unwrap(),
            CoderFix::Ready,
            mismatch,
        ),
        ("fix", |_| {}, CoderFix::Differs, differs),
    ];
    for (name, change, fix, words) in cases {
        let mut w = world();
        let c = unverified(&mut w);
        let d = with(change);
        assert_eq!(
            draft_of(&mut w, &c, &d, fix),
            CoderProposed::Refused(words.into()),
            "{name}"
        );
        assert_eq!(
            column(&w.s, "SELECT draft_refused FROM coder_jobs").as_deref(),
            Some(words),
            "{name}"
        );
        // Final: the job's own fix later gets the same answer.
        assert_eq!(
            draft_of(&mut w, &c, &parts(), CoderFix::Ready),
            CoderProposed::Refused(words.into()),
            "{name}"
        );
        assert_eq!(count(&w.s, "pushes"), 0, "{name}");
    }
}

/// The notes on the job's workstream: (text, author), oldest first.
fn notes(s: &Store) -> Vec<(String, String)> {
    s.connection()
        .prepare("SELECT text,author FROM notes WHERE workstream_id=?1 ORDER BY rowid")
        .unwrap()
        .query_map([WS], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn by_the_coder(text: &str) -> (String, String) {
    (text.into(), r#"{"by":"agent","role":"coder"}"#.into())
}

/// Finishes the job as `outcome`, with `why` no push will come of it.
fn finish_why(w: &mut World, c: &CoderClaim, outcome: CoderOutcome, why: &str) {
    let result = (outcome == CoderOutcome::Unverified).then(|| r#"{"assessment":"edits"}"#.into());
    let run = column(&w.s, "SELECT run FROM coder_jobs");
    w.s.finish_coder(c, run.as_deref(), t("11:10").into(), |_, _| {
        (outcome, result, Some(why.into()))
    })
    .unwrap()
    .unwrap();
}

#[test]
fn an_unverified_finish_with_no_push_leaves_the_coders_one_note() {
    let mut w = world();
    let c = started(&mut w);
    charge(&mut w.s);
    finish_why(
        &mut w,
        &c,
        CoderOutcome::Unverified,
        "Your git config has no user.name.",
    );
    let note = by_the_coder("No push was proposed. Your git config has no user.name.");
    assert_eq!(notes(&w.s), vec![note.clone()]);
    // The finish is once: a second one writes nothing.
    let run = column(&w.s, "SELECT run FROM coder_jobs");
    let again =
        w.s.finish_coder(&c, run.as_deref(), t("11:12").into(), |_, _| {
            (
                CoderOutcome::Unverified,
                Some("{}".into()),
                Some("Again.".into()),
            )
        });
    assert!(again.unwrap().is_none());
    assert_eq!(notes(&w.s), vec![note]);
    // Any other end has its own words: no note, even when a why came with it.
    for outcome in [
        CoderOutcome::Stale,
        CoderOutcome::Stopped,
        CoderOutcome::Failed,
    ] {
        let mut w = world();
        let c = started(&mut w);
        finish_why(&mut w, &c, outcome, "Your git config has no user.name.");
        assert_eq!(notes(&w.s), vec![], "{outcome:?}");
    }
}

#[test]
fn a_refused_push_leaves_the_coders_one_note_with_its_words() {
    let mut w = world();
    let c = unverified(&mut w);
    let differs = "The push isn't the fix this job made.";
    assert_eq!(
        draft_of(&mut w, &c, &parts(), CoderFix::Differs),
        CoderProposed::Refused(differs.into())
    );
    let note = by_the_coder("No push was proposed. The push isn't the fix this job made.");
    assert_eq!(notes(&w.s), vec![note.clone()]);
    assert_eq!(
        draft_of(&mut w, &c, &parts(), CoderFix::Ready),
        CoderProposed::Refused(differs.into())
    );
    assert_eq!(notes(&w.s), vec![note]);
    // A card leaves none.
    let mut w = world();
    let c = unverified(&mut w);
    assert!(matches!(
        draft_of(&mut w, &c, &parts(), CoderFix::Ready),
        CoderProposed::Card(_)
    ));
    assert_eq!(notes(&w.s), vec![]);
}

#[test]
fn a_draft_agents_cant_make_is_refused_for_good_with_the_coders_note() {
    let why = "The fix's commit couldn't be read back to show its push.";
    let mut w = world();
    let c = unverified(&mut w);
    let updated = |s: &Store| -> i64 {
        s.connection()
            .query_row(
                "SELECT updated_at FROM workstreams WHERE id=?1",
                [WS],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert!(updated(&w.s) < t("11:11").as_nanosecond() as i64);
    assert_eq!(
        w.s.refuse_coder_draft(&c, why, t("11:11")).unwrap(),
        CoderProposed::Refused(why.into())
    );
    // The note moves its workstream up, as any note does.
    assert_eq!(updated(&w.s), t("11:11").as_nanosecond() as i64);
    assert_eq!(
        column(&w.s, "SELECT draft_refused FROM coder_jobs").as_deref(),
        Some(why)
    );
    assert!(w.s.coder_kept(None, 1).unwrap()[0].drafted);
    let note = by_the_coder(&format!("No push was proposed. {why}"));
    assert_eq!(notes(&w.s), vec![note.clone()]);
    // Final: another refusal or a good draft gets the same answer, and nothing more.
    assert_eq!(
        w.s.refuse_coder_draft(&c, "Other words.", t("11:12"))
            .unwrap(),
        CoderProposed::Refused(why.into())
    );
    assert_eq!(
        draft_of(&mut w, &c, &parts(), CoderFix::Ready),
        CoderProposed::Refused(why.into())
    );
    assert_eq!(count(&w.s, "pushes"), 0);
    assert_eq!(notes(&w.s), vec![note]);
    // A card stands: nothing is refused or noted.
    let mut w = world();
    let c = unverified(&mut w);
    let CoderProposed::Card(card) = draft_of(&mut w, &c, &parts(), CoderFix::Ready) else {
        panic!("a card")
    };
    assert_eq!(
        w.s.refuse_coder_draft(&c, why, t("11:12")).unwrap(),
        CoderProposed::Card(card)
    );
    assert_eq!(column(&w.s, "SELECT draft_refused FROM coder_jobs"), None);
    assert_eq!(notes(&w.s), vec![]);
    // Unfinished, finished otherwise, or stale: Gone, nothing written.
    let mut w = world();
    let c = started(&mut w);
    assert_eq!(
        w.s.refuse_coder_draft(&c, why, t("11:11")).unwrap(),
        CoderProposed::Gone
    );
    finish(&mut w, &c, CoderOutcome::Failed);
    assert_eq!(
        w.s.refuse_coder_draft(&c, why, t("11:11")).unwrap(),
        CoderProposed::Gone
    );
    let mut w = world();
    let c = unverified(&mut w);
    disable(&mut w.s, "11:10");
    assert_eq!(
        w.s.refuse_coder_draft(&c, why, t("11:11")).unwrap(),
        CoderProposed::Gone
    );
    assert_eq!(column(&w.s, "SELECT draft_refused FROM coder_jobs"), None);
    assert_eq!(notes(&w.s), vec![]);
    // No words: refused as a conflict, nothing written.
    let mut w = world();
    let c = unverified(&mut w);
    assert!(w.s.refuse_coder_draft(&c, "  ", t("11:11")).is_err());
    assert_eq!(column(&w.s, "SELECT draft_refused FROM coder_jobs"), None);
}

/// `w`'s failure's stale cause after `events` arrive at 11:10.
fn after(events: Vec<Value>) -> Option<String> {
    let mut w = world();
    super::results::push(&mut w.s, "gitlab", events, t("11:10"));
    column(&w.s, "SELECT stale_why FROM coder_intake")
}

fn pipeline(id: &str, kind: &str, at: &str, mr: &str) -> Value {
    json!({"kind":kind,"id":id,"subject":id,"scope":"project:pay/api",
        "occurred_at":Timestamp::from(t(at)),"refs":[mr],
        "fields":{"status":"failed","ref":"fix/rounding","sha":HEAD,
            "failed_jobs":["test_proration"]}})
}

fn change(kind: &str, at: &str, mr: &str, state: &str) -> Value {
    json!({"kind":kind,"id":format!("{mr}:{kind}:{at}"),"subject":mr,"scope":"project:pay/api",
        "occurred_at":Timestamp::from(t(at)),"fields":{"state":state}})
}

#[test]
fn a_later_pipeline_of_its_mr_stales_a_failure_with_no_job() {
    const NEXT: &str = "gitlab:pipeline:pay/api#5532";
    const OTHER: &str = "gitlab:mr:pay/api!121";
    let mut revised = pipeline(PIPELINE, "pipeline.failed", "11:01", CHANGE);
    revised["title"] = json!("Pipeline #5531 failed again");
    for (name, event, why) in [
        (
            "a later run",
            pipeline(NEXT, "pipeline.succeeded", "11:09", CHANGE),
            Some("pipeline"),
        ),
        (
            "a later failure",
            pipeline(NEXT, "pipeline.failed", "11:09", CHANGE),
            Some("pipeline"),
        ),
        (
            "another at the same instant",
            pipeline(NEXT, "pipeline.succeeded", "11:01", CHANGE),
            Some("pipeline"),
        ),
        ("its trigger revised", revised, Some("pipeline")),
        (
            "its trigger again",
            pipeline(PIPELINE, "pipeline.failed", "11:01", CHANGE),
            None,
        ),
        (
            "an older run arriving late",
            pipeline(NEXT, "pipeline.succeeded", "11:00", CHANGE),
            None,
        ),
        (
            "another MR's",
            pipeline(NEXT, "pipeline.succeeded", "11:09", OTHER),
            None,
        ),
    ] {
        assert_eq!(after(vec![event]).as_deref(), why, "{name}");
    }
}

#[test]
fn its_mr_closed_or_merged_stales_a_failure_with_no_job() {
    const OTHER: &str = "gitlab:mr:pay/api!121";
    for (name, event, why) in [
        (
            "merged",
            change("change.merged", "11:09", CHANGE, "merged"),
            Some("merged"),
        ),
        (
            "closed",
            change("change.closed", "11:09", CHANGE, "closed"),
            Some("closed"),
        ),
        (
            "updated to merged",
            change("change.updated", "11:09", CHANGE, "merged"),
            Some("merged"),
        ),
        (
            "at the trigger's instant",
            change("change.closed", "11:01", CHANGE, "closed"),
            Some("closed"),
        ),
        (
            "still open",
            change("change.updated", "11:09", CHANGE, "opened"),
            None,
        ),
        (
            "closed before the failure",
            change("change.closed", "11:00", CHANGE, "closed"),
            None,
        ),
        (
            "another MR",
            change("change.merged", "11:09", OTHER, "merged"),
            None,
        ),
    ] {
        assert_eq!(after(vec![event]).as_deref(), why, "{name}");
    }
}

#[test]
fn only_a_job_not_yet_started_lets_its_failure_go_stale() {
    let merged = || change("change.merged", "11:09", CHANGE, "merged");
    type Phase = fn(&mut World) -> CoderClaim;
    for (name, phase, why) in [
        ("claimed", claimed as Phase, Some("merged")),
        ("prepared", prepared, Some("merged")),
        ("started", started, None),
        ("unverified", unverified, None),
    ] {
        let mut w = world();
        phase(&mut w);
        super::results::push(&mut w.s, "gitlab", vec![merged()], t("11:10"));
        assert_eq!(
            column(&w.s, "SELECT stale_why FROM coder_intake").as_deref(),
            why,
            "{name}"
        );
    }
}

#[test]
fn the_coder_is_offered_each_open_failure_with_no_job_oldest_first() {
    let mut w = world();
    let key = w.key.clone();
    assert_eq!(w.s.coder_unoffered(0, 10).unwrap(), vec![key.clone()]);
    assert_eq!(
        w.s.coder_unoffered(key.generation - 1, 1).unwrap(),
        vec![key.clone()]
    );
    assert!(w.s.coder_unoffered(key.generation, 10).unwrap().is_empty());
    assert!(w.s.coder_unoffered(0, 0).unwrap().is_empty());
    claimed(&mut w);
    assert!(w.s.coder_unoffered(0, 10).unwrap().is_empty());

    type Case = (&'static str, fn(&mut Store));
    let cases: &[Case] = &[
        ("coder off", |s| {
            let mut settings = s.agent_settings().unwrap();
            for r in &mut settings.roles {
                r.at_once = 0;
            }
            s.put_agent_settings(&PutAgentSettings { settings })
                .unwrap();
        }),
        // Its consent went: the writer that stales it is the next claim's.
        ("disabled", |s| disable(s, "11:04")),
        ("merged", |s| {
            super::results::push(
                s,
                "gitlab",
                vec![change("change.merged", "11:09", CHANGE, "merged")],
                t("11:10"),
            );
        }),
    ];
    for (name, case) in cases {
        let mut w = world();
        case(&mut w.s);
        assert!(w.s.coder_unoffered(0, 10).unwrap().is_empty(), "{name}");
    }
}

// ==== The Coder's acquisition (M8d-coder-acquire) ====

/// A world whose Coder may acquire: the project, the Coder, the intake and its cursor on.
fn coded() -> Store {
    let mut s = super::world();
    enable(&mut s);
    coder_on(&mut s);
    s.enable_coder_intake();
    s.begin_intake().unwrap();
    s
}

/// The trigger, a failed pipeline on `mr` at `at`: its generation.
fn stamped(s: &mut Store, at: &str, mr: &str) -> u64 {
    let event = json!({"kind":"pipeline.failed","id":PIPELINE,"subject":PIPELINE,
        "scope":"project:pay/api","occurred_at":Timestamp::from(t(at)),"refs":[mr],
        "fields":{"status":"failed","ref":"fix/rounding","sha":HEAD,
            "failed_jobs":["test_proration"]}});
    super::results::push(s, "gitlab", vec![event], t(at));
    u64::try_from(last_change(s.connection()).unwrap()).unwrap()
}

/// One acquisition's stage and why.
fn acquired(s: &Store, generation: u64) -> (String, Option<String>) {
    s.connection()
        .query_row(
            "SELECT stage,why FROM coder_acquire WHERE seq=?1",
            [i64::try_from(generation).unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

fn id(generation: u64) -> AcquireId {
    AcquireId(i64::try_from(generation).unwrap())
}

/// The batch's triage: its cursor commit.
fn commit(s: &mut Store) -> bool {
    let w = TriageWrite {
        at: t("11:33").into(),
        through: last_change(s.connection()).unwrap(),
        events: Vec::new(),
        record: "opaque".into(),
        decisions: Vec::new(),
    };
    s.record_triage_with_work(&w, |_| false).unwrap().coders
}

/// One read of `subject`, as its delivery answers it.
fn answered(s: &mut Store, at: &str, subject: &str, request: &armageddon_proto::RequestId) {
    s.request_sent(request, t(at)).unwrap();
    let outcome: RequestOutcome = serde_json::from_value(
        json!({"request_id":request,"status":"completed","at":Timestamp::from(t(at)),
            "result":{"ref":subject,"fields":{"head_sha":HEAD}}}),
    )
    .unwrap();
    s.record_outcome(&bridge("gitlab"), &outcome, &ResultCheck::Valid, t(at))
        .unwrap();
}

/// The acquisition of a failure on `mr`: promoted, its two reads answered, ready to settle.
fn readied(s: &mut Store, mr: &str) -> u64 {
    let g = stamped(s, "11:01", mr);
    assert!(commit(s), "the cursor promotes the acquisition");
    for (n, subject) in [1, 2].into_iter().zip([mr, PIPELINE]) {
        let at = format!("11:4{n}");
        let CoderStep::Dispatch(request) = s.advance_coder(id(g), t(&at), t("12:00"), 4).unwrap()
        else {
            panic!("read {n} was not dispatched");
        };
        assert_eq!(request.bridge, bridge("gitlab"));
        assert_eq!(request.kind.as_str(), "object");
        assert_eq!(json!(request.params), json!({"ref":subject}));
        answered(s, &at, subject, &request.id);
    }
    assert_eq!(acquired(s, g).0, "work");
    assert!(matches!(
        s.advance_coder(id(g), t("11:50"), t("12:00"), 4).unwrap(),
        CoderStep::Ready
    ));
    assert_eq!(acquired(s, g).0, "ready");
    g
}

#[test]
fn the_stamp_takes_one_fresh_single_mr_failure_and_nothing_else() {
    let edited = json!({"edited_at":Timestamp::from(t("11:01"))});
    let other = json!("gitlab:mr:pay/api!121");
    for (name, event, rows) in [
        ("fresh", json!({}), 1),
        (
            "history",
            json!({"occurred_at":Timestamp::from(t("10:59"))}),
            0,
        ),
        ("edited", edited, 0),
        ("two merge requests", json!({"refs":[CHANGE, other]}), 0),
        (
            "a scope with no project",
            json!({"scope":"project:pay/web"}),
            0,
        ),
        ("no failure", json!({"kind":"pipeline.succeeded"}), 0),
    ] {
        let mut s = coded();
        let at = event
            .get("occurred_at")
            .cloned()
            .unwrap_or(json!(Timestamp::from(t("11:01"))));
        let mut trigger = json!({"kind":"pipeline.failed","id":PIPELINE,"subject":PIPELINE,
            "scope":"project:pay/api","occurred_at":at,"refs":[CHANGE],
            "fields":{"status":"failed","ref":"fix/rounding","sha":HEAD,
                "failed_jobs":["test_proration"]}});
        for (key, value) in event.as_object().unwrap() {
            trigger[key.as_str()] = value.clone();
        }
        super::results::push(&mut s, "gitlab", vec![trigger], t("11:05"));
        assert_eq!(count(&s, "coder_acquire"), rows, "{name}");
        if rows == 1 {
            let row: (String, String, String) = s
                .connection()
                .query_row("SELECT stage,change,pipeline FROM coder_acquire", [], |r| {
                    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
                })
                .unwrap();
            assert_eq!(row, ("intake".into(), CHANGE.into(), PIPELINE.into()));
        }
    }
    // The Coder off, or the cursor or the worker absent: no acquisition at all.
    for (name, on, intake, cursor) in [
        ("the Coder off", false, true, true),
        ("the worker absent", true, false, true),
        ("no cursor", true, true, false),
    ] {
        let mut s = super::world();
        enable(&mut s);
        if on {
            coder_on(&mut s);
        } else {
            coder_off(&mut s);
        }
        if intake {
            s.enable_coder_intake();
        }
        if cursor {
            s.begin_intake().unwrap();
        }
        super::results::push(
            &mut s,
            "gitlab",
            vec![
                json!({"kind":"pipeline.failed","id":PIPELINE,"subject":PIPELINE,
                "scope":"project:pay/api","occurred_at":Timestamp::from(t("11:01")),
                "refs":[CHANGE],
                "fields":{"status":"failed","failed_jobs":["test_proration"]}}),
            ],
            t("11:05"),
        );
        assert_eq!(count(&s, "coder_acquire"), 0, "{name}");
    }
}

#[test]
fn an_acquisition_is_promoted_only_by_the_committed_cursor() {
    let mut s = coded();
    let g = stamped(&mut s, "11:01", CHANGE);
    assert_eq!(acquired(&s, g).0, "intake");
    assert!(s.coder_work(None, 10).unwrap().is_empty());
    assert!(commit(&mut s));
    assert_eq!(
        s.coder_work(None, 10).unwrap(),
        vec![(id(g), false)],
        "the merge request read is not made yet"
    );
}

#[test]
fn the_two_reads_are_reserved_one_at_a_time_and_then_ready() {
    let mut s = coded();
    let g = stamped(&mut s, "11:01", CHANGE);
    assert!(commit(&mut s));
    // A read in flight is the sweeper's, never a second reservation.
    let CoderStep::Dispatch(first) = s.advance_coder(id(g), t("11:41"), t("11:51"), 4).unwrap()
    else {
        panic!("the merge request read was not dispatched");
    };
    let CoderStep::Waiting { request, deadline } =
        s.advance_coder(id(g), t("11:42"), t("11:52"), 4).unwrap()
    else {
        panic!("the waiting read was not reported");
    };
    assert_eq!(request, first.id);
    assert_eq!(deadline, t("11:51").into());
    assert_eq!(acquired(&s, g), ("waiting".into(), None));
    // No bridge capacity: the second read waits, and the first stays reserved.
    answered(&mut s, "11:43", CHANGE, &first.id);
    assert_eq!(acquired(&s, g).0, "work");
    assert!(matches!(
        s.advance_coder(id(g), t("11:44"), t("11:54"), 0).unwrap(),
        CoderStep::Busy
    ));
    let CoderStep::Dispatch(second) = s.advance_coder(id(g), t("11:45"), t("11:55"), 4).unwrap()
    else {
        panic!("the pipeline read was not dispatched");
    };
    assert_eq!(json!(second.params), json!({"ref":PIPELINE}));
    assert_ne!(first.id, second.id);
    answered(&mut s, "11:46", PIPELINE, &second.id);
    assert!(matches!(
        s.advance_coder(id(g), t("11:47"), t("11:57"), 4).unwrap(),
        CoderStep::Ready
    ));
    assert_eq!(s.coder_ready(None, 10).unwrap(), vec![id(g)]);
    assert_eq!(acquired(&s, g).0, "ready");
    // Ready is final for the reads loop: no third read is reserved.
    assert!(s.coder_work(None, 10).unwrap().is_empty());
}

#[test]
fn a_read_that_never_answers_expires_its_acquisition() {
    let mut s = coded();
    let g = stamped(&mut s, "11:01", CHANGE);
    assert!(commit(&mut s));
    let CoderStep::Dispatch(first) = s.advance_coder(id(g), t("11:41"), t("11:51"), 4).unwrap()
    else {
        panic!()
    };
    let CoderStep::Waiting { request, deadline } =
        s.advance_coder(id(g), t("11:42"), t("12:00"), 4).unwrap()
    else {
        panic!()
    };
    assert_eq!(request, first.id);
    assert_eq!(deadline, t("11:51").into());
    assert!(matches!(
        s.advance_coder(id(g), t("11:52"), t("12:00"), 4).unwrap(),
        CoderStep::Expired
    ));
    assert_eq!(acquired(&s, g).0, "expired");
}

#[test]
fn an_acquisition_in_flight_survives_a_reopen_of_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("coder.db");
    let g = {
        let mut s = Store::open(&path).unwrap();
        super::populate(&mut s);
        enable(&mut s);
        coder_on(&mut s);
        s.enable_coder_intake();
        s.begin_intake().unwrap();
        let g = stamped(&mut s, "11:01", CHANGE);
        assert!(commit(&mut s));
        let CoderStep::Dispatch(_) = s.advance_coder(id(g), t("11:41"), t("12:00"), 4).unwrap()
        else {
            panic!()
        };
        assert_eq!(acquired(&s, g).0, "waiting");
        g
    };
    let mut s = Store::open(&path).unwrap();
    s.enable_coder_intake();
    assert_eq!(
        acquired(&s, g).0,
        "waiting",
        "the read in flight is the sweeper's"
    );
    // The read in flight when the store closed: delivered and answered after the reopen,
    // never reserved again.
    let waiting: String = s
        .connection()
        .query_row("SELECT waiting FROM coder_acquire", [], |r| r.get(0))
        .unwrap();
    let request: armageddon_proto::RequestId = waiting.parse().unwrap();
    answered(&mut s, "11:53", CHANGE, &request);
    assert_eq!(acquired(&s, g).0, "work");
    assert_eq!(
        s.coder_work(None, 10).unwrap(),
        vec![(id(g), true)],
        "the merge request read is made"
    );
    let CoderStep::Dispatch(second) = s.advance_coder(id(g), t("11:54"), t("12:00"), 4).unwrap()
    else {
        panic!()
    };
    assert_eq!(json!(second.params), json!({"ref":PIPELINE}));
}

#[test]
fn an_open_acquisition_stales_by_its_first_cause() {
    const NEXT: &str = "gitlab:pipeline:pay/api#5532";
    let tombstone = json!({"kind":"pipeline.failed","id":PIPELINE,"subject":PIPELINE,
        "scope":"project:pay/api","occurred_at":Timestamp::from(t("11:01")),
        "deleted":true});
    for (name, event, why, stage) in [
        (
            "a later pipeline",
            pipeline(NEXT, "pipeline.succeeded", "11:09", CHANGE),
            "pipeline",
            "work",
        ),
        (
            "a later failure",
            pipeline(NEXT, "pipeline.failed", "11:09", CHANGE),
            "pipeline",
            "work",
        ),
        (
            "the MR closed",
            change("change.closed", "11:09", CHANGE, "closed"),
            "closed",
            "work",
        ),
        (
            "the MR merged",
            change("change.merged", "11:09", CHANGE, "merged"),
            "merged",
            "work",
        ),
        (
            "a tombstoned trigger",
            tombstone.clone(),
            "pipeline",
            "waiting",
        ),
        (
            "a tombstoned trigger at intake",
            tombstone,
            "pipeline",
            "intake",
        ),
    ] {
        let mut s = coded();
        let g = stamped(&mut s, "11:01", CHANGE);
        if stage != "intake" {
            assert!(commit(&mut s));
        }
        if stage == "waiting" {
            let CoderStep::Dispatch(_) = s.advance_coder(id(g), t("11:41"), t("11:51"), 4).unwrap()
            else {
                panic!()
            };
        }
        super::results::push(&mut s, "gitlab", vec![event], t("11:10"));
        assert_eq!(
            acquired(&s, g),
            ("stale".into(), Some(why.into())),
            "{name}"
        );
    }
    // An older report arriving late stales nothing.
    let mut s = coded();
    let g = stamped(&mut s, "11:05", CHANGE);
    assert!(commit(&mut s));
    super::results::push(
        &mut s,
        "gitlab",
        vec![pipeline(NEXT, "pipeline.succeeded", "11:01", CHANGE)],
        t("11:10"),
    );
    assert_eq!(acquired(&s, g).0, "work");
}

#[test]
fn the_settle_records_the_agreed_failure_on_a_new_workstream_of_its_mr() {
    let mut s = coded();
    let g = readied(&mut s, CHANGE);
    let out = s
        .coder_settle(id(g), t("11:59"), |a| {
            assert!(a.is_some(), "the acquisition reads back");
            CoderSettled::Agrees {
                head: HEAD.parse().unwrap(),
                failed: "test_proration".into(),
            }
        })
        .unwrap();
    let Some(SettleDone::Observed(executed)) = &out else {
        panic!("a new workstream reached the board")
    };
    assert!(!executed.workstreams.is_empty());
    assert_eq!(acquired(&s, g).0, "observed");
    assert_eq!(count(&s, "coder_intake"), 1);
    let ws: String = s
        .connection()
        .query_row("SELECT workstream FROM coder_intake", [], |r| r.get(0))
        .unwrap();
    let linked: i64 = s
        .connection()
        .query_row(
            "SELECT count(*) FROM workstream_links WHERE workstream_id=?1 AND ref=?2",
            params![ws, CHANGE],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(linked, 1, "the new workstream links the merge request");
    assert_eq!(s.coder_unoffered(0, 10).unwrap().len(), 1, "it is offered");
}

#[test]
fn the_settle_reuses_the_mrs_active_workstream_and_refuses_an_ambiguous_one() {
    const W1: &str = "ws_01JFN00000000000000000000B";
    const W2: &str = "ws_01JFN00000000000000000000C";
    for (name, workstreams, want) in [
        ("one active", vec![(W1, "doing")], W1),
        ("an archived one only", vec![(W1, "archived")], "new"),
        ("no workstream", vec![], "new"),
        ("two active", vec![(W1, "doing"), (W2, "waiting")], "stale"),
    ] {
        let mut s = coded();
        let g = readied(&mut s, CHANGE);
        for (ws, state) in workstreams.clone() {
            s.connection()
                .execute(
                    "INSERT INTO workstreams (id, title, state, created_at, updated_at)
                     VALUES (?1, 'Another', ?2, 0, 0)",
                    params![ws, state],
                )
                .unwrap();
            s.connection()
                .execute(
                    "INSERT INTO workstream_links(workstream_id,ref,n) VALUES (?1,?2,0)",
                    params![ws, CHANGE],
                )
                .unwrap();
        }
        let out = s
            .coder_settle(id(g), t("11:59"), |a| {
                assert!(a.is_some(), "{name}");
                CoderSettled::Agrees {
                    head: HEAD.parse().unwrap(),
                    failed: "test_proration".into(),
                }
            })
            .unwrap();
        let (stage, why) = acquired(&s, g);
        match want {
            "stale" => {
                assert_eq!(
                    (stage.as_str(), why.as_deref()),
                    ("stale", Some("workstream")),
                    "{name}"
                );
                assert_eq!(count(&s, "coder_intake"), 0, "{name}");
            }
            "new" => {
                assert_eq!(stage, "observed", "{name}");
                let Some(SettleDone::Observed(executed)) = &out else {
                    panic!("{name}")
                };
                assert!(!executed.workstreams.is_empty(), "{name}");
                let ws: String = s
                    .connection()
                    .query_row("SELECT workstream FROM coder_intake", [], |r| r.get(0))
                    .unwrap();
                assert!(!workstreams.iter().any(|(w, _)| *w == ws), "{name}");
            }
            _ => {
                assert_eq!(stage, "observed", "{name}");
                let ws: String = s
                    .connection()
                    .query_row("SELECT workstream FROM coder_intake", [], |r| r.get(0))
                    .unwrap();
                assert_eq!(ws, want, "{name}");
                let SettleDone::Observed(executed) = out.as_ref().unwrap() else {
                    panic!("{name}")
                };
                assert!(executed.as_ref() == &Default::default(), "{name}");
            }
        }
    }
}

#[test]
fn the_settle_refuses_and_fails_without_a_card() {
    let mut s = coded();
    let g = readied(&mut s, CHANGE);
    let out = s
        .coder_settle(id(g), t("11:59"), |a| {
            assert!(a.is_some());
            CoderSettled::Refused("evidence")
        })
        .unwrap();
    assert_eq!(out, Some(SettleDone::Word("evidence")));
    assert_eq!(acquired(&s, g), ("refused".into(), Some("evidence".into())));
    assert_eq!(count(&s, "coder_intake"), 0);
    assert!(s.coder_unoffered(0, 10).unwrap().is_empty());
    // Unreadable now: final, with no word.
    let mut s = coded();
    let g = readied(&mut s, CHANGE);
    s.connection()
        .execute(
            "UPDATE requests SET result_valid=0, result_problem='not a change'",
            [],
        )
        .unwrap();
    let out = s
        .coder_settle(id(g), t("11:59"), |a| {
            assert!(a.is_none(), "an invalid read reads back as nothing");
            CoderSettled::Failed
        })
        .unwrap();
    assert_eq!(out, Some(SettleDone::Failed));
    assert_eq!(acquired(&s, g), ("failed".into(), None));
}

#[test]
fn a_failure_superseded_before_its_row_existed_is_never_observed() {
    // The MR's merge (even with no fields.state) or a later pipeline arrived first; the
    // trigger was stamped after it, so no staling saw the row it would have staled. The
    // settle's own checks decide, not the selection.
    let merged_without_state = json!({"kind":"change.merged","id":"gitlab:event:pay/api!120:merged",
        "subject":CHANGE,"scope":"project:pay/api","occurred_at":Timestamp::from(t("11:09"))});
    let later_pipeline = pipeline(
        "gitlab:pipeline:pay/api#5533",
        "pipeline.succeeded",
        "11:09",
        CHANGE,
    );
    for (name, event, why) in [
        ("prior merge", merged_without_state, "merged"),
        ("prior later pipeline", later_pipeline, "pipeline"),
    ] {
        let mut s = coded();
        super::results::push(&mut s, "gitlab", vec![event], t("11:09"));
        let g = readied(&mut s, CHANGE);
        let out = s
            .coder_settle(id(g), t("11:59"), |a| {
                panic!("{name}: a superseded failure never reaches the decision: {a:?}")
            })
            .unwrap();
        assert_eq!(out, Some(SettleDone::Word(why)), "{name}");
        assert_eq!(
            acquired(&s, g),
            ("stale".into(), Some(why.into())),
            "{name}"
        );
        assert_eq!(count(&s, "coder_intake"), 0, "{name}");
        assert!(s.coder_unoffered(0, 10).unwrap().is_empty(), "{name}");
    }
}

#[test]
fn a_tombstoned_trigger_stales_an_unstarted_observed_failure_by_its_pipeline() {
    let mut s = coded();
    let g = readied(&mut s, CHANGE);
    let out = s
        .coder_settle(id(g), t("11:59"), |a| {
            assert!(a.is_some());
            CoderSettled::Agrees {
                head: HEAD.parse().unwrap(),
                failed: "test_proration".into(),
            }
        })
        .unwrap();
    assert!(matches!(out, Some(SettleDone::Observed(_))));
    assert_eq!(s.coder_unoffered(0, 10).unwrap().len(), 1);
    let tombstone = json!({"kind":"pipeline.failed","id":PIPELINE,"subject":PIPELINE,
        "scope":"project:pay/api","occurred_at":Timestamp::from(t("11:01")),
        "deleted":true});
    super::results::push(&mut s, "gitlab", vec![tombstone], t("12:00"));
    let why: Option<String> = s
        .connection()
        .query_row(
            "SELECT stale_why FROM coder_intake WHERE generation=?1",
            [g as i64],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(why.as_deref(), Some("pipeline"));
    assert!(s.coder_unoffered(0, 10).unwrap().is_empty());
}

#[test]
fn turning_the_coder_off_before_commit_does_not_promote_a_stamped_failure() {
    let mut s = coded();
    let g = stamped(&mut s, "11:01", CHANGE);
    assert_eq!(acquired(&s, g).0, "intake");
    coder_off(&mut s);
    assert!(!commit(&mut s));
    assert_eq!(acquired(&s, g), ("stale".into(), Some("disabled".into())));
    assert!(s.coder_work(None, 10).unwrap().is_empty());
}

#[test]
fn a_read_answered_before_sent_at_reads_back_with_its_creation_time() {
    let mut s = coded();
    let g = stamped(&mut s, "11:01", CHANGE);
    assert!(commit(&mut s));
    let CoderStep::Dispatch(first) = s.advance_coder(id(g), t("11:41"), t("11:51"), 4).unwrap()
    else {
        panic!()
    };
    // An async bridge stamps outcome.at (11:42) before the daemon records 202 as sent_at (11:43).
    s.request_sent(&first.id, t("11:43")).unwrap();
    let outcome: RequestOutcome = serde_json::from_value(json!({
        "request_id": first.id,
        "status": "completed",
        "at": Timestamp::from(t("11:42")),
        "result": {"ref": CHANGE, "fields": {"head_sha": HEAD}}
    }))
    .unwrap();
    s.record_outcome(&first.bridge, &outcome, &ResultCheck::Valid, t("11:44"))
        .unwrap();
    let CoderStep::Dispatch(second) = s.advance_coder(id(g), t("11:45"), t("11:55"), 4).unwrap()
    else {
        panic!()
    };
    answered(&mut s, "11:46", PIPELINE, &second.id);
    assert_eq!(
        s.advance_coder(id(g), t("11:47"), t("11:57"), 4).unwrap(),
        CoderStep::Ready
    );
    s.coder_settle(id(g), t("11:48"), |a| {
        let a = a.expect("reads back whole");
        assert_eq!(a.change_read.submitted_at, Timestamp::from(t("11:41")));
        assert!(a.change_read.submitted_at <= a.change_read.outcome.at);
        CoderSettled::Agrees {
            head: HEAD.parse().unwrap(),
            failed: "test_proration".into(),
        }
    })
    .unwrap();
}

#[test]
fn a_settled_acquisition_is_final_and_never_settled_again() {
    let mut s = coded();
    let g = readied(&mut s, CHANGE);
    s.coder_settle(id(g), t("11:59"), |a| {
        assert!(a.is_some());
        CoderSettled::Agrees {
            head: HEAD.parse().unwrap(),
            failed: "test_proration".into(),
        }
    })
    .unwrap();
    assert_eq!(
        s.coder_settle(id(g), t("12:00"), |a| {
            panic!("an observed acquisition reads back: {a:?}")
        })
        .unwrap(),
        None
    );
    assert_eq!(count(&s, "coder_intake"), 1);
}
