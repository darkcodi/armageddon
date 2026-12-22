use super::*;
use serde_json::json;

fn workspace() -> State {
    let mut s = State::default();
    for name in ["Checkout", "Support"] {
        s.command(Command::Create {
            name: name.into(),
            first: String::new(),
        })
        .unwrap();
    }
    let id = s.id();
    s.connections.push(Connection {
        id,
        source: Source::Splunk,
        enabled: true,
        revision: 1,
        account: "reader".into(),
        ..Default::default()
    });
    s
}

fn add(s: &mut State, n: usize) -> Vec<Id> {
    let start = s.events.len();
    let deliveries=(start..start+n).map(|i|Delivery{
        key:i.to_string(),scope:"payments=index=production".into(),
        title:format!("payments · host-{}",i%7),
        body:format!("2026-12-20T10:01:02Z ERROR tenant={} timeout connecting to db shard {i}",
            if i%2==0{"acme_corp"}else{"globex_inc"}),
        at:100+i as Time,target:json!({"host":format!("host-{}",i%7),"index":"prod","source":"db","sourcetype":"log"}),
        ..Default::default()
    }).collect();
    s.scanned(
        3,
        1,
        now(),
        Ok(Scan {
            account: "reader".into(),
            deliveries,
            coverage: vec![],
        }),
    );
    s.events[start..].iter().map(|e| e.id).collect()
}

fn sorted(s: &mut State, links: &[Id], proposal: bool) {
    s.begin_sort().unwrap();
    let t = s.tasks.last().unwrap();
    let input = s.input(t);
    let mut rows: Vec<_> = input
        .events
        .iter()
        .map(|e| Routing {
            event: e.id,
            event_revision: e.revision,
            links: links.to_vec(),
            reason: "Same service".into(),
            proposal_key: if proposal {
                "new_1".into()
            } else {
                String::new()
            },
            propose: if proposal {
                "Database timeout".into()
            } else {
                String::new()
            },
            ..Default::default()
        })
        .collect();
    splunk::expand(input.log_groups, &mut rows);
    s.complete(
        t.id,
        Ok(agents::Turn {
            output: AgentOutput {
                routing: rows,
                ..Default::default()
            },
            patch: None,
            allowed: Default::default(),
        }),
    );
    assert!(s.notice.is_empty(), "{}", s.notice);
}

#[test]
fn thousand_logs_one_verdict_then_five_hundred_cache_hits_across_restart() {
    let mut s = workspace();
    let first = add(&mut s, 1000);
    sorted(&mut s, &[1], false);
    let sort = &s.tasks[0];
    assert_eq!(sort.events, first);
    assert_eq!(s.batches[0].decisions.len(), 1000);
    assert!(s.events.iter().all(|e| e.links == [1] && !e.pending));
    assert_eq!(s.log_rules.len(), 1);
    assert_eq!(s.log_rules[0].hits, 1000);
    let lead = s.input(&s.tasks[1]);
    assert_eq!(
        lead.events.iter().map(|e| e.id).collect::<Vec<_>>(),
        [first[0], first[998], first[999]]
    );
    let g = &lead.log_groups[0];
    assert_eq!((g.occurrences, g.first_at, g.last_at), (1000, 100, 1099));
    assert_eq!(g.sample_hosts.len(), 5);
    assert!(g.template.contains("tenant=<*>"));
    let second = add(&mut s, 500);
    assert!(s.cached_logs(now()).unwrap());
    assert_eq!(s.batches.len(), 2);
    assert!(s.batches[1].cached);
    assert_eq!(s.tasks.len(), 2);
    assert_eq!(s.log_wakes[0].waiting, second);
    let due = s.log_wakes[0].due.unwrap();
    s.flush_logs(due - 1);
    assert_eq!(s.tasks.len(), 2);
    let dir = tempfile::tempdir().unwrap();
    let (mut db, empty) = Store::open(dir.path()).unwrap();
    db.commit(&empty, &s).unwrap();
    drop(db);
    let (_, mut restored) = Store::open(dir.path()).unwrap();
    assert_eq!(restored.log_rules[0].hits, 1500);
    assert_eq!(restored.log_wakes[0].waiting, second);
    restored.flush_logs(due);
    restored.flush_logs(due + 1);
    assert_eq!(restored.tasks.len(), 3);
    assert_eq!(
        restored.input(&restored.tasks[2]).log_groups[0].occurrences,
        500
    );
    add(&mut restored, 1);
    assert!(restored.cached_logs(now()).unwrap());
    assert_eq!(restored.log_rules[0].hits, 1501);
}

#[test]
fn only_splunk_collapses_and_only_in_the_same_watch_and_metadata() {
    let mut s = workspace();
    add(&mut s, 9);
    s.events[2].connection = 77;
    s.events[3].data.scope = "other=index=production".into();
    s.events[4].data.target["index"] = json!("stage");
    s.events[5].data.target["source"] = json!("metrics");
    s.events[6].data.target["sourcetype"] = json!("test");
    s.events[7].source = Source::Slack;
    s.events[8].source = Source::Slack;
    let plan = splunk::plan(s.events.iter(), true);
    assert_eq!(plan.selected.len(), 8);
    assert_eq!(plan.groups.len(), 6);
    sorted(&mut s, &[1], false);
    assert_eq!(s.log_rules.len(), 6);
    let lead = s.input(&s.tasks[1]);
    assert_eq!(
        lead.events
            .iter()
            .filter(|e| e.source == Source::Slack)
            .count(),
        2
    );
    add(&mut s, 4);
    for (e, source) in
        s.events[9..]
            .iter_mut()
            .zip([Source::Slack, Source::GitLab, Source::Sentry, Source::Jira])
    {
        e.source = source;
    }
    assert!(!s.cached_logs(now()).unwrap());
    assert!(s.events[9..].iter().all(|e| e.pending));
}

#[test]
fn ten_distinct_templates_per_watch_then_next_batch_without_cache_starvation() {
    let mut s = workspace();
    add(&mut s, 15);
    for (i, e) in s.events.iter_mut().enumerate() {
        e.data.body = format!("{} failed", char::from(b'a' + i as u8));
    }
    sorted(&mut s, &[], false);
    assert_eq!(s.batches[0].decisions.len(), 10);
    assert!(s.events[10..].iter().all(|e| e.pending));
    sorted(&mut s, &[], false);
    assert_eq!(s.batches[1].decisions.len(), 5);
    assert!(s.tasks.iter().all(|t| t.role == "Sort"));
}

#[test]
fn pending_template_appends_then_follows_merge_creation_or_rejection() {
    let mut s = workspace();
    add(&mut s, 4);
    sorted(&mut s, &[], true);
    let id = s.proposals[0].id;
    add(&mut s, 3);
    assert!(s.cached_logs(now()).unwrap());
    assert_eq!(s.proposals[0].events.len(), 7);
    assert_eq!(s.proposals[0].revision, 2);
    assert!(s.decide(id, 1, true).is_err());
    for outcome in ["merge", "approve", "reject"] {
        let mut next = s.clone();
        if outcome == "merge" {
            next.command(Command::Merge {
                id,
                revision: 2,
                stream: 2,
            })
            .unwrap()
        } else {
            next.decide(id, 2, outcome == "approve").unwrap()
        }
        add(&mut next, 3);
        assert!(next.cached_logs(now()).unwrap());
        let links = if outcome == "reject" {
            vec![]
        } else {
            vec![next.proposals[0].stream]
        };
        assert!(next.events.iter().all(|e| !e.pending && e.links == links));
        assert_eq!(next.proposals.len(), 1);
    }
}

#[test]
fn manual_move_retargets_unlink_invalidates_and_resort_bypasses_cache() {
    let mut s = workspace();
    let ids = add(&mut s, 3);
    sorted(&mut s, &[1], false);
    let event = ids[0];
    s.command(Command::Link {
        event,
        revision: 2,
        remove: Some(1),
        add: Some(2),
    })
    .unwrap();
    add(&mut s, 3);
    assert!(s.cached_logs(now()).unwrap());
    assert!(s.events[3..].iter().all(|e| e.links == [2]));
    s.command(Command::Link {
        event,
        revision: 3,
        remove: Some(2),
        add: None,
    })
    .unwrap();
    assert!(s.log_rules.is_empty());
    s.command(Command::Resort { event, revision: 4 }).unwrap();
    add(&mut s, 1);
    s.begin_sort().unwrap();
    let input = s.input(s.tasks.last().unwrap());
    assert_eq!(input.events.len(), 2);
    assert_eq!(input.events[0].removed_links, [1, 2]);
}

#[test]
fn cooldown_breaks_for_spike_new_pattern_and_human_message() {
    let mut s = workspace();
    add(&mut s, 5);
    sorted(&mut s, &[1], false);
    add(&mut s, 49);
    assert!(s.cached_logs(now()).unwrap());
    assert_eq!(s.tasks.len(), 2);
    for reason in ["spike", "novel", "message"] {
        let mut state = s.clone();
        add(&mut state, 1);
        match reason {
            "novel" => state.events.last_mut().unwrap().data.body = "disk full".into(),
            "message" => state.events.last_mut().unwrap().source = Source::Slack,
            _ => {}
        }
        state.events.last_mut().unwrap().links = vec![1];
        let id = state.events.last().unwrap().id;
        state.log_wake(1, vec![id], now());
        assert_eq!(state.tasks.len(), 3);
        assert_eq!(state.tasks[2].events.len(), 50);
        assert!(state.log_wakes[0].waiting.is_empty());
        assert!(state.log_wakes[0].due.is_none());
        let input = state.input(&state.tasks[2]);
        if reason == "message" {
            assert_eq!(input.events[0].source, Source::Slack)
        }
    }
}

#[test]
fn expired_or_archived_destinations_never_fast_link() {
    let mut s = workspace();
    add(&mut s, 3);
    sorted(&mut s, &[1], false);
    add(&mut s, 1);
    let expiry = s.log_rules[0].last_hit + RULE_TTL;
    assert!(!s.cached_logs(expiry).unwrap());
    s.command(Command::Archive(1)).unwrap();
    assert!(!s.cached_logs(now()).unwrap());
    assert!(s.events.last().unwrap().pending);
    assert!(s.log_wakes.is_empty());
}

// Exercise the actual CLI boundary, including validation, sibling expansion,
// persistence and the Lead sample budget. No credentials or real providers.
#[test]
fn clustered_cli_round_trip() {
    use std::{fs, os::unix::fs::PermissionsExt};
    const MARKER: &str = "ARMAGEDDON_SPLUNK_CHILD";
    let dir = tempfile::tempdir().unwrap();
    if std::env::var_os(MARKER).is_none() {
        let fixture = dir.path().join("claude");
        fs::write(&fixture,r#"#!/usr/bin/env python3
import json,sys
if "--version" in sys.argv: sys.exit()
raw=json.loads(sys.stdin.readline())["message"]["content"].splitlines()[-2].encode() if "--input-format" in sys.argv else sys.stdin.buffer.read()
assert len(raw)<16000
assert "--max-budget-usd" not in sys.argv
data=json.loads(raw)
group,=data["splunk_groups"]
assert "pattern" not in group and "members" not in group
assert group["occurrences"]==1000 and len(group["sample_hosts"])==5
assert group["samples"]==[e["id"] for e in data["events"]]
if data["role"]=="Sort":
    assert len(data["events"])==1
    out=dict(text="",routing=[dict(event=group["samples"][0],links=[1],reason="Database",proposal_key="",propose="")])
else:
    assert data["role"]=="Lead" and len(data["events"])==3 and group["omitted_count"]==997
    out=dict(text="Saw a thousand logs",actions=[],reads=[],updates=[],guidelines=[],tasks=[],withdrawals=[],archive=False)
sid=sys.argv[sys.argv.index("--session-id")+1] if data["role"]=="Lead" else None
if sid: print(json.dumps(dict(type="system",subtype="init",session_id=sid)))
print(json.dumps(dict(type="result",subtype="success",is_error=False,session_id=sid,structured_output=out)))
"#).unwrap();
        fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("HOME", dir.path())
            .env(MARKER, "1")
            .env("PATH", format!("{}:/usr/bin:/bin", dir.path().display()))
            .args([
                "--exact",
                "backend::splunk::tests::clustered_cli_round_trip",
                "--nocapture",
            ])
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let mut s = workspace();
    // Pending events from a previously disabled workspace are due on open.
    s.settings =
        serde_json::from_value(json!({"agents": false, "budget_usd": 0, "limits": {"Daily": 0}}))
            .unwrap();
    add(&mut s, 1000);
    for event in &mut s.events {
        event.received -= 60;
    }
    let (mut db, empty) = Store::open(dir.path()).unwrap();
    db.commit(&empty, &s).unwrap();
    drop(db);
    let (backend, _) = Backend::open(Context::default(), dir.path()).unwrap();
    let start = std::time::Instant::now();
    loop {
        assert!(start.elapsed() < Duration::from_secs(10));
        if let Some(view) = backend.poll() {
            assert!(view.notice.is_empty(), "{}", view.notice);
            if view
                .messages
                .iter()
                .any(|m| m.text == "Saw a thousand logs")
            {
                assert_eq!(view.tasks.len(), 2);
                assert_eq!(view.batches[0].decisions.len(), 1000);
                break;
            }
        }
        thread::sleep(Duration::from_millis(10));
    }
    drop(backend);
    let (_, again) = Store::open(dir.path()).unwrap();
    assert_eq!(again.log_rules.len(), 1);
    assert!(again.events.iter().all(|e| e.links == [1]));
}

#[test]
fn manual_change_during_inference_wins_without_caching_the_disputed_route() {
    let mut s = workspace();
    let ids = add(&mut s, 3);
    s.begin_sort().unwrap();
    let task = s.tasks[0].clone();
    let input = s.input(&task);
    let mut rows = vec![Routing {
        event: ids[0],
        event_revision: 1,
        links: vec![1],
        ..Default::default()
    }];
    splunk::expand(input.log_groups, &mut rows);
    s.command(Command::Link {
        event: ids[1],
        revision: 1,
        add: Some(2),
        remove: None,
    })
    .unwrap();
    s.apply_routing(&task, rows).unwrap();
    assert_eq!(s.batches[0].decisions.len(), 2);
    assert_eq!(s.events[0].links, [1]);
    assert_eq!(s.events[1].links, [2]);
    assert_eq!(s.events[2].links, [1]);
    assert!(s.log_rules.is_empty());
}
