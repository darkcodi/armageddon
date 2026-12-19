//! Private sent-message fixtures. The inference projection is deterministic.
use super::{results::push, workstreams::new_ws, *};
use crate::store::{
    CommitmentBatch, CommitmentInput, CommitmentPage, LedgerCharge, LedgerReservation, TriageWrite,
    events::last_change,
};
use armageddon_proto::local_api::{
    agents::settings::{PutAgentSettings, RoleSettings},
    proposals::AgentRole,
};

const ROOT: &str = "slack:msg:private:root";
const WORDS: &str = "I'll review by Wednesday.";

fn declare(s: &mut Store, id: &str, system: &str, actor: &str, kinds: Value) {
    let mut h = serde_json::to_value(hello(system, world_kinds(system))).unwrap();
    h["account"] = json!({"id":actor});
    h["event_kinds"] = kinds;
    s.set_hello(&bridge(id), &serde_json::from_value(h).unwrap(), t("11:18"))
        .unwrap();
}
fn slack(s: &mut Store) {
    declare(
        s,
        "slack",
        "slack",
        "ME",
        json!(["message.thread_reply", "message.mention"]),
    );
}
fn setup(s: &mut Store) {
    slack(s);
    new_ws(s, "PAY", &[ROOT], t("11:19"));
    s.begin_intake().unwrap();
}
fn ready() -> Store {
    let mut s = world();
    setup(&mut s);
    s
}
fn sent(n: usize) -> Value {
    json!({"id":format!("slack:msg:private:{n}"),"subject":ROOT,"scope":"c","kind":"message.thread_reply","actor":{"id":"ME","name":"me","is_me":true},"text":WORDS,"occurred_at":"2026-12-15T11:30:00Z"})
}
fn report(s: &mut Store, events: Vec<Value>) {
    push(s, "slack", events, t("11:32"));
}
fn write(s: &Store) -> TriageWrite {
    TriageWrite {
        through: last_change(s.connection()).unwrap(),
        events: Vec::new(),
        at: t("11:33").into(),
        record: "opaque".into(),
        decisions: Vec::new(),
    }
}
fn triage(s: &mut Store) -> bool {
    let q = s.record_triage_with_work(&write(s), |_| false).unwrap();
    assert!(q.reviews.is_empty());
    q.commitments
}
fn page(s: &Store) -> CommitmentPage {
    s.commitment_work(None, 100).unwrap().unwrap()
}
fn batch(rows: &[CommitmentInput]) -> Option<CommitmentBatch> {
    let first = rows.first()?;
    Some(CommitmentBatch {
        bridge: first.message.bridge.clone(),
        registration: first.registration,
        members: rows
            .iter()
            .map(|r| (r.message.event.id.clone(), r.message.revision))
            .collect(),
        digest: [99; 32],
    })
}
fn settings(s: &Store) -> RoleSettings {
    s.agent_settings()
        .unwrap()
        .roles
        .into_iter()
        .find(|r| r.role == AgentRole::Summarize)
        .unwrap()
}
fn reserve(s: &mut Store, id: &str) {
    s.ledger_reserve(&LedgerReservation {
        run: id.into(),
        role: AgentRole::Summarize,
        most: None,
        at: t("11:34").into(),
        session: None,
    })
    .unwrap();
}
fn charge(s: &mut Store, id: &str, failed: bool) {
    s.ledger_charge(
        id,
        &LedgerCharge {
            usd: 10,
            at: t("11:36").into(),
            failed,
            session_total: None,
            estimated: false,
        },
    )
    .unwrap();
}

#[test]
fn mine_crosses_only_the_committed_range_even_when_the_model_saw_nothing() {
    let mut s = ready();
    report(&mut s, vec![sent(1)]);
    let first = write(&s);
    report(&mut s, vec![sent(2)]);
    assert!(s.commitment_work(None, 25).unwrap().is_none());
    s.connection().execute_batch("CREATE TEMP TRIGGER refuse BEFORE UPDATE OF cursor ON agent_intake BEGIN SELECT RAISE(ABORT,'late'); END;").unwrap();
    assert!(s.record_triage_with_work(&first, |_| false).is_err());
    assert!(s.commitment_work(None, 25).unwrap().is_none());
    s.connection().execute_batch("DROP TRIGGER refuse").unwrap();
    assert!(
        s.record_triage_with_work(&first, |_| false)
            .unwrap()
            .commitments
    );
    assert_eq!(page(&s).through, first.through);
    assert!(s.record_triage_with_work(&first, |_| false).is_err());
    assert!(triage(&mut s));
    let p = page(&s);
    assert_eq!(p.rows.len(), 2);
    assert_eq!(
        p.rows[0].message.event.text.as_ref().unwrap().as_str(),
        WORDS
    );
    assert_eq!(p.rows[0].seq, first.through);
    assert_eq!(p.rows[1].seq, p.through);
    assert_eq!(count(&s, "commitments"), 0);
}

#[test]
fn v35_never_adopts_history_and_recovery_cannot_reopen_an_unacknowledged_claim() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v35.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    report(&mut s, vec![sent(1)]);
    s.connection()
        .execute_batch(wire_migration::UNDO_V36)
        .unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert!(!triage(&mut s));
    new_ws(&mut s, "fresh", &["slack:msg:private:other"], t("11:19"));
    let mut next = sent(2);
    next["subject"] = json!("slack:msg:private:other");
    report(&mut s, vec![sent(1), next]);
    assert!(triage(&mut s));
    let p = page(&s);
    assert_eq!(p.rows.len(), 1);
    let b = batch(&p.rows).unwrap();
    let role = settings(&s);
    reserve(&mut s, "first");
    s.claim_commitments(&b, "first", &role, t("11:35"), batch)
        .unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert!(s.commitment_work(None, 25).unwrap().is_none());
    assert_eq!(s.interrupt_commitments(1).unwrap(), 1);
    assert_eq!(s.interrupt_commitments(1).unwrap(), 0);
    assert!(
        s.claim_commitments(&b, "first", &role, t("11:35"), batch)
            .is_err()
    );
    assert_eq!(count(&s, "commitment_intake"), 0);
    assert!(
        s.ledger_since(t("11:30").into()).unwrap()[0]
            .charge
            .is_none()
    );
}

#[test]
fn a_claim_requires_exact_projection_order_and_open_summarize_reservation() {
    let mut s = ready();
    report(&mut s, vec![sent(1), sent(2)]);
    assert!(triage(&mut s));
    let rows = page(&s).rows;
    let b = batch(&rows).unwrap();
    let role = settings(&s);
    let now = t("11:35");
    assert!(s.claim_commitments(&b, "run", &role, now, batch).is_err());
    reserve(&mut s, "failed");
    charge(&mut s, "failed", true);
    assert!(
        s.claim_commitments(&b, "failed", &role, now, batch)
            .is_err()
    );
    reserve(&mut s, "run");
    for field in ["reverse", "repeat", "rev", "source", "digest"] {
        let mut bad = b.clone();
        match field {
            "reverse" => bad.members.reverse(),
            "repeat" => bad.members[1] = bad.members[0].clone(),
            "rev" => bad.members[0].1 += 1,
            "source" => bad.registration = [0; 16],
            _ => bad.digest = [0; 32],
        }
        assert!(
            s.claim_commitments(&bad, "run", &role, now, batch).is_err(),
            "{field}"
        );
    }
    assert!(
        s.claim_commitments(&b, "run", &role, now, |_| None)
            .is_err()
    );
    let mut changed = role.clone();
    changed.at_once += 1;
    assert!(
        s.claim_commitments(&b, "run", &changed, now, batch)
            .is_err()
    );
    assert_eq!(page(&s).rows.len(), 2);
    let claim = s.claim_commitments(&b, "run", &role, now, batch).unwrap();
    assert!(claim.batch == b);
    s.skip_commitments(&[rows[0].seq]).unwrap();
    assert_eq!(count(&s, "commitment_intake"), 2);
    s.abandon_commitments("run").unwrap();
    s.abandon_commitments("run").unwrap();
    assert_eq!(count(&s, "commitment_intake"), 0);
    assert!(s.commitment_work(None, 25).unwrap().is_none());
}

#[test]
fn only_whole_own_current_messages_in_one_active_thread_or_issue_enter() {
    let mut s = ready();
    declare(
        &mut s,
        "jira",
        "jira",
        "me-jira",
        json!(["ticket.commented"]),
    );
    new_ws(&mut s, "issue", &["jira:issue:PAY-99"], t("11:19"));
    let mut invalid = Vec::new();
    for (n, (key, value)) in [
        ("subject", json!("slack:msg:other:wrong")),
        ("kind", json!("message.channel")),
        ("scope", json!("unknown")),
        ("occurred_at", json!("2026-12-15T07:59:59Z")),
        ("truncated", json!(true)),
        ("text", json!(" ")),
        ("text", json!("a".repeat(501))),
        ("text_format", json!("markdown")),
        (
            "actor",
            json!({"id":"ME","name":"me","is_me":true,"is_bot":true}),
        ),
        ("actor", json!({"id":"ME","name":"me"})),
        ("actor", json!({"id":"other","name":"other","is_me":true})),
        ("request_id", json!("req_01M9WPRWJ0QZ3DANRQP3HAHVDZ")),
        ("deleted", json!(true)),
    ]
    .into_iter()
    .enumerate()
    {
        let mut e = sent(n);
        e[key] = value;
        invalid.push(e);
    }
    report(&mut s, invalid);
    assert!(!triage(&mut s));
    push(
        &mut s,
        "jira",
        vec![
            json!({"id":"jira:comment:99","subject":"jira:issue:PAY-99","scope":"c",
        "kind":"ticket.commented","text":WORDS,"actor":{"id":"me-jira","name":"me","is_me":true},
        "occurred_at":"2026-12-15T11:30:00Z"}),
        ],
        t("11:32"),
    );
    assert!(triage(&mut s));
    let p = page(&s);
    assert_eq!(p.rows.len(), 1);
    assert_eq!(p.rows[0].message.bridge, bridge("jira"));
}

#[test]
fn losing_a_grant_or_editing_a_message_is_final_even_if_it_returns() {
    for loss in [
        "sender",
        "declaration",
        "disabled",
        "link",
        "scope",
        "permission",
        "edit",
        "metadata",
        "delete",
    ] {
        let mut s = ready();
        report(&mut s, vec![sent(1)]);
        assert!(triage(&mut s));
        let b = batch(&page(&s).rows).unwrap();
        match loss {
            "disabled" => {
                for enabled in [false, true] {
                    s.set_bridge_enabled(&bridge("slack"), enabled, t("11:19"))
                        .unwrap();
                }
            }
            "permission" => {
                for n in [0, 1] {
                    let mut settings = s.agent_settings().unwrap();
                    settings
                        .roles
                        .iter_mut()
                        .find(|r| r.role == AgentRole::Summarize)
                        .unwrap()
                        .at_once = n;
                    s.put_agent_settings(&PutAgentSettings { settings })
                        .unwrap();
                }
            }
            "link" => {
                new_ws(&mut s, "another", &[ROOT], t("11:33"));
            }
            "sender" => declare(
                &mut s,
                "slack",
                "slack",
                "OTHER",
                json!(["message.thread_reply"]),
            ),
            "declaration" => declare(&mut s, "slack", "slack", "ME", json!([])),
            "scope" => {
                s.connection()
                    .execute("DELETE FROM scopes WHERE bridge_id='slack'", [])
                    .unwrap();
            }
            _ => {
                let mut e = sent(1);
                if loss == "delete" {
                    e["deleted"] = json!(true);
                } else if loss == "edit" {
                    e["text"] = json!("other");
                } else {
                    e["actor"]["id"] = json!("OTHER");
                }
                report(&mut s, vec![e]);
            }
        }
        slack(&mut s);
        report(&mut s, vec![sent(1)]);
        reserve(&mut s, "run");
        assert!(
            s.claim_commitments(&b, "run", &settings(&s), t("11:35"), batch)
                .is_err(),
            "{loss}"
        );
        assert!(s.commitment_work(None, 25).unwrap().is_none(), "{loss}");
    }
}

#[test]
fn no_catch_up_on_enablement_first_link_or_duplicates() {
    let mut s = world();
    s.begin_intake().unwrap();
    report(&mut s, vec![sent(1)]);
    slack(&mut s);
    report(&mut s, vec![sent(2)]);
    new_ws(&mut s, "fresh", &[ROOT], t("11:19"));
    report(&mut s, vec![sent(1), sent(2)]);
    assert!(!triage(&mut s));
    report(&mut s, vec![sent(3), sent(3)]);
    assert!(triage(&mut s));
    assert_eq!(page(&s).rows.len(), 1);
    let mut other = s
        .bridges()
        .unwrap()
        .into_iter()
        .find(|b| b.id == bridge("slack"))
        .unwrap();
    other.id = bridge("slack2");
    s.insert_bridge(&other).unwrap();
    declare(
        &mut s,
        "slack2",
        "slack",
        "ME",
        json!(["message.thread_reply"]),
    );
    let filtered = page(&s);
    assert!(filtered.rows.is_empty());
    assert_eq!(filtered.scanned, 1);
    assert_eq!(filtered.stale, vec![filtered.through]);
    s.skip_commitments(&filtered.stale).unwrap();
    report(&mut s, vec![sent(4)]);
    assert!(!triage(&mut s));
    assert!(s.commitment_work(None, 25).unwrap().is_none());
}

#[test]
fn bounded_ordered_pages_and_one_winner_after_a_late_claim_failure() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("race.db");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    report(&mut s, (0..27).map(sent).collect());
    assert!(triage(&mut s));
    let p = page(&s);
    assert_eq!((p.rows.len(), p.scanned), (25, 25));
    let next = s.commitment_work(Some(p.through), 100).unwrap().unwrap();
    assert_eq!(next.rows.len(), 2);
    assert!(next.rows[0].seq > p.through);
    assert!(s.commitment_work(Some(next.through), 25).unwrap().is_none());
    s.skip_commitments(&next.rows.iter().map(|i| i.seq).collect::<Vec<_>>())
        .unwrap();
    let b = batch(&p.rows).unwrap();
    reserve(&mut s, "first");
    reserve(&mut s, "second");
    let role = settings(&s);
    s.connection().execute_batch("CREATE TEMP TRIGGER fail BEFORE UPDATE OF n ON commitment_intake WHEN NEW.n=24 BEGIN SELECT RAISE(ABORT,'last'); END;").unwrap();
    assert!(
        s.claim_commitments(&b, "first", &role, t("11:35"), batch)
            .is_err()
    );
    assert_eq!(count(&s, "commitment_runs"), 0);
    assert_eq!(page(&s).rows.len(), 25);
    s.connection().execute_batch("DROP TRIGGER fail").unwrap();
    let mut other = Store::open(&path).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let run = |store: &mut Store, id: &str| {
        barrier.wait();
        store
            .claim_commitments(&b, id, &role, t("11:35"), batch)
            .is_ok()
    };
    std::thread::scope(|scope| {
        let first = scope.spawn(|| run(&mut s, "first"));
        let second = run(&mut other, "second");
        assert_ne!(first.join().unwrap(), second);
    });
    assert_eq!(count(&s, "commitment_runs"), 1);
    assert_eq!(s.interrupt_commitments(25).unwrap(), 1);
    assert_eq!(count(&s, "commitment_intake"), 0);
}

#[test]
fn explicit_subject_ownership_survives_a_competing_bridge_but_never_transfers() {
    use armageddon_proto::local_api::{
        search::{SearchQuery, Section},
        workstreams::{CreateWorkstream, Priority},
    };
    let mut s = world();
    slack(&mut s);
    report(&mut s, vec![sent(0)]);
    let hits = s
        .search_query(&SearchQuery {
            text: ROOT.into(),
            section: Some(Section::Refs),
            ..Default::default()
        })
        .unwrap();
    let link = hits.refs[0].workstream_link().unwrap();
    s.create_workstream(
        &CreateWorkstream {
            key: "create".try_into().unwrap(),
            title: "chosen".into(),
            priority: Priority::Normal,
            goal: None,
            links: vec![link],
        },
        t("11:33"),
    )
    .unwrap();
    let mut other = s
        .bridges()
        .unwrap()
        .into_iter()
        .find(|b| b.id == bridge("slack"))
        .unwrap();
    other.id = bridge("slack2");
    s.insert_bridge(&other).unwrap();
    declare(
        &mut s,
        "slack2",
        "slack",
        "ME",
        json!(["message.thread_reply"]),
    );
    s.begin_intake().unwrap();
    report(&mut s, vec![sent(1)]);
    push(&mut s, "slack2", vec![sent(1)], t("11:34"));
    assert!(triage(&mut s));
    assert_eq!(page(&s).rows.len(), 1);
    assert_eq!(page(&s).rows[0].message.bridge, bridge("slack"));
    declare(
        &mut s,
        "slack",
        "slack",
        "OTHER",
        json!(["message.thread_reply"]),
    );
    slack(&mut s);
    report(&mut s, vec![sent(2)]);
    assert!(!triage(&mut s));
    assert!(s.commitment_work(None, 25).unwrap().is_none());
}
mod finish;

#[test]
fn a_proven_v35_legacy_link_accepts_only_new_mail_with_its_stable_alias() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("legacy.db");
    let mut s = Store::open(&path).unwrap();
    s.insert_bridge(&Registration {
        id: bridge("slack"),
        name: "slack".into(),
        created_at: t("08:00").into(),
        enabled: true,
        removing: false,
        mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
    })
    .unwrap();
    slack(&mut s);
    new_ws(&mut s, "old", &[ROOT], t("11:18"));
    report(&mut s, vec![sent(0)]);
    s.begin_intake().unwrap();
    s.connection()
        .execute_batch(wire_migration::UNDO_V36)
        .unwrap();
    s.connection()
        .execute_batch("UPDATE bridges SET link_source=X''; UPDATE events SET link_source=X'';")
        .unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(count(&s, "commitment_legacy"), 1);
    report(&mut s, vec![sent(0), sent(1)]);
    assert!(triage(&mut s));
    let p = page(&s);
    assert_eq!(p.rows.len(), 1);
    let alias = p.rows[0].registration;
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(page(&s).rows[0].registration, alias);
    let old = s.bridges().unwrap().remove(0);
    s.mark_bridge_removing(&old.id).unwrap();
    s.forget_bridge(&old.id, t("11:19")).unwrap();
    s.insert_bridge(&old).unwrap();
    slack(&mut s);
    report(&mut s, vec![sent(2)]);
    assert!(!triage(&mut s));
    assert!(s.commitment_work(None, 25).unwrap().is_none());
}
