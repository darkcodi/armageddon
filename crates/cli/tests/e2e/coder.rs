//! A scheduled GitLab failure and two real object receipts. Selection is
//! offline. Neither the agent host nor any code from the repository runs.

use std::{fs, path::Path, process::Command, sync::Arc, time::Duration};

use armageddon_agents::playbook::coder::{Error, Read, Trigger, Watch, select};
use armageddon_bridge::testing::FakeClock;
use armageddon_core::store::{RequestState, StoredRequest};
use armageddon_mock::Scenario;
use armageddon_proto::{
    BridgeId, Hello, RequestCall, RequestOutcome, ScanStatus, Timestamp,
    local_api::{coverage::CoverageReport, events::FoundEvent},
    requests::{ChangeDiffResult, ObjectResult, RequestStatus},
};
use armageddond::timer::ManualTimer;
use serde_json::{Value, json};

use crate::harness::{Api, E2e};
use crate::private_mock::{PrivateMock, read_db, start};
use crate::requests;

const STORY: &str = include_str!("../../../../fixtures/scenarios/gitlab.toml");

mod intake;
const START: &str = "2026-12-15T11:17:00Z";
const SCOPE: &str = "project:pay/api";
const MR: &str = "gitlab:mr:pay/api!120";
const PIPELINE: &str = "gitlab:pipeline:pay/api#5520";
const FAILURE: &str =
    "test_proration failed: assertion `left == right` failed, left: 1666, right: 1667";

fn git(root: &Path, args: &[&str]) -> String {
    let output = Command::new("/usr/bin/git")
        .current_dir(root)
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_AUTHOR_DATE", START)
        .env("GIT_COMMITTER_DATE", START)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=test@localhost",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "private Git fixture failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .unwrap()
        .trim_end()
        .to_owned()
}

// Build the two trees directly in a bare repository. The one hunk and
// failure transcript are data, never a checkout or a test command.
fn repository(e: &E2e, diff: &ChangeDiffResult) -> (String, String) {
    repository_at(e.root.path(), diff)
}

fn repository_at(dir: &Path, diff: &ChangeDiffResult) -> (String, String) {
    let [file] = diff.files.as_slice() else {
        panic!("one proration hunk")
    };
    assert_eq!(file.path.as_str(), "src/billing/proration.rs");
    let signature = file
        .diff
        .lines()
        .next()
        .unwrap()
        .strip_prefix("@@ -40,5 +40,5 @@ ")
        .unwrap();
    let root = dir.join("billing.git");
    fs::create_dir(&root).unwrap();
    git(
        &root,
        &["init", "--bare", "--template=", "--initial-branch=main"],
    );
    let tree = |omit| {
        let mut source = format!("{}{signature}\n", "\n".repeat(38));
        for line in file.diff.lines().skip(1) {
            let (sign, text) = line.split_at(1);
            assert!(matches!(sign, " " | "+" | "-"));
            if sign != omit {
                source.push_str(text);
                source.push('\n');
            }
        }
        fs::write(dir.join("hunk"), &source).unwrap();
        let blob = git(&root, &["hash-object", "-w", "--no-filters", "../hunk"]);
        git(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "100644",
                &blob,
                file.path.as_str(),
            ],
        );
        git(&root, &["write-tree"])
    };
    let base = git(
        &root,
        &["commit-tree", &tree("+"), "-m", "Original billing"],
    );
    let head = git(
        &root,
        &[
            "commit-tree",
            &tree("-"),
            "-p",
            &base,
            "-m",
            "Move to minor units",
        ],
    );
    git(&root, &["update-ref", "refs/heads/main", &base]);
    git(
        &root,
        &["update-ref", "refs/heads/billing-minor-units", &head],
    );
    fs::remove_file(root.join("index")).unwrap();
    assert_eq!(git(&root, &["rev-parse", "main"]), base);
    assert_eq!(git(&root, &["rev-parse", "billing-minor-units^"]), base);
    assert_eq!(git(&root, &["rev-parse", "billing-minor-units"]), head);
    assert!(
        git(
            &root,
            &["show", "billing-minor-units:src/billing/proration.rs"]
        )
        .contains("plan.price.minor_units() * days / period")
    );
    (base, head)
}

fn scenario(e: &E2e) -> (Scenario, String, String) {
    let story: Value = toml::from_str(STORY).unwrap();
    let mr = story["object"]
        .as_array()
        .unwrap()
        .iter()
        .find(|o| o["ref"] == MR)
        .unwrap();
    let diff: ChangeDiffResult = serde_json::from_value(mr["diff"].clone()).unwrap();
    let (base, head) = repository(e, &diff);
    // !123 shares the illustrative base. Change only the two adjacent
    // objects for !120 and #5520, leaving the other changes alone.
    let start = STORY.find(&format!("ref = \"{MR}\"")).unwrap();
    let end = STORY.find("ref = \"gitlab:mr:pay/api!121\"").unwrap();
    let objects = STORY.get(start..end).unwrap();
    assert_eq!(objects.matches(diff.head_sha.as_str()).count(), 3);
    assert_eq!(objects.matches(diff.base_sha.as_str()).count(), 1);
    let local = objects
        .replace(diff.head_sha.as_str(), &head)
        .replace(diff.base_sha.as_str(), &base);
    let private = STORY
        .replace(objects, &local)
        .replace("2026-12-15T11:24:00Z", START)
        .replace("until = \"11:22\"", "until = \"11:17\"")
        .replace("until = \"11:20\"", "until = \"11:17\"");
    (Scenario::parse(&private).unwrap(), base, head)
}

struct Receipt {
    registration: [u8; 16],
    stored: StoredRequest,
    call: RequestCall,
    outcome: RequestOutcome,
}

impl Receipt {
    fn read(&self) -> Read<'_> {
        Read {
            bridge: &self.stored.bridge,
            registration: &self.registration,
            submitted_at: self.stored.created_at,
            received_at: self.stored.finished_at.unwrap(),
            call: &self.call,
            outcome: &self.outcome,
        }
    }
}

// Ordinary object requests do not carry a registration stamp. Bracket
// each round trip with the active source and compare to the event below.
fn registration(e: &E2e, bridge: &BridgeId) -> [u8; 16] {
    read_db(e)
        .query_row(
            "SELECT link_source FROM bridges WHERE bridge_id=?1 AND enabled=1 AND removing=0",
            [bridge.as_str()],
            |r| r.get(0),
        )
        .unwrap()
}

async fn object(e: &E2e, mock: &PrivateMock, bridge: &BridgeId, target: &str) -> Receipt {
    let source = registration(e, bridge);
    let params = json!({"ref":target});
    let id = e
        .running()
        .registry()
        .links()
        .request(
            bridge,
            "object".try_into().unwrap(),
            params.as_object().unwrap().clone(),
            e.timer.now() + jiff::SignedDuration::from_mins(1),
        )
        .await
        .unwrap();
    let stored = requests::finished(e, &id).await;
    assert_eq!(source, registration(e, bridge));
    assert_eq!(stored.id, id);
    assert_eq!(&stored.bridge, bridge);
    assert_eq!(stored.state, RequestState::Completed);
    assert!(stored.error.is_none());

    let calls = mock.calls.of("POST", "/v1/requests");
    let call: RequestCall = serde_json::from_value(calls.last().unwrap().json()).unwrap();
    assert_eq!(call.request_id, id);
    assert_eq!(call.kind.as_str(), "object");
    assert_eq!(json!(call.params), params);
    assert_eq!(stored.params, call.params);
    assert_eq!(stored.kind, call.kind);
    assert_eq!(stored.deadline, call.deadline);

    let pushes = mock.pushes.of("POST", "/v1/outcomes");
    let [outcome]: [RequestOutcome; 1] =
        serde_json::from_value(pushes.last().unwrap().json()["outcomes"].clone()).unwrap();
    let accepted = stored.outcome.as_ref().unwrap();
    assert_eq!(outcome.request_id, id);
    assert_eq!(outcome.status, RequestStatus::Completed);
    assert_eq!(accepted.status, outcome.status);
    assert_eq!(accepted.at, outcome.at);
    assert_eq!(accepted.events, outcome.events);
    assert!(accepted.invalid_result.is_none());
    assert_eq!(
        accepted.result.as_ref(),
        Some(outcome.result.as_ref().unwrap().as_value())
    );
    let result = outcome.result_as::<ObjectResult>().unwrap().unwrap();
    assert_eq!(result.r#ref.as_str(), target);
    if target == PIPELINE {
        assert_eq!(result.text.unwrap().as_str(), FAILURE);
    }
    Receipt {
        registration: source,
        stored,
        call,
        outcome,
    }
}

async fn failure(e: &E2e, api: &mut Api, timer: &ManualTimer, clock: &FakeClock) -> FoundEvent {
    let params = json!({"bridge":"gitlab","id":PIPELINE,"revision":1});
    assert_eq!(
        api.call("events.get", params.clone()).await["error"]["code"],
        "not_found"
    );
    let step = Duration::from_secs(121);
    timer.advance(step);
    clock.advance(step);
    let scope = e
        .until("coverage", "the scheduled project scan", async |api| {
            let report: CoverageReport = serde_json::from_value(
                api.ok(
                    "coverage",
                    json!({"bridge":"gitlab","scope":SCOPE,"from":START}),
                )
                .await,
            )
            .unwrap();
            let scope = report.scopes.into_iter().next()?;
            (scope.timeline.last()?.to == report.to).then_some(scope)
        })
        .await;
    let row: FoundEvent = serde_json::from_value(api.ok("events.get", params).await).unwrap();
    assert_eq!(row.bridge.as_str(), "gitlab");
    assert_eq!(scope.bridge, row.bridge);
    assert_eq!(scope.scope.as_str(), SCOPE);
    let scan = scope.last_report.unwrap();
    assert_eq!(scan.status, ScanStatus::Partial);
    assert_eq!(row.event.scan_id.as_ref(), Some(&scan.scan_id));
    assert_eq!(
        row.event.occurred_at,
        "2026-12-15T11:18:00Z".parse().unwrap()
    );
    assert_eq!(row.event.text.as_ref().unwrap().as_str(), FAILURE);
    row
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_failed_proration_job_and_my_open_change_share_one_local_head() {
    let at: Timestamp = START.parse().unwrap();
    let timer = Arc::new(ManualTimer::new(at.as_jiff()));
    let clock = FakeClock::manual_at(at);
    let mut e = E2e::start_on(timer.clone()).await;
    let (story, base, head) = scenario(&e);
    let mut api = e.api().await;
    let mock = start(&e, &mut api, clock.clone(), "gitlab", story).await;
    let row = failure(&e, &mut api, &timer, &clock).await;

    let (source, since, hello): ([u8; 16], i64, String) = read_db(&e)
        .query_row(
            "SELECT e.link_source,w.from_at,h.hello FROM events e
         JOIN bridges b USING (bridge_id) JOIN hellos h USING (bridge_id)
         JOIN scope_watches w USING (bridge_id,scope)
         WHERE e.bridge_id=?1 AND e.id=?2 AND e.scope=?3 AND w.until IS NULL
         AND e.link_source=b.link_source AND b.enabled=1 AND b.removing=0",
            [row.bridge.as_str(), PIPELINE, SCOPE],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    let hello: Hello = serde_json::from_str(&hello).unwrap();
    let project = "gitlab:project:pay/api".try_into().unwrap();
    let watched = hello
        .scopes
        .iter()
        .find(|s| s.id.as_str() == SCOPE)
        .unwrap();
    let watch = Watch {
        bridge: &row.bridge,
        registration: &source,
        enabled: true,
        system: &hello.system,
        account: hello.account.as_ref(),
        project: &project,
        scope: &watched.id,
        watched_since: jiff::Timestamp::from_nanosecond(i128::from(since))
            .unwrap()
            .into(),
    };
    assert_eq!(watch.watched_since, at);
    assert!(mock.calls.of("POST", "/v1/requests").is_empty());
    let change = object(&e, &mock, &row.bridge, MR).await;
    let pipeline = object(&e, &mock, &row.bridge, PIPELINE).await;
    assert_ne!(change.stored.id, pipeline.stored.id);
    let choose = |read| {
        select(
            watch,
            Trigger {
                registration: &source,
                row: &row,
            },
            change.read(),
            read,
            e.timer.now().into(),
        )
    };
    let c = choose(pipeline.read()).unwrap();
    assert_eq!(c.bridge, row.bridge);
    assert_eq!(c.registration, source);
    assert_eq!(c.project, project);
    assert_eq!(c.scope.as_str(), SCOPE);
    assert_eq!(c.account.as_str(), "U0ZZZ");
    assert_eq!(c.author, "zzz");
    assert_eq!(c.event.as_str(), PIPELINE);
    assert_eq!(c.revision, 1);
    assert_eq!(c.revised_at, row.revised_at);
    assert_eq!(c.change.as_str(), MR);
    assert_eq!(c.pipeline.as_str(), PIPELINE);
    assert_eq!(c.change_read, change.stored.id);
    assert_eq!(c.pipeline_read, pipeline.stored.id);
    assert_eq!(c.head.as_str(), head);
    assert_eq!(c.source.as_str(), "billing-minor-units");
    assert_eq!(c.target.as_str(), "main");
    assert_eq!(c.failed_jobs, ["test_proration"]);

    let mut wrong = pipeline.outcome.clone();
    let mut result = wrong.result.take().unwrap().into_value();
    result["fields"]["sha"] = json!(base);
    wrong.result = Some(result.try_into().unwrap());
    assert!(matches!(
        choose(Read {
            outcome: &wrong,
            ..pipeline.read()
        }),
        Err(Error::Evidence)
    ));

    drop(api);
    e.stop().await;
    assert_eq!(mock.calls.of("POST", "/v1/requests").len(), 2);
    assert_eq!(mock.pushes.of("POST", "/v1/outcomes").len(), 2);
    assert!(mock.calls.of("POST", "/v1/actions").is_empty());
    let db = read_db(&e);
    for sql in [
        "SELECT count(*) FROM actions",
        "SELECT count(*) FROM agent_sessions",
        "SELECT count(*) FROM proposals WHERE kind IS NOT NULL",
    ] {
        assert_eq!(db.query_row(sql, [], |r| r.get::<_, u32>(0)).unwrap(), 0);
    }
    mock.bridge.stop(Duration::from_secs(5)).await;
}
