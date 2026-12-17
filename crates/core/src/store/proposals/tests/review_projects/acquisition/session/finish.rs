use super::*;
use crate::effects::{Effect, Executed};
use crate::store::{
    AgentsError, ReviewBatch, ReviewCard, ReviewClaim, ReviewFinished, ReviewResult,
};
use armageddon_proto::local_api::agents::transcript::{EntryWhat, ToolCall};
use armageddon_proto::local_api::proposals::{Claim, Packet, Provenance, Source};
use armageddon_proto::local_api::{
    Approver,
    proposals::{ApproveWorkstream, CancelCountdown, SaveDraft},
};

struct Attempt {
    claim: ReviewClaim,
    run: String,
    terminal: SessionRecord,
    batch: ReviewBatch,
}

impl Attempt {
    fn open(&self, s: &Store) -> bool {
        assert!(s.run_of(&self.run).unwrap().is_none());
        s.connection()
            .query_row(
                "SELECT ended_at IS NULL FROM agent_runs WHERE run_id=?1",
                [&self.run],
                |r| r.get(0),
            )
            .unwrap()
    }
    fn finish(&self, s: &mut Store) -> Result<ReviewFinished, AgentsError> {
        s.finish_review(&self.claim, &self.run, &self.terminal, &self.batch, &Accept)
    }
}

fn started(s: &mut Store, sides: &[&str], held: usize) -> Attempt {
    let id = start(s);
    let q = dispatch(s, id, "object");
    answer(s, &q, object());
    let d = dispatch(s, id, "change.diff");
    answer(
        s,
        &d,
        json!({"base_sha":B,"head_sha":A,"files":[
            {"path":"src/client.rs","status":"modified","diff":"@@ -118 +118 @@\n-old\n+new\n"},
            {"path":"unrelated","status":"added","diff":"@@ -0,0 +1 @@\n+unrelated\n"},
            {"path":"tests/retry.rs","status":"modified","diff":"@@ -12 +12 @@\n-before\n+after\n"}
        ]}),
    );
    assert!(matches!(step(s, id), ReviewStep::Ready(_)));
    let (j, _) = claim(s, id, 1);
    prepared(s, &j);
    let (run, r) = reserve(s, &j, "first");
    s.begin_review(&j.claim, &run, &r, &role(s))
        .unwrap()
        .unwrap();
    let c = j.claim;
    let mut summary = match sides.len() {
        1 => "1 finding".to_string(),
        n => format!("{n} findings"),
    };
    match held {
        0 => (),
        1 => summary.push_str(", 1 nitpick held back"),
        n => summary.push_str(&format!(", {n} nitpicks held back")),
    }
    let terminal = SessionRecord {
        state: SessionState::Done {
            summary: Some(summary.clone()),
        },
        cost_micros: Some(4),
        host: "private terminal summary".into(),
        ..stop(&r)
    };
    let source = |label: &str, note: String| Source {
        bridge: Some(c.key.bridge.clone()),
        r#ref: Some(c.key.change.clone()),
        label: label.into(),
        note: Some(note),
        at: Some(t("11:35").into()),
        url: None,
    };
    let mut findings = Vec::new();
    for (i, &side) in sides.iter().enumerate() {
        let note = if side == "old" {
            format!("Old side · {B}")
        } else {
            format!("New side · {A}")
        };
        let mut sources = vec![source("src/client.rs:118", note)];
        if i == 0 {
            sources.push(source("tests/retry.rs:12", format!("New side · {A}")));
        }
        let comment = serde_json::from_value(json!({
            "change": MR,
            "text": format!("Check refill {i}"),
            "position": {"path":"src/client.rs", "side":side, "line":118}
        }))
        .unwrap();
        let packet = Packet {
            why_now: "A review was requested".into(),
            summary: Some(summary.clone()),
            sources,
            checked: vec![Claim {
                text: "Concurrent refill was not reproduced.".into(),
                verified: false,
            }],
            risk: None,
            alternatives: vec![],
            provenance: Provenance::Agent {
                role: AgentRole::Reviewer,
                session: c.session.clone(),
            },
            prepared_at: t("11:37").into(),
            finding: None,
        };
        findings.push(ReviewCard { comment, packet });
    }
    let batch = ReviewBatch {
        bridge: c.key.bridge.clone(),
        request: c.trigger.clone(),
        object_read: c.object_read.clone(),
        diff_read: c.diff_read.clone(),
        change: c.key.change.clone(),
        head: c.head.clone(),
        held,
        findings,
    };
    Attempt {
        claim: c,
        run,
        terminal,
        batch,
    }
}

fn charged(s: &mut Store) {
    s.ledger_charge(
        "first",
        &crate::store::LedgerCharge {
            usd: 4,
            at: t("11:37").into(),
            failed: false,
            session_total: Some(4),
            estimated: false,
        },
    )
    .unwrap();
}

#[test]
fn both_sides_get_distinct_cards_and_completed_entries_in_driver_order() {
    let mut s = connected();
    let a = started(&mut s, &["new", "old"], 2);
    charged(&mut s);
    let out = a.finish(&mut s).unwrap();
    assert_eq!(out.result, ReviewResult::Published);
    assert!(out.cleanup);
    assert_eq!(out.saved.unwrap().brief.state, a.terminal.state);
    assert_eq!(out.proposals.len(), 2);
    assert_ne!(out.proposals[0], out.proposals[1]);
    assert_eq!(out.entries.len(), 2);
    assert_eq!(out.entries[1].n, out.entries[0].n + 1);
    assert!(out.executed.effects.is_empty());
    assert_eq!(
        out.executed.workstreams,
        a.claim.workstream.clone().into_iter().collect::<Vec<_>>()
    );
    for (i, id) in out.proposals.iter().enumerate() {
        let card = get(&s, id);
        assert_eq!(card.brief.workstream.map(|w| w.id), a.claim.workstream);
        assert_eq!(card.brief.state, ProposalState::Pending);
        let detail = card.action.unwrap();
        assert_eq!(detail.payload, json!(a.batch.findings[i].comment));
        assert_eq!(detail.packet, a.batch.findings[i].packet);
        assert_eq!(
            json!(detail.preconditions),
            json!({"exists":true,"change_head_sha":A})
        );
        assert_eq!(detail.context.events[0].event.id, a.claim.trigger);
        assert!(detail.context.events[0].event.raw.is_none());
        assert_eq!(json!(detail.context.objects[0].object), object());
        let diff = detail.context.diff.unwrap();
        assert_eq!(diff.fetched_at, t("11:35").into());
        assert_eq!(diff.diff.files.len(), 2 - i);
        assert!(
            diff.diff
                .files
                .iter()
                .all(|f| f.path.as_str() != "unrelated")
        );
        assert_eq!(
            out.entries[i].what,
            EntryWhat::Tool {
                call: ToolCall::ProposeAction {
                    proposal: Some(id.clone())
                },
                outcome: Some(Default::default()),
                took_ms: None
            }
        );
    }
    let replay = a.finish(&mut s).unwrap();
    assert_eq!(replay.result, ReviewResult::Replay);
    assert_eq!(out.proposals, replay.proposals);
    assert!(
        replay.entries.is_empty() && replay.saved.is_none() && replay.executed.effects.is_empty()
    );
}

fn level(s: &mut Store, level: Level) {
    autonomy::set(s, "gitlab", "change.comment", None, level).unwrap();
}

#[test]
fn v33_completion_replays_after_cleanup_edit_and_reopen_only_for_the_same_result() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("review");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    let mut a = started(&mut s, &["new"], 2);
    charged(&mut s);
    s.connection()
        .execute_batch(wire_migration::UNDO_V34)
        .unwrap();
    drop(s);
    let mut s = Store::open(&path).unwrap();
    assert_eq!(count(&s, "review_completions"), 0);
    let result = a.finish(&mut s).unwrap();
    let id = &result.proposals[0];
    let first = get(&s, id).action.unwrap();
    assert_eq!(
        first.packet.summary.as_deref(),
        Some("1 finding, 2 nitpicks held back")
    );
    assert_eq!(
        first.packet.checked[0].text,
        "Concurrent refill was not reproduced."
    );
    let transcript = s.agent_session(&a.claim.session).unwrap().unwrap();
    assert_eq!(transcript.entries, result.entries);
    assert!(transcript.head.automatic_review);
    s.review_cleaned(&a.claim).unwrap();
    let mut edit = first.payload.clone();
    edit["text"] = json!("Please check the refill before the retry.");
    let approved = s
        .edit_and_approve(&edit_params(&s, id, edit.clone()), &Accept, t("11:39"))
        .unwrap();
    assert!(matches!(approved.effects.as_slice(), [Effect::Post { .. }]));
    let second = get(&s, id).action.unwrap();
    assert_eq!(second.preconditions, first.preconditions);
    assert_eq!(second.payload, edit);
    assert_eq!(second.revisions.len(), 2);
    assert_eq!(second.revisions[0].by, Author::You);
    assert_eq!(
        second.revisions[1].by,
        Author::Agent {
            role: AgentRole::Reviewer
        }
    );
    report(&mut s, vec![event("another", "11:42")]);
    commit(&mut s);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    let before = dump(&s);
    let replay = a.finish(&mut s).unwrap();
    assert_eq!(replay.result, ReviewResult::Replay);
    assert!(!replay.cleanup && replay.entries.is_empty() && replay.saved.is_none());
    assert_eq!(replay.proposals, result.proposals);
    assert_eq!(replay.executed, Executed::default());
    a.run.push('x');
    assert!(a.finish(&mut s).is_err());
    a.run.pop();
    a.batch.findings[0].comment.text = "Replacement".try_into().unwrap();
    assert!(a.finish(&mut s).is_err());
    assert_eq!(dump(&s), before);
    assert_eq!(count(&s, "agent_entries"), 1);
    assert_eq!(count(&s, "actions"), 1);
}

#[test]
fn held_nits_and_empty_results_end_without_cards_or_tools_even_on_auto() {
    for n in [0, 20] {
        let mut s = connected();
        let mut a = started(&mut s, &[], n);
        level(&mut s, Level::Auto);
        a.terminal.cost_micros = None;
        s.ledger_charge(
            "first",
            &crate::store::LedgerCharge {
                at: t("11:37").into(),
                usd: role(&s).per_run_micros.unwrap_or(0),
                failed: false,
                estimated: true,
                session_total: None,
            },
        )
        .unwrap();
        let before = dump(&s);
        let out = a.finish(&mut s).unwrap();
        assert_eq!(out.result, ReviewResult::Published);
        assert_eq!(out.saved.unwrap().brief.state, a.terminal.state);
        assert!(out.proposals.is_empty() && out.entries.is_empty());
        assert_eq!(out.executed, Executed::default());
        assert_eq!(dump(&s), before);
        assert!(!a.open(&s));
        assert_eq!(a.finish(&mut s).unwrap().result, ReviewResult::Replay);
    }
}

#[test]
fn a_late_insert_failure_rolls_back_all_reservations_and_transcript() {
    let mut s = connected();
    let a = started(&mut s, &["old", "new"], 0);
    charged(&mut s);
    level(&mut s, Level::Auto);
    let before = dump(&s);
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER deny_second BEFORE INSERT ON agent_entries
 WHEN NEW.n=2 BEGIN SELECT RAISE(ABORT,'second entry'); END;",
        )
        .unwrap();
    assert!(matches!(a.finish(&mut s), Err(AgentsError::Store(_))));
    assert_eq!(dump(&s), before);
    assert_eq!(count(&s, "agent_entries"), 0);
    assert_eq!(count(&s, "review_completions"), 0);
    assert!(a.open(&s));
    s.connection()
        .execute_batch("DROP TRIGGER deny_second")
        .unwrap();
    let out = a.finish(&mut s).unwrap();
    assert_eq!(out.executed.effects.len(), 2);
    for (id, effect) in out.proposals.iter().zip(&out.executed.effects) {
        let ProposalState::Sending { approval, .. } = get(&s, id).brief.state else {
            panic!("no reservation")
        };
        assert_eq!(approval.by, Approver::Auto);
        assert!(matches!(effect,Effect::Post{key,..} if *key==approval.idempotency_key));
    }
    assert_eq!(a.finish(&mut s).unwrap().executed, Executed::default());
    assert_eq!(count(&s, "actions"), 2);
    assert_eq!(count(&s, "agent_entries"), 2);
}

#[test]
fn the_person_can_cancel_a_timer_then_approve_or_revoke_one_member_before_group_approval() {
    for revoke in [false, true] {
        let mut s = connected();
        let a = started(&mut s, &["new", "old"], 0);
        charged(&mut s);
        level(&mut s, Level::Countdown { seconds: 60 });
        let out = a.finish(&mut s).unwrap();
        assert_eq!(out.executed.effects.len(), 2);
        for id in &out.proposals {
            let ProposalState::CountingDown { approval, .. } = get(&s, id).brief.state else {
                panic!("missing countdown")
            };
            assert_eq!(approval.by, Approver::Countdown);
            s.cancel_countdown(&CancelCountdown { id: id.clone() }, t("11:37"))
                .unwrap();
        }
        let group = ApproveWorkstream {
            workstream: a.claim.workstream.unwrap(),
            revision: current(&s),
            items: out
                .proposals
                .iter()
                .map(|id| approve_params(&s, id))
                .collect(),
        };
        assert_eq!(s.approval_bridges(&group).unwrap(), [bridge("gitlab")]);
        if revoke {
            let id = out.proposals[1].clone();
            s.save_draft(
                &SaveDraft {
                    id: id.clone(),
                    base_revision: 1,
                    payload: Some(json!({"text":"unreviewed"})),
                },
                t("11:38"),
            )
            .unwrap();
            assert_eq!(workstream_group::blocked(&mut s, &group), [id]);
            assert_eq!(count(&s, "countdowns"), 0);
        } else {
            let ok = s.approve_workstream(&group, t("11:39")).unwrap();
            assert_eq!(ok.answer.rows.len(), 2);
            for (id, row) in out.proposals.iter().zip(&ok.answer.rows) {
                assert_eq!(id, &row.id);
                assert!(
                    matches!(&row.state,ProposalState::CountingDown{approval,..} if approval.by==Approver::You)
                );
            }
            report(&mut s, vec![update("changed", "11:40", B)]);
            for id in &out.proposals {
                assert!(matches!(
                    get(&s, id).brief.state,
                    ProposalState::Stale { .. }
                ))
            }
            assert!(s.wake(t("11:41")).unwrap().effects.is_empty());
        }
        assert_eq!(count(&s, "actions"), 0);
    }
}

#[test]
fn a_failed_charge_a_different_total_stop_and_interruption_all_prevent_success() {
    for reason in [
        "missing",
        "failed",
        "total",
        "usd",
        "estimated",
        "stopped",
        "uncertain",
    ] {
        let mut s = connected();
        let a = started(&mut s, &["new"], 0);
        if reason != "missing" {
            s.ledger_charge(
                "first",
                &crate::store::LedgerCharge {
                    usd: if reason == "usd" { 3 } else { 4 },
                    at: t("11:37").into(),
                    failed: reason == "failed",
                    session_total: Some(if reason == "total" { 6 } else { 4 }),
                    estimated: reason == "estimated",
                },
            )
            .unwrap();
        }
        if matches!(reason, "stopped" | "uncertain") {
            let mut terminal = stop(&a.terminal);
            let end = if reason == "stopped" {
                ReviewEnd::Stopped
            } else {
                terminal.state = SessionState::Failed {
                    why: Failure::Interrupted,
                    retry: false,
                };
                ReviewEnd::Uncertain
            };
            s.close_review(&a.claim, Some(&a.run), &terminal, end)
                .unwrap();
        }
        let before = dump(&s);
        assert!(a.finish(&mut s).is_err(), "{reason}");
        assert_eq!(dump(&s), before);
        assert_eq!(count(&s, "review_completions"), 0);
        assert_eq!(count(&s, "agent_entries"), 0);
    }
}

#[test]
fn a_bad_last_finding_never_publishes_the_first() {
    let mut s = connected();
    let mut a = started(&mut s, &["old", "new"], 0);
    charged(&mut s);
    level(&mut s, Level::Auto);
    let before = dump(&s);
    let original = a.batch.clone();
    for fault in [
        "change",
        "primary",
        "support",
        "duplicate",
        "verified",
        "source",
        "summary",
        "stamp",
        "limit",
        "key",
        "diff",
        "bridge",
        "head",
        "provenance",
        "thread",
        "url",
        "hunk",
    ] {
        a.batch = original.clone();
        let first = a.batch.findings[0].clone();
        let card = &mut a.batch.findings[1];
        let packet = &mut card.packet;
        match fault {
            "change" => card.comment.change = "gitlab:mr:pay/api!117".parse().unwrap(),
            "primary" => packet.sources[0].label = "src/client.rs:12".into(),
            "support" => packet.sources.push(Source {
                label: "missing:12".into(),
                ..first.packet.sources[1].clone()
            }),
            "duplicate" => *card = first,
            "verified" => packet.checked[0].verified = true,
            "source" => packet.sources[0].bridge = Some(bridge("slack")),
            "summary" => packet.summary = None,
            "stamp" => packet.sources[0].at = None,
            "limit" => {
                a.batch.held = 19;
                a.terminal.state = SessionState::Done {
                    summary: Some("2 findings, 19 nitpicks held back".into()),
                };
                for c in &mut a.batch.findings {
                    c.packet.summary = Some("2 findings, 19 nitpicks held back".into())
                }
            }
            "key" => a.batch.request = "gitlab:note:other".parse().unwrap(),
            "diff" => a.batch.diff_read = a.batch.object_read.clone(),
            "bridge" => a.batch.bridge = bridge("slack"),
            "head" => a.batch.head = B.try_into().unwrap(),
            "provenance" => {
                packet.provenance = Provenance::Agent {
                    role: AgentRole::Drafter,
                    session: a.claim.session.clone(),
                }
            }
            "thread" => card.comment.in_reply_to = Some(a.claim.trigger.clone()),
            "url" => packet.sources[0].url = Some("https://example.org".try_into().unwrap()),
            "hunk" => {
                packet.sources[0].label = "src/client.rs:119".into();
                card.comment.position.as_mut().unwrap().line = 119.try_into().unwrap()
            }
            _ => panic!("unknown case"),
        }
        assert!(a.finish(&mut s).is_err(), "{fault}");
        assert_eq!(dump(&s), before);
        assert_eq!(count(&s, "agent_entries"), 0);
        assert!(a.open(&s));
        a.terminal.state = SessionState::Done {
            summary: Some("2 findings".into()),
        };
    }
}

#[test]
fn losing_authority_or_evidence_fails_only_this_run_and_never_leaves_a_success_summary() {
    for reason in [
        "new head",
        "close",
        "new request",
        "disconnect",
        "never",
        "trigger",
        "disabled",
        "workspace",
        "reviewer",
    ] {
        let mut s = connected();
        let a = started(&mut s, &["old", "new"], 0);
        charged(&mut s);
        level(&mut s, Level::Auto);
        match reason {
            "new head" => report(&mut s, vec![update("later", "11:36", B)]),
            "close" => {
                let mut closed = update("done", "11:36", A);
                closed["fields"] = json!({"state":"closed"});
                report(&mut s, vec![closed]);
            }
            "new request" => report(&mut s, vec![event("next", "11:36")]),
            "disconnect" => {
                let op = disconnect(&read(&s));
                write(&mut s, &op);
            }
            "never" => level(&mut s, Level::Never),
            "trigger" => {
                let mut edit = event("sam", "11:22");
                edit["text"] = json!("changed");
                report(&mut s, vec![edit]);
            }
            "disabled" => {
                s.connection()
                    .execute("UPDATE bridges SET enabled=0 WHERE bridge_id='gitlab'", [])
                    .unwrap();
            }
            "workspace" => {
                s.connection()
                    .execute(
                        "UPDATE workstreams SET state='done' WHERE id=?1",
                        [a.claim.workstream.as_ref().unwrap().as_str()],
                    )
                    .unwrap();
            }
            "reviewer" => reviewer(&mut s, 0),
            _ => panic!("unknown case"),
        }
        let before = dump(&s);
        let out = a.finish(&mut s).unwrap();
        assert_eq!(out.result, ReviewResult::Stale, "{reason}");
        assert!(out.entries.is_empty() && out.proposals.is_empty() && out.cleanup);
        assert_eq!(out.executed, Executed::default());
        let stored = s
            .agent_session_record(&a.claim.session)
            .unwrap()
            .unwrap()
            .record;
        assert!(matches!(
            stored.state,
            SessionState::Failed { retry: false, .. }
        ));
        assert_ne!(stored.host, a.terminal.host);
        assert_eq!(out.saved.unwrap().brief.state, stored.state);
        assert!(!a.open(&s));
        assert_eq!(count(&s, "agent_entries"), 0);
        assert_eq!(dump(&s), before);
        let replay = a.finish(&mut s).unwrap();
        assert_eq!(replay.result, ReviewResult::Replay);
        assert!(replay.saved.is_none() && replay.proposals.is_empty() && replay.entries.is_empty());
    }
}

#[test]
fn an_old_read_cannot_publish_after_an_observed_head_round_trip() {
    let mut s = connected();
    let a = started(&mut s, &["old"], 0);
    // The contrary report and subsequent return arrive during the run.
    report(
        &mut s,
        vec![update("other", "11:36", B), update("back", "11:37", A)],
    );
    charged(&mut s);
    level(&mut s, Level::Auto);
    let before = dump(&s);
    assert_eq!(a.finish(&mut s).unwrap().result, ReviewResult::Stale);
    assert_eq!(dump(&s), before);
}

#[test]
fn a_merge_edited_away_after_launch_is_still_unsafe() {
    let mut s = connected();
    let a = started(&mut s, &["new"], 0);
    charged(&mut s);
    report(&mut s, vec![merged("11:37")]);
    report(&mut s, vec![update("done", "11:38", A)]);
    assert_eq!(a.finish(&mut s).unwrap().result, ReviewResult::Stale);
    assert_eq!(count(&s, "proposals"), 0);
}

#[test]
fn finish_revalidates_a_v33_run_even_without_an_ingest_invalidation() {
    for contrary in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("started");
        let mut s = Store::open(&path).unwrap();
        populate(&mut s);
        setup(&mut s);
        report(&mut s, vec![update("known", "11:37", A)]);
        let a = started(&mut s, &["new"], 0);
        charged(&mut s);
        v33_late_evidence(&mut s, contrary);
        drop(s);
        let mut s = Store::open(&path).unwrap();
        let out = a.finish(&mut s).unwrap();
        assert_eq!(out.result, ReviewResult::Stale);
        assert!(out.entries.is_empty() && out.proposals.is_empty());
        assert_eq!(out.executed, Executed::default());
        assert_eq!(count(&s, "proposals"), 0);
    }
}

#[test]
fn two_writers_observe_one_completion_and_only_one_gets_the_effects() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("writers");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    let a = started(&mut s, &["old", "new"], 0);
    charged(&mut s);
    level(&mut s, Level::Auto);
    let mut other = Store::open(&path).unwrap();
    let gate = std::sync::Barrier::new(2);
    let (one, two) = std::thread::scope(|workers| {
        let peer = workers.spawn(|| {
            gate.wait();
            a.finish(&mut other).unwrap()
        });
        gate.wait();
        (a.finish(&mut s).unwrap(), peer.join().unwrap())
    });
    let (fresh, duplicate) = if one.result == ReviewResult::Replay {
        (two, one)
    } else {
        (one, two)
    };
    assert_eq!(fresh.result, ReviewResult::Published);
    assert_eq!(duplicate.result, ReviewResult::Replay);
    assert_eq!(duplicate.proposals, fresh.proposals);
    assert_eq!(duplicate.executed, Executed::default());
    assert!(duplicate.entries.is_empty());
    assert_eq!(fresh.executed.effects.len(), 2);
    assert_eq!(count(&s, "agent_entries"), 2);
    assert_eq!(count(&s, "actions"), 2);
    assert_eq!(count(&s, "review_completions"), 1);
}

#[test]
fn stale_completion_reopens_failed_without_a_terminal_success_or_a_new_action() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("failure");
    let mut s = Store::open(&path).unwrap();
    populate(&mut s);
    setup(&mut s);
    let a = started(&mut s, &["new"], 2);
    charged(&mut s);
    let working = s
        .agent_session_record(&a.claim.session)
        .unwrap()
        .unwrap()
        .record;
    report(&mut s, vec![update("later", "11:39", B)]);
    assert_eq!(a.finish(&mut s).unwrap().result, ReviewResult::Stale);
    drop(s);
    let mut s = Store::open(&path).unwrap();
    let page = s.pending_reviews(None, 8).unwrap();
    assert_eq!(page.len(), 1);
    assert!(matches!(page[0].phase, ReviewPhase::Cleanup(_)));
    let record = &page[0].record.record;
    assert_eq!(record.host, working.host);
    assert_eq!(
        record.state,
        SessionState::Failed {
            why: Failure::Error {
                text: "Could not complete this review.".into()
            },
            retry: false
        }
    );
    assert!(record.running_since.is_none());
    assert_eq!(record.ended_at, a.terminal.ended_at);
    assert_eq!(record.cost_micros, a.terminal.cost_micros);
    assert_eq!(a.finish(&mut s).unwrap().result, ReviewResult::Replay);
    assert_eq!(count(&s, "proposals"), 0);
    assert_eq!(count(&s, "agent_entries"), 0);
}

#[test]
fn preconditions_follow_the_declaration_and_a_rejected_payload_leaves_no_earlier_auto() {
    struct OnlyFirst;
    impl PayloadCheck for OnlyFirst {
        fn check(&self, b: &BridgeId, k: &ActionKind, p: &Value) -> Result<(), Vec<Problem>> {
            assert_eq!(b, &bridge("gitlab"));
            assert_eq!(k.as_str(), "change.comment");
            if p["text"] == "Check refill 0" {
                Ok(())
            } else {
                Refuse.check(b, k, p)
            }
        }
    }
    for reject in [false, true] {
        let mut s = connected();
        let mut h = support();
        h["action_kinds"] = json!([decl("change.comment", &["change_head_sha"])]);
        declare(&mut s, h);
        let a = started(&mut s, &["new", "old"], 0);
        charged(&mut s);
        level(&mut s, Level::Auto);
        if reject {
            let before = dump(&s);
            let out = s
                .finish_review(&a.claim, &a.run, &a.terminal, &a.batch, &OnlyFirst)
                .unwrap();
            assert_eq!(out.result, ReviewResult::Stale);
            assert_eq!(out.executed, Executed::default());
            assert!(out.entries.is_empty() && out.proposals.is_empty());
            assert_eq!(dump(&s), before);
        } else {
            let out = a.finish(&mut s).unwrap();
            assert_eq!(out.proposals.len(), 2);
            for id in out.proposals {
                assert_eq!(
                    json!(get(&s, &id).action.unwrap().preconditions),
                    json!({"change_head_sha":A})
                );
            }
        }
    }
}
mod watch;
