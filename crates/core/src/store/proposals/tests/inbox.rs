//! The Inbox and the pages: what they carry, their counts, and their bounds.

use armageddon_proto::local_api::proposals::{
    DismissProposal, ListProposals, ProposalFilter, RejectProposal,
};
use armageddon_proto::local_api::{ApiErrorCode, MAX_LINE, ProposalState, StateName};
use armageddon_proto::{ScanReport, Timestamp};

use super::*;

/// 1,000 rows, each at the bounds proto gives what a row carries, within one line: the test
/// makes exactly 1,000, so a fit that fails fails the test and can't grow.
#[test]
fn a_thousand_maximal_rows_fit_a_line() {
    let mut store = world();
    // Six bytes per character in JSON. Hit the byte cap before the row cap.
    let wide = "\u{1}".repeat(200);
    let actor = json!({"id": "U".repeat(500), "name": wide, "display_name": wide});
    let place = json!({"label": wide, "ref": format!("slack:channel:{}", "C".repeat(400)),
        "url": format!("https://x/{}", "a".repeat(2_000))});
    let cause = json!({"cause": "asked", "by": actor, "at": "2026-12-15T09:21:00Z"});
    let payload = Value::Object(
        (0..25)
            .map(|k| (format!("{k:0>100}"), json!("\u{1F600}".repeat(250))))
            .collect(),
    );
    let conn = store.connection();
    conn.execute_batch("BEGIN").unwrap();
    conn.execute(
        "INSERT INTO workstreams (id, title, state, created_at, updated_at)
         VALUES ('ws_01JFW0000000000000000WIDE1', ?1, 'doing', 0, 0)",
        [&wide],
    )
    .unwrap();
    let hash = PayloadHash::of("x.slack.big", &payload, &Default::default()).unwrap();
    for n in 0..1_000 {
        let id = format!("prop_01JFP0000000000000000{n:05}");
        conn.execute(
            "INSERT INTO proposals (id, workstream_id, created_at, about, place, cause, why_now,
               bridge_id, kind, revision, state, state_name, state_at, needs_you)
             VALUES (?1, 'ws_01JFW0000000000000000WIDE1', 0, ?2, ?3, ?4, ?5, 'slack',
               'x.slack.big', 1, '{\"state\":\"pending\"}', 'pending', 0, 1)",
            rusqlite::params![
                id,
                actor.to_string(),
                place.to_string(),
                cause.to_string(),
                wide
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO revisions (proposal_id, n, payload, preconditions, payload_hash, packet,
               context, author, created_at)
             VALUES (?1, 1, ?2, '{}', ?3, '{}', '{}', '{\"by\":\"dev\"}', 0)",
            rusqlite::params![id, payload.to_string(), hash.to_string()],
        )
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
    let inbox = store.inbox(t("11:24"), t("00:00").into()).unwrap();
    let line = serde_json::to_vec(&inbox).unwrap();
    assert!(line.len() < MAX_LINE, "{} bytes", line.len());
    assert_eq!(
        inbox.rows.len() + usize::try_from(inbox.more).unwrap(),
        1_000
    );
    assert_eq!(inbox.summary.needs_you, 1_000);
    let failed = fixture_states()
        .into_iter()
        .find(|b| matches!(b.state, ProposalState::Failed { .. }))
        .unwrap();
    let mut state = serde_json::to_value(failed.state).unwrap();
    state["error"]["message"] = json!("\u{1}".repeat(500));
    state["error"]["field"] = json!(wide);
    conn.execute(
        "UPDATE proposals SET state_name='failed',state=?1",
        [state.to_string()],
    )
    .unwrap();
    suggestion(&mut store, 1);
    let zone = jiff::tz::TimeZone::UTC;
    let active = store
        .start_focus(&Default::default(), t("11:25"), &zone)
        .unwrap();
    let after = store.inbox_in(t("11:26"), &zone).unwrap();
    assert!(after.more > 1);
    assert_eq!(after.summary.needs_you, 1001);
    assert_eq!(active.held, 1001);
    assert_eq!(after.summary.focus, Some(active));
}

#[test]
fn the_inbox_holds_what_waits_and_counts_the_rest() {
    let mut store = world();
    let ids: Vec<ProposalId> = (0..6)
        .map(|n| reply(&mut store, &format!("inbox-{n}")))
        .collect();
    let s = suggestion(&mut store, 1);
    store
        .approve(&approve_params(&store, &ids[0]), t("11:20"))
        .unwrap();
    store
        .reject(
            &RejectProposal {
                id: ids[1].clone(),
                reason: None,
            },
            t("11:21"),
        )
        .unwrap();
    store
        .dismiss(&DismissProposal { id: ids[2].clone() }, t("08:00"))
        .unwrap();
    force(
        &mut store,
        &ids[3],
        &ProposalState::Deferred {
            until: armageddon_proto::local_api::proposals::Defer::Time {
                at: t("15:00").into(),
            },
        },
        t("11:22"),
    );
    let inbox = store.inbox(t("11:24"), t("09:00").into()).unwrap();
    let rows: Vec<&ProposalId> = inbox.rows.iter().map(|r| &r.id).collect();
    assert_eq!(
        rows,
        [&ids[5], &ids[4], &ids[0], &s],
        "newest first, the suggestion last"
    );
    assert_eq!(inbox.more, 0);
    assert_eq!(
        inbox.summary.needs_you, 3,
        "two replies and the suggestion; sending doesn't"
    );
    assert_eq!(inbox.summary.counts.deferred, 1);
    assert_eq!(inbox.summary.counts.hidden, 0);
    assert_eq!(
        inbox.summary.counts.decided_today, 1,
        "the dismissal at 08:00 was yesterday's"
    );
    assert_eq!(inbox.summary.watching.bridges, 4);
    assert!(inbox.summary.behind.iter().all(|b| b.scope.is_some()));
}

#[test]
fn a_scope_behind_is_named_with_why_and_since_when() {
    let mut store = world();
    store
        .set_hello(
            &bridge("slack"),
            &hello_with("slack", world_kinds("slack"), &[("c", "c")]),
            t("08:00"),
        )
        .unwrap();
    let complete: PerItem<ScanReport> = serde_json::from_value(json!({
        "scan_id": "s1", "scope": "c",
        "window": {"from": "2026-12-15T09:00:00Z", "to": "2026-12-15T10:00:00Z"},
        "status": "complete", "events": 0,
        "started_at": "2026-12-15T10:00:00Z", "finished_at": "2026-12-15T10:00:00Z"
    }))
    .unwrap();
    store
        .ingest_scans(&bridge("slack"), &[complete], t("10:00"))
        .unwrap();
    let failed = |n: u32| -> PerItem<ScanReport> {
        serde_json::from_value(json!({
            "scan_id": format!("f{n}"), "scope": "c",
            "window": {"from": "2026-12-15T09:00:00Z", "to": "2026-12-15T10:00:00Z"},
            "status": "failed", "events": 0, "error": {"code": "unavailable", "message": "429"},
            "started_at": "2026-12-15T10:00:00Z", "finished_at": "2026-12-15T10:00:00Z"
        }))
        .unwrap()
    };
    for (n, at) in [(1, "10:01"), (2, "10:02"), (3, "10:03")] {
        let receipt = store
            .ingest_scans(&bridge("jira"), &[failed(n)], t(at))
            .unwrap();
        assert!(receipt.response.rejected.is_empty(), "{receipt:?}");
    }
    let inbox = store.inbox(t("10:20"), t("00:00").into()).unwrap();
    let behind: Vec<(&str, armageddon_proto::local_api::Lag, Timestamp)> = inbox
        .summary
        .behind
        .iter()
        .map(|b| (b.bridge.as_str(), b.lag, b.since))
        .collect();
    let lag = armageddon_proto::local_api::Lag::Failing;
    assert!(
        behind.contains(&("jira", lag, t("10:01").into())),
        "{behind:?}"
    );
    let stale = inbox
        .summary
        .behind
        .iter()
        .find(|b| b.bridge.as_str() == "slack")
        .unwrap();
    assert_eq!(stale.lag, armageddon_proto::local_api::Lag::Stale);
    assert_eq!(stale.complete_until, Some(t("10:00").into()));
    assert_eq!(inbox.summary.watching.checked_at, Some(t("10:00").into()));
}

#[test]
fn a_page_is_newest_first_filtered_and_continues_from_its_cursor() {
    let mut store = world();
    let ids: Vec<ProposalId> = (0..5)
        .map(|n| reply(&mut store, &format!("page-{n}")))
        .collect();
    for id in &ids[..3] {
        store
            .dismiss(&DismissProposal { id: id.clone() }, t("11:20"))
            .unwrap();
    }
    let list = |before, limit| ListProposals {
        filter: ProposalFilter::Decided,
        workstream_id: None,
        before,
        limit: Some(limit),
    };
    let first = store.proposal_page(&list(None, 2)).unwrap();
    let rows: Vec<&ProposalId> = first.rows.iter().map(|r| &r.id).collect();
    assert_eq!(rows, [&ids[2], &ids[1]]);
    let next = store.proposal_page(&list(first.next.clone(), 2)).unwrap();
    let rows: Vec<&ProposalId> = next.rows.iter().map(|r| &r.id).collect();
    assert_eq!(rows, [&ids[0]]);
    assert_eq!(next.next, None, "the end");
    let needs = store
        .proposal_page(&ListProposals {
            filter: ProposalFilter::NeedsYou,
            workstream_id: None,
            before: None,
            limit: None,
        })
        .unwrap();
    assert_eq!(needs.rows.len(), 2);
    assert!(
        needs
            .rows
            .iter()
            .all(|r| r.state.name() == StateName::Pending)
    );
    let error = refused(store.proposal_page(&list(
        Some(armageddon_proto::OpaqueId::try_from("nonsense").unwrap()),
        2,
    )));
    assert_eq!(error.code, ApiErrorCode::InvalidParams);
    assert_eq!(error.details.path.as_deref(), Some("before"));
}

#[test]
fn proposal_reads_validate_before_attention_and_leave_the_store_alone() {
    let mut store = world();
    let now = t("11:25");
    let zone = jiff::tz::TimeZone::UTC;
    let p = dev(&previews()[3], "alert");
    let id = store
        .propose(&p, &Author::Dev, &Accept, t("11:15"))
        .unwrap()
        .0
        .proposal;
    let request = GetProposal { id: id.clone() };
    let mut list = ListProposals {
        filter: ProposalFilter::NeedsYou,
        workstream_id: None,
        before: None,
        limit: Some(1),
    };
    let original = store.proposal(&request).unwrap();
    assert_eq!(original.brief.breaks_through, None);
    assert_eq!(store.proposal_page(&list).unwrap().rows[0], original.brief);
    let before = store.connection().total_changes();
    let mut decorated = store.proposal_in(&request, now, &zone).unwrap();
    assert!(decorated.brief.breaks_through.is_some());
    let page = store.proposal_page_in(&list, now, &zone).unwrap();
    assert_eq!(page.rows[0], decorated.brief);
    assert!(page.next.is_none());
    decorated.brief.breaks_through = None;
    assert_eq!(decorated, original);
    assert_eq!(store.connection().total_changes(), before);

    // Even an unreadable policy cannot turn a missing id or a bad cursor
    // into an internal error.
    store
        .connection()
        .execute("UPDATE attention SET settings='invalid'", [])
        .unwrap();
    let absent = GetProposal {
        id: "prop_01JFP000000000000000000099".parse().unwrap(),
    };
    assert_eq!(
        refused(store.proposal_in(&absent, now, &zone)).code,
        ApiErrorCode::NotFound
    );
    for bad in ["nonsense", "999"] {
        list.before = Some(bad.parse().unwrap());
        assert_invalid_at(store.proposal_page_in(&list, now, &zone), "before");
    }
    assert_eq!(store.proposal(&request).unwrap(), original);
}
