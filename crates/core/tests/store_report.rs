//! What the local API asks of the store: each scope's timeline and counts over a range, its
//! summary now and when it goes stale, archived scopes, registered bridges only; updating a
//! registration; and a search page.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use armageddon_core::store::{
    CommandSpec, EnvValue, EnvVar, Mode, Registration, SearchQuery, Store,
};
use armageddon_proto::local_api::{ScopeHealth, Segment};
use armageddon_proto::{LoopbackUrl, ScanStatus, ScopeId};
use common::*;
use serde_json::json;

fn scope(id: &str) -> ScopeId {
    ScopeId::try_from(id).unwrap()
}

fn registration(id: &str) -> Registration {
    Registration {
        id: bridge(id),
        name: id.to_owned(),
        created_at: at("08:00"),
        enabled: true,
        removing: false,
        mode: Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:47900").unwrap()),
    }
}

/// A registered bridge `slack` whose hello declares `scopes` at 09:00.
fn registered(scopes: &[(&str, Option<u32>)]) -> Store {
    let mut store = Store::open_in_memory().unwrap();
    store.insert_bridge(&registration("slack")).unwrap();
    store
        .set_hello(&bridge("slack"), &hello(scopes), now("09:00"))
        .unwrap();
    store
}

fn segment(from: &str, to: &str, status: ScanStatus) -> Segment {
    Segment {
        from: at(from),
        to: at(to),
        status,
    }
}

#[test]
fn a_timeline_shows_the_best_status_of_each_moment_and_counts_within_the_range() {
    let b = bridge("slack");
    let mut store = registered(&[("mentions", Some(300))]);
    store
        .ingest_scans(
            &b,
            &reports([
                report("s1", "mentions", "10:00", "10:10", "complete"),
                report("s2", "mentions", "10:05", "10:20", "partial"),
                report("s3", "mentions", "10:15", "10:30", "failed"),
                report("s4", "mentions", "10:40", "10:50", "complete"),
                // Outside the range: neither in the timeline nor counted.
                report("s5", "mentions", "11:10", "11:20", "failed"),
            ]),
            now("11:30"),
        )
        .unwrap();
    // Two in the range (one of them late: it occurred in s1's complete window and came after
    // it), one deleted, one outside.
    let late = message(1, "mentions", "10:05", "late");
    let on_time = message(2, "mentions", "10:35", "on time");
    let mut deleted = message(3, "mentions", "10:36", "gone");
    let outside = message(4, "mentions", "11:15", "outside");
    store
        .ingest_events(
            &b,
            &events([late, on_time, deleted.clone(), outside]),
            now("11:31"),
        )
        .unwrap();
    deleted["deleted"] = json!(true);
    deleted["text"] = json!(null);
    store
        .ingest_events(&b, &events([deleted]), now("11:32"))
        .unwrap();

    let got = store
        .coverage_report(Some(&b), None, at("10:00"), at("11:00"), now("11:33"))
        .unwrap();
    assert_eq!(got.len(), 1);
    let c = &got[0];
    assert_eq!(
        c.timeline,
        [
            segment("10:00", "10:10", ScanStatus::Complete),
            segment("10:10", "10:20", ScanStatus::Partial),
            segment("10:20", "10:30", ScanStatus::Failed),
            segment("10:40", "10:50", ScanStatus::Complete),
        ]
    );
    let gaps: Vec<_> = c.gaps.iter().map(|w| (w.from(), w.to())).collect();
    assert_eq!(
        gaps,
        [(at("10:30"), at("10:40")), (at("10:50"), at("11:00"))]
    );
    assert_eq!((c.events, c.late, c.failed_scans), (2, 1, 1));
    assert_eq!(c.complete_until, Some(at("10:50")));
    assert_eq!(c.last_report.as_ref().unwrap().scan_id.as_str(), "s5");
    // 3 × 5 minutes after 10:50.
    assert_eq!(c.health, ScopeHealth::Stale { since: at("11:05") });
}

#[test]
fn a_scope_no_longer_declared_is_archived_after_the_declared_ones() {
    let b = bridge("slack");
    let mut store = registered(&[("a", Some(300)), ("b", Some(300))]);
    store
        .ingest_scans(
            &b,
            &reports([report("s1", "b", "09:00", "09:10", "complete")]),
            now("09:10"),
        )
        .unwrap();
    store
        .set_hello(&b, &hello(&[("c", None), ("a", Some(300))]), now("09:11"))
        .unwrap();
    let got = store.coverage_now(&b, now("09:12")).unwrap();
    let scopes: Vec<_> = got
        .iter()
        .map(|s| (s.summary.scope.as_str(), s.summary.health))
        .collect();
    assert_eq!(
        scopes,
        [
            ("a", ScopeHealth::Fresh),
            ("c", ScopeHealth::Fresh),
            ("b", ScopeHealth::Archived)
        ]
    );
    let archived = &got[2];
    assert_eq!(archived.summary.interval_seconds, None);
    assert_eq!(archived.summary.complete_until, Some(at("09:10")));
    assert_eq!(archived.stale_at, None);
    // On events only: never stale.
    assert_eq!(got[1].stale_at, None);
    // In the report too, filtered to one scope.
    let one = store
        .coverage_report(
            Some(&b),
            Some(&scope("b")),
            at("09:00"),
            at("10:00"),
            now("09:12"),
        )
        .unwrap();
    assert_eq!(one.len(), 1);
    assert_eq!(one[0].health, ScopeHealth::Archived);
    assert_eq!(
        one[0].timeline,
        [segment("09:00", "09:10", ScanStatus::Complete)]
    );
}

#[test]
fn a_fresh_scope_says_when_time_alone_makes_it_stale() {
    let b = bridge("slack");
    let mut store = registered(&[("a", Some(300))]);
    // No complete report yet: from its declaration at 09:00.
    let got = store.coverage_now(&b, now("09:01")).unwrap();
    let first = got[0].stale_at.unwrap();
    assert_eq!(
        first.as_jiff(),
        now("09:15") + jiff::SignedDuration::from_nanos(1)
    );
    store
        .ingest_scans(
            &b,
            &reports([report("s1", "a", "09:00", "09:10", "complete")]),
            now("09:10"),
        )
        .unwrap();
    let at_ten = store.coverage_now(&b, now("09:11")).unwrap();
    let stale_at = at_ten[0].stale_at.unwrap();
    assert_eq!(
        stale_at.as_jiff(),
        now("09:25") + jiff::SignedDuration::from_nanos(1)
    );
    // A nanosecond before, still fresh; at it, stale and no further moment.
    let before = stale_at.as_jiff() - jiff::SignedDuration::from_nanos(1);
    assert_eq!(
        store.coverage_now(&b, before).unwrap()[0].summary.health,
        ScopeHealth::Fresh
    );
    let then = store.coverage_now(&b, stale_at.as_jiff()).unwrap();
    assert_eq!(
        then[0].summary.health,
        ScopeHealth::Stale { since: at("09:25") }
    );
    assert_eq!(then[0].stale_at, None);
}

#[test]
fn only_registered_bridges_have_coverage() {
    let mut store = registered(&[("a", Some(300))]);
    // A hello with no registration, and a registered bridge being removed.
    store
        .set_hello(&bridge("loose"), &hello(&[("x", Some(300))]), now("09:00"))
        .unwrap();
    store.insert_bridge(&registration("gone")).unwrap();
    store
        .set_hello(&bridge("gone"), &hello(&[("y", Some(300))]), now("09:00"))
        .unwrap();
    store.mark_bridge_removing(&bridge("gone")).unwrap();
    let all = store
        .coverage_report(None, None, at("09:00"), at("10:00"), now("09:30"))
        .unwrap();
    let bridges: Vec<_> = all.iter().map(|s| s.bridge.as_str()).collect();
    assert_eq!(bridges, ["slack"]);
    assert!(
        store
            .coverage_now(&bridge("gone"), now("09:30"))
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .coverage_now(&bridge("loose"), now("09:30"))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn an_update_replaces_the_name_the_mode_and_the_variables() {
    let mut store = Store::open_in_memory().unwrap();
    let mut r = registration("jira");
    r.mode = Mode::Command(CommandSpec {
        program: "jira-bridge".into(),
        path: "/usr/bin/jira-bridge".into(),
        args: vec!["--fast".into()],
        cwd: None,
        env: vec![
            EnvVar {
                name: "A".into(),
                value: EnvValue::Plain("1".into()),
            },
            EnvVar {
                name: "KEY".into(),
                value: EnvValue::Secret,
            },
        ],
    });
    store.insert_bridge(&r).unwrap();
    let mode = Mode::Command(CommandSpec {
        program: "~/bin/jira".into(),
        path: "/home/u/bin/jira".into(),
        args: vec![],
        cwd: Some("/tmp".into()),
        env: vec![EnvVar {
            name: "KEY".into(),
            value: EnvValue::Secret,
        }],
    });
    assert!(store.update_bridge(&r.id, "Jira Cloud", &mode).unwrap());
    let got = store.bridges().unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].name, "Jira Cloud");
    assert_eq!(got[0].mode, mode);
    assert_eq!((got[0].created_at, got[0].enabled), (r.created_at, true));
    // To URL mode and back: the variables go with the command.
    let url = Mode::Url(LoopbackUrl::try_from("http://127.0.0.1:48000").unwrap());
    assert!(store.update_bridge(&r.id, "Jira", &url).unwrap());
    assert_eq!(store.bridges().unwrap()[0].mode, url);
    assert!(!store.update_bridge(&bridge("nope"), "x", &url).unwrap());
}

#[test]
fn a_search_page_says_whether_more_match_and_lists_the_newest_with_no_words() {
    let b = bridge("slack");
    let mut store = registered(&[("a", Some(300))]);
    let all = (1..=5).map(|n| message(n, "a", &format!("10:0{n}"), &format!("deploy {n}")));
    store.ingest_events(&b, &events(all), now("10:10")).unwrap();
    assert_eq!(store.event_count().unwrap(), 5);
    let mut query = SearchQuery::new("deploy");
    query.limit = 3;
    let (found, more) = store.search_page(&query).unwrap();
    assert!(more);
    let times: Vec<_> = found.iter().map(|e| e.event.occurred_at).collect();
    assert_eq!(times, [at("10:05"), at("10:04"), at("10:03")]);
    query.limit = 5;
    assert!(!store.search_page(&query).unwrap().1);
    // No words: the newest the filters allow.
    let mut none = SearchQuery::new("  ");
    none.limit = 2;
    none.to = Some(at("10:04"));
    let (found, more) = store.search_page(&none).unwrap();
    assert!(more);
    let times: Vec<_> = found.iter().map(|e| e.event.occurred_at).collect();
    assert_eq!(times, [at("10:03"), at("10:02")]);
    // Words with nothing to match on still find nothing.
    assert_eq!(
        store.search_page(&SearchQuery::new("***")).unwrap().0.len(),
        0
    );
}
