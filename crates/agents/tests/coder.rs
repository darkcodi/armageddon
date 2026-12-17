//! Typed projections of fixtures/scenarios/gitlab.toml. Both successful
//! object receipts and the local registration times are private test inputs.
#![allow(clippy::unwrap_used)]

use armageddon_agents::playbook::coder::{Candidate, Error, Read, Trigger, Watch, select};
use armageddon_proto::{
    BridgeId, Ref, RequestCall, RequestOutcome, ScopeId, System, Timestamp, hello::Account,
    local_api::events::FoundEvent, requests::RequestStatus,
};
use serde_json::{Value, json};

const PROJECT: &str = "gitlab:project:pay/api";
const PIPELINE: &str = "gitlab:pipeline:pay/api#5520";
const MR: &str = "gitlab:mr:pay/api!120";
const HEAD: &str = "c81e4f0a9b27d36e5f1c0a8b4d92e7f3a6c5b018";
const SOURCE: &str = "billing-minor-units";
const REG: [u8; 16] = [7; 16];
const CHANGE_ID: &str = "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q";
const PIPELINE_ID: &str = "req_01JFAX7Z9Y8X7W6V5U4T3S2R1R";
const AT: &str = "2026-12-15T11:18:00Z";

fn time(minute: u8) -> Timestamp {
    format!("2026-12-15T11:{minute:02}:00Z").parse().unwrap()
}

struct Receipt {
    bridge: BridgeId,
    registration: [u8; 16],
    sent: Timestamp,
    received: Timestamp,
    call: RequestCall,
    outcome: RequestOutcome,
}

impl Receipt {
    fn new(id: &str, subject: &str, fields: Value) -> Self {
        Self {
            bridge: "gitlab".parse().unwrap(),
            registration: REG,
            sent: time(20),
            received: time(22),
            call: serde_json::from_value(json!({
                "request_id":id, "deadline":time(23), "kind":"object","params":{"ref":subject}
            }))
            .unwrap(),
            outcome: serde_json::from_value(json!({
                "request_id":id, "status":"completed", "at":time(21),
                "result":{"ref":subject,"fields":fields}
            }))
            .unwrap(),
        }
    }

    fn edit(&mut self, f: impl FnOnce(&mut Value)) {
        let mut v = self.outcome.result.take().unwrap().into_value();
        f(&mut v);
        self.outcome.result = Some(v.try_into().unwrap());
    }

    fn read(&self) -> Read<'_> {
        Read {
            bridge: &self.bridge,
            registration: &self.registration,
            submitted_at: self.sent,
            received_at: self.received,
            call: &self.call,
            outcome: &self.outcome,
        }
    }
}

struct Story {
    bridge: BridgeId,
    enabled: bool,
    system: System,
    scope: ScopeId,
    project: Ref,
    account: Option<Account>,
    since: Timestamp,
    registration: [u8; 16],
    row: FoundEvent,
    change: Receipt,
    pipeline: Receipt,
}

fn story() -> Story {
    Story {
        bridge: "gitlab".parse().unwrap(),
        enabled: true,
        system: "gitlab".parse().unwrap(),
        scope: "project:pay/api".parse().unwrap(),
        project: PROJECT.parse().unwrap(),
        account: Some(
            serde_json::from_value(json!({
                "id":"U0ZZZ","name":"zzz","display_name":"Zed Ward"
            }))
            .unwrap(),
        ),
        since: time(0),
        registration: REG,
        row: serde_json::from_value(json!({
            "bridge":"gitlab","revision":1,"observed_at":AT,"received_at":AT,"revised_at":AT,
            "event":{"id":PIPELINE,"subject":PIPELINE,"kind":"pipeline.failed",
                "scope":"project:pay/api","occurred_at":AT,"refs":[MR],
                "location":{"ref":PROJECT,"label":"pay/api"},
                "fields":{"status":"failed","failed_jobs":["test_proration"]}}
        }))
        .unwrap(),
        change: Receipt::new(
            CHANGE_ID,
            MR,
            json!({
                "state":"opened","author":"zzz","source_branch":SOURCE,"target_branch":"main",
                "head_sha":HEAD,"pipeline_status":"failed","failed_jobs":["test_proration"],
                "approvals":0,"approvals_required":2
            }),
        ),
        pipeline: Receipt::new(
            PIPELINE_ID,
            PIPELINE,
            json!({
                "status":"failed","ref":SOURCE,"sha":HEAD,"failed_jobs":["test_proration"],
                "duration_seconds":412
            }),
        ),
    }
}

impl Story {
    fn select(&self) -> Result<Candidate, Error> {
        select(
            Watch {
                bridge: &self.bridge,
                registration: &REG,
                enabled: self.enabled,
                system: &self.system,
                account: self.account.as_ref(),
                project: &self.project,
                scope: &self.scope,
                watched_since: self.since,
            },
            Trigger {
                registration: &self.registration,
                row: &self.row,
            },
            self.change.read(),
            self.pipeline.read(),
            time(24),
        )
    }

    fn event(&mut self, f: impl FnOnce(&mut Value)) {
        let mut value = serde_json::to_value(&self.row.event).unwrap();
        f(&mut value);
        self.row.event = serde_json::from_value(value).unwrap();
    }

    fn jobs(&mut self, jobs: &Value) {
        self.change
            .edit(|v| v["fields"]["failed_jobs"] = jobs.clone());
        self.pipeline
            .edit(|v| v["fields"]["failed_jobs"] = jobs.clone());
        self.event(|v| v["fields"]["failed_jobs"] = jobs.clone());
    }
}

#[test]
fn pipeline_5520_and_120_are_observations_of_the_same_head() {
    let c = story().select().unwrap();
    assert_eq!(c.bridge, "gitlab");
    assert_eq!(c.registration, REG);
    assert_eq!(c.project, PROJECT);
    assert_eq!(c.scope, "project:pay/api");
    assert_eq!(c.account, "U0ZZZ");
    assert_eq!(c.author, "zzz");
    assert_eq!(c.event, PIPELINE);
    assert_eq!(c.revision, 1);
    assert_eq!(c.revised_at, time(18));
    assert_eq!(c.pipeline, PIPELINE);
    assert_eq!(c.change, MR);
    assert_eq!(c.change_read, CHANGE_ID);
    assert_eq!(c.pipeline_read, PIPELINE_ID);
    assert_eq!(c.head, HEAD);
    assert_eq!(c.source, SOURCE);
    assert_eq!(c.target, "main");
    assert_eq!(c.failed_jobs, ["test_proration"]);
}

#[test]
fn titles_logs_links_and_actor_do_not_select_the_project_or_author() {
    let original = story().select().unwrap();
    let mut s = story();
    let narrative = |v: &mut Value| {
        v["title"] = json!("!118 succeeded");
        v["url"] = json!("https://example.invalid/pay/web/118");
        v["text"] = json!("PRIVATE: failed on main for sam");
    };
    s.change.edit(narrative);
    s.pipeline.edit(narrative);
    s.event(|v| {
        narrative(v);
        v["actor"] = json!({"id":"1012","name":"sam"});
        v["subject_title"] = json!("!118");
        v["raw"] = json!({"author":"sam","head_sha":"wrong"});
    });
    assert!(s.select().unwrap() == original);
    s.event(|v| v["actor"] = json!({"id":"U0ZZZ","name":"zzz","is_me":true}));
    s.change.edit(|v| v["fields"]["author"] = json!("sam"));
    let e = s.select().err().unwrap();
    assert_eq!(e, Error::Evidence);
    assert!(!format!("{e:?} {e}").contains("PRIVATE"));
}

#[test]
fn only_a_current_watched_project_and_confirmed_account_qualify() {
    let changes: &[fn(&mut Story)] = &[
        |s| s.enabled = false,
        |s| s.bridge = "replaced".parse().unwrap(),
        |s| s.registration = [8; 16],
        |s| s.system = "gitlab-other".parse().unwrap(),
        |s| s.project = "gitlab:project:pay/ap".parse().unwrap(),
        |s| s.scope = "project:pay/web".parse().unwrap(),
        |s| s.since = time(19),
        |s| s.row.revision = 0,
        |s| s.row.revised_at = time(17),
        |s| s.row.revised_at = time(25),
        |s| s.row.observed_at = time(25),
        |s| s.row.observed_at = time(23),
        |s| s.row.event.occurred_at = time(23),
        |s| s.row.event.observed_at = Some(time(17)),
        |s| s.row.event.edited_at = Some(time(23)),
        |s| s.account = None,
        |s| s.account.as_mut().unwrap().name = None,
        |s| s.account.as_mut().unwrap().name = Some("ZZZ".into()),
        |s| s.account.as_mut().unwrap().name = Some("sam".into()),
        |s| s.row.event.deleted = true,
        |s| s.row.event.truncated = true,
        |s| s.row.event.request_id = Some(CHANGE_ID.parse().unwrap()),
    ];
    for (n, change) in changes.iter().enumerate() {
        let mut s = story();
        change(&mut s);
        assert!(s.select().is_err(), "watch {n}");
    }
}

#[test]
fn the_subject_and_sole_ref_must_identify_exactly_one_project() {
    for (key, value) in [
        ("id", json!("gitlab:pipeline:pay/api#5519")),
        ("id", json!("other:pipeline:pay/api#5520")),
        ("kind", json!("pipeline.succeeded")),
        ("scope", json!("project:pay/web")),
        (
            "location",
            json!({"ref":"gitlab:project:pay/web","label":"pay/api"}),
        ),
        ("refs", json!([])),
        ("refs", json!([MR, MR])),
        ("refs", json!([MR, "gitlab:mr:pay/api!118"])),
        ("refs", json!([MR, "gitlab:commit:pay/api@abc"])),
    ] {
        let mut s = story();
        s.event(|v| v[key] = value);
        assert_eq!(s.select().err(), Some(Error::Evidence), "{key}");
    }
    for mr in [
        "gitlab:mr:pay/web!120",
        "gitlab:mr:pay/api!0120",
        "gitlab:mr:pay/api!0",
        "gitlab-other:mr:pay/api!120",
        "gitlab:project:pay/api!120",
    ] {
        let mut s = story();
        s.event(|v| v["refs"] = json!([mr]));
        s.change.call.params["ref"] = json!(mr);
        s.change.edit(|v| v["ref"] = json!(mr));
        assert_eq!(s.select().err(), Some(Error::Evidence), "{mr}");
    }
    for id in [
        "gitlab:pipeline:pay/api#0",
        "gitlab:pipeline:pay/api#05520",
        "gitlab:pipeline:pay/api#5520#1",
        "gitlab:pipeline:pay/api2#5520",
        "gitlab:mr:pay/api!120",
        "other:pipeline:pay/api#5520",
    ] {
        let mut s = story();
        s.event(|v| {
            v["id"] = json!(id);
            v["subject"] = json!(id);
        });
        s.pipeline.call.params["ref"] = json!(id);
        s.pipeline.edit(|v| v["ref"] = json!(id));
        assert_eq!(s.select().err(), Some(Error::Evidence), "{id}");
    }
}

#[test]
fn both_receipts_must_answer_their_fresh_exact_calls() {
    let changes: &[fn(&mut Receipt)] = &[
        |r| r.bridge = "gitlab-two".parse().unwrap(),
        |r| r.registration = [4; 16],
        |r| r.call.kind = "thread".parse().unwrap(),
        |r| r.call.params["ref"] = json!(PROJECT),
        |r| {
            r.call.params.insert("extra".into(), json!(true));
        },
        |r| r.outcome.request_id = "req_01JFAX7Z9Y8X7W6V5U4T3S2R1S".parse().unwrap(),
        |r| r.outcome.status = RequestStatus::Failed,
        |r| r.outcome.events = 1,
        |r| {
            r.outcome.error = Some(
                serde_json::from_value(json!({"code":"not_found","message":"PRIVATE"})).unwrap(),
            )
        },
        |r| r.sent = time(17),
        |r| r.outcome.at = time(19),
        |r| r.outcome.at = time(23),
        |r| r.call.deadline = time(22),
        |r| {
            r.received = time(25);
            r.call.deadline = time(26);
        },
        |r| r.outcome.result = None,
        |r| r.edit(|v| v["ref"] = json!(PROJECT)),
        |r| r.edit(|v| *v = json!([v["ref"], null, null, null, null, v["fields"]])),
    ];
    for (n, change) in changes.iter().enumerate() {
        for pipeline in [true, false] {
            let mut s = story();
            change(if pipeline {
                &mut s.pipeline
            } else {
                &mut s.change
            });
            assert_eq!(
                s.select().err(),
                Some(Error::Read),
                "pipeline={pipeline} case {n}"
            );
        }
    }
    let mut s = story();
    s.pipeline
        .call
        .request_id
        .clone_from(&s.change.call.request_id);
    s.pipeline
        .outcome
        .request_id
        .clone_from(&s.change.call.request_id);
    assert_eq!(s.select().err(), Some(Error::Read));
    let mut s = story();
    s.row.revision = 2;
    s.row.revised_at = time(21);
    assert_eq!(s.select().err(), Some(Error::Read));
    let mut s = story();
    s.row.observed_at = time(19);
    s.row.event.observed_at = Some(time(19));
    assert!(s.select().is_ok());
    s.row.observed_at = time(21);
    s.row.event.observed_at = Some(time(21));
    assert_eq!(s.select().err(), Some(Error::Read));
}

#[test]
fn neither_object_can_silently_supply_a_different_pipeline() {
    for (key, value) in [
        ("state", json!("merged")),
        ("state", json!("closed")),
        ("author", json!("Zed Ward")),
        ("author", json!("U0ZZZ")),
        ("author_id", json!("1012")),
        ("pipeline_status", json!("running")),
        ("head_sha", json!("1".repeat(40))),
        ("source_branch", json!("other")),
        ("failed_jobs", json!(["other"])),
    ] {
        let mut s = story();
        s.change.edit(|v| v["fields"][key] = value);
        assert_eq!(s.select().err(), Some(Error::Evidence), "{key}");
    }
    for (key, value) in [
        ("ref", json!("main")),
        ("sha", json!("1".repeat(40))),
        ("status", json!("success")),
        ("failed_jobs", json!(["other"])),
        ("failed_jobs", json!("test_proration")),
    ] {
        let mut s = story();
        s.pipeline.edit(|v| v["fields"][key] = value);
        assert_eq!(s.select().err(), Some(Error::Evidence), "{key}");
    }
    for key in [
        "state",
        "author",
        "source_branch",
        "target_branch",
        "head_sha",
        "pipeline_status",
        "failed_jobs",
    ] {
        let mut s = story();
        s.change.edit(|v| {
            v["fields"].as_object_mut().unwrap().remove(key);
        });
        assert_eq!(s.select().err(), Some(Error::Evidence), "{key}");
    }
    for key in ["ref", "sha", "status", "failed_jobs"] {
        let mut s = story();
        s.pipeline.edit(|v| {
            v["fields"].as_object_mut().unwrap().remove(key);
        });
        assert_eq!(s.select().err(), Some(Error::Evidence), "{key}");
    }
}

#[test]
fn any_supplied_event_claims_must_agree() {
    let mut s = story();
    s.event(|v| {
        v["fields"]["sha"] = json!(HEAD);
        v["fields"]["ref"] = json!(SOURCE);
    });
    assert!(s.select().is_ok());
    for key in [
        "ref",
        "sha",
        "status",
        "head_sha",
        "source_branch",
        "target_branch",
        "author",
        "author_id",
        "pipeline_status",
        "failed_jobs",
    ] {
        let mut s = story();
        s.event(|v| {
            v["fields"][key] = if key == "failed_jobs" {
                json!(["other"])
            } else {
                json!("other")
            }
        });
        assert_eq!(s.select().err(), Some(Error::Evidence), "{key}");
    }
}

#[test]
fn even_agreeing_reads_require_full_lowercase_heads_and_distinct_short_branches() {
    for head in [
        "c81e4f0".into(),
        "0".repeat(40),
        HEAD.to_uppercase(),
        "f".repeat(41),
        "g".repeat(40),
        "0".repeat(64),
    ] {
        let mut s = story();
        s.change.edit(|v| v["fields"]["head_sha"] = json!(head));
        s.pipeline.edit(|v| v["fields"]["sha"] = json!(head));
        assert_eq!(s.select().err(), Some(Error::Evidence), "{head}");
    }
    for name in [
        "main",
        "HEAD",
        "FETCH_HEAD",
        "-f",
        "refs/heads/main",
        "../a",
        "a..b",
        "a/.b",
        "a//b",
        "a.lock/x",
        "a.",
        "@{-1}",
        "a:b",
        "bad\u{200b}",
        "a b",
        "a/",
        "",
        HEAD,
    ] {
        let mut s = story();
        s.change
            .edit(|v| v["fields"]["source_branch"] = json!(name));
        s.pipeline.edit(|v| v["fields"]["ref"] = json!(name));
        assert_eq!(s.select().err(), Some(Error::Evidence), "{name}");
    }
    let mut s = story();
    s.change
        .edit(|v| v["fields"]["target_branch"] = json!("refs/heads/main"));
    assert_eq!(s.select().err(), Some(Error::Evidence));
    s.change.edit(|v| {
        v["fields"]["target_branch"] = json!("release/1.2");
        v["fields"]["head_sha"] = json!("e".repeat(64));
    });
    s.pipeline
        .edit(|v| v["fields"]["sha"] = json!("e".repeat(64)));
    assert_eq!(s.select().unwrap().head.as_str().len(), 64);
}

#[test]
fn jobs_are_one_bounded_set_and_reads_have_a_byte_limit() {
    for jobs in [
        json!([]),
        json!(["a", "a"]),
        json!([""]),
        json!(["a "]),
        json!(["\u{202e}job"]),
    ] {
        let mut s = story();
        s.jobs(&jobs);
        assert_eq!(s.select().err(), Some(Error::Evidence));
    }
    let mut s = story();
    let mut names: Vec<_> = (0..20).map(|i| format!("test-{i:02}")).collect();
    s.jobs(&json!(names));
    s.pipeline
        .edit(|v| v["fields"]["failed_jobs"].as_array_mut().unwrap().reverse());
    assert_eq!(s.select().unwrap().failed_jobs, names);
    names.push("another".into());
    s.jobs(&json!(names));
    assert_eq!(s.select().err(), Some(Error::Limit));
    for pipeline in [true, false] {
        let mut s = story();
        let read = if pipeline {
            &mut s.pipeline
        } else {
            &mut s.change
        };
        read.edit(|v| v["text"] = json!("a".repeat(64 * 1024)));
        assert_eq!(s.select().err(), Some(Error::Limit));
    }
}

#[path = "coder/plan.rs"]
mod plan;

#[path = "support/leftovers.rs"]
mod planted;

#[path = "coder/tree.rs"]
mod tree;
