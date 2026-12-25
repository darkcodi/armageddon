use super::*;
use std::time::Instant;

mod answers;
mod calls;
mod costs;
mod failures;
mod folders;
mod groups;
mod names;
mod notes;
mod notices;
mod notifications;
mod offline;
mod restart;

// Real keyring access is confined to the private Secret Service integration test.
static KEYS: std::sync::LazyLock<Mutex<HashMap<(String, String), String>>> =
    std::sync::LazyLock::new(Default::default);
pub(super) enum Entry {
    Private(keyring::Entry),
    /// For a test whose bridges are processes of their own.
    File(std::path::PathBuf),
    Mock((String, String)),
}
/// Where the bridges of such a test find their secrets. It makes this folder in its temporary home,
/// which is all that a bridge gets to know of it.
pub(super) fn shared_keys() -> Option<std::path::PathBuf> {
    let home = std::path::PathBuf::from(std::env::var_os("HOME")?);
    Some(home.join("armageddon-test-keys")).filter(|dir| dir.is_dir())
}

impl Entry {
    pub(super) fn new(service: &str, key: &str) -> keyring::Result<Self> {
        if std::env::var_os("ARMAGEDDON_TEST_PRIVATE_KEYRING").is_some() {
            keyring::Entry::new(service, key).map(Self::Private)
        } else if let Some(dir) = shared_keys() {
            Ok(Self::File(dir.join(format!("{service} {key}"))))
        } else {
            Ok(Self::Mock((service.into(), key.into())))
        }
    }
    pub(super) fn get_password(&self) -> keyring::Result<String> {
        match self {
            Self::Private(e) => e.get_password(),
            Self::File(path) => std::fs::read_to_string(path).map_err(|_| keyring::Error::NoEntry),
            Self::Mock(k) => KEYS
                .lock()
                .unwrap()
                .get(k)
                .cloned()
                .ok_or(keyring::Error::NoEntry),
        }
    }
    pub(super) fn set_password(&self, v: &str) -> keyring::Result<()> {
        match self {
            Self::Private(e) => e.set_password(v),
            Self::File(path) => {
                std::fs::write(path, v).unwrap();
                Ok(())
            }
            Self::Mock(k) => {
                KEYS.lock().unwrap().insert(k.clone(), v.into());
                Ok(())
            }
        }
    }
    pub(super) fn delete_credential(&self) -> keyring::Result<()> {
        match self {
            Self::Private(e) => e.delete_credential(),
            Self::File(path) => std::fs::remove_file(path).map_err(|_| keyring::Error::NoEntry),
            Self::Mock(k) => KEYS
                .lock()
                .unwrap()
                .remove(k)
                .map(drop)
                .ok_or(keyring::Error::NoEntry),
        }
    }
}

fn seeded() -> State {
    let mut s = State::default();
    for name in ["Checkout", "Support"] {
        s.command(Command::Create {
            name: name.into(),
            first: String::new(),
            group: String::new(),
        })
        .unwrap();
    }
    let id = s.id();
    let (actions, reads) = providers::capabilities(Source::GitLab);
    s.connections.push(Connection {
        id,
        enabled: true,
        interval: 2,
        actions,
        reads,
        revision: 1,
        ..Default::default()
    });
    for _ in 0..2 {
        s.scanned(
            id,
            1,
            100,
            Ok(Scan {
                account: "Test".into(),
                deliveries: ["a", "b", "c"]
                    .into_iter()
                    .map(|k| Delivery {
                        key: k.into(),
                        title: "Same incident".into(),
                        urgent: k == "a",
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            }),
        );
    }
    s
}
fn route(event: Id, links: &[Id]) -> Routing {
    Routing {
        event,
        links: links.to_vec(),
        event_revision: 1,
        reason: "Verified".into(),
        ..Default::default()
    }
}
fn action(s: &mut State) -> Id {
    s.command(Command::Link {
        event: 4,
        revision: 1,
        remove: None,
        add: Some(1),
    })
    .unwrap();
    s.suggest_action(
        1,
        Action {
            event: 4,
            kind: "change.comment".into(),
            body: "Draft".into(),
            ..Default::default()
        },
        false,
        false,
    )
    .unwrap();
    s.proposals.last().unwrap().id
}
#[test]
fn bulk_link_wakes_the_workstream_once_and_bulk_resort_needs_unlinked_events() {
    let mut s = seeded();
    let leads = |s: &State| {
        s.tasks
            .iter()
            .filter(|t| t.stream == 1 && t.role == "Lead")
            .count()
    };
    let before = leads(&s);
    s.command(Command::LinkAll {
        events: vec![(4, 1), (5, 1), (6, 1)],
        stream: 1,
    })
    .unwrap();
    for id in [4, 5, 6] {
        let e = s.event(id).unwrap();
        assert_eq!(
            (e.links.as_slice(), e.revision, e.pending),
            (&[1][..], 2, false)
        );
    }
    let wakes: Vec<_> = s
        .messages
        .iter()
        .filter(|m| m.stream == 1 && m.author == "Wake")
        .collect();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].events, [4, 5, 6]);
    assert_eq!(leads(&s), before + 1);

    // A changed event, a repeated one or none at all is refused.
    for events in [vec![(4, 2), (5, 1)], vec![(4, 2), (4, 2)], vec![]] {
        let bulk = Command::LinkAll { events, stream: 2 };
        assert!(s.clone().command(bulk).is_err());
    }
    let many = (0..=BULK_EVENTS as Id).map(|id| (id, 1)).collect();
    assert!(
        s.clone()
            .command(Command::ResortAll { events: many })
            .is_err()
    );
    // Linked events stay where the person put them.
    let linked = Command::ResortAll {
        events: vec![(4, 2)],
    };
    assert!(s.clone().command(linked).is_err());
    for id in [4, 5] {
        s.command(Command::Link {
            event: id,
            revision: 2,
            remove: Some(1),
            add: None,
        })
        .unwrap();
    }
    s.command(Command::ResortAll {
        events: vec![(4, 3), (5, 3)],
    })
    .unwrap();
    for id in [4, 5] {
        assert!(s.event(id).unwrap().pending);
    }
    assert!(!s.event(6).unwrap().pending);
}

#[test]
fn bulk_unlink_tells_the_lead_once_and_needs_every_event_linked() {
    let mut s = seeded();
    s.command(Command::LinkAll {
        events: vec![(4, 1), (5, 1), (6, 1)],
        stream: 1,
    })
    .unwrap();
    s.command(Command::Link {
        event: 6,
        revision: 2,
        remove: None,
        add: Some(2),
    })
    .unwrap();
    // Event 6 isn't in workstream 2 at this revision; 4 isn't in it at all.
    for events in [vec![(4, 2)], vec![(5, 2), (6, 2)]] {
        let bulk = Command::UnlinkAll { events, stream: 2 };
        assert!(s.clone().command(bulk).is_err());
    }
    let queued = |s: &State| {
        s.tasks
            .iter()
            .filter(|t| t.stream == 1 && t.role == "Lead" && t.status == "Queued")
            .count()
    };
    let before = queued(&s);
    s.command(Command::UnlinkAll {
        events: vec![(4, 2), (5, 2), (6, 3)],
        stream: 1,
    })
    .unwrap();
    for (id, links) in [(4, vec![]), (5, vec![]), (6, vec![2])] {
        let e = s.event(id).unwrap();
        assert_eq!(e.links, links);
        assert_eq!(e.removed_links, [1]);
    }
    // One note about all of them, in a turn that may already be waiting.
    assert!(queued(&s) <= before + 1);
    let told = s
        .tasks
        .iter()
        .rfind(|t| t.stream == 1 && t.role == "Lead" && t.status == "Queued")
        .unwrap();
    for id in [4, 5, 6] {
        let note = format!("Unlinked event #{id} (");
        assert_eq!(told.prompt.matches(&note).count(), 1, "{}", told.prompt);
    }
}

#[test]
fn delivery_replays_manual_override_and_one_wake_per_batch() {
    let mut s = seeded();
    assert_eq!(s.events.len(), 3);
    s.begin_sort().unwrap();
    let task = s.tasks[0].id;
    assert!(s.begin_sort().is_err());
    s.command(Command::Link {
        event: 4,
        revision: 1,
        remove: None,
        add: Some(2),
    })
    .unwrap();
    s.command(Command::Link {
        event: 4,
        revision: 2,
        remove: Some(2),
        add: None,
    })
    .unwrap();
    let output = AgentOutput {
        routing: vec![route(4, &[2]), route(5, &[1, 2]), route(6, &[1])],
        ..Default::default()
    };
    s.complete(
        task,
        Ok(agents::Turn {
            output,
            allowed: Default::default(),
            patch: None,
        }),
    );
    assert_eq!(s.event(4).unwrap().links, Vec::<Id>::new());
    assert_eq!(s.batches[0].decisions.len(), 2);
    let wakes: Vec<_> = s
        .messages
        .iter()
        .filter(|m| m.stream == 1 && m.author == "Wake")
        .collect();
    assert_eq!(wakes.len(), 1);
    assert_eq!(wakes[0].events, [5, 6]);
    s.command(Command::Link {
        event: 5,
        revision: 2,
        remove: Some(1),
        add: None,
    })
    .unwrap();
    assert_eq!(s.event(5).unwrap().links, [2]);
    assert_eq!(s.batches[0].decisions[0].links, [1, 2]);
}
#[test]
fn invalid_agent_result_rolls_back_all_partial_changes() {
    let mut s = seeded();
    s.begin_sort().unwrap();
    let output = AgentOutput {
        routing: vec![route(4, &[1]), route(5, &[999])],
        ..Default::default()
    };
    s.complete(
        s.tasks[0].id,
        Ok(agents::Turn {
            output,
            allowed: Default::default(),
            patch: None,
        }),
    );
    assert_eq!(s.tasks[0].status, "Failed");
    assert!(s.batches.is_empty() && s.events.iter().all(|e| e.pending && e.links.is_empty()));
}
#[test]
fn first_poll_stores_history_but_only_sorts_live_activity_on_each_bridge() {
    let start = 100_000;
    for source in Source::BUILT_INS {
        let mut s = State::default();
        s.recover();
        assert_eq!(s.intake_cursor, Some(0));
        let mut c = Connection {
            id: s.id(),
            source,
            enabled: true,
            interval: 7,
            scopes: vec!["watch".into()],
            ..Default::default()
        };
        c.prepare_scans(start, false);
        let windows = c.scan_windows(start);
        assert!(!windows.is_empty());
        for (_, window) in windows {
            assert_eq!((window.from, window.to), (start - 420, start), "{source:?}");
        }
        s.connections.push(c);
        let delivery = |key: &str, at| Delivery {
            scope: "watch".into(),
            key: key.into(),
            at,
            urgent: true,
            target: serde_json::json!({"own": key == "own"}),
            ..Default::default()
        };
        let scan = Scan {
            deliveries: vec![
                delivery("history", start - 1),
                delivery("live", start),
                delivery("own", start + 1),
            ],
            ..Default::default()
        };
        s.scanned(1, 0, start + 2, Ok(scan));
        assert_eq!(s.events.len(), 3);
        assert_eq!(s.intake_cursor, Some(4));
        s.begin_sort().unwrap();
        // What the person did themselves is sorted as well.
        assert_eq!(s.tasks[0].events, [3, 4], "{source:?}");
        s.resort(2, 1).unwrap();
        assert!(s.events[0].pending);
    }
}

#[test]
fn what_the_app_sent_joins_its_workstream_and_only_what_the_person_did_is_sorted() {
    const MR: &str = "gitlab:mr:pay/api!118";
    let start = 1_797_328_800;
    let at = jiff::Timestamp::from_second(start).unwrap().to_string();
    let mut s = seeded();
    let id = action(&mut s);
    s.tasks.clear();
    for e in s.events.iter_mut() {
        e.pending = false;
    }
    let sent = |s: &mut State, made: &str| {
        let p = s.proposals.iter_mut().find(|p| p.id == id).unwrap();
        p.status = Status::Sent;
        p.payload["wire"] = serde_json::json!({"bridge":3,"outcome":{
            "status":"succeeded","at":at,"receipt":{"ref":made}}});
    };
    let arrive = |s: &mut State, key: &str, kind: &str, at: Time| {
        let data = Delivery {
            scope: "@mine".into(),
            key: key.into(),
            at,
            target: serde_json::json!({"object":MR,"own":true,"v1":{"kind":kind}}),
            ..Default::default()
        };
        let scan = Scan {
            account: "Test".into(),
            deliveries: vec![data],
            ..Default::default()
        };
        s.scanned(3, 1, at, Ok(scan));
        s.events.iter().last().unwrap().id
    };

    // A comment is known by its reference, an approval by its merge request and the time.
    sent(&mut s, "gitlab:note:pay/api!118:1");
    let comment = arrive(
        &mut s,
        "gitlab:note:pay/api!118:1",
        "change.commented",
        start,
    );
    s.begin_sort().unwrap();
    sent(&mut s, MR);
    let approval = arrive(
        &mut s,
        "gitlab:note:pay/api!118:2",
        "change.approved",
        start + 5,
    );
    s.begin_sort().unwrap();
    for id in [comment, approval] {
        let e = s.event(id).unwrap();
        assert_eq!((e.pending, &e.links[..]), (false, &[1][..]));
    }
    // Neither its Lead nor the Sorting Hat has anything to do, so no reply can answer itself.
    assert!(s.tasks.is_empty() && s.sort_at.is_none());

    // The person's own words at that time, and their approval on another day, are news.
    let words = arrive(
        &mut s,
        "gitlab:note:pay/api!118:3",
        "change.commented",
        start + 6,
    );
    let later = arrive(
        &mut s,
        "gitlab:note:pay/api!118:4",
        "change.approved",
        start + 86_400,
    );
    // So is what they took out of the workstream and sent back.
    let e = s.event(approval).unwrap();
    let (event, revision) = (e.id, e.revision);
    s.command(Command::Link {
        event,
        revision,
        remove: Some(1),
        add: None,
    })
    .unwrap();
    s.resort(event, s.event(event).unwrap().revision).unwrap();
    s.begin_sort().unwrap();
    let sort = s.tasks.iter().find(|t| t.role == "Sort").unwrap().clone();
    assert_eq!(sort.events, [approval, words, later]);

    // The Sorting Hat links the approval, and the Lead hears of it.
    let decisions = sort.events.iter().map(|&id| Routing {
        event_revision: s.event(id).unwrap().revision,
        ..route(id, if id == later { &[2] } else { &[] })
    });
    let decisions = decisions.collect();
    s.apply_routing(&sort, decisions).unwrap();
    assert_eq!(s.event(later).unwrap().links, [2]);
    let mut leads = s.tasks.iter().filter(|t| t.role == "Lead");
    assert!(leads.any(|t| t.stream == 2 && t.events == [later]));
}

#[test]
fn intake_starts_at_the_newest_change_once_and_preserves_pending_catch_up() {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, empty) = Store::open(dir.path()).unwrap();
    let mut s = seeded();
    s.connections[0].prepare_scans(100, false);
    s.events[0].changed = s.id();
    s.intake_cursor = None;
    db.commit(&empty, &s).unwrap();
    drop(db);

    let (mut db, old) = Store::open(dir.path()).unwrap();
    let mut s = old.clone();
    s.recover();
    assert_eq!(s.intake_cursor, Some(7));
    assert!(s.sort_at.is_none());
    assert!(s.events.iter().all(|e| !e.pending));
    s.scanned(
        3,
        1,
        86_400,
        Ok(Scan {
            account: "Test".into(),
            deliveries: vec![Delivery {
                scope: "@mine".into(),
                key: "while-offline".into(),
                at: 101,
                ..Default::default()
            }],
            ..Default::default()
        }),
    );
    db.commit(&old, &s).unwrap();
    drop(db);

    let (_, mut s) = Store::open(dir.path()).unwrap();
    s.recover();
    assert_eq!(s.intake_cursor, Some(8));
    s.begin_sort().unwrap();
    assert_eq!(s.tasks[0].events, [8]);
}

#[test]
fn exact_revision_and_uncertain_delivery_survive_restart() {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, empty) = Store::open(dir.path()).unwrap();
    assert!(Store::open(dir.path()).is_err());
    let mut s = seeded();
    let id = action(&mut s);
    s.command(Command::Edit {
        id,
        revision: 1,
        body: "Corrected".into(),
    })
    .unwrap();
    assert!(s.decide(id, 1, true).is_err());
    s.decide(id, 2, true).unwrap();
    assert_eq!(s.proposal(id).unwrap().status, Status::Sending);
    assert!(s.decide(id, 2, true).is_err());
    s.command(Command::Draft(1, "Follow-up".into(), vec![4]))
        .unwrap();
    db.commit(&empty, &s).unwrap();
    drop(db);
    let (mut db, mut loaded) = Store::open(dir.path()).unwrap();
    loaded.recover();
    assert_eq!(loaded.draft_events[&1], [4]);
    assert_eq!(loaded.drafts[&1], "Follow-up");
    let p = loaded.proposal(id).unwrap();
    assert_eq!(p.body, "Corrected");
    assert_eq!(p.status, Status::Unknown);
    loaded.decide(id, p.revision, true).unwrap();
    assert_eq!(loaded.proposal(id).unwrap().status, Status::Sent);
    loaded.command(Command::Disconnect(3)).unwrap();
    db.commit(&s, &loaded).unwrap();
    drop(db);
    let (_, again) = Store::open(dir.path()).unwrap();
    assert!(again.connections.is_empty());
    assert_eq!(again.events.len(), 3);
    assert_eq!(again.proposal(id).unwrap().status, Status::Sent);
}
#[test]
fn approval_is_checked_again_after_policy_and_connection_changes() {
    let mut s = seeded();
    s.command(Command::Policy(
        3,
        "change.comment".into(),
        Policy::Countdown(15),
    ))
    .unwrap();
    let id = action(&mut s);
    assert!(matches!(
        s.proposal(id).unwrap().status,
        Status::Countdown(_)
    ));
    s.recover();
    assert_eq!(s.proposal(id).unwrap().status, Status::Pending);
    let p = s.proposal(id).unwrap().clone();
    s.command(Command::Policy(3, "change.comment".into(), Policy::Never))
        .unwrap();
    assert!(s.check_dispatch(&p).is_err());
    assert_eq!(s.proposal(id).unwrap().status, Status::Superseded);
    assert!(s.decide(id, p.revision, true).is_err());
    s.command(Command::Enable(3, false)).unwrap();
    assert!(s.check_dispatch(&p).is_err());
}
#[test]
fn stale_guideline_cannot_overwrite_a_newer_edit() {
    let mut s = State::default();
    s.command(Command::Guideline {
        scope: GuidelineScope::all(),
        id: 0,
        revision: 0,
        name: "Release checks".into(),
        text: Some("Original".into()),
    })
    .unwrap();
    let id = s.propose(Proposal {
        change: Change::Guideline(1),
        base: 1,
        body: "New".into(),
        ..Default::default()
    });
    s.command(Command::Guideline {
        scope: GuidelineScope::all(),
        id: 1,
        revision: 1,
        name: "Release checks".into(),
        text: Some("Manual".into()),
    })
    .unwrap();
    assert!(s.decide(id, 1, true).is_err());
    assert_eq!(s.proposal(id).unwrap().status, Status::Superseded);
    assert_eq!(s.guidelines[0].text, "Manual");
}

#[test]
fn lead_drafts_without_dispatch_and_applies_only_confirmed_internal_actions() {
    let mut s = seeded();
    s.command(Command::Link {
        event: 4,
        revision: 1,
        remove: None,
        add: Some(1),
    })
    .unwrap();
    let t = &s.tasks[0];
    let allowed = s.input(t).capabilities;
    let output = AgentOutput {
        text: "Drafted a response.".into(),
        actions: vec![Action {
            event: 4,
            kind: "change.comment".into(),
            body: "Reply".into(),
            ..Default::default()
        }],
        guidelines: vec!["Check release".into()],
        ..Default::default()
    };
    s.complete(
        t.id,
        Ok(agents::Turn {
            output,
            allowed,
            patch: None,
        }),
    );
    assert_eq!(s.proposals.len(), 2);
    assert!(s.proposals.iter().all(|p| p.status == Status::Pending));
    s.decide(s.proposals[1].id, 1, true).unwrap();
    assert_eq!(s.guidelines[0].text, "Check release");
    let id = s.proposals[0].id;
    s.decide(id, 1, true).unwrap();
    s.dispatched(id, Err("Unknown: timeout".into()));
    s.dispatched(id, Ok("Unexpected duplicate answer".into()));
    assert_eq!(s.proposal(id).unwrap().status, Status::Unknown);
}

#[test]
fn edit_permission_is_specific_to_the_active_file_selection() {
    let mut s = seeded();
    s.settings.tools.insert("Edit".into(), Policy::Ask);
    s.command(Command::Files(1, vec!["src/lib.rs".into()]))
        .unwrap();
    let task = s.queue(1, "Subagent", "Check foo".into(), vec![]);
    task.capability = SubagentCapability::WriteFolders;
    let id = task.id;
    assert!(s.needs_consent(&s.tasks[0]));
    s.file_consent(id).unwrap();
    s.command(Command::Files(1, vec!["src/main.rs".into()]))
        .unwrap();
    assert_eq!(s.tasks[0].status, "Stopped");
    assert_eq!(s.proposals[0].status, Status::Superseded);
    assert!(
        s.command(Command::Files(1, vec!["../private".into()]))
            .is_err()
    );
}

fn wait_for(backend: &Backend, ready: impl Fn(&State) -> bool) -> Arc<State> {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if let Some(view) = backend.poll()
            && ready(&view)
        {
            return view;
        }
        thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for a committed view")
}
#[test]
fn live_coordinator_scans_slack_and_recovers_after_close() {
    if !in_slack_fixture(
        "backend::tests::live_coordinator_scans_slack_and_recovers_after_close",
        "single",
        r#"#!/usr/bin/env python3
import json, sys
assert json.loads(json.loads(sys.stdin.readline())["message"]["content"].splitlines()[-2])["role"] == "Lead"
sid = sys.argv[sys.argv.index("--resume" if "--resume" in sys.argv else "--session-id")+1]
print(json.dumps(dict(type="system", subtype="init", session_id=sid)),flush=True)
out = dict(text="Verified",actions=[],reads=[],updates=[],guidelines=[],tasks=[],withdrawals=[],archive=False)
print(json.dumps(dict(type="result",subtype="success",is_error=False,session_id=sid,structured_output=out)))
"#,
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (backend, initial) = Backend::open(Context::default(), dir.path()).unwrap();
    assert!(initial.streams.is_empty());
    assert!(backend.submit(slack_connection()).is_ok());
    let scanned = wait_for(&backend, |s| s.events.len() == 1);
    assert_eq!(scanned.events[0].source, Source::Slack);
    assert_eq!(
        scanned.connections[0].wire.as_ref().unwrap().mode,
        BridgeMode::Builtin(Source::Slack)
    );
    assert!(scanned.events[0].data.body.contains("Verified"));
    assert!(!scanned.events[0].pending);
    assert!(
        backend
            .submit(Command::Create {
                name: "Release".into(),
                first: "Verify the build".into(),
                group: String::new(),
            })
            .is_ok()
    );
    let state = wait_for(&backend, |s| !s.streams.is_empty());
    let stream = state.streams[0].id;
    assert!(
        backend
            .submit(Command::Link {
                event: 2,
                revision: 1,
                add: Some(stream),
                remove: None
            })
            .is_ok()
    );
    wait_for(&backend, |s| s.tasks.len() == 2);
    drop(backend);
    let (_backend, view) = Backend::open(Context::default(), dir.path()).unwrap();
    assert_eq!(view.events[0].links, [stream]);
    assert_eq!(view.messages[0].text, "Verify the build");
    assert_eq!(view.tasks.len(), 2);
}

fn slack_settings() -> armageddon_proto::SettingsPut {
    serde_json::from_value(
        serde_json::json!({"base_revision":"r0","values":{"watch_dms":true,"interval_minutes":5}}),
    )
    .unwrap()
}

fn slack_connection() -> Command {
    Command::ConnectBuiltin {
        source: Source::Slack,
        name: "Slack".into(),
        previous: None,
        settings: Box::new(slack_settings()),
        history: Default::default(),
    }
}

// The mock messages arrived ten seconds ago while the app was closed.
fn reopen_slack(dir: &std::path::Path, stream: &str) -> Backend {
    let (mut db, old) = Store::open(dir).unwrap();
    let mut s = old.clone();
    // Somebody who has done the setup.
    s.setup = Default::default();
    s.recover();
    s.command(Command::Create {
        name: stream.into(),
        first: String::new(),
        group: String::new(),
    })
    .unwrap();
    s.connect_builtin(
        &dir.join("bridges"),
        Source::Slack,
        "Slack".into(),
        None,
        slack_settings(),
        Default::default(),
    )
    .unwrap();
    let c = &mut s.connections[0];
    c.scopes = vec!["dms".into()];
    c.prepare_scans(now() - 60, false);
    db.commit(&old, &s).unwrap();
    drop(db);
    Backend::open(Context::default(), dir).unwrap().0
}

// Route the built-in Slack connector and optional agent turns through the
// same isolated Claude Code fixture. Keep replay timestamps stable across runs.
fn in_slack_fixture(test: &str, scenario: &str, agent: &str) -> bool {
    let mock = r####"#!/usr/bin/env python3
import json, os, pathlib, sys, time
home = pathlib.Path.home()
if "--version" in sys.argv:
    print("2.1.354 (Claude Code)")
    sys.exit()
if sys.argv[1] != "-p" or "--input-format" in sys.argv or "--json-schema" in sys.argv:
    os.execv(home/"agent", ["agent", *sys.argv[1:]])
scenario = "SCENARIO"
if scenario == "slow":
    (home/"slow.pid").write_text(str(os.getpid()))
    time.sleep(20)
cmd = sys.stdin.read()
assert cmd.startswith("/armageddon-slack ")
results = []
for call in json.loads(cmd.split(" ",1)[1])["calls"]:
    if call["tool"] == "slack_read_user_profile":
        results.append(dict(result=dict(content=json.dumps(dict(result="User ID: U07ZZZ0WARD\nUsername: zzz\nReal Name: Zed Ward\n")))))
        continue
    assert call["tool"] == "slack_search_public_and_private"
    args = call["input"]
    start, end = int(args["after"])+1, int(args["before"])-1
    stamp = home/"stamp"
    first = not stamp.exists()
    if first:
        stamp.write_text(str(end-10))
    ts = int(stamp.read_text())
    rows = [(ts, "Verified")]
    page = "End of results - No more pages available.\n"
    if scenario == "group":
        rows = [(ts,"Checkout timeout"), (ts+1,"Payment timeout")] if first else [(ts+2,"Checkout still failing")]
    if scenario == "partial" and first:
        results.append(dict(lost="interrupted"))
        continue
    body = f"# Search Results for: \n\n## Messages ({len(rows)} results)\n"
    body += "".join(f"### Result {i} of {len(rows)}\nChannel: DM (ID: D0PAY00001)\nFrom: Dana (ID: U0DANA0001)\nMessage_ts: {at}.000100\nText: \n> {title}\n\n---\n\n"
                   for i,(at,title) in enumerate(rows,1))
    results.append(dict(result=dict(content=json.dumps(dict(results=body,pagination_info=page)))))
print(json.dumps(dict(num_turns=0,modelUsage={},result="armageddon-slack: "+json.dumps(dict(user="U07ZZZ0WARD",results=results)))))
"####.replace("SCENARIO",scenario);
    isolated_cli(test, &mock, agent)
}

/// Does what a page asks for as the coordinator does, for tests of the window. Nothing runs, so
/// what a bridge or the Sorting Hat says is for the test to add.
pub(crate) fn obey(s: &mut State, c: Command, root: &std::path::Path) {
    let mut next = s.clone();
    let done = match c {
        Command::ConnectBuiltin {
            source,
            name,
            previous,
            settings,
            history,
        } => match next.setup.connection(source) {
            None => next.connect_builtin(root, source, name, previous, *settings, history),
            Some(id) => {
                let mut all = next.connections.iter_mut();
                let c = all.find(|c| c.id == id).unwrap();
                let w = c.wire.as_mut().unwrap();
                (w.settings, w.edited) = (None, true);
                c.status = "Saving settings…".into();
                c.revision += 1;
                Ok(())
            }
        },
        c => next.command(c),
    };
    match done {
        Ok(()) => *s = next,
        Err(why) => s.notice = why,
    }
}

pub(super) fn isolated_cli(test: &str, script: &str, agent: &str) -> bool {
    // Keep changes to PATH and HOME in a new process. No model credentials,
    // MCP configuration or shell startup files from the developer's account.
    use crate::runtime::tests::program;
    const MARKER: &str = "ARMAGEDDON_TEST_WORKFLOW_CHILD";
    if let Some(ran) = std::env::var_os(MARKER) {
        std::fs::write(ran, "").unwrap();
        return true;
    }
    let dir = tempfile::tempdir().unwrap();
    let ran = dir.path().join("ran");
    program(&dir.path().join("agent"), agent);
    program(&dir.path().join("claude"), script);
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .env_clear()
        .env("HOME", dir.path())
        .env(MARKER, &ran)
        .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
        .args(["--exact", test, "--include-ignored", "--nocapture"])
        .status()
        .unwrap();
    assert!(status.success());
    // A name that no test has would pass without running anything.
    assert!(ran.exists(), "There is no test {test}");
    false
}

#[test]
fn lead_sessions_survive_reopen_and_only_replace_missing_transcripts() {
    if !isolated_cli(
        "backend::tests::lead_sessions_survive_reopen_and_only_replace_missing_transcripts",
        r#"#!/usr/bin/env python3
import json, os, pathlib, sys, uuid
args=sys.argv
message=json.loads(sys.stdin.readline())["message"]["content"]
if message=="/compact":
    sid=args[args.index("--resume")+1]
    assert pathlib.Path("transcript").read_text()==sid
    print(json.dumps(dict(type="system",subtype="init",session_id=sid)))
    print(json.dumps(dict(type="system",subtype="compact_boundary",session_id=sid)))
    print(json.dumps(dict(type="result",subtype="success",session_id=sid,is_error=False)))
    sys.exit(0)
data=json.loads(message.splitlines()[-2])
task=data["task"]
assert task!="/compact"
assert data["role"]=="Lead" and "--no-session-persistence" not in args
assert args[args.index("--autocompact")+1]=="auto"
assert "--max-budget-usd" not in args
assert "--strict-mcp-config" in args and "--permission-prompt-tool" in args and "--input-format" in args
cwd=pathlib.Path.cwd()
assert cwd.name==str(data["stream"]) and str(cwd)!=os.environ["TMPDIR"]
record=cwd/"transcript"
resume="--resume" in args
assert resume!=("--session-id" in args)
sid=args[args.index("--resume" if resume else "--session-id")+1]
assert str(uuid.UUID(sid))==sid and sid not in str(data)
history=[m["text"] for m in data["history"]]
if resume:
    assert record.read_text()==sid and "first" not in history
    if task=="missing":
        record.unlink()
        print(json.dumps(dict(type="result",session_id=sid,is_error=True,num_turns=0,
            subtype="error_during_execution",startup_failure_reason="resume_target_not_found")))
        sys.exit(1)
    if task=="mismatch":
        sid=str(uuid.uuid4())
else:
    assert not record.exists()
    if task=="missing":
        assert "first" in history and "answered second" in history
    else:
        assert task in ("first","other") and history==[task]
    record.write_text(sid)
print(json.dumps(dict(type="system",subtype="init",session_id=record.read_text())))
print(json.dumps(dict(type="system",subtype="compact_boundary",session_id=sid)))
out=dict(text="answered "+task,actions=[],reads=[],updates=[],guidelines=[],tasks=[],withdrawals=[],archive=False)
print(json.dumps(dict(type="result",subtype="success",is_error=False,session_id=sid,structured_output=out)))
"#,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let open = || Backend::open(Context::default(), dir.path()).unwrap();
    let (backend, _) = open();
    for first in ["first", "other"] {
        assert!(
            backend
                .submit(Command::Create {
                    name: first.into(),
                    first: first.into(),
                    group: String::new(),
                })
                .is_ok()
        );
    }
    let view = wait_for(&backend, |s| {
        s.tasks.len() == 2 && s.tasks.iter().all(|t| terminal(&t.status))
    });
    let first = view.streams[0].lead_session.clone().unwrap();
    let other = view.streams[1].lead_session.clone().unwrap();
    assert_ne!(first.id, other.id);
    drop(backend);

    let (backend, restored) = open();
    assert_eq!(restored.streams[0].lead_session.as_ref(), Some(&first));
    let send = |text: &str, status: &str| {
        assert!(
            backend
                .submit(Command::Send {
                    stream: restored.streams[0].id,
                    text: text.into(),
                    events: vec![],
                })
                .is_ok()
        );
        let state = wait_for(&backend, |s| {
            s.tasks
                .iter()
                .any(|t| t.prompt == text && terminal(&t.status))
        });
        assert_eq!(state.tasks.last().unwrap().status, status);
        assert_eq!(state.streams[1].lead_session.as_ref(), Some(&other));
        state.streams[0].lead_session.clone().unwrap()
    };
    let second = send("second", "Completed");
    assert_eq!(second.id, first.id);
    assert!(second.through > first.through);
    assert_eq!(send("/compact", "Completed"), second);
    assert_eq!(send("mismatch", "Failed"), second);
    let replacement = send("missing", "Completed");
    assert_ne!(replacement.id, first.id);
    assert_eq!(send("next", "Completed").id, replacement.id);
}

#[test]
fn hat_session_survives_reopen_supports_compact_and_recovers_missing_transcript() {
    if !isolated_cli(
        "backend::tests::hat_session_survives_reopen_supports_compact_and_recovers_missing_transcript",
        r#"#!/usr/bin/env python3
import json, os, pathlib, sys, uuid
args=sys.argv
message=json.loads(sys.stdin.readline())["message"]["content"]
if message=="/compact":
    sid=args[args.index("--resume")+1]
    assert pathlib.Path("transcript").read_text()==sid
    print(json.dumps(dict(type="system",subtype="init",session_id=sid)))
    print(json.dumps(dict(type="system",subtype="compact_boundary",session_id=sid)))
    print(json.dumps(dict(type="result",subtype="success",session_id=sid,is_error=False)))
    sys.exit(0)
data=json.loads(message.splitlines()[-2])
task=data["task"]
assert data["role"]=="Hat" and data["stream"]==0
assert "--no-session-persistence" not in args
assert args[args.index("--autocompact")+1]=="auto"
assert args[args.index("--tools")+1]==""
assert "--strict-mcp-config" in args and "--permission-prompt-tool" in args and "--input-format" in args
cwd=pathlib.Path.cwd()
assert cwd.name=="0" and str(cwd)!=os.environ["TMPDIR"]
record=cwd/"transcript"
resume="--resume" in args
assert resume!=("--session-id" in args)
sid=args[args.index("--resume" if resume else "--session-id")+1]
assert str(uuid.UUID(sid))==sid and sid not in str(data)
history=[m["text"] for m in data["history"]]
if resume:
    assert record.read_text()==sid and "first" not in history and "answered first" not in history
    if task=="missing":
        record.unlink()
        print(json.dumps(dict(type="result",session_id=sid,is_error=True,num_turns=0,
            subtype="error_during_execution",startup_failure_reason="resume_target_not_found")))
        sys.exit(1)
else:
    assert not record.exists()
    if task=="missing":
        assert "first" in history and "answered second" in history
    else:
        assert history==["first"]
    record.write_text(sid)
print(json.dumps(dict(type="system",subtype="init",session_id=record.read_text())))
print(json.dumps(dict(type="result",subtype="success",is_error=False,session_id=sid,result="answered "+task)))
"#,
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let open = || Backend::open(Context::default(), dir.path()).unwrap();
    let (backend, _) = open();
    // /compact before any Hat session exists is refused.
    assert!(
        State::default()
            .command(Command::Send {
                stream: 0,
                text: "/compact".into(),
                events: vec![],
            })
            .is_err()
    );
    let ask = |backend: &Backend, text: &str| {
        assert!(
            backend
                .submit(Command::Send {
                    stream: 0,
                    text: text.into(),
                    events: vec![],
                })
                .is_ok()
        );
        let state = wait_for(backend, |s| {
            s.tasks
                .iter()
                .any(|t| t.prompt == text && terminal(&t.status))
        });
        assert_eq!(state.tasks.last().unwrap().status, "Completed");
        state.hat_session.clone().unwrap()
    };
    let first = ask(&backend, "first");
    drop(backend);

    let (backend, restored) = open();
    assert_eq!(restored.hat_session.as_ref(), Some(&first));
    let second = ask(&backend, "second");
    assert_eq!(second.id, first.id);
    assert!(second.through > first.through);
    assert_eq!(ask(&backend, "/compact"), second);
    let replacement = ask(&backend, "missing");
    assert_ne!(replacement.id, first.id);
    assert_eq!(ask(&backend, "next").id, replacement.id);
}

#[test]
fn end_to_end_with_isolated_executables() {
    if !in_slack_fixture(
        "backend::tests::end_to_end_with_isolated_executables",
        "single",
        r#"#!/bin/sh
set -eu
case " $* " in
  *" --input-format "*) input=$(python3 -c 'import json,sys; print(json.loads(sys.stdin.readline())["message"]["content"].splitlines()[-2])') ;;
  *) input=$(cat) ;;
esac
sid=
model=
stateless=false
while [ "$#" -gt 0 ]; do
  case "$1" in
    --model) model=$2 ;;
    --no-session-persistence) stateless=true ;;
    --session-id) sid=$2; case "$input" in *'"role":"Lead"'*) test ! -e "$HOME/lead"; echo "$sid" > "$HOME/lead" ;; esac ;;
    --resume) sid=$2; test "$sid" = "$(cat "$HOME/lead")" ;;
  esac
  shift
done
case "$input" in
  *'"role":"Lead"'*|*'"role":"Subagent"'*) test -n "$sid" && test "$stateless" = false || exit 1
    test "$model" = opus
    printf '{"type":"system","subtype":"init","session_id":"%s"}\n' "$sid" ;;
  *) test -z "$sid" && test "$stateless" = true || exit 1 ;;
esac
case "$input" in
  *'"role":"Sort"'*) result='{"text":"","routing":[{"event":3,"links":[1],"propose":"","group":"","proposal_key":"","reason":"Release candidate"}]}' ;;
  *'Summarize the delegated findings'*) echo "$input" | grep -q 'Artifact verified.'; result='{"text":"Review complete.","updates":[],"actions":[],"reads":[],"guidelines":[],"withdrawals":[],"archive":false,"tasks":[{"label":"Repeat","task":"Loop.","capability":"read_only"}]}' ;;
  *'The person acted on this workstream'*) result='{"text":"Noted.","updates":[],"actions":[],"reads":[],"guidelines":[],"withdrawals":[],"archive":false,"tasks":[]}' ;;
  *'"role":"Lead"'*) result='{"text":"Reviewed build.","updates":[],"actions":[],"reads":[],"guidelines":["Verify artifacts."],"withdrawals":[],"archive":false,"tasks":[{"label":"Check build","task":"Check artifacts.","capability":"read_only"}]}' ;;
  *'"role":"Subagent"'*) echo "$input" | grep -q '"label":"Check build"'; echo "$input" | grep -q '"capability":"read_only"'; result='{"text":"Artifact verified."}' ;;
  *) exit 1 ;;
esac
printf '{"type":"result","subtype":"success","is_error":false,"session_id":"%s","structured_output":%s}\n' "$sid" "$result"
"#,
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let backend = reopen_slack(dir.path(), "Release");
    let send = |cmd| assert!(backend.submit(cmd).is_ok());
    wait_for(&backend, |s| s.events.len() == 1);
    send(Command::Sort);
    let view = wait_for(&backend, |s| {
        s.messages.iter().any(|m| m.text == "Review complete.")
    });
    assert_eq!(view.event(3).unwrap().links, [1]);
    assert_eq!(view.tasks.len(), 4);
    assert_eq!(view.tasks[2].result, "Artifact verified.");
    assert_eq!(view.tasks[3].parent, Some(view.tasks[1].id));
    assert_eq!(view.batches.len(), 1);
    assert_eq!(view.proposals.len(), 1);
    let id = view.proposals[0].id;
    send(Command::Edit {
        id,
        revision: 1,
        body: "Always check the release signature.".into(),
    });
    send(Command::Decide {
        id,
        revision: 1,
        approve: true,
    });
    let stale = wait_for(&backend, |s| !s.notice.is_empty());
    assert!(stale.guidelines.is_empty());
    assert_eq!(stale.proposals[0].status, Status::Pending);
    send(Command::Decide {
        id,
        revision: 2,
        approve: true,
    });
    wait_for(&backend, |s| s.guidelines.len() == 1);
    send(Command::Scan(2));
    let replay = wait_for(&backend, |s| {
        s.connections[0].coverage.len() == 2 && s.messages.iter().any(|m| m.text == "Noted.")
    });
    assert_eq!(replay.events.len(), 1);
    assert!(replay.tasks.len() >= 5);
    drop(backend);
    let (_, loaded) = Store::open(dir.path()).unwrap();
    assert_eq!(
        loaded.guidelines[0].text,
        "Always check the release signature."
    );
    assert_eq!(loaded.proposals[0].status, Status::Approved);
    assert_eq!(loaded.batches[0].decisions[0].links, [1]);
}

#[test]
fn unresolved_write_blocks_rewording_across_events_for_one_object() {
    let mut s = seeded();
    for e in &mut s.events {
        e.data.target = serde_json::json!({"object":"project/1/mr/2"});
    }
    let id = action(&mut s);
    s.decide(id, 1, true).unwrap();
    s.dispatched(id, Err("Unknown: timeout".into()));
    s.command(Command::Policy(3, "change.comment".into(), Policy::Always))
        .unwrap();
    s.command(Command::Link {
        event: 5,
        revision: 1,
        remove: None,
        add: Some(2),
    })
    .unwrap();
    s.suggest_action(
        2,
        Action {
            event: 5,
            kind: "change.comment".into(),
            body: "Reworded".into(),
            ..Default::default()
        },
        false,
        false,
    )
    .unwrap();
    let p = s.proposals.last().unwrap().clone();
    assert_eq!(p.status, Status::Pending);
    assert!(s.check_dispatch(&p).is_err());
    s.decide(id, s.proposal(id).unwrap().revision, false)
        .unwrap();
    s.decide(p.id, p.revision, true).unwrap();
    assert_eq!(s.proposal(p.id).unwrap().status, Status::Sending);
}

#[test]
fn a_turn_knows_its_own_answer_among_the_same_words() {
    let mut s = seeded();
    // The second is asked for before the first has answered.
    let turns = ["First", "Second"].map(|text| s.queue(1, "Lead", text.into(), vec![]).id);
    let answers = turns.map(|id| {
        let output = AgentOutput {
            text: "No change.".into(),
            ..Default::default()
        };
        s.complete(
            id,
            Ok(agents::Turn {
                output,
                allowed: Default::default(),
                patch: None,
            }),
        );
        let m = s.messages.last().unwrap();
        assert_eq!((&*m.author, &*m.text), ("Lead", "No change."));
        m.id
    });
    assert!(answers[0] > turns[1]);
    let known = |s: &State| {
        let of = |id| s.last_message(s.tasks.iter().find(|t| t.id == id).unwrap());
        turns.map(of)
    };
    assert_eq!(known(&s), answers.map(Some));
    // One that was saved without it is found by what it says, and a silent one has none.
    s.tasks.iter_mut().for_each(|t| t.ended = None);
    assert_eq!(known(&s)[0], Some(answers[0]));
    s.tasks.iter_mut().for_each(|t| t.result.clear());
    assert_eq!(known(&s), [None, None]);
}
#[test]
fn queued_input_includes_late_answers_without_future_questions() {
    let mut s = seeded();
    for question in ["One", "Two", "Three"] {
        s.command(Command::Send {
            stream: 1,
            text: question.into(),
            events: vec![],
        })
        .unwrap();
    }
    s.message(1, "Lead", "Answer to one".into(), vec![], None);
    let input = s.input(&s.tasks[1]);
    let messages: Vec<_> = input.history.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(messages, ["One", "Two", "Answer to one"]);
}

#[cfg(target_os = "linux")]
#[test]
#[ignore = "requires dbus-run-session and gnome-keyring-daemon"]
fn isolated_secret_service_token_lifecycle() {
    use std::{env, fs, process::Command as Process};
    const MARKER: &str = "ARMAGEDDON_TEST_PRIVATE_KEYRING";
    if env::var_os(MARKER).is_none() {
        let dir = tempfile::tempdir().unwrap();
        let status = Process::new("timeout")
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", dir.path())
            .env("XDG_RUNTIME_DIR", dir.path())
            .env(MARKER, "1")
            .args(["20", "dbus-run-session", "--", "/bin/bash", "-ec", r#"
                printf testpass | gnome-keyring-daemon --foreground --unlock --components=secrets --control-directory "$HOME/keyring" &
                pid=$!
                trap 'kill "$pid" || true' EXIT
                for i in {1..100}; do
                    test -S "$HOME/keyring/control" && break
                    sleep 0.02
                done
                test -S "$HOME/keyring/control"
                sleep 0.2
                "$1" --exact backend::tests::isolated_secret_service_token_lifecycle --ignored --nocapture
            "#, "private-keyring"])
            .arg(env::current_exe().unwrap())
            .status().unwrap();
        assert!(status.success());
        return;
    }
    let home = std::path::PathBuf::from(env::var_os("HOME").unwrap());
    assert!(home.join("keyring/control").exists());
    let dir = home.join("profile");
    let (mut store, empty) = Store::open(&dir).unwrap();
    let mut state = empty.clone();
    let first = "synthetic-first-token-for-storage-check";
    let second = "synthetic-second-token-for-storage-check";
    let before = Connection {
        id: state.id(),
        name: "GitLab".into(),
        address: "https://example.invalid".into(),
        credential: "old-id".into(),
        ..Default::default()
    };
    state.connections.push(before.clone());
    store.commit(&empty, &state).unwrap();
    drop(store);
    let before = &before;
    let vault_entry = keyring::Entry::new(vault::VAULT_SERVICE, vault::VAULT_ACCOUNT).unwrap();
    let current = keyring::Entry::new("dev.armageddon.bridge", &before.credential).unwrap();
    let old = keyring::Entry::new("dev.armageddon-new.bridge", &before.credential).unwrap();
    current.set_password(first).unwrap();
    // Recreate a pre-rename credential and verify that first use moves it into the single vault.
    current.delete_credential().unwrap();
    old.set_password(first).unwrap();
    assert_eq!(bridges::secret(before).unwrap().as_str(), first);
    assert!(vault_entry.get_password().unwrap().contains(first));
    assert!(matches!(
        current.get_password(),
        Err(keyring::Error::NoEntry)
    ));
    assert!(matches!(old.get_password(), Err(keyring::Error::NoEntry)));
    // A stale copy cannot override the current token or survive rotation.
    old.set_password("stale").unwrap();
    assert_eq!(bridges::secret(before).unwrap().as_str(), first);
    let (backend, _) = Backend::open(Context::default(), &dir).unwrap();
    let settings=serde_json::from_value(serde_json::json!({"base_revision":"r0","values":{"base_url":before.address},"secrets":{"token":second}})).unwrap();
    assert!(
        backend
            .submit(Command::ConnectBuiltin {
                source: Source::GitLab,
                name: "GitLab".into(),
                previous: Some((before.id, 0)),
                settings,
                history: Default::default()
            })
            .is_ok()
    );
    let updated = wait_for(&backend, |s| s.connections[0].wire.is_some());
    let after = &updated.connections[0];
    assert!(bridges::secret(before).is_err());
    let provider = keyring::Entry::new(protocol::PROVIDER_SERVICE, &after.credential).unwrap();
    assert!(matches!(
        provider.get_password(),
        Err(keyring::Error::NoEntry)
    ));
    assert!(vault_entry.get_password().unwrap().contains(second));
    for file in fs::read_dir(&dir).unwrap() {
        let path = file.unwrap().path();
        if !path.is_file() {
            continue;
        }
        let data = fs::read(path).unwrap();
        for token in [first, second] {
            assert!(!data.windows(token.len()).any(|w| w == token.as_bytes()));
        }
    }
    assert!(backend.submit(Command::Disconnect(after.id)).is_ok());
    wait_for(&backend, |s| s.connections.is_empty());
    assert!(bridges::secret(after).is_err());
    assert!(matches!(
        vault_entry.get_password(),
        Err(keyring::Error::NoEntry)
    ));
}

#[test]
fn changing_to_automatic_sending_cannot_upgrade_an_earlier_turn() {
    let mut s = seeded();
    let before = s.connections.clone();
    let output = AgentOutput {
        actions: vec![Action {
            event: 4,
            kind: "change.comment".into(),
            body: "Reply".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(s.check_permissions(&before, &output).is_ok());
    s.command(Command::Policy(3, "change.approve".into(), Policy::Always))
        .unwrap();
    assert!(s.check_permissions(&before, &output).is_ok());
    s.command(Command::Policy(3, "change.comment".into(), Policy::Always))
        .unwrap();
    assert!(s.check_permissions(&before, &output).is_err());
}

#[test]
fn close_stops_running_bridge_and_flushes_drafts_without_waiting_for_timeout() {
    if !in_slack_fixture(
        "backend::tests::close_stops_running_bridge_and_flushes_drafts_without_waiting_for_timeout",
        "slow",
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let path = std::path::PathBuf::from(std::env::var_os("HOME").unwrap()).join("slow.pid");
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    assert!(backend.submit(slack_connection()).is_ok());
    let start = Instant::now();
    let pid = loop {
        if let Ok(value) = std::fs::read_to_string(&path)
            && let Ok(pid) = value.parse::<libc::pid_t>()
        {
            break pid;
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::sleep(Duration::from_millis(10));
    };
    assert!(
        backend
            .submit(Command::Draft(0, "Closing draft".into(), vec![]))
            .is_ok()
    );
    let close = Instant::now();
    drop(backend);
    // What was killed can take a moment to be gone, but far less than it would run by itself.
    loop {
        assert!(close.elapsed() < Duration::from_secs(3));
        #[expect(unsafe_code, reason = "POSIX process existence probe")]
        // SAFETY: kill takes integer arguments only. Signal 0 sends no signal.
        let status = unsafe { libc::kill(pid, 0) };
        if status == -1 {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    let (_, view) = Store::open(dir.path()).unwrap();
    assert_eq!(view.drafts[&0], "Closing draft");
    assert!(!view.connections[0].wire.as_ref().unwrap().online);
}

fn group(event: Id, key: &str) -> Routing {
    Routing {
        proposal_key: key.into(),
        propose: if key.starts_with("new_") {
            "Incident".into()
        } else {
            String::new()
        },
        ..route(event, &[])
    }
}

fn finish_sort(s: &mut State, routing: Vec<Routing>) {
    s.begin_sort().unwrap();
    let id = s.tasks.last().unwrap().id;
    s.complete(
        id,
        Ok(agents::Turn {
            output: AgentOutput {
                routing,
                ..Default::default()
            },
            patch: None,
            allowed: Default::default(),
        }),
    );
    let t = s.tasks.iter().find(|t| t.id == id).unwrap();
    assert_eq!(t.status, "Completed", "{}", t.result);
}

#[test]
fn group_across_batches_persist_and_merge_once() {
    let mut s = seeded();
    s.events[1].source = Source::Slack;
    let last = s.events.pop().unwrap();
    finish_sort(&mut s, vec![group(4, "new_1"), group(5, "new_1")]);
    assert_eq!(s.proposals.len(), 1);
    let id = s.proposals[0].id;
    assert_eq!(s.proposals[0].events, [4, 5]);
    assert!(
        s.batches[0]
            .decisions
            .iter()
            .all(|r| r.proposal == Some(id))
    );
    assert!(s.events.iter().all(|e| e.links.is_empty() && !e.pending));
    assert!(s.tasks.iter().all(|t| t.role == "Sort"));
    let dir = tempfile::tempdir().unwrap();
    let (mut db, empty) = Store::open(dir.path()).unwrap();
    db.commit(&empty, &s).unwrap();
    drop(db);
    let (_, mut s) = Store::open(dir.path()).unwrap();
    s.events.push(last);
    let input = s.input(&Task {
        role: "Sort".into(),
        events: vec![6],
        ..Default::default()
    });
    assert_eq!(input.pending_streams.len(), 1);
    assert_eq!(input.pending_streams[0].snippets.len(), 2);
    finish_sort(&mut s, vec![group(6, &input.pending_streams[0].key)]);
    assert_eq!(s.batches[1].decisions[0].proposal, Some(id));
    assert_eq!(s.batches[1].decisions[0].propose, "Incident");
    assert_eq!(s.proposals.len(), 1);
    assert_eq!(s.messages.len(), 1);
    assert_eq!(s.messages[0].events, [4, 5, 6]);
    assert!(s.decide(id, 1, true).is_err());
    for (revision, stream) in [(1, 1), (2, 0), (2, 999)] {
        assert!(
            s.command(Command::Merge {
                id,
                revision,
                stream
            })
            .is_err()
        );
    }
    s.command(Command::Archive(2)).unwrap();
    assert!(
        s.command(Command::Merge {
            id,
            revision: 2,
            stream: 2
        })
        .is_err()
    );
    s.command(Command::Merge {
        id,
        revision: 2,
        stream: 1,
    })
    .unwrap();
    assert!(
        s.command(Command::Merge {
            id,
            revision: 3,
            stream: 1
        })
        .is_err()
    );
    assert_eq!(s.streams.len(), 2);
    assert_eq!(s.proposals[0].stream, 1);
    assert_eq!(s.proposals[0].status, Status::Approved);
    assert!(s.events.iter().all(|e| e.links == [1]));
    assert_eq!(s.tasks.iter().filter(|t| t.role == "Lead").count(), 1);
    assert_eq!(s.tasks.last().unwrap().events, [4, 5, 6]);
}

#[test]
fn moving_one_event_preserves_the_rest_and_original_batch() {
    let mut s = seeded();
    finish_sort(
        &mut s,
        vec![group(4, "new_1"), group(5, "new_1"), group(6, "new_2")],
    );
    assert_eq!(s.proposals.len(), 2); // distinct groups can share a title
    let id = s.proposals[0].id;
    s.command(Command::Link {
        event: 4,
        revision: 2,
        remove: None,
        add: Some(1),
    })
    .unwrap();
    assert_eq!(s.proposals[0].events, [5]);
    assert_eq!(s.messages[0].events, [5]);
    assert_eq!(s.batches[0].decisions[0].proposal, Some(id));
    assert!(s.decide(id, 1, true).is_err());
    s.decide(id, 2, true).unwrap();
    assert_eq!(s.streams.len(), 3);
    assert_eq!(s.event(5).unwrap().links, [s.streams[2].id]);
    assert_eq!(s.event(4).unwrap().links, [1]);
    s.command(Command::Link {
        event: 6,
        revision: 2,
        remove: None,
        add: Some(2),
    })
    .unwrap();
    assert_eq!(s.proposals[1].status, Status::Superseded);
}

#[test]
fn corrected_assignments_guide_the_hat_and_cannot_be_automatically_restored() {
    let mut s = seeded();
    finish_sort(&mut s, vec![route(4, &[1]), route(5, &[1]), route(6, &[1])]);
    for (event, add) in [(4, None), (5, Some(2)), (6, None)] {
        s.command(Command::Link {
            event,
            revision: 2,
            remove: Some(1),
            add,
        })
        .unwrap();
    }
    assert!(
        s.command(Command::Resort {
            event: 5,
            revision: 3
        })
        .is_err()
    );
    for event in [4, 6] {
        s.command(Command::Resort { event, revision: 3 }).unwrap();
        assert!(s.command(Command::Resort { event, revision: 3 }).is_err());
    }
    let input = s.input(&Task {
        role: "Sort".into(),
        events: vec![4, 6],
        ..Default::default()
    });
    assert!(
        input
            .corrections
            .iter()
            .any(|c| c.removed == [1] && c.links == [2])
    );
    finish_sort(
        &mut s,
        vec![
            Routing {
                event_revision: 4,
                ..route(4, &[1, 2])
            },
            Routing {
                event_revision: 4,
                ..route(6, &[1])
            },
        ],
    );
    assert_eq!(s.event(4).unwrap().links, [2]);
    assert!(s.event(6).unwrap().links.is_empty());
    assert!(s.batches[1].decisions[1].reason.contains("unlinked"));
    s.command(Command::Link {
        event: 6,
        revision: 5,
        remove: None,
        add: Some(1),
    })
    .unwrap();
    assert!(s.event(6).unwrap().removed_links.is_empty());
}

#[test]
fn revised_proposal_invalidates_inflight_attachment_atomically() {
    let mut s = seeded();
    let remaining = s.events.split_off(1);
    finish_sort(&mut s, vec![group(4, "new_1")]);
    let id = s.proposals[0].id;
    let key = s.proposals[0].pending_stream_key().unwrap();
    s.events.extend(remaining);
    s.begin_sort().unwrap();
    let task = s.tasks.last().unwrap().id;
    s.command(Command::Edit {
        id,
        revision: 1,
        body: "Renamed".into(),
    })
    .unwrap();
    s.complete(
        task,
        Ok(agents::Turn {
            output: AgentOutput {
                routing: vec![group(5, "new_2"), group(6, &key)],
                ..Default::default()
            },
            allowed: Default::default(),
            patch: None,
        }),
    );
    assert_eq!(s.tasks.last().unwrap().status, "Failed");
    assert_eq!(s.proposals.len(), 1);
    assert_eq!(s.proposals[0].events, [4]);
    assert_eq!(s.proposals[0].body, "Renamed");
    assert_eq!(s.batches.len(), 1);
    assert!(s.events[1..].iter().all(|e| e.pending));
}

#[test]
fn sorting_hat_workflow_with_slack() {
    if !in_slack_fixture(
        "backend::tests::sorting_hat_workflow_with_slack",
        "group",
        r#"#!/usr/bin/env python3
import json, sys
data = json.loads(json.loads(sys.stdin.readline())["message"]["content"].splitlines()[-2]) if "--input-format" in sys.argv else json.load(sys.stdin)
if data["role"] == "Lead":
    print(json.dumps(dict(type="system",subtype="init",session_id=sys.argv[sys.argv.index("--session-id")+1])),flush=True)
    sid = sys.argv[sys.argv.index("--session-id")+1]
    out = dict(text="Merged",actions=[],reads=[],updates=[],guidelines=[],tasks=[],withdrawals=[],archive=False)
    print(json.dumps(dict(type="result",subtype="success",is_error=False,session_id=sid,structured_output=out)))
    sys.exit()
assert data["role"] == "Sort"
pending = data["pending_streams"]
if pending:
    assert len(pending)==1 and len(pending[0]["snippets"])==2
    assert pending[0]["title"]=="Checkout"
    key = pending[0]["key"]
else:
    key = "new_incident"
rows = [dict(event=e["id"], links=[], proposal_key=key, propose="", group="", reason="Timeout")
        for e in data["events"]]
if not pending:
    rows[0]["propose"]="Checkout"
print(json.dumps(dict(type="result", subtype="success", is_error=False,
                      structured_output=dict(text="", routing=rows))))
"#,
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let backend = reopen_slack(dir.path(), "Store");
    let send = |cmd| assert!(backend.submit(cmd).is_ok());
    wait_for(&backend, |s| s.events.len() == 2);
    send(Command::Sort);
    let before = wait_for(&backend, |s| s.batches.len() == 1);
    let id = before.proposals[0].id;
    assert_eq!(before.proposals[0].events.len(), 2);
    send(Command::Scan(2));
    wait_for(&backend, |s| s.events.len() == 3);
    send(Command::Sort);
    let after = wait_for(&backend, |s| s.batches.len() == 2);
    assert_eq!(after.proposals.len(), 1);
    assert_eq!(after.proposals[0].events.len(), 3);
    send(Command::Merge {
        id,
        revision: before.proposals[0].revision,
        stream: 1,
    });
    let changed = wait_for(&backend, |s| !s.notice.is_empty());
    assert!(changed.events.iter().all(|e| e.links.is_empty()));
    send(Command::Merge {
        id,
        revision: after.proposals[0].revision,
        stream: 1,
    });
    let merged = wait_for(&backend, |s| s.proposals[0].status == Status::Approved);
    assert!(merged.events.iter().all(|e| e.links == [1]));
    assert_eq!(merged.tasks.last().unwrap().events.len(), 3);
    assert_eq!(merged.streams.len(), 1);
}

#[test]
fn chat_group_reserves_events_for_review_and_rejection_does_not_wake() {
    let mut s = seeded();
    s.command(Command::Send {
        stream: 0,
        text: "Group these".into(),
        events: vec![4, 5],
    })
    .unwrap();
    let task = s.tasks[0].clone();
    s.apply_routing(&task, vec![group(4, "new_1"), group(5, "new_1")])
        .unwrap();
    assert!(s.batches.is_empty());
    let id = s.proposals[0].id;
    assert_eq!(s.proposals[0].events, [4, 5]);
    assert!(!s.event(4).unwrap().pending && !s.event(5).unwrap().pending);
    assert!(
        s.command(Command::Resort {
            event: 4,
            revision: 2
        })
        .is_err()
    );
    s.decide(id, 1, false).unwrap();
    assert_eq!(s.tasks.len(), 1);
    assert_eq!(s.streams.len(), 2);
    assert!(s.events.iter().all(|e| e.links.is_empty()));
    assert!(
        s.command(Command::Merge {
            id,
            revision: 2,
            stream: 1
        })
        .is_err()
    );
    s.command(Command::Resort {
        event: 4,
        revision: 2,
    })
    .unwrap();
    assert!(s.event(4).unwrap().pending);
}

#[test]
fn large_proposal_preserves_all_links_and_bounds_the_single_lead_turn() {
    let mut s = seeded();
    for _ in 0..27 {
        let id = s.id();
        s.events.push(Event {
            id,
            revision: 1,
            pending: true,
            ..Default::default()
        });
    }
    let ids: Vec<_> = s.events.iter().map(|e| e.id).collect();
    finish_sort(
        &mut s,
        ids[..25].iter().map(|id| group(*id, "new_1")).collect(),
    );
    let key = s.proposals[0].pending_stream_key().unwrap();
    finish_sort(
        &mut s,
        ids[25..].iter().map(|id| group(*id, &key)).collect(),
    );
    s.decide(s.proposals[0].id, 2, true).unwrap();
    let stream = s.streams.last().unwrap().id;
    assert!(s.events.iter().all(|e| e.links == [stream]));
    assert_eq!(s.messages.last().unwrap().events, ids);
    assert_eq!(s.tasks.iter().filter(|t| t.role == "Lead").count(), 1);
    let lead = s.tasks.last().unwrap();
    assert_eq!(lead.events, ids[5..]);
    // The 25 it is for, and the newest one of the other bridge.
    let shown = s.input(lead).events;
    assert_eq!(shown.len(), 26);
    assert_eq!((shown[24].connection, shown[25].connection), (0, 3));
}

#[test]
fn managed_slack_recovers_after_a_partial_scan_and_persists_coverage() {
    if !in_slack_fixture(
        "backend::tests::managed_slack_recovers_after_a_partial_scan_and_persists_coverage",
        "partial",
        "",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    assert!(backend.submit(slack_connection()).is_ok());
    let first = wait_for(&backend, |s| !s.connections[0].coverage.is_empty());
    assert!(first.connections[0].coverage[0].partial);
    assert!(backend.submit(Command::Scan(1)).is_ok());
    let s = wait_for(&backend, |s| s.connections[0].coverage.len() >= 2);
    let c = &s.connections[0];
    assert!(!c.coverage[1].partial);
    assert!(!c.watches["dms"].covered.is_empty());
    drop(backend);
    let (_, loaded) = Store::open(dir.path()).unwrap();
    assert_eq!(loaded.connections[0].watches, c.watches);
}

#[test]
fn failed_identification_and_late_scan_responses_cannot_advance_coverage() {
    let mut state = seeded();
    let c = &mut state.connections[0];
    c.prepare_scans(100, false);
    for t in [100, 220, 340] {
        state.scanned(3, 1, t, Err("Credential unavailable".into()));
    }
    let c = &state.connections[0];
    assert_eq!(c.coverage.len(), 6);
    assert!(
        c.watches
            .values()
            .all(|w| w.health(c.interval, 340) == crate::scans::Health::Broken)
    );
    assert!(!c.scan_due(341));
    let old = c.watches.clone();
    state.command(Command::Enable(3, false)).unwrap();
    state.scanned(3, 1, 470, Ok(Scan::default()));
    assert_eq!(state.connections[0].watches, old);
    assert!(!state.connections[0].scan_due(1000));
    state.demo = true;
    state.command(Command::Enable(3, true)).unwrap();
    assert!(state.connections[0].scan_due(471));
    assert!(
        state.connections[0]
            .scan_windows(471)
            .iter()
            .all(|(_, w)| w.from == 0 && w.to == 100)
    );
}

#[test]
fn direct_connections_are_refused_and_slack_has_only_a_bridge_token() {
    let mut state = State::default();
    for source in Source::BUILT_INS {
        assert!(
            state
                .command(Command::Connect {
                    connection: Box::new(Connection {
                        source,
                        ..Default::default()
                    }),
                    secret: String::new()
                })
                .is_err()
        );
    }
    let dir = tempfile::tempdir().unwrap();
    state
        .connect_builtin(
            dir.path(),
            Source::Slack,
            "Slack".into(),
            None,
            slack_settings(),
            Default::default(),
        )
        .unwrap();
    let c = &state.connections[0];
    assert_eq!(c.builtin(), Some(Source::Slack));
    assert!(bridges::secret(c).unwrap().starts_with("armb_"));
    assert!(matches!(
        bridges::entry(protocol::PROVIDER_SERVICE, &c.credential)
            .unwrap()
            .get_password(),
        Err(keyring::Error::NoEntry)
    ));
}

#[test]
fn bash_approval_is_bound_to_the_workstream_selection_and_current_permission() {
    let mut state = seeded();
    let request = Action {
        kind: "Bash".into(),
        body: "wc -l src/lib.rs".into(),
        ..Default::default()
    };
    assert!(state.suggest_tool(1, request.clone()).is_err());
    state.settings.tools.insert("Bash".into(), Policy::Ask);
    state.streams[0].files = vec!["src/lib.rs".into()];
    state.suggest_tool(1, request).unwrap();
    let p = state.proposals.last().unwrap().clone();
    assert_eq!(p.status, Status::Pending);
    assert_eq!(p.body, "wc -l src/lib.rs");
    state.decide(p.id, p.revision, true).unwrap();
    let approved = state.proposal(p.id).unwrap().clone();
    assert_eq!(approved.status, Status::Sending);
    state.streams[0].files.clear();
    let cancel = AtomicBool::new(false);
    assert_eq!(
        dispatch(&state, &approved, &cancel).unwrap_err(),
        "File selection has changed"
    );
    state.settings.tools.insert("Bash".into(), Policy::Never);
    assert_eq!(
        dispatch(&state, &approved, &cancel).unwrap_err(),
        "Tool access revoked"
    );
}

#[test]
fn read_tool_approval_covers_one_turn_and_one_selection() {
    let mut s = seeded();
    s.settings.tools.insert("Read".into(), Policy::Ask);
    s.command(Command::Files(1, vec!["src/lib.rs".into()]))
        .unwrap();
    let id = s.queue(1, "Lead", "Investigate".into(), vec![]).id;
    assert!(s.needs_consent(&s.tasks[0]));
    s.file_consent(id).unwrap();
    let p = s.proposals[0].clone();
    assert_eq!(p.change, Change::Tool("Read".into()));
    assert!(!p.lead_draft(1));
    s.decide(p.id, p.revision, true).unwrap();
    assert_eq!(s.tasks[0].status, "Queued");
    assert!(!s.needs_consent(&s.tasks[0]));
    let next = s.queue(1, "Subagent", "Check".into(), vec![]).id;
    assert!(s.needs_consent(&s.tasks[1]));
    s.file_consent(next).unwrap();
    s.command(Command::Files(1, vec!["src/main.rs".into()]))
        .unwrap();
    assert!(s.needs_consent(&s.tasks[0]));
    assert_eq!(s.tasks[1].status, "Stopped");
    assert_eq!(s.proposals[1].status, Status::Superseded);
}

#[test]
fn old_web_requests_cannot_approve_a_change_in_provider() {
    for (kind, body) in [
        ("WebSearch", "test query"),
        ("WebFetch", "https://example.org"),
    ] {
        let mut s = seeded();
        s.settings.tools.insert(kind.into(), Policy::Ask);
        s.suggest_tool(
            1,
            Action {
                kind: kind.into(),
                body: body.into(),
                ..Default::default()
            },
        )
        .unwrap();
        s.check_dispatch(&s.proposals[0]).unwrap();
        s.proposals[0].payload = serde_json::Value::Null;
        assert_eq!(s.check_dispatch(&s.proposals[0]).unwrap_err(), web::CHANGED);
        s.recover();
        assert_eq!(s.proposals[0].status, Status::Superseded);
    }
}

#[test]
fn upgrading_legacy_delegates_preserves_approvals_and_retry_capabilities() {
    let dir = tempfile::tempdir().unwrap();
    let (mut db, empty) = Store::open(dir.path()).unwrap();
    let mut s = seeded();
    s.settings.tools.insert("Read".into(), Policy::Ask);
    s.settings.tools.insert("Edit".into(), Policy::Ask);
    s.command(Command::Files(1, vec!["lib.rs".into()])).unwrap();
    for role in ["Reviewer", "Investigator", "Coder"] {
        let t = s.queue(1, role, "Check build".into(), vec![]);
        t.parent = Some(20);
        let mut record = serde_json::to_value(&*t).unwrap();
        record.as_object_mut().unwrap().remove("label");
        record.as_object_mut().unwrap().remove("capability");
        *t = serde_json::from_value(record).unwrap();
    }
    s.message(1, "Reviewer", "Existing finding".into(), vec![], None);
    let id = s.tasks[2].id;
    s.tasks[2].status = "Awaiting approval".into();
    let grant = s.propose(Proposal {
        stream: 1,
        base: id,
        change: Change::Tool("Edit".into()),
        payload: serde_json::json!([s.streams[0].folder, s.streams[0].files]),
        ..Default::default()
    });
    s.recover();
    assert!(s.tasks.iter().all(|t| t.role == "Subagent"));
    assert!(
        s.messages
            .iter()
            .any(|m| m.author == "Subagent" && m.text == "Existing finding")
    );
    s.decide(grant, 1, true).unwrap();
    assert!(!s.needs_consent(&s.tasks[2]));
    db.commit(&empty, &s).unwrap();
    drop(db);
    let (_, mut s) = Store::open(dir.path()).unwrap();
    s.recover();
    for i in 0..3 {
        let expected = if i == 2 {
            SubagentCapability::WriteFolders
        } else {
            SubagentCapability::ReadOnly
        };
        let id = s.tasks[i].id;
        assert_eq!(s.tasks[i].capability, expected);
        s.tasks[i].label = "Trace spike".into();
        s.command(Command::Stop(id)).unwrap();
        s.command(Command::Retry(id)).unwrap();
        let retry = s.tasks.last().unwrap();
        assert_eq!(retry.label, "Trace spike");
        assert_eq!(retry.parent, Some(20));
        assert_eq!(s.input(retry).capability, expected);
        assert!(s.needs_consent(retry));
    }
}

#[test]
fn session_permissions_and_live_folders() {
    const TEST: &str = "backend::tests::session_permissions_and_live_folders";
    if !isolated_cli(
        TEST,
        r#"#!/usr/bin/env python3
import json,os,sys,pathlib,subprocess
args=sys.argv
def arg(key):return args[args.index(key)+1]
def send(**r):print(json.dumps(r),flush=True)
sid=arg("--session-id")
assert arg("--model")=="fable"
data=json.loads(json.loads(sys.stdin.readline())["message"]["content"].splitlines()[-2])
folder=pathlib.Path(data["write_folders"][0])
assert folder.is_dir() and folder!=pathlib.Path.cwd() and len(data["write_folders"])==2
assert "WebFetch" not in arg("--tools") and "Edit" in arg("--tools")
settings=json.loads(pathlib.Path(arg("--settings")).read_text()) if not arg("--settings").startswith("{") else json.loads(arg("--settings"))
assert "Edit" in settings["permissions"]["ask"]
config=json.loads(pathlib.Path(arg("--mcp-config")).read_text())["mcpServers"]
assert set(config)=={"armageddon","example"} and config["example"]["type"]=="http"
server=config["armageddon"]
# Run an authenticated relay with the real parent/child relationship.
relay=subprocess.Popen([sys.executable,"-c",'''
import sys,socket,os
s=socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
s.sendall((os.environ["RUN_SECRET"]+"\\n").encode())
stream=s.makefile('rb')
for line in sys.stdin:
 s.sendall(line.encode())
 print(stream.readline().decode(),end='',flush=True)
''',server["args"][-1]],env={"RUN_SECRET":next(iter(server["env"].values()))},stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
def rpc(i,method,**params):
 print(json.dumps(dict(jsonrpc="2.0",id=i,method=method,params=params)),file=relay.stdin,flush=True)
 return json.loads(relay.stdout.readline())["result"]
rpc(1,"initialize",protocolVersion="2025-03-26",capabilities={},clientInfo={"name":"mock","version":"1"})
assert "spawn_subagent" in [x["name"] for x in rpc(2,"tools/list")["tools"]]
for n in [3,4]:
 assert not rpc(n,"tools/call",name="workstream_note",arguments=dict(workstream=data["workstream"],text="From MCP")).get("isError")
send(type="system",subtype="init",session_id=sid,model="test-model")
def call(n,path):
 send(type="control_request",request_id=str(n),request=dict(subtype="can_use_tool",tool_name="Edit",tool_use_id=str(n),input=dict(file_path=str(path),old_string="before",new_string="after")))
 return json.loads(sys.stdin.readline())["response"]["response"]["behavior"]
assert call(1,folder.parent/"outside")=="deny"
assert call(2,folder/"real file")=="allow"
assert call(3,folder/"real file")=="deny"
send(type="result",subtype="success",session_id=sid,is_error=False,result="Finished",total_cost_usd=0.02,usage={"output_tokens":42})
relay.stdin.close()
relay.wait()
"#,
        "",
    ) {
        return;
    }
    let base = tempfile::tempdir().unwrap();
    let folder = base.path().join("no git");
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(folder.join("real file"), "before").unwrap();
    let other = base.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::write(crate::runtime::cli::config_file().unwrap(),r#"{"mcpServers":{"example":{"type":"http","url":"https://example.invalid/mcp"},"excluded":{"command":"never"}}}"#).unwrap();
    let (backend, _) = Backend::open(Context::default(), &base.path().join("data")).unwrap();
    let submit = |c| assert!(backend.submit(c).is_ok());
    submit(Command::Create {
        name: "Live".into(),
        first: String::new(),
        group: String::new(),
    });
    let mut settings = Settings::default();
    settings.tools.insert("Edit".into(), Policy::Ask);
    settings.tools.insert("mcp:example".into(), Policy::Ask);
    settings.tools.insert("WebFetch".into(), Policy::Always);
    settings.models.insert("Lead".into(), "fable".into());
    submit(Command::ConfigureModels(ModelSettings::from(&settings)));
    submit(Command::ConfigureTools(settings.tools));
    submit(Command::Override(1, "WebFetch".into(), Some(Policy::Never)));
    for f in [&folder, &other] {
        submit(Command::Grant(1, f.display().to_string(), true));
    }
    submit(Command::Send {
        stream: 1,
        text: "Inspect".into(),
        events: vec![],
    });
    for approve in [true, false] {
        let view = wait_for(&backend, |s| {
            s.proposals.iter().any(|p| p.status == Status::Pending)
                || s.tasks.iter().any(|t| terminal(&t.status))
        });
        let p = view
            .proposals
            .last()
            .unwrap_or_else(|| panic!("{}", view.notice));
        assert!(matches!(p.change, Change::Permission(_)) && p.body.contains("real file"));
        submit(Command::Decide {
            id: p.id,
            revision: p.revision,
            approve,
        });
    }
    let done = wait_for(&backend, |s| terminal(&s.tasks[0].status));
    assert_eq!(done.tasks[0].result, "Finished");
    assert_eq!(done.tasks[0].cost, Some(0.02));
    assert_eq!(done.tasks[0].usage.as_ref().unwrap().output_tokens, 42);
    assert_eq!(
        done.messages
            .iter()
            .filter(|m| m.text == "From MCP")
            .count(),
        1
    );
}

#[test]
fn failed_and_retried_children_each_wake_once() {
    let mut s = seeded();
    let parent = s.queue(1, "Lead", "Investigate".into(), vec![]).clone();
    let child = s
        .delegate(
            &parent,
            "Research".into(),
            "Check".into(),
            armageddon_agents::SubagentCapability::ReadOnly,
        )
        .unwrap();
    s.complete(child, Err("No connection".into()));
    assert_eq!(s.tasks.len(), 2);
    s.complete(
        parent.id,
        Ok(agents::Turn {
            output: AgentOutput::default(),
            patch: None,
            allowed: Default::default(),
        }),
    );
    assert_eq!(s.tasks.len(), 3);
    let wake = s.tasks[2].id;
    s.complete(wake, Err("No answer".into()));
    s.command(Command::Retry(child)).unwrap();
    let retry = s.tasks.last().unwrap().id;
    s.complete(retry, Err("No connection".into()));
    s.report_children();
    assert_eq!(s.tasks.len(), 5);
    assert_eq!(s.tasks.last().unwrap().parent, Some(parent.id));
}

#[test]
fn only_permission_changes_stop_sessions_that_inherit_them() {
    let mut s = seeded();
    s.command(Command::Override(2, "Read".into(), Some(Policy::Never)))
        .unwrap();
    s.queue(1, "Lead", "Inspect".into(), vec![]).status = "Running".into();
    s.queue(2, "Subagent", "Other".into(), vec![]).status = "Running".into();
    let mut models = ModelSettings::from(&s.settings);
    models.models.insert("Lead".into(), "sonnet".into());
    models.concurrency = 3;
    s.command(Command::ConfigureModels(models)).unwrap();
    assert!(s.settings.tools.is_empty());
    assert!(s.tasks.iter().all(|t| t.status == "Running"));

    let tools = [("Read".into(), Policy::Ask)].into();
    s.settings.tools.insert("mcp:new".into(), Policy::Never);
    s.command(Command::ConfigureTools(tools)).unwrap();
    assert_eq!(s.tasks[0].status, "Stopped");
    assert_eq!(s.tasks[1].status, "Running");
    assert_eq!(s.settings.tools["mcp:new"], Policy::Never);
    assert_eq!(s.settings.models["Lead"], "sonnet");
    assert_eq!(s.settings.concurrency, 3);
}

#[test]
fn old_spending_settings_and_reservations_are_ignored_on_reload() {
    let mut s = seeded();
    let settings: Settings = serde_json::from_value(serde_json::json!({
        "budget_usd": 0, "limits": {"Lead": 0, "Daily": 0},
        "models": {"Lead": "sonnet"}, "concurrency": 2, "children": 0
    }))
    .unwrap();
    s.command(Command::ConfigureModels(ModelSettings::from(&settings)))
        .unwrap();
    assert_eq!(s.settings.models["Lead"], "sonnet");
    assert_eq!((s.settings.concurrency, s.settings.children), (2, 0));
    let saved = serde_json::to_value(&s.settings).unwrap();
    assert!(saved.get("budget_usd").is_none() && saved.get("limits").is_none());

    let mut old = serde_json::to_value(s.queue(1, "Lead", "First".into(), vec![])).unwrap();
    old["started"] = 100000.into();
    old["reserved"] = 1.0.into();
    old["cost"] = 0.5.into();
    let task: Task = serde_json::from_value(old).unwrap();
    assert_eq!(task.cost, Some(0.5));
    let saved = serde_json::to_value(task).unwrap();
    assert!(saved.get("reserved").is_none() && saved.get("started").is_none());
}

#[test]
fn subagent_followup_preserves_session_and_revocation_stops_only_that_stream() {
    let mut s = seeded();
    let child = s.queue(1, "Subagent", "Inspect folder".into(), vec![]);
    child.model = "previous-model".into();
    child.session = Some(LeadSession {
        id: uuid::Uuid::new_v4(),
        through: 2,
    });
    child.status = "Completed".into();
    child.question = Some("Which folder?".into());
    let id = child.id;
    s.command(Command::Continue(id, "The first".into()))
        .unwrap();
    assert_eq!(s.tasks[0].session, s.tasks[1].session);
    assert!(s.tasks[1].model.is_empty());
    assert!(s.tasks[0].question.is_none());
    assert!(
        s.command(Command::Continue(id, "Duplicate".into()))
            .is_err()
    );
    s.tasks[1].status = "Running".into();
    s.queue(2, "Lead", "Other".into(), vec![]).status = "Running".into();
    s.command(Command::Override(1, "Bash".into(), Some(Policy::Never)))
        .unwrap();
    assert_eq!(s.tasks[1].status, "Stopped");
    assert_eq!(s.tasks[2].status, "Running");
}

#[test]
fn permission_is_not_an_editable_or_replayable_action() {
    let mut s = seeded();
    let id = s.queue(1, "Lead", "Inspect".into(), vec![]).id;
    s.tasks[0].status = "Running".into();
    let p = s.propose(Proposal {
        stream: 1,
        change: Change::Permission(id),
        body: "exact arguments".into(),
        ..Default::default()
    });
    assert!(
        s.command(Command::Edit {
            id: p,
            revision: 1,
            body: "other arguments".into()
        })
        .is_err()
    );
    s.recover();
    assert_eq!(s.proposal(p).unwrap().status, Status::Superseded);
    assert!(s.decide(p, 1, true).is_err());
}

#[test]
fn scoped_guidance_is_only_sent_to_the_matching_agent() {
    let mut s = seeded();
    let scopes = [
        GuidelineScope::lead_only(),
        GuidelineScope::subagents_only(),
        GuidelineScope::lead_and_subagents(),
        GuidelineScope::sorting_hat(),
        GuidelineScope {
            lead: true,
            subagents: false,
            sorting_hat: true,
        },
        GuidelineScope::all(),
    ];
    for scope in scopes {
        s.command(Command::Guideline {
            scope,
            id: 0,
            revision: 0,
            name: scope.summary(),
            text: Some(format!("Scope {}", scope.summary())),
        })
        .unwrap();
    }
    for (role, expected) in [("Lead", 4), ("Subagent", 3), ("Sort", 3), ("Hat", 3)] {
        let input = s.input(&Task {
            role: role.into(),
            stream: 1,
            ..Default::default()
        });
        assert_eq!(input.guidelines.len(), expected, "role {role}");
        assert!(input.guidelines.iter().all(|g| g.scope.matches_role(role)));
    }
}

#[test]
fn empty_guideline_scope_is_rejected_and_legacy_sorting_deserializes() {
    let mut s = State::default();
    let empty = GuidelineScope {
        lead: false,
        subagents: false,
        sorting_hat: false,
    };
    assert!(
        s.command(Command::Guideline {
            scope: empty,
            id: 0,
            revision: 0,
            name: "No target".into(),
            text: Some("No target".into()),
        })
        .is_err()
    );
    assert!(
        s.command(Command::Guideline {
            scope: GuidelineScope::lead_only(),
            id: 0,
            revision: 0,
            name: "Line 1\nLine 2".into(),
            text: Some("Single line name required".into()),
        })
        .is_err()
    );
    assert!(
        s.command(Command::Guideline {
            scope: GuidelineScope::lead_only(),
            id: 0,
            revision: 0,
            name: "x".repeat(101),
            text: Some("Too long name".into()),
        })
        .is_err()
    );
    s.command(Command::Guideline {
        scope: GuidelineScope::lead_only(),
        id: 0,
        revision: 0,
        name: "  Lead rule  ".into(),
        text: Some("Lead only".into()),
    })
    .unwrap();
    assert_eq!(s.guidelines[0].name, "Lead rule");
    let p = s.propose(Proposal {
        change: Change::Guideline(1),
        base: 1,
        body: "Lead only revised".into(),
        ..Default::default()
    });
    s.decide(p, 1, true).unwrap();
    assert_eq!(s.guidelines[0].scope, GuidelineScope::lead_only());
    assert_eq!(s.guidelines[0].name, "Lead rule");
    let p2 = s.propose(Proposal {
        change: Change::Guideline(0),
        body: "Sort payment alerts together".into(),
        payload: serde_json::json!({"scope": GuidelineScope::sorting_hat(), "name": "Payment routing"}),
        ..Default::default()
    });
    s.decide(p2, 1, true).unwrap();
    assert_eq!(s.guidelines[1].name, "Payment routing");
    assert_eq!(s.guidelines[1].scope, GuidelineScope::sorting_hat());
    // Removing a guideline ignores scope.
    s.command(Command::Guideline {
        scope: empty,
        id: 1,
        revision: 2,
        name: String::new(),
        text: None,
    })
    .unwrap();
    assert_eq!(s.guidelines.len(), 1);

    let legacy_all: Guideline =
        serde_json::from_str(r#"{"sorting":null,"id":1,"text":"a","revision":1}"#).unwrap();
    assert_eq!(legacy_all.scope, GuidelineScope::all());
    assert_eq!(legacy_all.name, "");
    assert_eq!(legacy_all.display_name(), "Guideline 1");
    let legacy_omitted: Guideline =
        serde_json::from_str(r#"{"id":2,"text":"b","revision":1}"#).unwrap();
    assert_eq!(legacy_omitted.scope, GuidelineScope::all());
    let legacy_general: Guideline =
        serde_json::from_str(r#"{"sorting":false,"id":3,"text":"c","revision":1}"#).unwrap();
    assert_eq!(legacy_general.scope, GuidelineScope::lead_and_subagents());
    let legacy_hat: Guideline =
        serde_json::from_str(r#"{"sorting":true,"id":4,"text":"d","revision":1}"#).unwrap();
    assert_eq!(legacy_hat.scope, GuidelineScope::sorting_hat());
}

#[test]
fn late_bridge_results_resume_the_requesting_child_in_full() {
    let mut s = seeded();
    let child = s.queue(1, "Subagent", "Check a thread".into(), vec![]);
    child.status = "Completed".into();
    child.session = Some(LeadSession {
        id: uuid::Uuid::new_v4(),
        through: 3,
    });
    let id = child.id;
    for n in 1..=5 {
        let p = s.propose(Proposal {
            requester: Some(id),
            change: Change::Read("thread".into()),
            stream: 1,
            status: Status::Sending,
            ..Default::default()
        });
        let body = format!("{} {n}", "detail ".repeat(1000));
        s.dispatched(p, Ok(body.clone()));
        let last = s.tasks.last().unwrap();
        assert_eq!(last.role, "Subagent");
        assert_eq!(last.session, s.tasks[0].session);
        assert_eq!(s.input(last).answers.last().unwrap().text, body);
    }
}

#[test]
fn workstream_grant_never_reinterprets_a_legacy_selection() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().canonicalize().unwrap().display().to_string();
    let mut s = seeded();
    s.streams[0].folder = path.clone();
    s.streams[0].files = vec!["old.rs".into()];
    s.recover();
    assert!(s.streams[0].folders.is_empty());
    s.command(Command::Grant(1, path.clone(), true)).unwrap();
    assert_eq!(s.streams[0].folders, std::slice::from_ref(&path));
    s.command(Command::Grant(1, path, false)).unwrap();
    assert!(s.streams[0].folders.is_empty());
    assert_eq!(s.streams[0].files, ["old.rs"]);
}

#[test]
fn only_the_user_can_compact_a_saved_session() {
    let mut s = seeded();
    let cmd = || Command::Send {
        stream: 1,
        text: "/compact".into(),
        events: vec![],
    };
    assert!(s.command(cmd()).is_err());
    let session = LeadSession {
        id: uuid::Uuid::new_v4(),
        through: 12,
    };
    s.streams[0].lead_session = Some(session.clone());
    let child = s.queue(1, "Subagent", "/compact".into(), vec![]);
    assert!(!child.compact);
    child.session = Some(session);
    child.status = "Completed".into();
    let id = child.id;
    s.command(Command::Continue(id, "/compact".into())).unwrap();
    assert!(s.tasks.last().unwrap().compact);
    assert!(s.tasks.last().unwrap().reported);
    s.command(cmd()).unwrap();
    assert!(s.tasks.last().unwrap().compact);
}

#[test]
fn requests_default_to_always_allow_across_all_bridges() {
    for source in Source::BUILT_INS {
        let (actions, reads) = crate::providers::capabilities(source);
        let c = Connection {
            source,
            actions: actions.clone(),
            reads: reads.clone(),
            ..Default::default()
        };
        assert!(!reads.is_empty(), "{source:?} should declare reads");
        for kind in &reads {
            assert_eq!(c.policy(kind, true), Policy::Always);
        }
        for kind in &actions {
            assert_eq!(c.policy(kind, false), Policy::Ask);
        }
    }

    let mut s = State::default();
    let stream = s.id();
    s.streams.push(Workspace {
        id: stream,
        name: "Work".into(),
        ..Default::default()
    });
    let cid = s.id();
    s.connections.push(Connection {
        id: cid,
        source: Source::Protocol,
        name: "Custom".into(),
        enabled: true,
        actions: vec!["x.custom.act".into()],
        reads: vec!["x.custom.read".into()],
        ..Default::default()
    });
    let event = s.id();
    s.events.push(Event {
        id: event,
        connection: cid,
        source: Source::Protocol,
        links: vec![stream],
        ..Default::default()
    });

    // Unset request defaults to Always allow -> Sending immediately.
    s.suggest_action(
        stream,
        Action {
            event,
            kind: "x.custom.read".into(),
            ..Default::default()
        },
        true,
        false,
    )
    .unwrap();
    assert_eq!(s.proposals.last().unwrap().status, Status::Sending);

    // Unset action still defaults to Ask -> Pending.
    s.suggest_action(
        stream,
        Action {
            event,
            kind: "x.custom.act".into(),
            ..Default::default()
        },
        false,
        false,
    )
    .unwrap();
    assert_eq!(s.proposals.last().unwrap().status, Status::Pending);

    // Explicit Ask override on a request holds it for review.
    s.command(Command::Policy(cid, "x.custom.read".into(), Policy::Ask))
        .unwrap();
    s.proposals.clear();
    s.suggest_action(
        stream,
        Action {
            event,
            kind: "x.custom.read".into(),
            ..Default::default()
        },
        true,
        false,
    )
    .unwrap();
    assert_eq!(s.proposals.last().unwrap().status, Status::Pending);
}

#[test]
fn user_proposal_reject_edit_approve_and_unlink_wake_lead_and_coalesce() {
    let mut s = seeded();
    let event = s.events[0].id;
    s.events[0].links = vec![1];
    s.events[0].pending = false;

    let rejected = s.propose(Proposal {
        stream: 1,
        events: vec![event],
        change: Change::Action("message.reply".into()),
        target: "#ops".into(),
        body: "Post update".into(),
        ..Default::default()
    });
    let edited = s.propose(Proposal {
        stream: 1,
        change: Change::Guideline(0),
        body: "Check logs first".into(),
        ..Default::default()
    });

    // Reject, edit, approve, and unlink in a row coalesce into one queued Lead turn.
    s.decide(rejected, 1, false).unwrap();
    s.command(Command::Edit {
        id: edited,
        revision: 1,
        body: "Check metrics and logs first".into(),
    })
    .unwrap();
    s.decide(edited, 2, true).unwrap();
    let rev = s.event(event).unwrap().revision;
    s.command(Command::Link {
        event,
        revision: rev,
        remove: Some(1),
        add: None,
    })
    .unwrap();

    let queued: Vec<_> = s
        .tasks
        .iter()
        .filter(|t| t.stream == 1 && t.role == "Lead" && t.status == "Queued")
        .collect();
    assert_eq!(queued.len(), 1, "{queued:#?}");
    let prompt = &queued[0].prompt;
    assert!(prompt.starts_with(workspace::USER_ACTION), "{prompt}");
    assert!(prompt.contains("Rejected proposal"), "{prompt}");
    assert!(prompt.contains("Post update"), "{prompt}");
    assert!(prompt.contains("Edited proposal"), "{prompt}");
    assert!(
        prompt.contains("Check metrics and logs first")
            && prompt.contains("previous body: Check logs first"),
        "{prompt}"
    );
    assert!(prompt.contains("Approved proposal"), "{prompt}");
    assert!(
        prompt.contains(&format!("Unlinked event #{event}")),
        "{prompt}"
    );
}

#[test]
fn approved_async_action_wakes_lead_only_after_dispatch_and_skips_auto_sends() {
    let mut s = seeded();
    // Approving an async action does not wake Lead while Sending; it wakes after dispatch.
    let approved = action(&mut s);
    s.tasks.clear();
    s.decide(approved, 1, true).unwrap();
    assert_eq!(s.proposal(approved).unwrap().status, Status::Sending);
    assert!(s.tasks.is_empty(), "{:#?}", s.tasks);

    s.dispatched(approved, Ok("Comment posted".into()));
    assert_eq!(s.tasks.len(), 1);
    assert!(s.tasks[0].prompt.starts_with(workspace::USER_ACTION));
    assert!(
        s.tasks[0].prompt.contains("succeeded (Comment posted)"),
        "{}",
        s.tasks[0].prompt
    );

    // Countdown auto-dispatch does not wake Lead when dispatch completes.
    let mut s = seeded();
    let countdown = action(&mut s);
    s.tasks.clear();
    s.proposals.last_mut().unwrap().status = Status::Countdown(now() - 1);
    s.decide_countdown(countdown, 1).unwrap();
    s.dispatched(countdown, Ok("Comment posted".into()));
    assert!(s.tasks.is_empty(), "{:#?}", s.tasks);

    // Approving archive does not wake Lead on the archived stream.
    let archive = s.propose(Proposal {
        stream: 1,
        change: Change::Archive,
        ..Default::default()
    });
    s.decide(archive, 1, true).unwrap();
    assert!(s.stream(1).unwrap().archived);
    assert!(s.tasks.is_empty(), "{:#?}", s.tasks);
}
