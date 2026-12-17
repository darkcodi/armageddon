//! Pure conversion between the private incident worker and the V40 receipt.
//! Only core sees the mapping id and validates the independent intake stamp.
use super::job;
use crate::agents::record::to_core;
use armageddon_agents::{
    SessionId,
    host::SessionRecord,
    mcp::RunRef,
    playbook::incident::{Observation, SavedSearch},
};
use armageddon_core::store::{self, AgentsError, IncidentClaim, IncidentEvidence, IncidentPending};
use armageddon_proto::{
    StandardEventKind as Kind, Timestamp,
    local_api::{AgentRole, agents::SessionState},
};

fn inconsistent() -> AgentsError {
    AgentsError::Conflict("Inconsistent incident record.".into())
}

/// Inside claim_incident's factory, compare every host field with the
/// transaction's evidence before reducing the claim to a session and text.
#[cfg_attr(not(test), expect(dead_code, reason = "for the V40 claim writer"))]
pub(super) fn queued(
    claim: &job::Claim,
    record: &SessionRecord,
    e: &IncidentEvidence,
    at: Timestamp,
    secret: &dyn Fn(&str) -> bool,
) -> Result<(store::SessionRecord, Option<String>), AgentsError> {
    if record.check_incident_marker(true).is_err()
        || record != &claim.record()
        || super::claim(claim.key.clone(), claim.candidate.clone(), e, at).as_ref() != Some(claim)
    {
        return Err(inconsistent());
    }
    let reported = &claim.alert.reported;
    if reported.as_deref().is_some_and(|text| {
        secret(text)
            || e.mapping
                .as_ref()
                .is_some_and(|m| text.contains(m.config.query.as_str().trim()))
    }) {
        return Err(inconsistent());
    }
    Ok((
        to_core(record).map_err(|_| inconsistent())?,
        reported.clone(),
    ))
}

/// Only for a receipt returned by core, which has checked the entire
/// observation, key and registration independently of the host record.
pub(super) fn expand(c: IncidentClaim) -> Result<job::Claim, AgentsError> {
    let claude = SessionId::parse(&c.claude).map_err(|_| inconsistent())?;
    let a = c.alert;
    let Some(kind @ (Kind::AlertFired | Kind::QueryThresholdBreached)) = a.kind.standard() else {
        return Err(inconsistent());
    };
    if claude.as_str() != c.claude
        || c.role.role != AgentRole::Investigator
        || c.role.at_once == 0
        || c.key.generation == 0
        || c.mapping_id.is_some() != c.mapping_revision.is_some()
        || a.revision != 1
        || a.at > c.at
        || a.revised_at > c.at
    {
        return Err(inconsistent());
    }
    Ok(job::Claim {
        source: SavedSearch {
            bridge: c.key.bridge.clone(),
            subject: c.key.subject.clone(),
            registration: c.registration,
            scope: c.scope,
        },
        key: job::IncidentKey {
            bridge: c.key.bridge,
            subject: c.key.subject,
            generation: c.key.generation,
        },
        candidate: job::Candidate {
            session: c.session,
            claude,
            role: c.role,
            at: c.at,
        },
        workstream: c.workstream,
        alert: Observation {
            event: a.event,
            revision: a.revision,
            revised_at: a.revised_at,
            kind,
            at: a.at,
            severity: a.severity,
            value: a.value,
            threshold: a.threshold,
            reported: a.reported,
        },
        settings_revision: c.settings_revision,
        mapping_revision: c.mapping_revision,
    })
}

/// Compare the exact queued record, including its JSON. Ordinary recovery
/// reconciles state and times, which would silently repair a mixed receipt.
/// For an interrupted run only the state and clock may have moved. Core
/// independently checks the waiting row and the host checks the run on exit.
#[cfg_attr(not(test), expect(dead_code, reason = "for the V40 recovery writer"))]
pub(super) fn pending(p: IncidentPending) -> Result<job::Pending, AgentsError> {
    let claim = expand(p.claim)?;
    let mut record = claim.record();
    let r = p.record.record;
    match (&p.run, r.running_since, &r.state, &p.waiting) {
        (None, None, SessionState::Queued { .. }, None) => {}
        (Some(run), Some(at), SessionState::Working { doing: None }, None)
        | (Some(run), Some(at), SessionState::NeedsYou { .. }, Some(_))
            if at >= record.started_at
                && run
                    .split_once('/')
                    .is_some_and(|(id, _)| id == record.id.as_str()) =>
        {
            record.state = r.state.clone();
            record.running_since = Some(at);
        }
        _ => return Err(inconsistent()),
    }
    if p.record.live_pid.is_some()
        || record.check_incident_marker(true).is_err()
        || to_core(&record).map_err(|_| inconsistent())? != r
    {
        return Err(inconsistent());
    }
    Ok(job::Pending {
        claim,
        record,
        run: p.run.map(RunRef),
        waiting: p.waiting,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::super::tests::{QUERY, evidence, owner, seed, t};
    use super::*;
    use armageddon_core::store::{IncidentClaimed, Store};
    use armageddon_proto::local_api::AgentRole;

    fn create(db: &std::path::Path, mapped: bool) -> job::Claim {
        let (mut s, key) = seed(Store::open(db).unwrap(), mapped, mapped, true);
        let c = owner(&evidence(&s, &key));
        let result = s
            .claim_incident(&key, &c.candidate.role, t(26), |e| {
                queued(&c, &c.record(), e, t(26), &|_| false)
            })
            .unwrap();
        let IncidentClaimed::New(binding, saved) = result else {
            panic!("expected a new owner")
        };
        assert!(saved.brief.automatic_incident);
        assert!(s.incident_claim(&c.candidate.session).unwrap().as_ref() == Some(&binding));
        assert!(
            matches!(s.claim_incident(&key, &c.candidate.role, t(27), |_| panic!("second claim")).unwrap(), IncidentClaimed::Existing(id) if id == c.candidate.session)
        );
        c
    }

    #[test]
    fn queued_claim_survives_reopen_without_a_search_or_generic_turn() {
        for mapped in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("store");
            let c = create(&db, mapped);
            let s = Store::open(&db).unwrap();
            assert!(s.open_agent_sessions().unwrap().is_empty());
            let mut rows = s.pending_incidents(None, 8).unwrap();
            assert_eq!(rows.len(), 1);
            let p = rows.pop().unwrap();
            for text in [
                &p.record.record.host,
                &serde_json::to_string(&p.claim).unwrap(),
            ] {
                assert!(!text.contains(QUERY) && !text.contains("untrusted"));
            }
            let recovered = pending(p).unwrap();
            assert!(recovered.claim == c && recovered.record == c.record());
            assert!(recovered.run.is_none() && recovered.waiting.is_none());
            assert!(super::super::super::ordinary(&recovered.record).is_err());
        }
    }

    #[test]
    fn changes_to_the_durable_generation_or_observation_are_detected_on_reopen() {
        for path in [
            "$.key.generation",
            "$.alert.value",
            "$.registration[0]",
            "$.role.at_once",
            "$.settings_revision",
        ] {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("store");
            let c = create(&db, true);
            let conn = rusqlite::Connection::open(&db).unwrap();
            let change = "UPDATE incident_sessions SET binding=\
                json_set(binding,?1,(json_extract(binding,?1)+1)%256)";
            assert!(
                matches!(conn.execute(change, [path]),
                    Err(rusqlite::Error::SqliteFailure(error, Some(reason)))
                        if error.extended_code.get() == rusqlite::ffi::SQLITE_CONSTRAINT_TRIGGER
                            && reason == "fixed incident binding"),
                "{path}"
            );
            // Simulate damaged storage only in this fixture, beyond the write-once guard.
            conn.execute_batch("DROP TRIGGER incident_binding_fixed")
                .unwrap();
            assert_eq!(conn.execute(change, [path]).unwrap(), 1, "{path}");
            drop(conn);
            let s = Store::open(&db).unwrap();
            assert!(s.pending_incidents(None, 8).is_err(), "{path}");
            assert!(s.incident_claim(&c.candidate.session).is_err(), "{path}");
            assert!(s.open_agent_sessions().unwrap().is_empty());
        }
    }

    #[test]
    fn recovery_never_repairs_the_host_json_from_columns_or_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("store");
        let c = create(&db, true);
        let s = Store::open(&db).unwrap();
        let read = || s.pending_incidents(None, 1).unwrap().pop().unwrap();
        for field in [
            "marker",
            "owner",
            "claude",
            "role",
            "workstream",
            "time",
            "prompt",
        ] {
            let mut p = read();
            let mut host = c.record();
            match field {
                "marker" => host.setup.first.kind = armageddon_agents::host::TurnKind::First,
                "owner" => host.id = "ses_00000000000000000000000002".try_into().unwrap(),
                "claude" => host.claude = SessionId::random(),
                "role" => host.setup.role = armageddon_agents::Role::Reviewer,
                "workstream" => host.setup.workstream = None,
                "time" => host.started_at = t(24),
                _ => host.setup.prompt = Some("private fixture".into()),
            }
            p.record.record.host = to_core(&host).unwrap().host;
            assert!(
                matches!(pending(p), Err(AgentsError::Conflict(reason)) if reason == "Inconsistent incident record."),
                "{field}"
            );
        }
        let mut p = read();
        p.claim.claude = p.claim.claude.replace('-', "");
        assert!(pending(p).is_err());
        let mut p = read();
        p.claim.role.role = AgentRole::Reviewer;
        assert!(pending(p).is_err());
        let mut p = read();
        p.record.record.started_at = t(24);
        assert!(pending(p).is_err());
        let mut p = read();
        p.run = Some("unexpected".into());
        assert!(pending(p).is_err());
    }

    #[test]
    fn only_an_exact_safe_source_statement_can_be_retained() {
        let (s, key) = seed(Store::open_in_memory().unwrap(), true, false, true);
        let mut e = evidence(&s, &key);
        for text in ["Latency above threshold", "fixture-secret", QUERY] {
            e.trigger.event.text = Some(text.try_into().unwrap());
            let c = owner(&e);
            let result = queued(&c, &c.record(), &e, t(25), &|v| v == "fixture-secret");
            if text == "Latency above threshold" {
                let (record, reported) = result.unwrap();
                assert_eq!(reported.as_deref(), Some(text));
                assert!(!record.host.contains(text));
            } else {
                assert!(
                    matches!(result, Err(AgentsError::Conflict(reason)) if reason == "Inconsistent incident record.")
                );
            }
        }
    }

    #[test]
    fn queued_requires_the_exact_claim_and_host_record() {
        let (s, key) = seed(Store::open_in_memory().unwrap(), true, false, true);
        let e = evidence(&s, &key);
        let c = owner(&e);
        for change in 0..7 {
            let mut copy = c.clone();
            match change {
                0 => copy.key.generation += 1,
                1 => copy.source.registration[0] ^= 1,
                2 => copy.alert.value = None,
                3 => copy.candidate.role.role = AgentRole::Reviewer,
                4 => copy.mapping_revision = None,
                5 => copy.source.subject = "splunk:search:other/name".try_into().unwrap(),
                _ => copy.settings_revision += 1,
            }
            assert!(
                queued(&copy, &copy.record(), &e, t(25), &|_| false).is_err(),
                "{change}"
            );
        }
        let mut other = c.record();
        other.claude = armageddon_agents::SessionId::random();
        assert!(queued(&c, &other, &e, t(25), &|_| false).is_err());
    }
}
