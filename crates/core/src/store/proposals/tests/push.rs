//! `git.push` proposals and the executor's local calls, with synthetic remotes and checkouts.
use super::*;
use crate::effects::{Effect, NotRun, PushAnswer, RefAnswer};
use crate::store::PushDraft;
use armageddon_proto::local_api::ApiErrorCode::Conflict;
use armageddon_proto::local_api::agents::coder::{
    ApplyCoderProject, CoderProjectChange, GetCoderProjects,
};
use armageddon_proto::local_api::autonomy::{ApplyAutonomy, AutonomyChange, Level};
use armageddon_proto::local_api::proposals::{AnswerUnknown, ApproveGroup, CheckedBy, ConfirmedBy};
use armageddon_proto::local_api::recent::CheckAction;
use armageddon_proto::local_api::{CoderMappingId, SessionId, WorkstreamId};
use armageddon_proto::{ErrorCode, IdempotencyKey};

const PROJECT: &str = "gitlab:project:pay/api";
const CHANGE: &str = "gitlab:mr:pay/api!120";
const PIPELINE: &str = "gitlab:pipeline:pay/api:900";
const ACCOUNT: &str = "user-42";
pub(super) const WS: &str = "ws_01JFN00000000000000000000A";
const SESSION: &str = "ses_01JFN00000000000000000000A";
const OTHER_SESSION: &str = "ses_01JFN00000000000000000000B";
const BRANCH: &str = "armageddon/fix-5f1c";

fn sha(c: char) -> String {
    c.to_string().repeat(40)
}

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

fn declare(s: &mut Store, value: Value) {
    let h: Hello = serde_json::from_value(value).unwrap();
    s.set_hello(&bridge("gitlab"), &h, t("11:00")).unwrap();
}

fn enable(s: &mut Store) -> CoderMappingId {
    let get = GetCoderProjects {
        bridge: bridge("gitlab"),
    };
    let view = s.coder_projects(&get).unwrap();
    let op = ApplyCoderProject {
        bridge: bridge("gitlab"),
        revision: view.revision,
        change: CoderProjectChange::EnableLocalFixes {
            project: PROJECT.parse().unwrap(),
            account: ACCOUNT.parse().unwrap(),
            directory: "/private/local/api.git".to_owned().try_into().unwrap(),
        },
    };
    let view = s
        .apply_coder_project(&op, Some([7; 32]), t("11:00"))
        .unwrap();
    view.projects[0].id.clone()
}

fn disable(s: &mut Store) {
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
    s.apply_coder_project(&op, None, t("11:19")).unwrap();
}

/// A coder project and the workstream, with a finished Unverified Coder job (V47) for each of
/// SESSION and OTHER_SESSION, failures 1 and 2: a push is a finished job's.
pub(super) fn ready() -> (Store, CoderMappingId) {
    let mut s = world();
    declare(&mut s, declaration());
    let coder = enable(&mut s);
    s.connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'Fix !120', 'doing', 0, 0)",
            [WS],
        )
        .unwrap();
    for (generation, session) in [(1, SESSION), (2, OTHER_SESSION)] {
        super::coder_jobs::unverified(s.connection(), generation, session, coder.as_str(), WS);
    }
    (s, coder)
}

fn payload() -> Value {
    json!({
        "remote": "ssh://git@gitlab.example/pay/api.git",
        "branch": BRANCH,
        "new": sha('b'),
        "project": PROJECT,
        "change": CHANGE,
        "base": sha('a'),
        "author": {"name": "Ana", "email": "ana@example.dev"},
        "committer": {"name": "Ana", "email": "ana@example.dev"},
        "message": "Fix test_proration for !120\n",
    })
}

fn diff() -> Value {
    json!({"files": [{"path": "src/proration.rs", "status": "modified", "old_mode": "regular",
        "new_mode": "regular", "hunks": [{"lines": [
            {"old": 42, "text": "    total * days / 30"},
            {"new": 42, "text": "    (total * days).div_round(30)"}]}]}]})
}

fn draft_with(coder: &CoderMappingId, session: &str, payload: Value) -> PushDraft {
    PushDraft {
        bridge: bridge("gitlab"),
        coder: coder.clone(),
        session: SessionId::try_from(session).unwrap(),
        workstream: WorkstreamId::try_from(WS).unwrap(),
        payload: serde_json::from_value(payload).unwrap(),
        push: serde_json::from_value(diff()).unwrap(),
        packet: serde_json::from_value(json!({"why_now": "The fix for !120's failed pipeline.",
            "provenance": {"by": "agent", "role": "coder", "session": session},
            "prepared_at": "2026-12-15T11:08:00Z"}))
        .unwrap(),
        pipeline: PIPELINE.parse().unwrap(),
        evidence_at: t("11:05").into(),
    }
}

fn draft(coder: &CoderMappingId) -> PushDraft {
    draft_with(coder, SESSION, payload())
}

pub(super) fn propose(s: &mut Store, coder: &CoderMappingId) -> ProposalId {
    s.propose_push(&draft(coder), t("11:10")).unwrap().0
}

fn state(s: &Store, id: &ProposalId) -> ProposalState {
    get(s, id).brief.state
}

/// Approves `id` at `at` and returns its one Push's key and call.
fn approve_at(s: &mut Store, id: &ProposalId, at: &str) -> (IdempotencyKey, u32) {
    let done = s.approve(&approve_params(s, id), t(at)).unwrap();
    let pushes: Vec<_> = done
        .effects
        .iter()
        .filter_map(|e| match e {
            Effect::Push {
                key,
                call,
                body,
                session,
            } => Some((key.clone(), *call, body.clone(), session.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(pushes.len(), 1, "{:?}", done.effects);
    let (key, call, body, session) = pushes.into_iter().next().unwrap();
    assert_eq!(session, SESSION);
    assert_eq!(
        body,
        armageddon_proto::jcs::to_string(&payload())
            .unwrap()
            .into_bytes()
    );
    assert!(no_bridge_call(&done.effects));
    (key, call)
}

fn approve(s: &mut Store, id: &ProposalId) -> (IdempotencyKey, u32) {
    approve_at(s, id, "11:12")
}

fn no_bridge_call(effects: &[Effect]) -> bool {
    !effects
        .iter()
        .any(|e| matches!(e, Effect::Post { .. } | Effect::Get { .. }))
}

fn pushes(effects: &[Effect]) -> usize {
    effects
        .iter()
        .filter(|e| matches!(e, Effect::Push { .. }))
        .count()
}

/// The one read `effects` start, its call.
fn read_call(effects: &[Effect]) -> Option<u32> {
    let reads: Vec<u32> = effects
        .iter()
        .filter_map(|e| match e {
            Effect::RemoteRef {
                call,
                session,
                remote,
                branch,
                ..
            } => {
                // The job whose setup the push had.
                assert_eq!(session, SESSION);
                assert_eq!(branch, BRANCH);
                assert_eq!(remote, "ssh://git@gitlab.example/pay/api.git");
                Some(*call)
            }
            _ => None,
        })
        .collect();
    assert!(reads.len() <= 1, "{effects:?}");
    reads.first().copied()
}

fn answered(
    s: &mut Store,
    key: &IdempotencyKey,
    call: u32,
    answer: PushAnswer,
) -> crate::effects::Executed {
    let out = s.push_answered(key, call, answer, t("11:13")).unwrap();
    assert_eq!(pushes(&out.effects), 0);
    assert!(no_bridge_call(&out.effects));
    out
}

fn read(
    s: &mut Store,
    key: &IdempotencyKey,
    call: u32,
    answer: RefAnswer,
    at: &str,
) -> Vec<Effect> {
    let out = s.remote_ref_answered(key, call, answer, t(at)).unwrap();
    assert_eq!(pushes(&out.effects), 0);
    assert!(no_bridge_call(&out.effects));
    out.effects
}

fn commit(c: char) -> armageddon_proto::CommitSha {
    sha(c).as_str().try_into().unwrap()
}

#[track_caller]
fn assert_sent_by_remote(s: &Store, id: &ProposalId) {
    let ProposalState::Sent {
        confirmed, receipt, ..
    } = state(s, id)
    else {
        panic!("{:?}", state(s, id))
    };
    assert_eq!(confirmed, ConfirmedBy::Remote);
    assert_eq!(receipt, None);
}

#[track_caller]
fn assert_not_sent(s: &Store, id: &ProposalId, precondition: &str, found: Option<&str>) {
    let ProposalState::NotSent {
        precondition: p,
        found: f,
        by,
        ..
    } = state(s, id)
    else {
        panic!("{:?}", state(s, id))
    };
    assert_eq!(
        (p.as_str(), f.as_deref(), by),
        (precondition, found, CheckedBy::Daemon)
    );
}

#[test]
fn v44_upgrades_and_downgrades_with_its_local_tables() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("push.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V45)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 44);
    let old = dump(&s);
    drop(s);
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    let local: i64 = s
        .connection()
        .query_row("SELECT count(*) FROM actions WHERE local=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(local, 0);
    s.connection()
        .execute_batch(wire_migration::UNDO_V45)
        .unwrap();
    assert_eq!(dump(&s), old);
}

#[test]
fn a_push_is_a_pending_card_of_the_coder_bridge_with_its_whole_commit() {
    let (mut s, coder) = ready();
    let (id, out) = s.propose_push(&draft(&coder), t("11:10")).unwrap();
    assert!(out.effects.is_empty());
    assert_eq!(out.workstreams, [WorkstreamId::try_from(WS).unwrap()]);
    let card = get(&s, &id);
    assert_eq!(card.brief.state, ProposalState::Pending);
    let What::Action(brief) = &card.brief.what else {
        panic!()
    };
    assert_eq!(brief.kind.as_str(), "git.push");
    assert_eq!(brief.bridge, bridge("gitlab"));
    let action = card.action.unwrap();
    assert_eq!(
        serde_json::to_value(action.preconditions.as_map()).unwrap(),
        json!({"remote_ref_at": sha('a')})
    );
    assert_eq!(
        serde_json::to_value(action.context.push.as_ref().unwrap()).unwrap(),
        diff()
    );
    assert_eq!(action.payload, payload());
}

#[test]
fn a_push_needs_a_valid_commit_and_the_clean_coder_project_it_was_made_under() {
    let (mut s, coder) = ready();
    let mut d = draft(&coder);
    d.push = serde_json::from_value(json!({"files": []})).unwrap();
    assert_invalid_at(s.propose_push(&d, t("11:10")), "push.files");
    let mut other = payload();
    other["project"] = json!("gitlab:project:pay/web");
    other["change"] = json!("gitlab:mr:pay/web!120");
    assert_invalid_at(
        s.propose_push(&draft_with(&coder, SESSION, other), t("11:10")),
        "payload.project",
    );
    let stranger = CoderMappingId::try_from("fix_01JFN00000000000000000000Z").unwrap();
    assert_eq!(
        refused(s.propose_push(&draft(&stranger), t("11:10"))).code,
        Conflict
    );
    s.connection()
        .execute("UPDATE coder_projects SET problem='account_changed'", [])
        .unwrap();
    assert_eq!(
        refused(s.propose_push(&draft(&coder), t("11:10"))).code,
        Conflict
    );
    assert_eq!(count(&s, "pushes"), 0);
    assert_eq!(count(&s, "proposals WHERE kind='git.push'"), 0);
}

#[test]
fn a_push_is_a_finished_unverified_coder_jobs() {
    let (mut s, coder) = ready();
    let why = "a push is a finished coder job's";
    let words = "Only a finished local fix can be pushed.";
    let stranger = "ses_01JFN00000000000000000000C";
    let e = s.propose_push(&draft_with(&coder, stranger, payload()), t("11:10"));
    assert_eq!(refused(e).message, words);
    // A job that ended otherwise has nothing to push.
    let c = s.connection();
    super::coder_jobs::intake(c, 3, coder.as_str(), WS);
    c.execute_batch(&format!(
        "INSERT INTO agent_sessions (id, role, cwd, claude, model, state, state_name, started_at,
           ran_ms, host)
         VALUES ('{stranger}', 'coder', '', 'native-c', '', '{{\"state\":\"working\"}}',
           'working', 0, 0, '{{}}');
         INSERT INTO coder_jobs (generation, session_id, claude, binding, claimed_at, phase,
           outcome, finished_at)
         VALUES (3, '{stranger}', 'native-c', '{{}}', 0, 'finished', 'failed', 1);"
    ))
    .unwrap();
    let e = s.propose_push(&draft_with(&coder, stranger, payload()), t("11:10"));
    assert_eq!(refused(e).message, words);
    assert_eq!(count(&s, "pushes"), 0);
    propose(&mut s, &coder);
    assert_eq!(count(&s, "pushes"), 1);
    // The trigger holds for a writer that skips propose_push's words.
    let e = s
        .connection()
        .execute_batch(&format!(
            "INSERT INTO pushes SELECT proposal_id,bridge_id,coder_id,'{stranger}',project,
               change,pipeline,base,new,branch,remote,evidence_at,created_at,stale_at,stale_why
             FROM pushes"
        ))
        .unwrap_err();
    assert!(e.to_string().contains(why), "{e}");
}

#[test]
fn v46_upgrades_and_downgrades_with_the_coder_jobs_and_keeps_its_pushes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("coder.db");
    let (mut s, coder) = ready();
    propose(&mut s, &coder);
    s.connection()
        .execute_batch(&format!("VACUUM INTO '{}'", path.display()))
        .unwrap();
    drop(s);
    let s = Store::open(&path).unwrap();
    s.connection()
        .execute_batch(wire_migration::UNDO_V47)
        .unwrap();
    assert_eq!(s.schema_version().unwrap(), 46);
    let old = dump(&s);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), Store::known_version());
    // The push made before keeps; a new one needs its job.
    assert_eq!(count(&s, "pushes"), 1);
    assert_eq!(count(&s, "coder_jobs"), 0);
    let mut other = payload();
    other["new"] = json!(sha('c'));
    assert!(
        s.propose_push(&draft_with(&coder, OTHER_SESSION, other), t("11:11"))
            .is_err()
    );
    s.connection()
        .execute_batch(wire_migration::UNDO_V47)
        .unwrap();
    assert_eq!(dump(&s), old);
}

#[test]
fn a_push_needs_its_packet_bridge_and_workstream() {
    let (mut s, coder) = ready();
    let mut d = draft(&coder);
    d.packet.why_now = String::new();
    assert_invalid_at(s.propose_push(&d, t("11:10")), "packet.why_now");
    let mut d = draft(&coder);
    d.workstream = WorkstreamId::try_from("ws_01JFN00000000000000000000Z").unwrap();
    assert_eq!(
        refused(s.propose_push(&d, t("11:10"))).code,
        armageddon_proto::local_api::ApiErrorCode::NotFound
    );
    assert!(s.mark_bridge_removing(&bridge("gitlab")).unwrap());
    assert_eq!(
        refused(s.propose_push(&draft(&coder), t("11:10"))).code,
        armageddon_proto::local_api::ApiErrorCode::NotFound
    );
    assert_eq!(count(&s, "pushes"), 0);
}

#[test]
fn one_push_waits_per_checkout_until_it_settles_or_goes_stale() {
    let (mut s, coder) = ready();
    let first = propose(&mut s, &coder);
    let busy = refused(s.propose_push(&draft(&coder), t("11:10")));
    assert_eq!(busy.code, Conflict);
    // Another checkout is free.
    let mut other = payload();
    other["branch"] = json!("armageddon/fix-other");
    s.propose_push(&draft_with(&coder, OTHER_SESSION, other), t("11:10"))
        .unwrap();
    let approval = || {
        serde_json::from_value(json!({"by":"you","at":"2026-12-15T11:12:00Z","revision":1,
            "idempotency_key":"act_01JFK000000000000000000001","deadline":"2026-12-15T11:27:00Z"}))
        .unwrap()
    };
    let busy_states = [
        ProposalState::Sending {
            approval: approval(),
            step: armageddon_proto::local_api::proposals::SendStep::Sent,
        },
        ProposalState::Unknown {
            approval: approval(),
            since: t("11:13").into(),
            reason: None,
        },
        ProposalState::Failed {
            approval: approval(),
            at: t("11:13").into(),
            error: None,
            confirmed: ConfirmedBy::You,
        },
        ProposalState::Expired {
            approval: approval(),
            at: t("11:27").into(),
        },
        ProposalState::Deferred {
            until: armageddon_proto::local_api::proposals::Defer::Time {
                at: t("23:00").into(),
            },
        },
    ];
    for busy in busy_states {
        force(&mut s, &first, &busy, t("11:14"));
        assert_eq!(
            refused(s.propose_push(&draft(&coder), t("11:15"))).code,
            Conflict,
            "{busy:?}"
        );
    }
    for done in [
        ProposalState::Sent {
            approval: approval(),
            at: t("11:13").into(),
            receipt: None,
            confirmed: ConfirmedBy::Remote,
        },
        ProposalState::Dismissed {
            at: t("11:13").into(),
        },
    ] {
        force(&mut s, &first, &done, t("11:14"));
        let next = s.propose_push(&draft(&coder), t("11:15")).unwrap().0;
        force(
            &mut s,
            &next,
            &ProposalState::Dismissed {
                at: t("11:15").into(),
            },
            t("11:15"),
        );
    }
    // A stale push frees it too, even one you may approve again.
    force(&mut s, &first, &busy_failed(), t("11:16"));
    s.push_checkout_gone(&SessionId::try_from(SESSION).unwrap(), t("11:17"))
        .unwrap();
    s.propose_push(&draft(&coder), t("11:18")).unwrap();
}

fn busy_failed() -> ProposalState {
    serde_json::from_value(json!({"state": "failed", "at": "2026-12-15T11:13:00Z",
        "confirmed": "you", "approval": {"by":"you","at":"2026-12-15T11:12:00Z","revision":1,
        "idempotency_key":"act_01JFK000000000000000000001","deadline":"2026-12-15T11:27:00Z"}}))
    .unwrap()
}

#[test]
fn approval_starts_exactly_one_push_and_a_clean_answer_is_sent_by_the_remote() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    assert!(matches!(state(&s, &id), ProposalState::Sending { .. }));
    assert!(s.push_call_current(&key, call, t("11:12")).unwrap());
    assert!(!s.push_call_current(&key, call + 1, t("11:12")).unwrap());
    // Wrong call numbers change nothing.
    let out = answered(&mut s, &key, call + 1, PushAnswer::Lost("late".into()));
    assert!(out.changed.is_empty());
    answered(&mut s, &key, call, PushAnswer::Pushed { at: commit('b') });
    assert_sent_by_remote(&s, &id);
    assert!(!s.push_call_current(&key, call, t("11:13")).unwrap());
    // A second answer to the same Push changes nothing.
    let out = answered(&mut s, &key, call, PushAnswer::Refused("no".into()));
    assert!(out.changed.is_empty());
    assert_sent_by_remote(&s, &id);
}

#[test]
fn every_push_answer_settles_as_its_table_says() {
    let cases: Vec<(&str, PushAnswer)> = vec![
        (
            "lease",
            PushAnswer::StaleLease {
                found: Some(commit('c')),
            },
        ),
        ("gone", PushAnswer::StaleLease { found: None }),
        (
            "refused",
            PushAnswer::Refused("pre-receive hook declined\n".into()),
        ),
        ("commit", PushAnswer::NotRun(NotRun::Commit)),
        ("checkout", PushAnswer::NotRun(NotRun::Checkout)),
        ("current", PushAnswer::NotRun(NotRun::NotCurrent)),
        ("lost", PushAnswer::Lost("killed".into())),
        ("elsewhere", PushAnswer::Pushed { at: commit('c') }),
    ];
    for (case, answer) in cases {
        let (mut s, coder) = ready();
        let id = propose(&mut s, &coder);
        let (key, call) = approve(&mut s, &id);
        let out = answered(&mut s, &key, call, answer);
        match case {
            "lease" => assert_not_sent(&s, &id, "remote_ref_at", Some(&sha('c'))),
            "gone" => assert_not_sent(&s, &id, "remote_ref_at", None),
            "refused" => {
                let ProposalState::Failed {
                    error, confirmed, ..
                } = state(&s, &id)
                else {
                    panic!("{case}")
                };
                let error = error.unwrap();
                assert_eq!(error.code, ErrorCode::UpstreamError);
                assert!(error.message.contains("pre-receive hook declined"));
                assert_eq!(confirmed, ConfirmedBy::Remote);
            }
            "commit" => assert_not_sent(&s, &id, "the local commit", None),
            "checkout" => assert_not_sent(&s, &id, "the checkout", None),
            "current" => assert_not_sent(&s, &id, "the local fix", None),
            _ => {
                assert!(
                    matches!(state(&s, &id), ProposalState::Unknown { .. }),
                    "{case}"
                );
                assert!(read_call(&out.effects).is_some(), "{case}");
            }
        }
        let reads = read_call(&out.effects).is_some();
        assert_eq!(reads, matches!(case, "lost" | "elsewhere"), "{case}");
    }
}

#[test]
fn a_push_never_run_past_its_deadline_expires() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    assert!(!s.push_call_current(&key, call, t("11:27")).unwrap());
    s.push_answered(
        &key,
        call,
        PushAnswer::NotRun(NotRun::NotCurrent),
        t("11:28"),
    )
    .unwrap();
    assert!(matches!(state(&s, &id), ProposalState::Expired { .. }));
}

#[test]
fn a_lost_push_is_settled_only_by_the_remote_or_by_you() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    let out = answered(&mut s, &key, call, PushAnswer::Lost("timeout".into()));
    let mut n = read_call(&out.effects).unwrap();
    // No answer: read again after 1 s, then 2 s, never push.
    let mut now = t("11:14");
    for wait in [1, 2] {
        let effects = read(&mut s, &key, n, RefAnswer::NoAnswer("down".into()), "11:14");
        let Some(Effect::WakeAt { at }) = effects.first() else {
            panic!("{effects:?}")
        };
        assert_eq!(at.as_jiff(), now + jiff::SignedDuration::from_secs(wait));
        let saved: i64 = s
            .connection()
            .query_row("SELECT wake_at FROM local_calls", [], |r| r.get(0))
            .unwrap();
        assert_eq!(crate::store::time::from_ns(saved), *at);
        // The fixtures' own timers may come sooner.
        assert!(s.next_wake().unwrap().unwrap() <= *at);
        assert_eq!(
            read_call(
                &s.wake(at.as_jiff() - jiff::SignedDuration::from_nanos(1))
                    .unwrap()
                    .effects
            ),
            None
        );
        let out = s.wake(at.as_jiff()).unwrap();
        n = read_call(&out.effects).unwrap();
        assert_eq!(pushes(&out.effects), 0);
        now = t("11:14");
    }
    // Absent or elsewhere: still unknown, no more reads of its own, and the backoff starts over.
    for answer in [RefAnswer::Absent, RefAnswer::At(commit('c'))] {
        let effects = read(&mut s, &key, n, answer, "11:15");
        assert!(effects.is_empty(), "{effects:?}");
        assert!(matches!(state(&s, &id), ProposalState::Unknown { .. }));
        let out = s
            .check_action(
                &CheckAction {
                    bridge: bridge("gitlab"),
                    idempotency_key: key.clone(),
                },
                t("11:15"),
            )
            .unwrap();
        n = read_call(&out.effects).unwrap();
    }
    let effects = read(&mut s, &key, n, RefAnswer::NoAnswer("down".into()), "11:15");
    assert_eq!(
        effects,
        [Effect::WakeAt {
            at: (t("11:15") + jiff::SignedDuration::from_secs(1)).into()
        }]
    );
    n = read_call(&s.wake(t("11:16")).unwrap().effects).unwrap();
    // An answer to an earlier read changes nothing.
    read(&mut s, &key, n - 1, RefAnswer::At(commit('b')), "11:17");
    assert!(matches!(state(&s, &id), ProposalState::Unknown { .. }));
    read(&mut s, &key, n, RefAnswer::At(commit('b')), "11:17");
    assert_sent_by_remote(&s, &id);
}

#[test]
fn reads_are_bounded_and_your_answer_stops_them_but_the_remote_still_wins() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    let out = answered(&mut s, &key, call, PushAnswer::Lost("cut".into()));
    let mut n = read_call(&out.effects).unwrap();
    let mut reads = 1;
    let mut now = t("11:14");
    loop {
        let out = s
            .remote_ref_answered(&key, n, RefAnswer::NoAnswer("x".into()), now)
            .unwrap();
        now += jiff::SignedDuration::from_secs(61);
        let woke = s.wake(now).unwrap();
        assert!(
            out.effects
                .iter()
                .all(|e| matches!(e, Effect::WakeAt { .. }))
        );
        match read_call(&woke.effects) {
            Some(next) => {
                n = next;
                reads += 1;
            }
            None => break,
        }
        assert!(reads <= executor_max_calls(), "unbounded reads");
    }
    assert_eq!(reads, executor_max_calls());
    // You answer No: it may be approved again, under a new key.
    s.answer_unknown(
        &AnswerUnknown {
            id: id.clone(),
            posted: false,
        },
        now,
    )
    .unwrap();
    assert!(matches!(
        state(&s, &id),
        ProposalState::Failed {
            confirmed: ConfirmedBy::You,
            ..
        }
    ));
    let out = s
        .check_action(
            &CheckAction {
                bridge: bridge("gitlab"),
                idempotency_key: key.clone(),
            },
            now,
        )
        .unwrap();
    // The bound applies to Check too: nothing more to read.
    assert_eq!(read_call(&out.effects), None);
}

fn executor_max_calls() -> usize {
    super::super::executor::MAX_CALLS
}

#[test]
fn after_your_yes_the_remote_at_the_commit_still_confirms_it() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    let out = answered(&mut s, &key, call, PushAnswer::Lost("cut".into()));
    let n = read_call(&out.effects).unwrap();
    // A read waits on its backoff when you answer.
    assert_eq!(
        read(&mut s, &key, n, RefAnswer::NoAnswer("x".into()), "11:14").len(),
        1
    );
    s.answer_unknown(
        &AnswerUnknown {
            id: id.clone(),
            posted: true,
        },
        t("11:14"),
    )
    .unwrap();
    assert!(matches!(
        state(&s, &id),
        ProposalState::Sent {
            confirmed: ConfirmedBy::You,
            ..
        }
    ));
    // Your answer stops reads of its own.
    assert_eq!(read_call(&s.wake(t("11:15")).unwrap().effects), None);
    let check = |s: &mut Store| {
        let out = s
            .check_action(
                &CheckAction {
                    bridge: bridge("gitlab"),
                    idempotency_key: key.clone(),
                },
                t("11:15"),
            )
            .unwrap();
        read_call(&out.effects).unwrap()
    };
    let n = check(&mut s);
    assert!(read(&mut s, &key, n, RefAnswer::NoAnswer("x".into()), "11:15").is_empty());
    let n = check(&mut s);
    read(&mut s, &key, n, RefAnswer::At(commit('b')), "11:16");
    assert_sent_by_remote(&s, &id);
}

#[test]
fn a_read_after_a_settled_push_changes_nothing() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    answered(
        &mut s,
        &key,
        call,
        PushAnswer::StaleLease {
            found: Some(commit('c')),
        },
    );
    let check = |s: &mut Store| {
        let out = s
            .check_action(
                &CheckAction {
                    bridge: bridge("gitlab"),
                    idempotency_key: key.clone(),
                },
                t("11:15"),
            )
            .unwrap();
        read_call(&out.effects).unwrap()
    };
    let n = check(&mut s);
    assert!(read(&mut s, &key, n, RefAnswer::NoAnswer("x".into()), "11:15").is_empty());
    let n = check(&mut s);
    read(&mut s, &key, n, RefAnswer::At(commit('b')), "11:16");
    assert_not_sent(&s, &id, "remote_ref_at", Some(&sha('c')));
}

#[test]
fn a_failed_push_may_be_approved_again_under_a_new_key() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    answered(&mut s, &key, call, PushAnswer::Refused("protected".into()));
    let (again, call2) = approve_at(&mut s, &id, "11:14");
    assert_ne!(again, key);
    answered(
        &mut s,
        &again,
        call2,
        PushAnswer::Pushed { at: commit('b') },
    );
    assert_sent_by_remote(&s, &id);
}

#[test]
fn a_failed_push_is_never_approved_again_once_its_consent_went() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    answered(&mut s, &key, call, PushAnswer::Refused("protected".into()));
    let params = approve_params(&s, &id);
    disable(&mut s);
    // Still the failed card you saw, until the wake: approving it is refused even so.
    assert!(matches!(state(&s, &id), ProposalState::Failed { .. }));
    assert_eq!(refused(s.approve(&params, t("11:20"))).code, Conflict);
    s.wake(t("11:20")).unwrap();
    assert_eq!(refused(s.approve(&params, t("11:20"))).code, Conflict);
}

#[test]
fn a_workstream_approval_never_includes_a_push() {
    let (mut s, coder) = ready();
    let first = propose(&mut s, &coder);
    let mut other = payload();
    other["branch"] = json!("armageddon/fix-other");
    let (second, _) = s
        .propose_push(&draft_with(&coder, OTHER_SESSION, other), t("11:10"))
        .unwrap();
    let group = armageddon_proto::local_api::proposals::ApproveWorkstream {
        workstream: WorkstreamId::try_from(WS).unwrap(),
        revision: s.autonomy().unwrap().revision.unwrap(),
        items: vec![approve_params(&s, &first), approve_params(&s, &second)],
    };
    assert_invalid_at(s.approve_workstream(&group, t("11:12")), "items[0].id");
    assert_eq!(state(&s, &first), ProposalState::Pending);
}

/// Every point a daemon can die at, then a restart: never a second Push for one approval.
#[test]
fn a_restart_at_every_step_never_pushes_twice() {
    for step in ["pushed", "reading", "read_no_answer", "settled"] {
        let (mut s, coder) = ready();
        let id = propose(&mut s, &coder);
        let (key, call) = approve(&mut s, &id);
        let mut total = 1;
        let mut read_n = None;
        if step != "pushed" {
            let out = answered(&mut s, &key, call, PushAnswer::Lost("killed".into()));
            read_n = read_call(&out.effects);
        }
        if step == "read_no_answer" {
            read(
                &mut s,
                &key,
                read_n.unwrap(),
                RefAnswer::NoAnswer("x".into()),
                "11:14",
            );
        }
        if step == "settled" {
            read(
                &mut s,
                &key,
                read_n.unwrap(),
                RefAnswer::At(commit('b')),
                "11:14",
            );
        }
        for restart in 0..2 {
            let out = s.resume(t("11:20")).unwrap();
            total += pushes(&out.effects);
            assert!(no_bridge_call(&out.effects), "{step} {restart}");
            if step == "settled" {
                assert!(out.effects.is_empty(), "{step}: {:?}", out.effects);
                continue;
            }
            assert!(
                matches!(state(&s, &id), ProposalState::Unknown { .. }),
                "{step}"
            );
            // A read waiting on its backoff is the wake's to make.
            let n = read_call(&out.effects)
                .or_else(|| read_call(&s.wake(t("11:25")).unwrap().effects))
                .unwrap_or_else(|| panic!("{step}: no read"));
            // The Push's own call is over: its late answer changes nothing.
            let late = answered(&mut s, &key, call, PushAnswer::Pushed { at: commit('b') });
            assert!(late.changed.is_empty(), "{step}");
            if restart == 1 {
                read(&mut s, &key, n, RefAnswer::At(commit('b')), "11:21");
            }
        }
        assert_eq!(total, 1, "{step}");
        assert_sent_by_remote(&s, &id);
        // And nothing restarts it afterwards.
        let out = s.resume(t("11:30")).unwrap();
        assert!(out.effects.is_empty(), "{step}");
        let n: i64 = s
            .connection()
            .query_row(
                "SELECT count(*) FROM local_calls WHERE pushed_at IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1);
    }
}

#[test]
fn a_bridge_never_hears_of_a_push() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    for effects in [
        s.bridge_hello(&bridge("gitlab"), t("11:13"))
            .unwrap()
            .effects,
        s.wake(t("11:40")).unwrap().effects,
    ] {
        assert!(no_bridge_call(&effects), "{effects:?}");
        assert_eq!(pushes(&effects), 0);
    }
    // Check before the Push answers reads nothing and pushes nothing.
    let out = s
        .check_action(
            &CheckAction {
                bridge: bridge("gitlab"),
                idempotency_key: key.clone(),
            },
            t("11:13"),
        )
        .unwrap();
    assert!(out.effects.is_empty());
    let outcome: armageddon_proto::ActionOutcome = serde_json::from_value(json!({
        "idempotency_key": key.as_str(), "status": "succeeded", "at": "2026-12-15T11:13:00Z"
    }))
    .unwrap();
    let (pushed, _) = s
        .outcome_pushed(&bridge("gitlab"), outcome, t("11:13"))
        .unwrap();
    assert_eq!(pushed, crate::effects::Pushed::NotFound);
    let unknown = answered(&mut s, &key, call, PushAnswer::Lost("x".into()));
    assert!(read_call(&unknown.effects).is_some());
    let out = s.bridge_hello(&bridge("gitlab"), t("11:14")).unwrap();
    assert!(out.effects.is_empty(), "{:?}", out.effects);
    let raw: Vec<u8> = s
        .connection()
        .query_row(
            "SELECT body FROM actions WHERE idempotency_key=?1",
            [key.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert!(!String::from_utf8(raw).unwrap().contains("idempotency_key"));
}

/// The events that stale a push, each its own cause.
fn cause_event(case: &str) -> Value {
    let base = json!({"occurred_at": "2026-12-15T11:20:00Z", "scope": "project:pay/api"});
    let with = |extra: Value| {
        let mut e = base.clone();
        e.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        e
    };
    match case {
        "pipeline" => with(
            json!({"id": "gitlab:pipeline:901:failed", "kind": "pipeline.failed",
            "subject": "gitlab:pipeline:pay/api:901", "refs": [CHANGE]}),
        ),
        "head" => with(
            json!({"id": "gitlab:mr:120:updated", "kind": "change.updated",
            "subject": CHANGE, "fields": {"head_sha": sha('d')}}),
        ),
        "closed" => with(
            json!({"id": "gitlab:mr:120:closed", "kind": "change.closed",
            "subject": CHANGE}),
        ),
        "state_closed" => with(
            json!({"id": "gitlab:mr:120:state", "kind": "change.updated",
            "subject": CHANGE, "fields": {"state": "closed"}}),
        ),
        "state_merged" => with(
            json!({"id": "gitlab:mr:120:state", "kind": "change.updated",
            "subject": CHANGE, "fields": {"state": "merged"}}),
        ),
        _ => with(
            json!({"id": "gitlab:mr:120:merged", "kind": "change.merged",
            "subject": CHANGE}),
        ),
    }
}

fn ingest(s: &mut Store, event: Value) {
    let event: Event = serde_json::from_value(event).unwrap();
    let response = s
        .ingest_events(&bridge("gitlab"), &[PerItem::Valid(event)], t("11:20"))
        .unwrap()
        .0;
    assert!(response.rejected.is_empty(), "{:?}", response.rejected);
}

/// Causes `case`. A consent that went is queued for the next wake, which is due at once.
fn cause(s: &mut Store, case: &str) {
    match case {
        "disabled" => disable(s),
        "problem" => {
            // A latch that keeps the sender: the failure declaration went.
            let mut h = declaration();
            h["event_kinds"] = json!(["change.updated"]);
            declare(s, h);
        }
        "checkout" => {
            s.push_checkout_gone(&SessionId::try_from(SESSION).unwrap(), t("11:20"))
                .unwrap();
        }
        "reenabled" => {
            disable(s);
            enable(s);
        }
        event => ingest(s, cause_event(event)),
    }
    if matches!(case, "disabled" | "problem" | "reenabled") {
        assert_eq!(
            s.next_wake().unwrap(),
            Some(crate::store::time::from_ns(i64::MIN)),
            "{case}"
        );
    }
}

/// The cause a case records.
fn why(case: &str) -> &str {
    match case {
        "reenabled" => "disabled",
        "state_closed" => "closed",
        "state_merged" => "merged",
        other => other,
    }
}

const CAUSES: [&str; 10] = [
    "pipeline",
    "head",
    "closed",
    "merged",
    "state_closed",
    "state_merged",
    "disabled",
    "problem",
    "checkout",
    "reenabled",
];

#[test]
fn each_cause_stales_a_waiting_push_and_approval_is_refused() {
    for case in CAUSES {
        let (mut s, coder) = ready();
        let id = propose(&mut s, &coder);
        let params = approve_params(&s, &id);
        cause(&mut s, case);
        s.wake(t("11:20")).unwrap();
        assert_eq!(count(&s, "push_invalidations"), 0, "{case}");
        let ProposalState::Stale { changed, .. } = state(&s, &id) else {
            panic!("{case}: {:?}", state(&s, &id))
        };
        let on_change = matches!(why(case), "pipeline" | "head" | "closed" | "merged");
        assert_eq!(
            changed.as_str(),
            if on_change { CHANGE } else { PROJECT },
            "{case}"
        );
        assert_eq!(
            refused(s.approve(&params, t("11:31"))).code,
            Conflict,
            "{case}"
        );
    }
}

#[test]
fn each_cause_stops_an_approved_push_before_git_starts() {
    for case in CAUSES {
        let (mut s, coder) = ready();
        let id = propose(&mut s, &coder);
        let (key, call) = approve(&mut s, &id);
        cause(&mut s, case);
        // Refused at once, and answered with its cause, before the wake records it.
        assert!(
            !s.push_call_current(&key, call, t("11:21")).unwrap(),
            "{case}"
        );
        s.push_answered(
            &key,
            call,
            PushAnswer::NotRun(NotRun::NotCurrent),
            t("11:21"),
        )
        .unwrap();
        assert_not_sent(&s, &id, "the local fix", Some(why(case)));
    }
}

#[test]
fn a_cause_after_git_started_keeps_the_push_outcome() {
    for case in CAUSES {
        let (mut s, coder) = ready();
        let id = propose(&mut s, &coder);
        let (key, call) = approve(&mut s, &id);
        assert!(s.push_call_current(&key, call, t("11:12")).unwrap());
        cause(&mut s, case);
        s.wake(t("11:20")).unwrap();
        answered(&mut s, &key, call, PushAnswer::Pushed { at: commit('b') });
        assert_sent_by_remote(&s, &id);
    }
}

#[test]
fn a_deferred_push_returns_stale() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let defer = armageddon_proto::local_api::proposals::DeferProposal {
        id: id.clone(),
        until: armageddon_proto::local_api::proposals::Defer::Time {
            at: t("11:30").into(),
        },
    };
    s.defer(&defer, t("11:11")).unwrap();
    cause(&mut s, "checkout");
    assert!(matches!(state(&s, &id), ProposalState::Deferred { .. }));
    s.wake(t("11:30")).unwrap();
    // Stale since its cause, not since its return.
    let ProposalState::Stale { since, .. } = state(&s, &id) else {
        panic!("{:?}", state(&s, &id))
    };
    assert_eq!(since, t("11:20").into());
}

#[test]
fn older_or_unrelated_evidence_never_stales_a_push() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let mut old = cause_event("head");
    old["occurred_at"] = json!("2026-12-15T11:00:00Z");
    ingest(&mut s, old);
    // The failed pipeline itself, and the same head, again.
    let mut same = cause_event("pipeline");
    same["subject"] = json!(PIPELINE);
    ingest(&mut s, same);
    let mut head = cause_event("head");
    head["id"] = json!("gitlab:mr:120:same");
    head["fields"]["head_sha"] = json!(sha('a'));
    ingest(&mut s, head);
    let mut elsewhere = cause_event("merged");
    elsewhere["subject"] = json!("gitlab:mr:pay/api!121");
    ingest(&mut s, elsewhere);
    // A deleted event, and a state that isn't a change's.
    let mut deleted = cause_event("merged");
    deleted["id"] = json!("gitlab:mr:120:deleted");
    deleted["deleted"] = json!(true);
    ingest(&mut s, deleted);
    let mut ticket = cause_event("state_closed");
    ticket["id"] = json!("gitlab:issue:120");
    ticket["kind"] = json!("issue.updated");
    ingest(&mut s, ticket);
    assert_eq!(state(&s, &id), ProposalState::Pending);
    let n: i64 = s
        .connection()
        .query_row(
            "SELECT count(*) FROM pushes WHERE stale_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(n, 1);
}

#[test]
fn only_the_first_cause_is_kept() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    // A consent queued behind a cause the store already has changes nothing.
    cause(&mut s, "disabled");
    cause(&mut s, "closed");
    cause(&mut s, "checkout");
    s.wake(t("11:20")).unwrap();
    let why: String = s
        .connection()
        .query_row("SELECT stale_why FROM pushes", [], |r| r.get(0))
        .unwrap();
    assert_eq!(why, "closed");
    assert!(
        s.connection()
            .execute("UPDATE pushes SET stale_why='head'", [])
            .is_err()
    );
    assert!(matches!(state(&s, &id), ProposalState::Stale { .. }));
}

#[test]
fn git_push_is_ask_or_never_and_listed_only_with_a_coder_project() {
    let mut s = world();
    declare(&mut s, declaration());
    let listed = |s: &Store| {
        s.autonomy()
            .unwrap()
            .kinds
            .iter()
            .any(|k| k.kind.as_str() == "git.push")
    };
    assert!(!listed(&s));
    let before = s.autonomy().unwrap().revision;
    let coder = enable(&mut s);
    assert_ne!(s.autonomy().unwrap().revision, before);
    let autonomy = s.autonomy().unwrap();
    let push = autonomy
        .kinds
        .iter()
        .find(|k| k.kind.as_str() == "git.push")
        .unwrap();
    assert_eq!(push.level, Level::Ask);
    let set = |s: &Store, level: Level, scope: Option<&str>| ApplyAutonomy {
        revision: s.autonomy().unwrap().revision.unwrap(),
        change: AutonomyChange::Set {
            bridge: bridge("gitlab"),
            kind: "git.push".try_into().unwrap(),
            scope: scope.map(|x| x.try_into().unwrap()),
            level,
            confirmed: false,
        },
    };
    for level in [Level::Auto, Level::Countdown { seconds: 30 }] {
        let op = set(&s, level, None);
        assert_invalid_at(s.apply_autonomy(&op, t("11:01")), "change.level");
    }
    let op = set(&s, Level::Ask, Some("project:pay/api"));
    assert_invalid_at(s.apply_autonomy(&op, t("11:01")), "change.scope");
    let op = set(&s, Level::Never, None);
    s.apply_autonomy(&op, t("11:01")).unwrap();
    s.connection()
        .execute(
            "INSERT INTO workstreams (id, title, state, created_at, updated_at)
             VALUES (?1, 'Fix !120', 'doing', 0, 0)",
            [WS],
        )
        .unwrap();
    assert_invalid_at(s.propose_push(&draft(&coder), t("11:10")), "kind");
    assert_eq!(count(&s, "pushes"), 0);
    let before = s.autonomy().unwrap().revision;
    disable(&mut s);
    assert!(!listed(&s));
    assert_ne!(s.autonomy().unwrap().revision, before);
}

#[test]
fn a_push_is_never_counted_down_even_with_a_level_saying_so() {
    let (mut s, coder) = ready();
    s.connection()
        .execute(
            "INSERT INTO autonomy_levels (bridge_id, kind, level, seconds, confirmed, set_at)
             VALUES ('gitlab','git.push','countdown',30,1,0)",
            [],
        )
        .unwrap();
    let id = propose(&mut s, &coder);
    assert_eq!(state(&s, &id), ProposalState::Pending);
    approve(&mut s, &id);
}

#[test]
fn a_push_is_approved_alone_and_exactly_as_proposed() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let group = ApproveGroup {
        items: vec![approve_params(&s, &id)],
    };
    assert_invalid_at(s.approve_group(&group, t("11:12")), "items[0].id");
    let mut edited = payload();
    edited["message"] = json!("Another message\n");
    assert_invalid_at(
        s.edit_and_approve(&edit_params(&s, &id, edited), &Accept, t("11:12")),
        "id",
    );
    assert_eq!(state(&s, &id), ProposalState::Pending);
}

#[test]
fn the_schema_pushes_once_and_answers_once() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    let c = s.connection();
    assert!(
        c.execute("UPDATE local_calls SET pushed_at=pushed_at+1", [])
            .is_err()
    );
    assert!(
        c.execute("UPDATE local_calls SET pushed_at=NULL", [])
            .is_err()
    );
    assert!(c.execute("UPDATE actions SET local=0", []).is_err());
    assert!(c.execute("DELETE FROM local_calls", []).is_err());
    answered(&mut s, &key, call, PushAnswer::Refused("no".into()));
    assert!(
        s.connection()
            .execute("UPDATE local_calls SET answer='pushed'", [])
            .is_err()
    );
    // A bridge action is never local, and has no Push.
    let reply = reply(&mut s, "bridge");
    let approved = s.approve(&approve_params(&s, &reply), t("11:14")).unwrap();
    assert_eq!(pushes(&approved.effects), 0);
    let key: String = s
        .connection()
        .query_row(
            "SELECT idempotency_key FROM actions WHERE local=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        s.connection()
            .execute(
                "INSERT INTO local_calls(idempotency_key,n,calling,pushed_at) VALUES(?1,1,'push',1)",
                [&key],
            )
            .is_err()
    );
    let c = s.connection();
    // A Push is never in flight unrecorded.
    raises(
        c,
        &format!("INSERT INTO local_calls(idempotency_key,n,calling) VALUES('{key}',1,'push')"),
        "CHECK constraint failed",
    );
    c.execute(
        "INSERT INTO local_calls(idempotency_key,n,calling) VALUES(?1,1,'remote_ref')",
        [&key],
    )
    .unwrap();
    raises(
        c,
        "UPDATE local_calls SET pushed_at=1 WHERE pushed_at IS NULL",
        "only git.push pushes",
    );
    raises(
        c,
        "CREATE TEMP TABLE copy AS SELECT * FROM actions WHERE local=0;
         UPDATE copy SET idempotency_key='act_01JFN00000000000000000000Z', local=1;
         INSERT INTO actions SELECT * FROM copy;",
        "only git.push is a local action",
    );
    raises(c, "DELETE FROM pushes", "a push is kept");
    raises(
        c,
        &format!(
            "INSERT INTO pushes SELECT '{reply}',bridge_id,coder_id,session,project,
               change,pipeline,base,new,branch,remote,evidence_at,created_at,NULL,NULL FROM pushes"
        ),
        "a push is its own git.push proposal",
    );
}

#[track_caller]
fn raises(c: &rusqlite::Connection, sql: &str, message: &str) {
    let error = c.execute_batch(sql).unwrap_err().to_string();
    assert!(error.contains(message), "{error}");
}

#[test]
fn a_new_sender_withdraws_a_push_before_git_starts() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    let mut h = declaration();
    h["account"]["id"] = json!("someone-else");
    declare(&mut s, h);
    assert!(!s.push_call_current(&key, call, t("11:13")).unwrap());
    s.push_answered(
        &key,
        call,
        PushAnswer::NotRun(NotRun::NotCurrent),
        t("11:13"),
    )
    .unwrap();
    assert!(
        matches!(state(&s, &id), ProposalState::Withdrawn { .. }),
        "{:?}",
        state(&s, &id)
    );
}

#[test]
fn an_orphaned_push_never_starts() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    // As an upgrade that can't vouch for open actions orphans them.
    s.connection()
        .execute("UPDATE actions SET orphaned_at=1", [])
        .unwrap();
    assert!(!s.push_call_current(&key, call, t("11:13")).unwrap());
}

#[test]
fn a_removed_bridge_withdraws_an_approved_push_before_git_starts() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    assert!(s.mark_bridge_removing(&bridge("gitlab")).unwrap());
    assert!(!s.push_call_current(&key, call, t("11:13")).unwrap());
    s.push_answered(
        &key,
        call,
        PushAnswer::NotRun(NotRun::NotCurrent),
        t("11:13"),
    )
    .unwrap();
    assert!(matches!(state(&s, &id), ProposalState::Withdrawn { .. }));
}

// The merge request's head: the review cards' own proposal_heads.

/// A head report for the merge request: `sha` at `occurred`, received at `seen`.
fn head_at(s: &mut Store, id: &str, sha_of: char, occurred: &str, seen: &str) {
    let mut e = cause_event("head");
    e["id"] = json!(id);
    e["occurred_at"] = json!(format!("2026-12-15T{occurred}:00Z"));
    e["fields"]["head_sha"] = json!(sha(sha_of));
    at(s, e, seen);
}

fn at(s: &mut Store, event: Value, seen: &str) {
    let event: Event = serde_json::from_value(event).unwrap();
    let response = s
        .ingest_events(&bridge("gitlab"), &[PerItem::Valid(event)], t(seen))
        .unwrap()
        .0;
    assert!(response.rejected.is_empty(), "{:?}", response.rejected);
}

#[test]
fn a_head_moved_after_its_evidence_stales_a_push_when_drafted() {
    let (mut s, coder) = ready();
    // Read with its evidence (11:05): its base.
    head_at(&mut s, "gitlab:mr:120:a", 'a', "11:04", "11:06");
    head_at(&mut s, "gitlab:mr:120:d", 'd', "11:06", "11:07");
    let id = propose(&mut s, &coder);
    let ProposalState::Stale { since, changed } = state(&s, &id) else {
        panic!("{:?}", state(&s, &id))
    };
    assert_eq!((since, changed.as_str()), (t("11:07").into(), CHANGE));
    // It holds no checkout.
    let mut next = payload();
    next["base"] = json!(sha('d'));
    let next = s
        .propose_push(&draft_with(&coder, SESSION, next), t("11:11"))
        .unwrap()
        .0;
    assert_eq!(state(&s, &next), ProposalState::Pending);
}

#[test]
fn a_head_before_its_evidence_or_at_its_base_never_stales_a_push() {
    let (mut s, coder) = ready();
    head_at(&mut s, "gitlab:mr:120:old", 'd', "11:04", "11:06");
    head_at(&mut s, "gitlab:mr:120:a", 'a', "11:05", "11:06");
    let id = propose(&mut s, &coder);
    head_at(&mut s, "gitlab:mr:120:a2", 'a', "11:20", "11:20");
    assert_eq!(state(&s, &id), ProposalState::Pending);
    let (key, call) = approve(&mut s, &id);
    assert!(s.push_call_current(&key, call, t("11:21")).unwrap());
}

#[test]
fn two_heads_at_one_instant_stale_an_approved_push() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    head_at(&mut s, "gitlab:mr:120:a", 'a', "11:20", "11:20");
    assert!(s.push_call_current(&key, call, t("11:20")).unwrap());
    head_at(&mut s, "gitlab:mr:120:d", 'd', "11:20", "11:21");
    assert!(!s.push_call_current(&key, call, t("11:21")).unwrap());
    s.push_answered(
        &key,
        call,
        PushAnswer::NotRun(NotRun::NotCurrent),
        t("11:21"),
    )
    .unwrap();
    assert_not_sent(&s, &id, "the local fix", Some("head"));
}

#[test]
fn a_push_stale_by_its_head_frees_its_checkout_even_failed() {
    let (mut s, coder) = ready();
    let first = propose(&mut s, &coder);
    force(&mut s, &first, &busy_failed(), t("11:16"));
    assert_eq!(
        refused(s.propose_push(&draft(&coder), t("11:17"))).code,
        Conflict
    );
    head_at(&mut s, "gitlab:mr:120:d", 'd', "11:17", "11:17");
    // Failed, it keeps its state, but you may no longer approve it.
    assert_eq!(state(&s, &first), busy_failed());
    assert_eq!(
        refused(s.approve(&approve_params(&s, &first), t("11:18"))).code,
        Conflict
    );
    s.propose_push(&draft(&coder), t("11:18")).unwrap();
}

/// Closes the merge request (received at `seen`) and moves its head, in the order asked.
fn closed_and_moved(s: &mut Store, head_first: bool) {
    if head_first {
        head_at(s, "gitlab:mr:120:d", 'd', "11:20", "11:20");
        at(s, cause_event("closed"), "11:21");
    } else {
        at(s, cause_event("closed"), "11:20");
        head_at(s, "gitlab:mr:120:d", 'd', "11:20", "11:21");
    }
}

#[test]
fn a_push_keeps_its_first_cause_head_or_another() {
    for (head_first, why) in [(true, "head"), (false, "closed")] {
        let (mut s, coder) = ready();
        let id = propose(&mut s, &coder);
        let (key, call) = approve(&mut s, &id);
        closed_and_moved(&mut s, head_first);
        s.push_answered(
            &key,
            call,
            PushAnswer::NotRun(NotRun::NotCurrent),
            t("11:22"),
        )
        .unwrap();
        assert_not_sent(&s, &id, "the local fix", Some(why));
        // A waiting card is stale since its first cause, read again too.
        let (mut s, coder) = ready();
        let id = propose(&mut s, &coder);
        closed_and_moved(&mut s, head_first);
        let ProposalState::Stale { since, .. } = state(&s, &id) else {
            panic!("{why}")
        };
        assert_eq!(since, t("11:20").into(), "{why}");
        let row = super::super::load(s.connection(), &id).unwrap().unwrap();
        let again = super::super::push::stale(s.connection(), &row, t("11:30")).unwrap();
        assert!(
            matches!(again, Some(ProposalState::Stale { since, .. }) if since == t("11:20").into()),
            "{why}: {again:?}"
        );
    }
}

#[test]
fn a_deferred_push_returns_stale_since_its_first_cause_even_after_its_head() {
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let defer = armageddon_proto::local_api::proposals::DeferProposal {
        id: id.clone(),
        until: armageddon_proto::local_api::proposals::Defer::Time {
            at: t("11:30").into(),
        },
    };
    s.defer(&defer, t("11:11")).unwrap();
    closed_and_moved(&mut s, false);
    assert!(matches!(state(&s, &id), ProposalState::Deferred { .. }));
    s.wake(t("11:30")).unwrap();
    let ProposalState::Stale { since, .. } = state(&s, &id) else {
        panic!("{:?}", state(&s, &id))
    };
    assert_eq!(since, t("11:20").into());
}

#[test]
fn a_lost_push_keeps_gits_words_cleaned_on_the_unknown_card_and_activity() {
    use armageddon_proto::local_api::activity::{ActivityFilter, Happened, ListActivity};
    use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
    use armageddon_proto::local_api::proposals::AnswerUnknown;

    // 1) Lost with git stderr + BiDi/control chars -> cleaned on card, Activity, and local_calls.
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    let _ = answered(
        &mut s,
        &key,
        call,
        PushAnswer::Lost("Permission denied (publickey)\r\n\u{202E}fatal: could not read".into()),
    );
    let want = "Permission denied (publickey) fatal: could not read";
    let stored: Option<String> = s
        .connection()
        .query_row(
            "SELECT text FROM local_calls WHERE idempotency_key = ?1",
            [key.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored.as_deref(), Some(want));
    assert!(matches!(
        state(&s, &id),
        ProposalState::Unknown {
            reason: Some(ref r),
            ..
        } if r == want
    ));
    let acts = s
        .activity(&ListActivity {
            filter: ActivityFilter::AsYou,
            ..Default::default()
        })
        .unwrap()
        .items;
    assert_eq!(acts.len(), 1);
    let Happened::Action { proposal, .. } = &acts[0].item else {
        panic!("{:?}", acts[0]);
    };
    assert!(matches!(
        &proposal.state,
        ProposalState::Unknown {
            reason: Some(r),
            ..
        } if r == want
    ));
    // Answering No still moves to Failed { error: None, confirmed: You }.
    s.answer_unknown(
        &AnswerUnknown {
            id: id.clone(),
            posted: false,
        },
        t("11:16"),
    )
    .unwrap();
    assert!(matches!(
        state(&s, &id),
        ProposalState::Failed {
            error: None,
            confirmed: ConfirmedBy::You,
            ..
        }
    ));

    // 2) Overlong lost words are cut to MAX_LABEL_CHARS with ellipsis.
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    let long = "x".repeat(MAX_LABEL_CHARS + 50);
    let _ = answered(&mut s, &key, call, PushAnswer::Lost(long));
    let ProposalState::Unknown {
        reason: Some(reason),
        ..
    } = state(&s, &id)
    else {
        panic!("{:?}", state(&s, &id));
    };
    assert_eq!(reason.chars().count(), MAX_LABEL_CHARS);
    assert!(reason.ends_with('…'));

    // Later RemoteRef confirming `new` settles to Sent (dropping Unknown).
    let read_call: u32 = s
        .connection()
        .query_row(
            "SELECT n FROM local_calls WHERE idempotency_key = ?1",
            [key.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    s.remote_ref_answered(&key, read_call, RefAnswer::At(commit('b')), t("11:17"))
        .unwrap();
    assert!(matches!(
        state(&s, &id),
        ProposalState::Sent {
            confirmed: ConfirmedBy::Remote,
            ..
        }
    ));

    // 3) Blank / control-only Lost stores NULL and omits `reason` on the wire.
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    let _ = answered(
        &mut s,
        &key,
        call,
        PushAnswer::Lost("  \u{202E}\r\n\t ".into()),
    );
    let stored: Option<String> = s
        .connection()
        .query_row(
            "SELECT text FROM local_calls WHERE idempotency_key = ?1",
            [key.as_str()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(stored, None);
    let st = state(&s, &id);
    assert!(matches!(st, ProposalState::Unknown { reason: None, .. }));
    assert!(serde_json::to_value(&st).unwrap().get("reason").is_none());

    // 4) Daemon restart mid-push (`resume`) and Pushed at wrong sha keep `reason: None`.
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let _ = approve(&mut s, &id);
    s.resume(t("11:16")).unwrap();
    assert!(matches!(
        state(&s, &id),
        ProposalState::Unknown { reason: None, .. }
    ));

    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    let _ = answered(
        &mut s,
        &key,
        call,
        PushAnswer::Pushed {
            at: "d".repeat(40).parse().unwrap(),
        },
    );
    assert!(matches!(
        state(&s, &id),
        ProposalState::Unknown { reason: None, .. }
    ));

    // 5) Even an uncleaned or control-only `local_calls.text` row on disk is cleaned on read.
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    let _ = answered(&mut s, &key, call, PushAnswer::Lost("ok".into()));
    let dirty = format!("raw\r\n\u{202E}{}", "z".repeat(MAX_LABEL_CHARS + 20));
    s.connection()
        .execute(
            "UPDATE local_calls SET text = ?1 WHERE idempotency_key = ?2",
            rusqlite::params![dirty, key.as_str()],
        )
        .unwrap();
    let ProposalState::Unknown {
        reason: Some(reason),
        ..
    } = s.action_state(&key).unwrap().unwrap()
    else {
        panic!("{:?}", s.action_state(&key));
    };
    assert_eq!(reason.chars().count(), MAX_LABEL_CHARS);
    assert!(reason.ends_with('…'));
    assert!(!reason.contains('\u{202E}'));
    assert!(!reason.contains('\n'));
    s.connection()
        .execute(
            "UPDATE local_calls SET text = ' \u{202E}\n\t ' WHERE idempotency_key = ?1",
            [key.as_str()],
        )
        .unwrap();
    assert!(matches!(
        s.action_state(&key).unwrap().unwrap(),
        ProposalState::Unknown { reason: None, .. }
    ));
}

#[test]
fn never_rules_stop_git_push_at_propose_reeval_start_and_dispatch_and_draft_is_refused() {
    use armageddon_proto::local_api::proposals::SaveDraft;
    use armageddon_proto::local_api::rules::{AddRule, RulePart, SetRuleEnabled};

    let add_never = |s: &mut Store, name: &str, target: &str, enabled: bool| {
        s.add_rule(
            &AddRule {
                name: name.into(),
                does: serde_json::from_value::<RulePart>(json!({
                    "does": "never",
                    "bridge": "gitlab",
                    "target": target,
                }))
                .unwrap(),
                enabled,
            },
            t("11:09"),
        )
        .unwrap()
    };

    // 1) `propose_push` refuses a `never` rule on `change` AND persists `rules.applied`.
    let (mut s, coder) = ready();
    let (r_change, _) = add_never(&mut s, "No push to MR", "gitlab:mr:pay/api!120", true);
    assert_invalid_at(s.propose_push(&draft(&coder), t("11:10")), "payload.change");
    let got = s
        .rules_book()
        .unwrap()
        .rules
        .into_iter()
        .find(|r| r.id == r_change.id)
        .unwrap();
    assert_eq!(got.applied, 1);

    // 2) `propose_push` also refuses a `never` rule on `project` AND persists `rules.applied`.
    let (mut s, coder) = ready();
    let (r_proj, _) = add_never(&mut s, "No push to project", "gitlab:project:pay/api", true);
    assert_invalid_at(
        s.propose_push(&draft(&coder), t("11:10")),
        "payload.project",
    );
    let got = s
        .rules_book()
        .unwrap()
        .rules
        .into_iter()
        .find(|r| r.id == r_proj.id)
        .unwrap();
    assert_eq!(got.applied, 1);

    // 3) `reeval::on` hides an existing pending `git.push` when a `never` rule targets `project`,
    // and `reeval::off` keeps it hidden while another `never` rule on `change` covers it.
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (r_proj, out) = add_never(&mut s, "Freeze project", "gitlab:project:pay/api", true);
    assert_eq!(out.withdrawn, vec![id.clone()]);
    assert!(matches!(
        state(&s, &id),
        ProposalState::Hidden { ref rule } if rule.id == r_proj.id
    ));
    let (r_change, _) = add_never(&mut s, "Freeze MR", "gitlab:mr:pay/api!120", true);
    let (_, out) = s
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r_proj.id.clone(),
                version: r_proj.version,
                enabled: false,
            },
            t("11:12"),
        )
        .unwrap();
    assert!(out.returned.is_empty());
    assert!(matches!(
        state(&s, &id),
        ProposalState::Hidden { ref rule } if rule.id == r_change.id
    ));
    // And re-enabling `r_proj` then turning off `r_change` keeps it hidden under `r_proj`.
    let (r_proj, _) = s
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r_proj.id.clone(),
                version: r_proj.version + 1,
                enabled: true,
            },
            t("11:13"),
        )
        .unwrap();
    let (_, out) = s
        .set_rule_enabled(
            &SetRuleEnabled {
                id: r_change.id.clone(),
                version: r_change.version,
                enabled: false,
            },
            t("11:14"),
        )
        .unwrap();
    assert!(out.returned.is_empty());
    assert!(matches!(
        state(&s, &id),
        ProposalState::Hidden { ref rule } if rule.id == r_proj.id
    ));

    // 4) `executor::local::start`: a `never` rule added before approving a failed/retriable push
    // settles `NotSent` with `RULE` precondition and emits NO `Effect::Push`.
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    let _ = answered(&mut s, &key, call, PushAnswer::Refused("hook".into()));
    assert!(matches!(state(&s, &id), ProposalState::Failed { .. }));
    let (r_proj, _) = add_never(&mut s, "Block retry", "gitlab:project:pay/api", true);
    let approved = s.approve(&approve_params(&s, &id), t("11:16")).unwrap();
    assert!(
        approved.effects.is_empty(),
        "must not emit Effect::Push: {:?}",
        approved.effects
    );
    assert_not_sent(&s, &id, "rule", Some("Block retry"));
    let got = s
        .rules_book()
        .unwrap()
        .rules
        .into_iter()
        .find(|r| r.id == r_proj.id)
        .unwrap();
    assert_eq!(got.applied, 1);

    // 5) `push_call_current` returns `false` when bridge disabled (`enabled = 0`) OR when a
    // `never` rule is added mid-flight, and `NotRun(NotCurrent)` settles `NotSent` with `RULE`.
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    let (key, call) = approve(&mut s, &id);
    assert!(s.push_call_current(&key, call, t("11:15")).unwrap());
    s.set_bridge_enabled(&bridge("gitlab"), false, t("11:15"))
        .unwrap();
    assert!(!s.push_call_current(&key, call, t("11:15")).unwrap());
    s.set_bridge_enabled(&bridge("gitlab"), true, t("11:15"))
        .unwrap();
    assert!(s.push_call_current(&key, call, t("11:15")).unwrap());
    let (r_mid, _) = add_never(&mut s, "Stop in flight", "gitlab:project:pay/api", true);
    assert!(!s.push_call_current(&key, call, t("11:15")).unwrap());
    // Read-only `push_call_current` must not increment `applied`.
    let got = s
        .rules_book()
        .unwrap()
        .rules
        .into_iter()
        .find(|r| r.id == r_mid.id)
        .unwrap();
    assert_eq!(got.applied, 0);
    s.push_answered(
        &key,
        call,
        PushAnswer::NotRun(NotRun::NotCurrent),
        t("11:16"),
    )
    .unwrap();
    assert_not_sent(&s, &id, "rule", Some("Stop in flight"));

    // 6) `save_draft` refuses `git.push` (matching `edit_and_approve`).
    let (mut s, coder) = ready();
    let id = propose(&mut s, &coder);
    assert_invalid_at(
        s.save_draft(
            &SaveDraft {
                id: id.clone(),
                base_revision: 1,
                payload: Some(json!({"branch": "other"})),
            },
            t("11:12"),
        ),
        "id",
    );
}

#[test]
fn a_store_error_during_propose_push_rolls_back_without_orphaning_a_proposal() {
    let (mut s, coder) = ready();
    let before = dump(&s);
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_pushes_insert BEFORE INSERT ON pushes
             BEGIN SELECT RAISE(ABORT, 'injected pushes failure'); END;",
        )
        .unwrap();
    let err = s.propose_push(&draft(&coder), t("11:10")).unwrap_err();
    assert!(
        matches!(err, CallError::Store(_)),
        "expected Store error, got {err:?}"
    );
    s.connection()
        .execute_batch("DROP TRIGGER temp.fail_pushes_insert;")
        .unwrap();
    let proposals: i64 = s
        .connection()
        .query_row("SELECT count(*) FROM proposals", [], |r| r.get(0))
        .unwrap();
    assert_eq!(proposals, 0, "must not leave an orphaned proposals row");
    assert_eq!(dump(&s), before);
}
