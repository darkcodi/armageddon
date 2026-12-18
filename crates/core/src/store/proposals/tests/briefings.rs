use super::*;
use armageddon_proto::local_api::attention::{ClockTime, SetAttention, Weekday};
use armageddon_proto::local_api::briefings::{
    Briefing,
    BriefingKind::{EndOfDay, Morning},
    DueBriefing, GetBriefing, NeedsYou, SeenBriefing,
};
use armageddon_proto::local_api::proposals::WatchFor;
use armageddon_proto::local_api::workstreams::{AddCommitment, AddWatch};
use jiff::{
    Timestamp,
    tz::{TimeZone, offset},
};

const UTC: TimeZone = TimeZone::UTC;
fn day(when: &str) -> Timestamp {
    format!("2026-12-{when}:00Z").parse().unwrap()
}
fn morning(store: &mut Store, now: Timestamp) -> Briefing {
    store
        .briefing(&GetBriefing { kind: Morning }, now, &UTC)
        .unwrap()
}
fn due(store: &mut Store, now: Timestamp, zone: &TimeZone) -> Option<DueBriefing> {
    store.briefings_due(now, zone).unwrap().due
}
fn see(
    store: &mut Store,
    slot: &DueBriefing,
    now: Timestamp,
    zone: &TimeZone,
) -> Option<DueBriefing> {
    store
        .see_briefing(
            &SeenBriefing {
                kind: slot.kind,
                at: slot.at,
            },
            now,
            zone,
        )
        .unwrap()
        .due
}

#[test]
fn late_first_run_does_not_invent_missed_slots_and_disabled_get_keeps_the_last_period() {
    let mut store = Store::open_in_memory().unwrap();
    let get = GetBriefing { kind: Morning };
    assert_eq!(due(&mut store, t("09:00"), &UTC), None);
    store.finish_first_run(t("09:01")).unwrap();
    assert_eq!(
        refused(store.briefing(&get, t("09:02"), &UTC)).code,
        ApiErrorCode::NotFound
    );
    assert_eq!(due(&mut store, t("09:03"), &UTC), None);
    // The daemon was asleep when evening came. A settings change is its first observation.
    let mut a = store.attention().unwrap();
    a.briefings.end_of_day.on = false;
    a.briefings.morning.on = false;
    let mut a = store
        .set_attention_in(&SetAttention { attention: a }, t("19:00"), &UTC)
        .unwrap();
    let evening = GetBriefing { kind: EndOfDay };
    let b = store.briefing(&evening, day("16T10:00"), &UTC).unwrap();
    assert_eq!((b.at, b.since), (t("17:30").into(), t("08:45").into()));
    assert_eq!(due(&mut store, day("16T10:01"), &UTC), None);
    a.briefings.end_of_day.on = true;
    store
        .set_attention_in(&SetAttention { attention: a }, day("16T18:00"), &UTC)
        .unwrap();
    assert_eq!(due(&mut store, day("16T18:01"), &UTC), None);
    assert_eq!(
        store.briefing(&evening, day("16T18:01"), &UTC).unwrap().at,
        b.at
    );
    let next = store.briefing(&evening, day("17T17:30"), &UTC).unwrap();
    assert_eq!(next.since, day("17T09:00").into());
}

#[test]
fn morning_uses_the_last_app_call_strictly_before_its_local_day_and_freezes_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("briefings.db");
    let mut store = Store::open(&path).unwrap();
    store.finish_first_run(day("11T07:30")).unwrap();
    let zone = TimeZone::fixed(offset(5));
    let last = day("14T19:00")
        .checked_sub(jiff::SignedDuration::from_nanos(1))
        .unwrap();
    for at in [
        last,
        day("14T19:00"),
        day("14T18:59"),
        last,
        t("01:00"),
        t("03:59"),
    ] {
        store.record_app_action(at).unwrap();
    }
    let slot = due(&mut store, t("04:00"), &zone).unwrap();
    assert_eq!(slot.at, t("03:45").into());
    drop(store);
    let mut store = Store::open(&path).unwrap();
    let b = store
        .briefing(&GetBriefing { kind: Morning }, t("04:10"), &zone)
        .unwrap();
    assert_eq!(b.since, last.into());
    assert_eq!(b.at, slot.at);
    assert_eq!(see(&mut store, &slot, t("04:11"), &zone), None);
    // Moving west creates a different wall slot on the same date.
    assert_eq!(due(&mut store, t("09:00"), &UTC), None);
    assert_eq!(morning(&mut store, t("09:00")).since, last.into());
    assert_eq!(due(&mut store, day("19T10:00"), &UTC), None);
    let mon = morning(&mut store, day("21T09:00"));
    assert_eq!(mon.since, t("03:59").into());
}

#[test]
fn seen_is_guarded_by_instant_and_day_never_a_high_water_mark() {
    let mut store = Store::open_in_memory().unwrap();
    store.finish_first_run(day("10T07:00")).unwrap();
    let west = TimeZone::fixed(offset(-10));
    let east = TimeZone::fixed(offset(14));
    let slot = due(&mut store, t("18:45"), &west).unwrap();
    assert_eq!(slot.kind, Morning);
    assert_eq!(see(&mut store, &slot, t("18:45"), &west), None);
    assert_eq!(see(&mut store, &slot, t("18:46"), &west), None);
    // Same UTC instant, tomorrow in the new zone.
    assert_eq!(due(&mut store, t("18:47"), &east), None);
    // The clock goes back to another date. This earlier occurrence is unseen.
    let earlier = due(&mut store, day("14T09:00"), &UTC).unwrap();
    assert_eq!(earlier.at, day("14T08:45").into());
    assert_eq!(
        see(&mut store, &slot, day("14T09:01"), &UTC),
        Some(earlier.clone())
    );
    let next = due(&mut store, day("14T17:30"), &UTC).unwrap();
    assert_eq!(next.kind, EndOfDay);
    assert_eq!(see(&mut store, &earlier, day("14T17:31"), &UTC), Some(next));
    assert_eq!(due(&mut store, day("15T00:00"), &UTC), None);
    let monday = morning(&mut store, day("14T09:02"));
    assert_eq!(monday.since, day("11T18:00").into());
}

#[test]
fn a_changed_schedule_supersedes_the_open_sheet_and_never_reuses_its_seen() {
    let mut store = Store::open_in_memory().unwrap();
    store.finish_first_run(t("08:45")).unwrap();
    let old = due(&mut store, t("08:45"), &UTC).unwrap();
    let mut a = store.attention().unwrap();
    a.briefings.morning.at = ClockTime::parse("10:00").unwrap();
    let mut a = store
        .set_attention_in(&SetAttention { attention: a }, t("09:10"), &UTC)
        .unwrap();
    assert_eq!(due(&mut store, t("09:11"), &UTC), None);
    assert_eq!(morning(&mut store, t("09:11")).at, old.at);
    let new = due(&mut store, t("10:00"), &UTC).unwrap();
    assert_eq!(see(&mut store, &old, t("10:01"), &UTC), Some(new.clone()));
    assert_eq!(see(&mut store, &new, t("10:02"), &UTC), None);
    a.briefings.morning.at = ClockTime::parse("11:00").unwrap();
    store
        .set_attention_in(&SetAttention { attention: a }, t("10:10"), &UTC)
        .unwrap();
    assert_eq!(due(&mut store, t("11:10"), &UTC), None);
    assert_eq!(morning(&mut store, t("11:10")).at, new.at);
}

#[test]
fn dst_gap_merges_slots_and_fold_does_not_repeat_them() {
    let mut store = Store::open_in_memory().unwrap();
    let zone = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
    let at = |s: &str| s.parse::<Timestamp>().unwrap();
    let mut a = store.attention().unwrap();
    a.working_hours.days = vec![Weekday::Sunday];
    a.briefings.morning.at = ClockTime::parse("02:10").unwrap();
    a.briefings.end_of_day.at = ClockTime::parse("02:40").unwrap();
    let begin = at("2026-03-08T05:00:00Z");
    let mut a = store
        .set_attention_in(&SetAttention { attention: a }, begin, &zone)
        .unwrap();
    store.finish_first_run(begin).unwrap();
    let jump = at("2026-03-08T07:00:00Z");
    assert_eq!(due(&mut store, jump, &zone).unwrap().kind, EndOfDay);
    let b = store
        .briefing(&GetBriefing { kind: EndOfDay }, jump, &zone)
        .unwrap();
    assert_eq!(b.at, b.since);
    assert_eq!(
        refused(store.briefing(&GetBriefing { kind: Morning }, jump, &zone)).code,
        ApiErrorCode::NotFound
    );
    a.briefings.morning.at = ClockTime::parse("01:30").unwrap();
    store
        .set_attention_in(
            &SetAttention { attention: a },
            at("2026-11-01T04:00:00Z"),
            &zone,
        )
        .unwrap();
    let first = at("2026-11-01T05:30:00Z");
    let slot = due(&mut store, first, &zone).unwrap();
    assert_eq!(slot.at, first.into());
    assert_eq!(see(&mut store, &slot, first, &zone), None);
    assert_eq!(due(&mut store, at("2026-11-01T06:30:00Z"), &zone), None);
}

#[test]
fn morning_counts_current_rows_and_first_arrivals_and_end_of_day_has_its_own_lists() {
    use armageddon_proto::local_api::proposals::AgentRole;
    let mut store = world();
    store.finish_first_run(t("07:00")).unwrap();
    store.record_app_action(day("14T18:10")).unwrap();
    let mut p = dev(&previews()[3], "post");
    p.workstream = Target::New {
        title: "Checkout".into(),
        links: vec!["slack:msg:B:1".parse().unwrap()],
    };
    let card = store
        .propose(&p, &Author::Dev, &Accept, t("11:15"))
        .unwrap()
        .0
        .proposal;
    let ws = get(&store, &card).brief.workstream.unwrap().id;
    super::agent::drafter(&mut store, "11:16", Some(ws.as_str()));
    let mut event = json!({"id":"slack:msg:B:1","kind":"message.channel","subject":"slack:msg:B:1",
        "scope":"c","occurred_at":"2026-12-10T11:00:00Z","text":"overnight","raw":{"absent":true}});
    let before = morning(&mut store, t("11:16"));
    super::results::push(&mut store, "slack", vec![event.clone()], t("11:17"));
    event["text"] = json!("edited");
    super::results::push(&mut store, "slack", vec![event], t("11:18"));
    let later = reply(&mut store, "needs");
    for who in [None, Some("Sam")] {
        let mut w: WatchFor =
            serde_json::from_value(json!({"subject":"jira:issue:OPS-7"})).unwrap();
        w.by = who.map(|name| serde_json::from_value(json!({"id":name,"name":name})).unwrap());
        store
            .add_watch(
                &AddWatch {
                    id: ws.clone(),
                    watch: w,
                },
                t("11:19"),
            )
            .unwrap();
    }
    for d in [17, 16, 15, 14] {
        store
            .add_commitment(
                &AddCommitment {
                    workstream: ws.clone(),
                    to: None,
                    text: format!("day {d}"),
                    due: Some(jiff::civil::date(2026, 12, d)),
                },
                t("11:20"),
            )
            .unwrap();
    }
    store
        .start_focus(&Default::default(), t("11:21"), &UTC)
        .unwrap();
    let state = dump(&store);
    let b = morning(&mut store, t("11:22"));
    assert_eq!(b.since, day("14T18:10").into());
    assert_eq!(b.new_events, before.new_events + 1);
    assert_eq!(b.changed.total(), 1);
    let change = &b.changed.rows[0];
    assert_eq!(change.workstream.id, ws);
    assert!(change.event.event.raw.is_none());
    assert_eq!(change.event.revision, 2);
    assert_eq!(change.agent, Some(AgentRole::Drafter));
    assert_eq!(b.needs_you.total(), 2);
    assert!(matches!(&b.needs_you.rows[0],NeedsYou::Proposal{proposal} if proposal.id==later));
    assert!(
        matches!(&b.needs_you.rows[1],NeedsYou::Proposal{proposal} if proposal.id==card && proposal.breaks_through.is_some())
    );
    assert_eq!(b.waiting_on.total(), 1);
    assert_eq!(b.promises.total(), 3);
    assert_eq!(b.promises.rows[0].commitment.text, "day 14");
    assert!(b.done.is_empty());
    assert_eq!(dump(&store), state);
    let e = store
        .briefing(&GetBriefing { kind: EndOfDay }, t("17:30"), &UTC)
        .unwrap();
    assert_eq!(e.promises.total(), 1);
    assert_eq!(e.promises.rows[0].commitment.text, "day 16");
    assert_eq!(e.waiting_on, b.waiting_on);
    assert!(e.changed.is_empty() && e.needs_you.is_empty() && e.gaps.is_empty());
    assert_eq!(e.new_events, 0);
}

#[test]
fn done_orders_actual_sent_instants_with_fractional_edges_not_arrival_times() {
    let mut store = world();
    store.finish_first_run(t("07:00")).unwrap();
    let mut expected = vec![];
    for (key, at) in [
        ("excluded", "08:45:00"),
        ("later", "11:30:00.000000001"),
        ("first", "11:30:00"),
        ("end", "18:00:00"),
        ("future", "18:00:00.1"),
    ] {
        let id = reply(&mut store, key);
        let approved = store
            .approve(&approve_params(&store, &id), t("11:23"))
            .unwrap();
        let ProposalState::Sending { approval, .. } = approved.answer.state else {
            panic!()
        };
        let mut outcome = super::results::outcome(
            &approval.idempotency_key,
            armageddon_proto::ActionStatus::Succeeded,
            format!("2026-12-15T{at}Z").parse().unwrap(),
        );
        outcome.receipt = None;
        store
            .outcome_pushed(&bridge("slack"), outcome, t("11:24"))
            .unwrap();
        expected.push(id);
    }
    let b = store
        .briefing(&GetBriefing { kind: EndOfDay }, t("18:00"), &UTC)
        .unwrap();
    assert_eq!(
        b.done.rows.iter().map(|r| &r.id).collect::<Vec<_>>(),
        [&expected[2], &expected[1], &expected[3]]
    );
    assert_eq!(b.done.total(), 3);
}

#[test]
fn sleep_backfill_closes_scope_gaps_but_not_the_bridges_own_outage() {
    use super::lapse_watch::{complete, registered};
    let mut store = Store::open_in_memory().unwrap();
    let id = bridge("gitlab");
    registered(&mut store, "gitlab", day("14T18:00"));
    store.finish_first_run(day("14T18:05")).unwrap();
    complete(
        &mut store,
        "gitlab",
        "before",
        day("14T18:00"),
        day("14T18:55"),
        day("14T18:55"),
    );
    let start = day("14T19:00");
    store
        .bridge_behind(&id, Some(crate::store::BridgeLag::Failed), start, start)
        .unwrap();
    store.bridge_behind(&id, None, start, t("08:30")).unwrap();
    let before = morning(&mut store, t("08:45"));
    assert_eq!(before.gaps.total(), 2);
    assert_eq!(before.gaps.rows[0].from, day("14T18:55").into());
    assert_eq!(before.gaps.rows[0].to, t("08:45").into());
    let outage = before.gaps.rows[1].clone();
    assert!(outage.scope.is_none());
    assert_eq!((outage.from, outage.to), (start.into(), t("08:30").into()));
    for (key, from, to) in [
        ("finish", t("06:00"), t("08:46")),
        ("middle", day("14T21:00"), t("07:00")),
        ("begin", day("14T18:55"), day("14T22:00")),
    ] {
        complete(&mut store, "gitlab", key, from, to, t("08:46"));
    }
    let after = morning(&mut store, t("08:47"));
    assert_eq!(after.gaps.rows, [outage]);
    assert_eq!(after.gaps.more, 0);
}

#[test]
fn off_time_and_dropped_scopes_are_never_missing_coverage() {
    use super::lapse_watch::registered;
    let mut store = Store::open_in_memory().unwrap();
    let id = bridge("gitlab");
    registered(&mut store, "gitlab", day("14T18:00"));
    store.finish_first_run(day("14T18:05")).unwrap();
    store
        .set_bridge_enabled(&id, false, day("14T19:00"))
        .unwrap();
    store.set_bridge_enabled(&id, true, t("08:30")).unwrap();
    store.set_bridge_enabled(&id, true, t("08:31")).unwrap();
    let first = morning(&mut store, t("08:45"));
    assert_eq!(first.gaps.total(), 1);
    assert_eq!(first.gaps.rows[0].to, day("14T19:00").into());
    store
        .set_hello(
            &id,
            &hello_with("gitlab", world_kinds("gitlab"), &[]),
            t("09:00"),
        )
        .unwrap();
    store
        .set_hello(
            &id,
            &hello_with("gitlab", world_kinds("gitlab"), &[("c", "c")]),
            t("11:00"),
        )
        .unwrap();
    store.forget_bridge(&id, t("12:00")).unwrap();
    let b = morning(&mut store, t("12:10"));
    assert_eq!(
        b.gaps
            .rows
            .iter()
            .map(|g| (g.from.as_jiff(), g.to.as_jiff()))
            .collect::<Vec<_>>(),
        [
            (day("14T18:00"), day("14T19:00")),
            (t("08:30"), t("09:00")),
            (t("11:00"), t("12:00"))
        ]
    );
}

#[test]
fn promises_are_bounded_and_counted_in_due_order() {
    let mut store = world();
    store.finish_first_run(t("07:00")).unwrap();
    let mut p = dev(&previews()[3], "post");
    p.workstream = Target::New {
        title: "Checkout".into(),
        links: vec![],
    };
    let card = store
        .propose(&p, &Author::Dev, &Accept, t("11:15"))
        .unwrap()
        .0
        .proposal;
    let ws = get(&store, &card).brief.workstream.unwrap().id;
    for i in 0..105 {
        store
            .add_commitment(
                &AddCommitment {
                    workstream: ws.clone(),
                    to: None,
                    text: format!("item {i}"),
                    due: Some(jiff::civil::date(2026, 12, if i == 104 { 15 } else { 16 })),
                },
                t("11:16")
                    .checked_add(jiff::SignedDuration::from_secs(i))
                    .unwrap(),
            )
            .unwrap();
    }
    let page = morning(&mut store, t("12:00")).promises;
    assert_eq!((page.rows.len(), page.more, page.total()), (100, 5, 105));
    assert_eq!(page.rows[0].commitment.text, "item 104");
    assert_eq!(page.rows[99].commitment.text, "item 98");
}

/// A promise you ticked kept (V51's `done_at`) is no longer one the morning lists.
#[test]
fn a_promise_kept_is_not_listed() {
    let mut store = world();
    store.finish_first_run(t("07:00")).unwrap();
    let mut p = dev(&previews()[3], "post");
    p.workstream = Target::New {
        title: "Checkout".into(),
        links: vec![],
    };
    let card = store
        .propose(&p, &Author::Dev, &Accept, t("11:15"))
        .unwrap()
        .0
        .proposal;
    let ws = get(&store, &card).brief.workstream.unwrap().id;
    for (i, text) in ["kept", "open"].into_iter().enumerate() {
        store
            .add_commitment(
                &AddCommitment {
                    workstream: ws.clone(),
                    to: None,
                    text: text.to_owned(),
                    due: Some(jiff::civil::date(2026, 12, 15)),
                },
                t("11:16")
                    .checked_add(jiff::SignedDuration::from_secs(i as i64))
                    .unwrap(),
            )
            .unwrap();
    }
    store
        .connection()
        .execute("UPDATE commitments SET done_at=1 WHERE text='kept'", [])
        .unwrap();
    let page = morning(&mut store, t("12:00")).promises;
    let texts: Vec<_> = page
        .rows
        .iter()
        .map(|r| r.commitment.text.as_str())
        .collect();
    assert_eq!((texts, page.total()), (vec!["open"], 1));
}

#[test]
fn an_active_unseen_morning_can_precede_the_seen_one_across_the_date_line() {
    let mut store = Store::open_in_memory().unwrap();
    store.finish_first_run(day("14T07:00")).unwrap();
    let east = TimeZone::fixed(offset(14));
    let west = TimeZone::fixed(offset(-8));
    let now = t("19:00");
    let east_slot = due(&mut store, now, &east).unwrap();
    assert_eq!(east_slot.at, t("18:45").into());
    assert_eq!(see(&mut store, &east_slot, now, &east), None);
    let west_slot = due(&mut store, now, &west).unwrap();
    assert_eq!(west_slot.at, t("16:45").into());
    let b = store
        .briefing(&GetBriefing { kind: Morning }, now, &west)
        .unwrap();
    assert_eq!(b.at, west_slot.at);
    assert_eq!(
        see(&mut store, &east_slot, now, &west),
        Some(west_slot.clone())
    );
    assert_eq!(see(&mut store, &west_slot, now, &west), None);
    assert_eq!(due(&mut store, now, &east), None);
}
