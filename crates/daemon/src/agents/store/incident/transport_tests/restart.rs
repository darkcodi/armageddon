//! A restart carries a begun investigation on where it was, under its own run, until its
//! deadline: the same permission, the same reserved read, never a second search.
use super::*;
use armageddon_proto::{
    Timestamp, Window,
    local_api::{
        agents::{Failure, asks::Answer},
        ids::AskId,
    },
};

/// A crash here: the private DB copied before orderly shutdown ends the run, `edit`ed as
/// the stopped daemon could have left it, then a new daemon on the copy at `at`.
async fn crash(f: Fixture, at: Timestamp, edit: impl FnOnce(&mut Store)) -> Fixture {
    restart(f, at, false, edit).await
}

/// A crash, and a restart whose source says hello only when the test says so if `quiet`.
async fn restart(f: Fixture, at: Timestamp, quiet: bool, edit: impl FnOnce(&mut Store)) -> Fixture {
    let claim = f
        .api
        .incidents()
        .unwrap()
        .pending(None, 1)
        .await
        .unwrap()
        .pop()
        .unwrap()
        .claim;
    let copy = tempfile::tempdir().unwrap();
    let db = copy.path().join("private.db");
    rusqlite::Connection::open(f.dir.path().join("private.db"))
        .unwrap()
        .execute("VACUUM INTO ?1", [db.to_str().unwrap()])
        .unwrap();
    f.close().await;
    let mut store = Store::open(&db).unwrap();
    store.enable_incident_intake();
    edit(&mut store);
    let restart = Restart {
        quiet,
        ..Restart::at(at)
    };
    Fixture::attach_at(copy, store, claim, 1, None, restart).await
}

/// `seconds` after the run began at 11:25, inside the fixture's minute for a permission.
fn soon(seconds: i64) -> Timestamp {
    t(25)
        .as_jiff()
        .checked_add(jiff::SignedDuration::from_secs(seconds))
        .unwrap()
        .into()
}

async fn state(f: &Fixture, id: &HostSessionId) -> SessionState {
    f.api.session(id.clone()).await.unwrap().unwrap().state
}

async fn waiting(f: &Fixture, id: &HostSessionId) -> AskId {
    timeout(WAIT, async {
        loop {
            if let SessionState::NeedsYou { ask } = state(f, id).await {
                break ask.id;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap()
}

/// Allow once, as the app does: again while the resumed run is still taking its slot back.
async fn allow(f: &Fixture, ask: &AskId, at: Timestamp) {
    timeout(WAIT, async {
        while f
            .host
            .answer_permission(ask, PermissionChoice::AllowOnce, at)
            .await
            .is_err()
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
}

/// The person's Allow once, committed just before the crash.
fn answered(s: &mut Store, ask: &AskId) {
    let p = s.pending_incidents(None, 1).unwrap().pop().unwrap();
    let mut r = super::super::record::pending(p).unwrap().record;
    r.state = SessionState::Working { doing: None };
    let r = crate::agents::record::to_core(&r).unwrap();
    s.answer_incident_at(
        ask,
        &Answer::Permission(PermissionChoice::AllowOnce),
        soon(10),
        &r,
        soon(10),
    )
    .unwrap();
}

fn text(f: &Fixture, sql: &str) -> String {
    rusqlite::Connection::open(f.dir.path().join("private.db"))
        .unwrap()
        .query_row(sql, [], |row| row.get(0))
        .unwrap()
}

async fn asked(ask: bool) -> (Fixture, HostSessionId, Option<AskId>) {
    let f = Fixture::new(ask, 1).await;
    let id = f.start().await;
    let a = if ask {
        Some(waiting(&f, &id).await)
    } else {
        None
    };
    (f, id, a)
}

/// One search, completed, and the run closed on its own zero-cost ledger run.
async fn searched_once(f: &mut Fixture, id: &HostSessionId, request: Option<&str>) {
    let post = f.next().await;
    if let Some(request) = request {
        assert_eq!(post.call().request_id.as_str(), request);
    }
    post.complete_at(soon(20));
    f.ended().await;
    let end = state(f, id).await;
    assert!(
        matches!(end, SessionState::Done { .. }),
        "{end:?} read {} ledger {}",
        text(f, "SELECT state FROM incident_reads"),
        text(
            f,
            "SELECT failed||'/'||estimated||'/'||ifnull(charged_at,'open')||'/'||at FROM agent_ledger"
        )
    );
    assert_eq!(f.count("SELECT count(*) FROM requests"), 1);
    assert_eq!(
        f.count("SELECT count(*) FROM agent_ledger WHERE usd=0 AND failed=0 AND estimated=0"),
        1
    );
    assert_eq!(f.count("SELECT count(*) FROM agent_ledger"), 1);
}

#[tokio::test]
async fn a_waiting_permission_survives_a_restart_and_its_answer_searches_once() {
    let (f, id, ask) = asked(true).await;
    let ask = ask.unwrap();
    let mut f = crash(f, soon(20), |_| {}).await;
    assert_eq!(waiting(&f, &id).await, ask);
    assert_eq!(f.count("SELECT count(*) FROM agent_asks"), 1);
    assert_eq!(f.count("SELECT count(*) FROM requests"), 0);
    allow(&f, &ask, soon(20)).await;
    searched_once(&mut f, &id, None).await;
    f.close().await;
}

#[tokio::test]
async fn an_answer_committed_before_the_crash_searches_once_after_it() {
    let (f, id, ask) = asked(true).await;
    let ask = ask.unwrap();
    let mut f = crash(f, soon(20), |s| answered(s, &ask)).await;
    assert_eq!(f.count("SELECT count(*) FROM agent_asks"), 1);
    searched_once(&mut f, &id, None).await;
    f.close().await;
}

#[tokio::test]
async fn a_reserved_read_carries_on_with_the_same_request_after_a_restart() {
    // Preallowed in every phase, and allowed once by the person.
    for (ask, phase) in [
        (false, "created"),
        (false, "attempted"),
        (false, "sent"),
        (true, "created"),
        (true, "attempted"),
    ] {
        let mut f = Fixture::new(ask, 1).await;
        // Holding the bridge's permits keeps the reserved read from its first attempt.
        let mut held = (!ask && phase == "created").then(|| f.held());
        let id = f.start().await;
        if ask {
            let a = waiting(&f, &id).await;
            held = (phase == "created").then(|| f.held());
            allow(&f, &a, t(25)).await;
        }
        let mut pending = None;
        if held.is_some() {
            f.stage("SELECT count(*) FROM incident_reads WHERE attempts=0")
                .await;
        } else {
            let post = f.next().await;
            if phase == "sent" {
                post.answer(StatusCode::ACCEPTED, json!({"status":"accepted"}));
                f.stage("SELECT count(*) FROM requests WHERE state='sent'")
                    .await;
            } else {
                pending = Some(post);
            }
        }
        let request = text(&f, "SELECT request FROM incident_reads");
        let mut f = crash(f, soon(20), |_| {}).await;
        drop((held, pending));
        if phase == "sent" {
            // The bridge took it before the crash: only its push settles it.
            f.push(request.as_str().try_into().unwrap()).await;
            f.ended().await;
            assert!(
                matches!(state(&f, &id).await, SessionState::Done { .. }),
                "{ask} {phase}"
            );
            assert_eq!(f.count("SELECT attempts FROM incident_reads"), 1);
            assert_eq!(f.count("SELECT count(*) FROM requests"), 1);
            f.close().await;
            continue;
        }
        let attempts = f.count("SELECT attempts FROM incident_reads");
        searched_once(&mut f, &id, Some(&request)).await;
        assert_eq!(
            f.count("SELECT attempts FROM incident_reads"),
            attempts + 1,
            "{ask} {phase}"
        );
        f.close().await;
    }
}

#[tokio::test]
async fn past_its_deadline_a_waiting_permission_expires_with_no_search() {
    let (f, id, ask) = asked(true).await;
    let ask = ask.unwrap();
    let f = crash(f, t(31), |_| {}).await;
    f.ended().await;
    assert!(
        matches!(state(&f, &id).await, SessionState::Done { summary: Some(s) } if s == "Search permission expired.")
    );
    assert_eq!(
        text(&f, "SELECT state_name FROM agent_asks"),
        "expired",
        "{ask}"
    );
    assert_eq!(f.count("SELECT count(*) FROM requests"), 0);
    assert_eq!(
        f.count("SELECT count(*) FROM agent_ledger WHERE usd=0 AND failed=1 AND estimated=0"),
        1
    );
    f.close().await;
}

#[tokio::test]
async fn past_its_deadline_an_allowed_search_fails_with_no_search() {
    let (f, id, ask) = asked(true).await;
    let ask = ask.unwrap();
    let f = crash(f, t(31), |s| answered(s, &ask)).await;
    f.ended().await;
    assert!(matches!(
        state(&f, &id).await,
        SessionState::Failed {
            why: Failure::Error { .. },
            retry: false
        }
    ));
    assert_eq!(f.count("SELECT count(*) FROM requests"), 0);
    f.close().await;
}

#[tokio::test]
async fn a_settings_change_while_down_ends_the_waiting_investigation() {
    use armageddon_proto::local_api::agents::{
        incident::{ApplyIncidentSettings, GetIncidentSettings, IncidentChange},
        settings::PutAgentSettings,
    };
    for change in ["budget", "saved search"] {
        let (f, id, _) = asked(true).await;
        let bridge = f.key.bridge.clone();
        let f = crash(f, soon(20), |s| {
            if change == "budget" {
                let mut settings = s.agent_settings().unwrap();
                settings.total.per_day_micros = Some(5_000_000);
                s.put_agent_settings(&PutAgentSettings { settings })
                    .unwrap();
            } else {
                let get = GetIncidentSettings { bridge };
                let view = s.incident_settings(&get).unwrap();
                let p = ApplyIncidentSettings {
                    bridge: get.bridge,
                    revision: view.revision,
                    change: IncidentChange::Remove {
                        id: view.saved.unwrap().id,
                    },
                };
                s.apply_incident_settings(&p, soon(10).as_jiff()).unwrap();
            }
        })
        .await;
        f.ended().await;
        let end = state(&f, &id).await;
        assert!(
            matches!(
                end,
                SessionState::Failed {
                    why: Failure::Error { .. },
                    retry: false
                }
            ),
            "{change}: {end:?}"
        );
        assert_eq!(f.count("SELECT count(*) FROM requests"), 0, "{change}");
        assert_eq!(
            f.count("SELECT count(*) FROM agent_asks WHERE state_name='waiting'"),
            0,
            "{change}"
        );
        f.close().await;
    }
}

/// A reserved read rebuilt from a grant that differs from it in any one fact builds no
/// dispatch: nothing is posted and the run fails.
#[tokio::test]
async fn a_dispatch_rebuilt_from_a_mismatched_grant_builds_nothing() {
    fn later(t: Timestamp) -> Timestamp {
        t.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(60))
            .unwrap()
            .into()
    }
    let cases: [(&str, super::super::writer::Tamper); 4] = [
        ("window", |g| {
            g.window = Window::new(later(g.window.from()), later(g.window.to())).unwrap();
        }),
        ("key", |g| g.key.push('x')),
        ("consent", |g| {
            if let armageddon_core::store::IncidentConsent::You(row) = &mut g.consent {
                row.id = "ask_01JFAX7Z9Y8X7W6V5U4T3S2R1Q".try_into().unwrap();
            }
        }),
        ("started", |g| g.started_at = later(g.started_at)),
    ];
    for (case, tamper) in cases {
        let (mut f, id, ask) = asked(true).await;
        allow(&f, &ask.unwrap(), t(25)).await;
        let held = f.held();
        f.stage("SELECT count(*) FROM incident_reads WHERE attempts=0")
            .await;
        let claim = f
            .api
            .incidents()
            .unwrap()
            .pending(None, 1)
            .await
            .unwrap()
            .pop()
            .unwrap()
            .claim;
        let copy = tempfile::tempdir().unwrap();
        let db = copy.path().join("private.db");
        rusqlite::Connection::open(f.dir.path().join("private.db"))
            .unwrap()
            .execute("VACUUM INTO ?1", [db.to_str().unwrap()])
            .unwrap();
        f.close().await;
        drop(held);
        let mut store = Store::open(&db).unwrap();
        store.enable_incident_intake();
        let restart = Restart {
            tamper: Some(tamper),
            ..Restart::at(soon(20))
        };
        f = Fixture::attach_at(copy, store, claim, 1, None, restart).await;
        f.ended().await;
        let end = state(&f, &id).await;
        assert!(
            matches!(
                end,
                SessionState::Failed {
                    why: Failure::Error { .. },
                    retry: false
                }
            ),
            "{case}: {end:?}"
        );
        assert_eq!(f.count("SELECT attempts FROM incident_reads"), 0, "{case}");
        assert!(f.calls.try_recv().is_err(), "{case}");
        f.close().await;
    }
}

/// A source is published again only by its bridge's next hello, after the restart: the
/// run waits for it, then carries on with the same permission or the same reserved read.
#[tokio::test]
async fn a_restart_before_the_sources_hello_waits_for_it() {
    for phase in ["waiting", "reserved"] {
        let (f, id, ask) = asked(true).await;
        let ask = ask.unwrap();
        let held = (phase == "reserved").then(|| f.held());
        if phase == "reserved" {
            allow(&f, &ask, t(25)).await;
            f.stage("SELECT count(*) FROM incident_reads WHERE attempts=0")
                .await;
        }
        let mut f = restart(f, soon(20), true, |_| {}).await;
        drop(held);
        // Nothing ends it, asks again or posts before the hello.
        for _ in 0..50 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !matches!(
                state(&f, &id).await,
                SessionState::Done { .. } | SessionState::Failed { .. }
            ),
            "{phase}"
        );
        assert!(f.calls.try_recv().is_err(), "{phase}");
        let request = (phase == "reserved").then(|| text(&f, "SELECT request FROM incident_reads"));
        f.hello();
        if phase == "waiting" {
            assert_eq!(waiting(&f, &id).await, ask);
            allow(&f, &ask, soon(20)).await;
        }
        searched_once(&mut f, &id, request.as_deref()).await;
        f.close().await;
    }
}
