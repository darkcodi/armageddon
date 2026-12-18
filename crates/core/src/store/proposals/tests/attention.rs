use super::*;
use armageddon_proto::events::Severity;
use armageddon_proto::local_api::BreakThrough;
use armageddon_proto::local_api::attention::{
    Attention, Person, SetAttention, StartFocus, Weekday,
};
use armageddon_proto::local_api::workstreams::AddCommitment;
use jiff::tz::TimeZone;

const UTC: TimeZone = TimeZone::UTC;

fn save(store: &mut Store, a: Attention, at: &str) -> Attention {
    store
        .set_attention(&SetAttention { attention: a }, t(at))
        .unwrap()
}

fn anchors(store: &Store) -> (Option<i64>, Option<i64>) {
    store
        .connection()
        .query_row(
            "SELECT morning_since, evening_since FROM attention",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

fn person(on: &str, id: &str) -> Person {
    serde_json::from_value(json!({"bridge":on,"actor":{"id":id,"name":"Chosen"}})).unwrap()
}

#[test]
fn first_run_and_each_schedule_have_their_own_clock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("attention.db");
    let mut store = Store::open(&path).unwrap();
    let mut a = store.attention().unwrap();
    assert_eq!(a, Attention::default());
    a.focus.minutes = 12;
    let mut a = save(&mut store, a, "09:00");
    assert_eq!(anchors(&store), (None, None));
    let ns = |hm| Some(i64::try_from(t(hm).as_nanosecond()).unwrap());
    assert_eq!(
        store.finish_first_run(t("10:00")).unwrap(),
        t("10:00").into()
    );
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert_eq!(store.attention().unwrap(), a);
    assert_eq!(
        store.finish_first_run(t("08:00")).unwrap(),
        t("10:00").into()
    );
    assert_eq!(store.first_run_done_at().unwrap(), Some(t("10:00").into()));
    a.working_hours.days.reverse();
    a.focus.minutes = 50;
    let mut a = save(&mut store, a, "10:05");
    assert_eq!(anchors(&store), (ns("10:00"), ns("10:00")));
    a.briefings.morning.on = false;
    let mut a = save(&mut store, a, "10:06");
    assert_eq!(anchors(&store), (None, ns("10:00")));
    a.briefings.morning.on = true;
    let mut a = save(&mut store, a, "10:07");
    assert_eq!(anchors(&store), (ns("10:07"), ns("10:00")));
    a.briefings.end_of_day.at = a.working_hours.to;
    let mut a = save(&mut store, a, "10:08");
    assert_eq!(anchors(&store), (ns("10:07"), ns("10:08")));
    a.working_hours.days.push(Weekday::Saturday);
    save(&mut store, a, "10:09");
    assert_eq!(anchors(&store), (ns("10:09"), ns("10:09")));
}

#[test]
fn invalid_stale_removed_and_exhausted_forms_never_replace_the_winner() {
    let mut store = world();
    let mut set = SetAttention {
        attention: Attention::default(),
    };
    set.attention.focus.minutes = 0;
    assert_eq!(
        refused(store.set_attention(&set, t("11:00"))).code,
        ApiErrorCode::InvalidParams
    );
    set.attention.focus.minutes = 45;
    set.attention.focus.people.people = vec![person("jira", "U1"), person("slack", "U1")];
    let saved = store.set_attention(&set, t("11:01")).unwrap();
    assert_eq!(saved.revision, 1);
    assert_eq!(saved.focus.people, set.attention.focus.people);
    assert_eq!(
        refused(store.set_attention(&set, t("11:01"))).code,
        ApiErrorCode::Conflict
    );
    let slack = bridge("slack");
    let r = store
        .bridges()
        .unwrap()
        .into_iter()
        .find(|r| r.id == slack)
        .unwrap();
    let stale = SetAttention {
        attention: saved.clone(),
    };
    store.mark_bridge_removing(&slack).unwrap();
    assert_eq!(
        refused(store.set_attention(&stale, t("11:02"))).code,
        ApiErrorCode::Conflict
    );
    assert_eq!(store.attention().unwrap(), saved);
    store.forget_bridge(&slack, t("11:02")).unwrap();
    store.insert_bridge(&r).unwrap();
    assert_eq!(
        refused(store.set_attention(&stale, t("11:03"))).code,
        ApiErrorCode::Conflict
    );
    let mut current = store.attention().unwrap();
    assert_eq!(current.revision, 2);
    assert_eq!(current.focus.people.people, [person("jira", "U1")]);
    current.focus.people.people.push(person("other", "U1"));
    assert_eq!(
        refused(store.set_attention(&SetAttention { attention: current }, t("11:04"))).code,
        ApiErrorCode::Conflict
    );
    store
        .connection()
        .execute("UPDATE attention SET revision=4294967295", [])
        .unwrap();
    let max = SetAttention {
        attention: store.attention().unwrap(),
    };
    store.forget_bridge(&bridge("jira"), t("11:04")).unwrap();
    assert_eq!(
        refused(store.set_attention(&max, t("11:05"))).code,
        ApiErrorCode::Conflict
    );
    let now = store.attention().unwrap();
    assert_eq!(now.revision, u32::MAX);
    assert!(now.focus.people.people.is_empty());
}

#[test]
fn focus_is_an_absolute_interval_that_cannot_revive() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("focus.db");
    let mut store = Store::open(&path).unwrap();
    let mut a = Attention::default();
    a.focus.minutes = 30;
    save(&mut store, a, "11:00");
    let first = store
        .start_focus(&StartFocus::default(), t("11:10"), &UTC)
        .unwrap();
    assert_eq!(first.until, t("11:40").into());
    let next = store
        .start_focus(&StartFocus { minutes: Some(60) }, t("11:20"), &UTC)
        .unwrap();
    assert_eq!(next.started_at, t("11:20").into());
    assert_eq!(next.until, t("12:20").into());
    assert!(!store.expire_focus(t("11:40")).unwrap());
    let edge = jiff::Timestamp::from_nanosecond(i128::from(i64::MAX)).unwrap();
    assert!(
        store
            .start_focus(&StartFocus::default(), edge, &UTC)
            .is_err()
    );
    assert_eq!(
        refused(store.start_focus(&StartFocus { minutes: Some(721) }, t("11:40"), &UTC)).code,
        ApiErrorCode::InvalidParams
    );
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(
        store.next_attention_wake(t("11:32"), &UTC).unwrap(),
        Some(next.until)
    );
    assert_eq!(
        store.inbox_in(t("11:30"), &UTC).unwrap().summary.focus,
        Some(next)
    );
    assert!(
        store
            .inbox_in(t("12:20"), &UTC)
            .unwrap()
            .summary
            .focus
            .is_none()
    );
    drop(store);
    let mut store = Store::open(&path).unwrap();
    assert!(!store.attention_for(None, t("11:35"), &UTC).unwrap().focused);
    store
        .start_focus(&StartFocus::default(), t("11:40"), &UTC)
        .unwrap();
    assert!(store.expire_focus(t("11:39")).unwrap());
    assert!(!store.expire_focus(t("11:40")).unwrap());
    store
        .start_focus(&StartFocus::default(), t("11:40"), &UTC)
        .unwrap();
    assert!(store.stop_focus().unwrap());
    assert!(!store.stop_focus().unwrap());
    let zone = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
    let before = "2026-03-08T06:55:00Z".parse().unwrap();
    let active = store
        .start_focus(&StartFocus::default(), before, &zone)
        .unwrap();
    assert_eq!(
        active.until.as_jiff(),
        "2026-03-08T07:25:00Z".parse::<jiff::Timestamp>().unwrap()
    );
}

fn reason(store: &Store, id: &ProposalId) -> Option<BreakThrough> {
    let notice = store.attention_for(Some(id), t("11:35"), &UTC).unwrap();
    let inbox = store.inbox_in(t("11:35"), &UTC).unwrap();
    let row = inbox.rows.iter().find(|r| r.id == *id).unwrap();
    assert_eq!(notice.breaks_through, row.breaks_through);
    assert_eq!(notice.focused, inbox.summary.focus.is_some());
    assert!(notice.in_working_hours);
    notice.breaks_through
}

#[test]
fn live_context_by_bridge_and_id_then_todays_promise() {
    let mut store = world();
    let mut p = dev(&previews()[3], "oncall");
    p.workstream = Target::New {
        title: "Checkout".into(),
        links: vec![],
    };
    let mut alert =
        serde_json::to_value(&previews()[3].action.as_ref().unwrap().context.events[0].event)
            .unwrap();
    let hostile = "A.'[0]\" OR 1=1 --🦀";
    let mut dm = json!({"id":"slack:msg:D:123","kind":"message.dm","occurred_at":"2026-12-15T11:02:00Z",
        "scope":"d","subject":"slack:msg:D:123","actor":{"id":hostile,"name":"Live"}});
    super::results::push(&mut store, "slack", vec![dm.clone()], t("11:05"));
    p.context.events.push("slack:msg:D:123".parse().unwrap());
    let id = store
        .propose(&p, &Author::Dev, &Accept, t("11:15"))
        .unwrap()
        .0
        .proposal;
    let ws = get(&store, &id).brief.workstream.unwrap().id;
    let high = Some(BreakThrough::Alert {
        severity: Severity::High,
    });
    assert_eq!(reason(&store, &id), high);
    let mut a = store.attention().unwrap();
    a.focus.people.people = vec![person("jira", hostile), person("slack", "wrong")];
    a.focus.promises_due = true;
    let mut a = save(&mut store, a, "11:16");
    let ordinary = reply(&mut store, "also");
    let before = dump(&store);
    let focus = store
        .start_focus(&StartFocus::default(), t("11:17"), &UTC)
        .unwrap();
    assert_eq!(focus.held, 1);
    assert_eq!(reason(&store, &id), high);
    assert_eq!(dump(&store), before);
    assert_eq!(reason(&store, &ordinary), None);
    // A different bridge now reports the same event id, but only the original counts.
    super::results::push(&mut store, "jira", vec![alert.clone()], t("11:18"));
    alert["fields"]["severity"] = json!("low");
    super::results::push(&mut store, "splunk", vec![alert.clone()], t("11:19"));
    assert_eq!(reason(&store, &id), None);
    assert_eq!(
        store
            .inbox_in(t("11:35"), &UTC)
            .unwrap()
            .summary
            .focus
            .unwrap()
            .held,
        2
    );
    a.focus.people.people.push(person("slack", hostile));
    let mut a = save(&mut store, a, "11:20");
    let direct = Some(BreakThrough::DirectMessage {
        from: serde_json::from_value(dm["actor"].clone()).unwrap(),
    });
    assert_eq!(reason(&store, &id), direct);
    let due = jiff::civil::date(2026, 12, 15);
    store
        .add_commitment(
            &AddCommitment {
                workstream: ws,
                to: None,
                text: "Reply".into(),
                due: Some(due),
            },
            t("11:21"),
        )
        .unwrap();
    assert_eq!(reason(&store, &id), direct);
    a.focus.alerts.severities.push(Severity::Low);
    let mut a = save(&mut store, a, "11:22");
    assert_eq!(
        reason(&store, &id),
        Some(BreakThrough::Alert {
            severity: Severity::Low
        })
    );
    a.focus.alerts.on = false;
    let mut a = save(&mut store, a, "11:23");
    assert_eq!(reason(&store, &id), direct);
    a.focus.people.on = false;
    let mut a = save(&mut store, a, "11:24");
    assert_eq!(reason(&store, &id), Some(BreakThrough::PromiseDue { due }));
    a.focus.people.on = true;
    save(&mut store, a, "11:25");
    dm["deleted"] = json!(true);
    super::results::push(&mut store, "slack", vec![dm], t("11:26"));
    assert_eq!(reason(&store, &id), Some(BreakThrough::PromiseDue { due }));
    // The promise kept is no longer due: it breaks through no more, and nothing else does.
    store
        .connection()
        .execute("UPDATE commitments SET done_at = 1", [])
        .unwrap();
    assert_eq!(reason(&store, &id), None);
    store
        .connection()
        .execute("UPDATE commitments SET done_at = NULL", [])
        .unwrap();
    assert_eq!(reason(&store, &id), Some(BreakThrough::PromiseDue { due }));
    let tomorrow = TimeZone::fixed(jiff::tz::offset(14));
    let remote = store.inbox_in(t("11:35"), &tomorrow).unwrap();
    assert!(remote.rows.iter().all(|r| r.breaks_through.is_none()));
    assert_eq!(remote.summary.focus.unwrap().held, 2);
    assert_eq!(remote.summary.needs_you, 2);
    store
        .connection()
        .execute("UPDATE commitments SET due=NULL", [])
        .unwrap();
    assert_eq!(reason(&store, &id), None);
}

#[test]
fn a_readded_source_never_inherits_the_old_context() {
    let mut store = world();
    let mut p = dev(&previews()[3], "one");
    let id = store
        .propose(&p, &Author::Dev, &Accept, t("11:15"))
        .unwrap()
        .0
        .proposal;
    assert!(reason(&store, &id).is_some());
    let source = bridge("splunk");
    let r = store
        .bridges()
        .unwrap()
        .into_iter()
        .find(|r| r.id == source)
        .unwrap();
    store.mark_bridge_removing(&source).unwrap();
    assert_eq!(reason(&store, &id), None);
    store.forget_bridge(&source, t("11:18")).unwrap();
    store.insert_bridge(&r).unwrap();
    assert_eq!(reason(&store, &id), None);
    p.key = "two".parse().unwrap();
    let archived = store
        .propose(&p, &Author::Dev, &Accept, t("11:19"))
        .unwrap()
        .0
        .proposal;
    assert_eq!(reason(&store, &archived), None);
    let mut alert =
        serde_json::to_value(&previews()[3].action.as_ref().unwrap().context.events[0].event)
            .unwrap();
    alert["fields"]["severity"] = json!("critical");
    super::results::push(&mut store, "splunk", vec![alert], t("11:20"));
    assert_eq!(reason(&store, &id), None);
    assert_eq!(reason(&store, &archived), None);
    p.key = "three".parse().unwrap();
    let fresh = store
        .propose(&p, &Author::Dev, &Accept, t("11:21"))
        .unwrap()
        .0
        .proposal;
    assert_eq!(
        reason(&store, &fresh),
        Some(BreakThrough::Alert {
            severity: Severity::Critical
        })
    );
}

#[test]
fn agent_replaces_its_sources_and_the_most_severe_enabled_alert_wins() {
    let mut store = world();
    let session = super::agent::drafter(&mut store, "11:10", None);
    let mut p = dev(&previews()[0], "one");
    let fixtures = previews();
    let alert = &fixtures[3].action.as_ref().unwrap().context.events[0].event;
    p.context.events.push(alert.id.clone());
    let mut other = serde_json::to_value(alert).unwrap();
    other["id"] = json!("splunk:query:threshold");
    other["kind"] = json!("query.threshold_breached");
    other["fields"]["severity"] = json!("critical");
    super::results::push(&mut store, "splunk", vec![other], t("11:17"));
    p.context
        .events
        .push("splunk:query:threshold".parse().unwrap());
    let (one, _) = store
        .propose_as_agent(&session.id, &p, &Accept, t("11:18"))
        .unwrap();
    assert_eq!(
        reason(&store, &one.proposal),
        Some(BreakThrough::Alert {
            severity: Severity::Critical
        })
    );
    let mut next = dev(&previews()[0], "two");
    next.payload["text"] = json!("Changed");
    let (two, _) = store
        .propose_as_agent(&session.id, &next, &Accept, t("11:19"))
        .unwrap();
    assert_eq!(two.proposal, one.proposal);
    assert!(two.revised);
    assert_eq!(reason(&store, &two.proposal), None);
}

#[test]
fn focus_leaves_cancel_reachable_and_does_not_decide_or_reorder() {
    use armageddon_proto::local_api::autonomy::Level;
    let mut store = world();
    let a = reply(&mut store, "a");
    store
        .approve(&approve_params(&store, &a), t("11:19"))
        .unwrap();
    super::autonomy::set(
        &mut store,
        "slack",
        "message.reply",
        None,
        Level::Countdown { seconds: 120 },
    )
    .unwrap();
    let b = reply(&mut store, "b");
    suggestion(&mut store, 1);
    let before = store.inbox_in(t("11:19"), &UTC).unwrap();
    let wake = store.next_wake().unwrap();
    let active = store
        .start_focus(&StartFocus::default(), t("11:19"), &UTC)
        .unwrap();
    assert_eq!(active.held, 1);
    let mut after = store.inbox_in(t("11:19"), &UTC).unwrap();
    assert_eq!(after.summary.focus.take(), Some(active));
    assert_eq!(after, before);
    assert_eq!(store.next_wake().unwrap(), wake);
    assert!(matches!(
        get(&store, &b).brief.state,
        ProposalState::CountingDown { .. }
    ));
    assert!(matches!(
        get(&store, &a).brief.state,
        ProposalState::Sending { .. }
    ));
}
