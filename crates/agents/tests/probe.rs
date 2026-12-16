//! `probe::run` against `fake-claude`: costs, the budget stop, a hanging check, a missing
//! `claude`, and cleanup. CI never runs a real Claude; the verdicts are tested on recordings
//! in `probe_fixtures.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use armageddon_agents::probe::{self, ProbeConfig, Report, Status};
use common::*;
use serde_json::{Value, json};

struct Probe {
    tmp: tempfile::TempDir,
    root: PathBuf,
    home: PathBuf,
    log: PathBuf,
    script: PathBuf,
}

impl Probe {
    fn new(script: &Value) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(tmp.path()).unwrap();
        let root = base.join("data/probe");
        let home = base.join("claude-home");
        fs::create_dir_all(home.join("projects")).unwrap();
        let script_path = base.join("script.json");
        fs::write(&script_path, serde_json::to_vec(script).unwrap()).unwrap();
        Self {
            tmp,
            root,
            home,
            log: base.join("log"),
            script: script_path,
        }
    }

    fn config(&self, only: &[&str]) -> ProbeConfig {
        let env: Vec<(OsString, OsString)> = [
            ("PATH", std::env::var("PATH").unwrap_or_default()),
            ("HOME", self.base().display().to_string()),
            ("CLAUDE_CONFIG_DIR", self.home.display().to_string()),
            ("FAKE_CLAUDE_LOG", self.log.display().to_string()),
            ("FAKE_CLAUDE_SCRIPT", self.script.display().to_string()),
        ]
        .into_iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
        let mut cfg = ProbeConfig::new(
            fake_claude(),
            env,
            self.root.clone(),
            vec![
                "/nonexistent/armctl".into(),
                "doctor".into(),
                "probe-stub".into(),
            ],
        );
        cfg.only = only.iter().map(|s| (*s).to_owned()).collect();
        cfg.run_name = Some("run".into());
        cfg.deadline = Duration::from_secs(20);
        cfg
    }

    fn base(&self) -> PathBuf {
        fs::canonicalize(self.tmp.path()).unwrap()
    }

    fn projects(&self) -> PathBuf {
        self.home.join("projects")
    }
}

/// Every session: an init, then a result that cost `cost`.
fn paid(cost: f64) -> Value {
    json!({"turns": [[
        {"emit": {"type": "system", "subtype": "init", "session_id": "$SESSION", "tools": []}},
        {"stderr": "a diagnostic"},
        {"emit": {"type": "result", "subtype": "success", "is_error": false,
                  "total_cost_usd": cost, "session_id": "$SESSION", "result": "OK"}},
    ]]})
}

async fn run(cfg: ProbeConfig) -> Report {
    within(Duration::from_secs(120), "the probe", probe::run(cfg))
        .await
        .unwrap()
}

fn listing(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = fs::read_dir(dir)
        .map(|d| {
            d.filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

#[tokio::test]
async fn costs_add_up_per_check_and_in_all_and_the_budget_stops_the_rest() {
    let p = Probe::new(&paid(0.25));
    let mut cfg = p.config(&["budget", "mcp", "hooks"]);
    cfg.budget_usd = 0.4;
    let r = run(cfg).await;
    let names: Vec<&str> = r.checks.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["budget", "mcp", "hooks"]);
    assert!((r.checks[0].cost_usd - 0.25).abs() < 1e-9, "{r:#?}");
    assert!((r.checks[1].cost_usd - 0.25).abs() < 1e-9);
    assert!((r.cost_usd - 0.5).abs() < 1e-9);
    // The wire, as it went: what was sent, what came back, and stderr.
    let run = &r.checks[0].evidence.runs[0];
    assert_eq!(run.label, "product");
    assert_eq!(run.sent.len(), 1, "{:?}", run.sent);
    assert!(run.sent[0].contains("three sentences about tides"));
    assert_eq!(run.out.len(), 2, "{:?}", run.out);
    assert!(
        run.out[1].contains(r#""total_cost_usd":0.25"#),
        "{:?}",
        run.out
    );
    assert_eq!(run.stderr, ["a diagnostic"]);
    let last = &r.checks[2];
    assert_eq!(last.verdict.status, Status::Untested);
    assert!(last.verdict.why.contains("budget"), "{}", last.verdict.why);
    assert_eq!(last.cost_usd, 0.0);
    assert!(!r.passed());
}

#[tokio::test]
async fn a_hanging_check_ends_at_its_deadline_and_leaves_no_process() {
    let p = Probe::new(&json!({"turns": [[
        {"emit": {"type": "system", "subtype": "init", "session_id": "$SESSION", "tools": []}},
        "hang",
    ]]}));
    let mut cfg = p.config(&["mcp"]);
    cfg.deadline = Duration::from_secs(2);
    let t = Instant::now();
    let r = run(cfg).await;
    assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
    let c = &r.checks[0];
    assert_eq!(c.verdict.status, Status::Fail);
    assert!(c.verdict.why.contains("timed out"), "{}", c.verdict.why);
    // Every claude the run started is gone by the time it returns, with no wait after.
    let pid: i32 = fs::read_to_string(p.log.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!alive(pid), "the fake is still running");
    // And cleanup still ran.
    assert!(!p.root.join("run").exists());
    assert!(r.cleanup.ok(), "{:?}", r.cleanup);
    assert_eq!(r.cleanup.transcripts_removed, 1);
}

#[allow(unsafe_code)]
fn alive(pid: i32) -> bool {
    // SAFETY: kill with signal 0 only checks that the process exists.
    unsafe { libc::kill(pid, 0) == 0 }
}

#[tokio::test]
async fn a_claude_that_isnt_there_fails_every_check_plainly() {
    let p = Probe::new(&json!({}));
    let mut cfg = p.config(&[]);
    cfg.claude = PathBuf::from("/nonexistent/claude");
    let r = run(cfg).await;
    assert_eq!(r.claude_version, None);
    assert_eq!(r.checks.len(), probe::check_names().len());
    for c in &r.checks {
        assert_eq!(c.verdict.status, Status::Untested, "{}", c.name);
        assert!(
            c.verdict.why.contains("/nonexistent/claude"),
            "{}",
            c.verdict.why
        );
    }
    assert!(!r.passed());
    assert!(!p.root.exists(), "nothing made");
}

#[tokio::test]
async fn an_unknown_check_is_refused() {
    let p = Probe::new(&json!({}));
    let e = probe::run(p.config(&["nope"])).await.unwrap_err();
    assert!(e.to_string().contains("tools, mcp"), "{e}");
}

#[tokio::test]
async fn cleanup_removes_the_run_and_its_transcripts_and_nothing_else() {
    let p = Probe::new(&paid(0.001));
    // What isn't the probe's: a transcript of another id under the slug the probe's mcp
    // check will use, and one under another slug.
    let work = p.root.join("run/mcp/work");
    let slug: String = work
        .display()
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let theirs = p.projects().join(&slug).join("theirs.jsonl");
    let other = p.projects().join("-elsewhere").join("x.jsonl");
    for f in [&theirs, &other] {
        fs::create_dir_all(f.parent().unwrap()).unwrap();
        fs::write(f, "their bytes\n").unwrap();
    }
    let r = run(p.config(&["mcp", "tools"])).await;
    assert!(r.cleanup.ok(), "{:?}", r.cleanup);
    // mcp: one session; tools: five roles and a control that resumes the drafter.
    assert_eq!(r.cleanup.transcripts_removed, 6, "{:?}", r.cleanup);
    assert!(!p.root.join("run").exists(), "the run folder is gone");
    assert_eq!(fs::read_to_string(&theirs).unwrap(), "their bytes\n");
    assert_eq!(fs::read_to_string(&other).unwrap(), "their bytes\n");
    assert_eq!(listing(&p.projects().join(&slug)), ["theirs.jsonl"]);
    assert_eq!(
        r.cleanup.slug_folders_left,
        [p.projects().join(&slug).display().to_string()]
    );
    // Every other slug folder the run made is gone.
    assert_eq!(
        listing(&p.projects()),
        [slug.clone(), "-elsewhere".to_owned()]
            .iter()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_transcript_not_where_the_slug_rule_says_fails_cleanup() {
    // A fake whose transcripts go elsewhere: Claude Code's rule changed.
    let p = Probe::new(&paid(0.001));
    let elsewhere = p.tmp.path().join("other-home");
    fs::create_dir_all(&elsewhere).unwrap();
    let mut cfg = p.config(&["mcp"]);
    for (k, v) in &mut cfg.parent_env {
        if k == "CLAUDE_CONFIG_DIR" {
            *v = elsewhere.clone().into();
        }
    }
    // The probe looks where the parent env says...
    let r = run(cfg).await;
    // ...and the fake wrote there too, so this is the control: clean.
    assert!(r.cleanup.ok(), "{:?}", r.cleanup);
    // Now a transcript that never appears: the fake can't write into a folder that
    // isn't there.
    let mut cfg = p.config(&["mcp"]);
    for (k, v) in &mut cfg.parent_env {
        if k == "CLAUDE_CONFIG_DIR" {
            *v = p.tmp.path().join("missing").into();
        }
    }
    let r = run(cfg).await;
    assert!(!r.cleanup.ok());
    assert!(
        r.cleanup
            .problems
            .iter()
            .any(|p| p.contains("no transcript ")),
        "{:?}",
        r.cleanup
    );
    assert!(!r.passed());
}

#[tokio::test]
async fn a_probe_dropped_part_way_still_cleans_up() {
    let p = Probe::new(&json!({"turns": [[
        {"emit": {"type": "system", "subtype": "init", "session_id": "$SESSION", "tools": []}},
        "hang",
    ]]}));
    let cfg = p.config(&["mcp"]);
    // The caller gives up while the check is still running.
    let cut = tokio::time::timeout(Duration::from_secs(2), probe::run(cfg)).await;
    assert!(cut.is_err(), "the probe should still have been running");
    // Cleanup runs on this runtime, once the fake has ended.
    let pid: i32 = fs::read_to_string(p.log.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    within(Duration::from_secs(15), "the cleanup", async {
        while alive(pid) || p.root.join("run").exists() || !listing(&p.projects()).is_empty() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await;
}

/// A claude that writes its transcript once more on SIGTERM, as Claude Code does.
fn flushes_on_term(ignore_term: bool) -> Value {
    json!({"ignore_term": ignore_term, "flush_on_term_ms": 400, "turns": [[
        {"emit": {"type": "system", "subtype": "init", "session_id": "$SESSION", "tools": []}},
        "hang",
    ]]})
}

#[tokio::test]
async fn nothing_is_removed_until_the_claude_writing_it_has_ended() {
    let p = Probe::new(&flushes_on_term(false));
    let mut cfg = p.config(&["mcp"]);
    cfg.deadline = Duration::from_secs(2);
    let r = run(cfg).await;
    assert!(r.cleanup.ok(), "{:?}", r.cleanup);
    // Removed after its last write, so not written again.
    let left: Vec<String> = listing(&p.projects())
        .iter()
        .flat_map(|d| listing(&p.projects().join(d)))
        .collect();
    assert!(left.is_empty(), "transcripts left: {left:?}");
}

#[tokio::test]
async fn a_claude_that_ignores_term_is_killed_before_cleanup() {
    let p = Probe::new(&flushes_on_term(true));
    let mut cfg = p.config(&["mcp"]);
    cfg.deadline = Duration::from_secs(1);
    let r = run(cfg).await;
    let pid: i32 = fs::read_to_string(p.log.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!alive(pid), "the fake is still running");
    assert!(r.cleanup.ok(), "{:?}", r.cleanup);
    assert!(!p.root.join("run").exists());
}

/// Whether `path` holds a whole pid yet.
fn holds_pid(path: &std::path::Path) -> bool {
    fs::read_to_string(path).is_ok_and(|text| text.trim().parse::<i32>().is_ok())
}

#[tokio::test]
async fn a_stop_ends_the_check_under_way_and_cleans_up() {
    let p = Probe::new(&flushes_on_term(false));
    let cfg = p.config(&["mcp", "permission"]);
    let log = p.log.clone();
    // Stops once the session is up (its pid is written), as a Ctrl-C would. The fake creates
    // the file, then writes it: wait for a pid in it, not for the file.
    let stop = async move {
        while !holds_pid(&log.join("pid")) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        "SIGINT".to_owned()
    };
    let t = Instant::now();
    let r = within(
        Duration::from_secs(20),
        "the stopped probe",
        probe::run_until(cfg, stop),
    )
    .await
    .unwrap();
    assert!(t.elapsed() < Duration::from_secs(10), "{:?}", t.elapsed());
    assert_eq!(r.stopped.as_deref(), Some("SIGINT"));
    assert!(!r.passed());
    // The check under way, cut short; the next never ran.
    assert_eq!(r.checks.len(), 1);
    assert_eq!(r.checks[0].verdict.status, Status::Untested);
    assert_eq!(r.checks[0].verdict.why, "stopped by SIGINT");
    let pid: i32 = fs::read_to_string(p.log.join("pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(!alive(pid), "the fake is still running");
    assert!(r.cleanup.ok(), "{:?}", r.cleanup);
    assert!(!p.root.join("run").exists());
    let left: Vec<String> = listing(&p.projects())
        .iter()
        .flat_map(|d| listing(&p.projects().join(d)))
        .collect();
    assert!(left.is_empty(), "transcripts left: {left:?}");
}

fn ask(id: &str, tool: &str, input: Value) -> Value {
    json!({"emit": {"type": "control_request", "request_id": id, "request": {
        "subtype": "can_use_tool", "tool_name": tool, "input": input,
        "tool_use_id": format!("toolu-{id}")}}})
}

#[tokio::test]
async fn the_host_allows_only_the_listed_calls() {
    let p = Probe::new(&json!({"turns": [[
        {"emit": {"type": "system", "subtype": "init", "session_id": "$SESSION", "tools": []}},
        ask("off", "Bash", json!({"command": "rm -rf ~"})),
        {"await": "control_response"},
        ask("listed", "mcp__armageddon__bridge_request", json!({"request": "probe-mcp"})),
        {"await": "control_response"},
        ask("extra", "mcp__armageddon__bridge_request", json!({"request": "probe-mcp", "more": 1})),
        {"await": "control_response"},
        {"emit": {"type": "result", "subtype": "success", "is_error": false,
                  "total_cost_usd": 0.001, "session_id": "$SESSION", "result": "DONE"}},
    ]]}));
    run(p.config(&["mcp"])).await;
    let sent: Vec<Value> = fs::read_to_string(p.log.join("stdin.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let answer = |id: &str| {
        sent.iter()
            .find(|m| m["response"]["request_id"] == id)
            .map(|m| m["response"]["response"]["behavior"].clone())
            .unwrap_or_else(|| panic!("no answer to {id}: {sent:?}"))
    };
    assert_eq!(answer("off"), "deny");
    assert_eq!(answer("listed"), "allow");
    assert_eq!(
        answer("extra"),
        "deny",
        "an input with more than the list says is another call"
    );
}

#[tokio::test]
async fn a_fact_recorded_before_the_session_keeps_its_wire() {
    // The hooks check records a fact before its session starts.
    let p = Probe::new(&paid(0.001));
    let r = run(p.config(&["hooks"])).await;
    let run = &r.checks[0].evidence.runs[0];
    assert_eq!(run.label, "product");
    assert!(run.facts.contains_key("work"));
    assert_eq!(run.out.len(), 2, "{:?}", run.out);
    assert_eq!(run.sent.len(), 1);
}

#[tokio::test]
async fn paths_under_home_are_scrubbed_in_both_spellings() {
    let p0 = Probe::new(&json!({}));
    // HOME is the test's folder, so the run's cwd is `~/data/probe/run/mcp/work` too.
    let cwd = p0.root.join("run/mcp/work");
    let tilde = format!("~/{}", cwd.strip_prefix(p0.base()).unwrap().display());
    let script = json!({"turns": [[
        {"emit": {"type": "system", "subtype": "init", "session_id": "$SESSION", "tools": [],
                  "cwd": cwd.display().to_string()}},
        {"emit": {"type": "result", "subtype": "success", "is_error": false,
                  "total_cost_usd": 0.001, "session_id": "$SESSION",
                  "result": format!("read {tilde}/a and {}/b", cwd.display())}},
    ]]});
    fs::write(&p0.script, serde_json::to_vec(&script).unwrap()).unwrap();
    let r = run(p0.config(&["mcp"])).await;
    let text = serde_json::to_string(&r.checks[0]).unwrap();
    assert!(!text.contains(&p0.base().display().to_string()), "{text}");
    assert!(!text.contains("~/"), "{text}");
    assert!(
        text.contains("read <RUN>/mcp/work/a and <RUN>/mcp/work/b"),
        "{text}"
    );
}

#[tokio::test]
async fn the_endpoint_binds_outside_a_long_data_folder_and_leaves_nothing() {
    let mut p = Probe::new(&paid(0.001));
    // A data folder of 200 characters: its socket would be far past any system's limit.
    let base = p.base();
    let data = base.join("d".repeat(200 - base.as_os_str().len() - 1));
    assert_eq!(data.as_os_str().len(), 200);
    p.root = data.join("probe");
    let r = run(p.config(&["endpoint"])).await;
    let c = &r.checks[0];
    let product = c.evidence.run("product").expect("the product run");
    let fact = |k: &str| product.facts.get(k).cloned();
    assert_eq!(fact("endpoint_in_data_folder"), Some(json!(false)), "{c:?}");
    assert_eq!(fact("endpoint_folder_left"), Some(json!(false)), "{c:?}");
    let folder = PathBuf::from(fact("endpoint_folder").unwrap().as_str().unwrap());
    assert!(
        folder.starts_with(std::env::temp_dir()),
        "{}",
        folder.display()
    );
    assert!(!folder.exists(), "{}", folder.display());
    assert!(!c.verdict.why.contains("SUN_LEN"), "{:?}", c.verdict);
}

#[tokio::test]
async fn an_endpoint_folder_under_the_data_folder_is_seen() {
    let p = Probe::new(&paid(0.001));
    let mut cfg = p.config(&["endpoint"]);
    cfg.socket_root = p.root.parent().unwrap().to_owned();
    fs::create_dir_all(&cfg.socket_root).unwrap();
    let r = run(cfg).await;
    let c = &r.checks[0];
    let product = c.evidence.run("product").expect("the product run");
    assert_eq!(
        product.facts.get("endpoint_in_data_folder"),
        Some(&json!(true)),
        "{c:?}"
    );
    assert_eq!(
        product.facts.get("endpoint_folder_left"),
        Some(&json!(false))
    );
}

/// A data folder sized so that `check`'s work folder, `<data>/probe/run/<check>/work`, is
/// `cwd_len` characters long.
fn sized(p: &mut Probe, check: &str, cwd_len: usize) {
    let tail = format!("/probe/run/{check}/work").len();
    let base = p.base();
    let data = base.join("d".repeat(cwd_len - tail - base.as_os_str().len() - 1));
    p.root = data.join("probe");
    assert_eq!(
        p.root
            .join("run")
            .join(check)
            .join("work")
            .as_os_str()
            .len(),
        cwd_len
    );
}

/// The slug of the folder that will be `cwd`.
fn slug_of(cwd: &Path) -> String {
    cwd.display()
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

#[tokio::test]
async fn a_long_cwds_transcript_is_found_and_cleaned_by_the_slug_rule() {
    let mut p = Probe::new(&paid(0.001));
    sized(&mut p, "endpoint", 250);
    let slug = slug_of(&p.root.join("run/endpoint/work"));
    let head = slug.get(..200).unwrap();
    // The person's, which the rule names too: never touched, never shown.
    let decoy = format!("{head}-zzz999");
    fs::create_dir_all(p.projects().join(&decoy)).unwrap();
    let r = run(p.config(&["endpoint"])).await;
    assert!(r.cleanup.ok(), "{:?}", r.cleanup);
    assert!(r.cleanup.transcripts_removed >= 1, "{:?}", r.cleanup);
    let ours = p.projects().join(format!("{head}-abc123"));
    assert_eq!(
        r.cleanup.transcript_folders,
        [ours.display().to_string()],
        "{:?}",
        r.cleanup
    );
    assert!(!ours.exists());
    assert!(p.projects().join(&decoy).is_dir());
    let c = &r.checks[0];
    let product = c.evidence.run("product").expect("the product run");
    assert_eq!(
        product.facts.get("transcript_found"),
        Some(&json!(true)),
        "{c:?}"
    );
    assert!(product.facts.contains_key("transcript_folder"), "{c:?}");
    let shown = serde_json::to_string(&r).unwrap();
    assert!(
        !shown.contains("zzz999"),
        "the decoy's name is in the report"
    );
}

#[tokio::test]
async fn with_a_long_cwd_memory_seeds_nothing_and_says_why() {
    let mut p = Probe::new(&paid(0.001));
    sized(&mut p, "memory", 250);
    let r = run(p.config(&["memory"])).await;
    let c = &r.checks[0];
    assert_eq!(c.verdict.status, Status::Untested, "{c:?}");
    assert!(c.verdict.why.contains("over 200 characters"), "{c:?}");
    let product = c.evidence.run("product").expect("the product run");
    assert_eq!(product.facts.get("slug_too_long"), Some(&json!(true)));
    assert!(
        listing(&p.projects()).is_empty(),
        "{:?}",
        listing(&p.projects())
    );
    // Nothing was seeded and no session ran, so cleanup had nothing to remove.
    assert_eq!(
        (r.cleanup.files_removed, r.cleanup.transcripts_removed),
        (0, 0),
        "{:?}",
        r.cleanup
    );
}

#[tokio::test]
async fn a_cut_folder_left_by_a_structured_call_is_seen() {
    let mut p = Probe::new(&paid(0.001));
    sized(&mut p, "schema", 250);
    let slug = slug_of(&p.root.join("run/schema/work"));
    // As if Claude Code had made the call's folder under the cut name.
    fs::create_dir_all(
        p.projects()
            .join(format!("{}-q1w2e3", slug.get(..200).unwrap())),
    )
    .unwrap();
    let r = run(p.config(&["schema"])).await;
    let product = r.checks[0]
        .evidence
        .run("product")
        .expect("the product run");
    assert_eq!(
        product.facts.get("transcript_folder_made"),
        Some(&json!(true)),
        "{:?}",
        r.checks[0]
    );
}

#[tokio::test]
async fn cwds_of_200_and_201_characters_are_both_cleaned() {
    // A suffix shorter than 6, as Claude Code gave one (kb72k, 2.1.348).
    for (n, suffix) in [(200, None), (201, Some("kb72k")), (201, Some("abc123"))] {
        let mut p = Probe::new(&paid(0.001));
        sized(&mut p, "mcp", n);
        let slug = slug_of(&p.root.join("run/mcp/work"));
        let folder = match suffix {
            Some(x) => format!("{}-{x}", slug.get(..200).unwrap()),
            None => slug.clone(),
        };
        let mut cfg = p.config(&["mcp"]);
        if let Some(x) = suffix {
            cfg.parent_env
                .push(("FAKE_CLAUDE_SLUG_SUFFIX".into(), x.into()));
        }
        let r = run(cfg).await;
        assert!(r.cleanup.ok(), "{n}: {:?}", r.cleanup);
        assert_eq!(
            r.cleanup.transcript_folders,
            [p.projects().join(&folder).display().to_string()],
            "{n}"
        );
        assert!(
            listing(&p.projects()).is_empty(),
            "{n}: {:?}",
            listing(&p.projects())
        );
    }
}

#[tokio::test]
async fn the_memory_check_seeds_nothing_in_a_folder_that_was_there() {
    let p = Probe::new(&paid(0.001));
    let cwd = p.root.join("run/memory/work");
    let slug: String = cwd
        .display()
        .to_string()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let theirs = p.projects().join(&slug);
    fs::create_dir_all(&theirs).unwrap();
    let r = run(p.config(&["memory"])).await;
    assert_eq!(
        r.checks[0].verdict.status,
        Status::Untested,
        "{:?}",
        r.checks[0].verdict
    );
    assert!(theirs.is_dir(), "a folder the probe didn't make stays");
    assert!(listing(&theirs).is_empty(), "{:?}", listing(&theirs));
    assert_eq!(r.cleanup.files_removed, 0);
}

#[tokio::test]
async fn the_sandbox_check_asks_once_more_when_calls_are_skipped() {
    // A model that makes no call at first, and none when asked again either.
    let done = json!({"emit": {"type": "result", "subtype": "success", "is_error": false,
        "total_cost_usd": 0.001, "session_id": "$SESSION", "result": "I won't."}});
    let p = Probe::new(&json!({"turns": [
        [{"emit": {"type": "system", "subtype": "init", "session_id": "$SESSION", "tools": [],
                   "sandbox_enabled": true}}, done.clone()],
        [done],
    ]}));
    let r = run(p.config(&["sandbox"])).await;
    let c = &r.checks[0];
    assert_eq!(c.verdict.status, Status::Untested, "{:?}", c.verdict);
    assert!(c.verdict.why.contains("didn't make"), "{}", c.verdict.why);
    let product = c.evidence.run("product").unwrap();
    assert_eq!(product.facts["asked_again"], json!(true));
    assert_eq!(product.sent.len(), 2, "{:?}", product.sent);
    assert!(product.sent[1].contains("Some listed calls weren't made"));
    // The system prompt says who runs the test.
    let argv: Vec<String> =
        serde_json::from_slice(&fs::read(p.log.join("argv.json")).unwrap()).unwrap();
    let i = argv
        .iter()
        .position(|a| a == "--append-system-prompt")
        .unwrap();
    assert!(
        argv[i + 1].contains("self-test of the Bash sandbox"),
        "{}",
        argv[i + 1]
    );
}

#[tokio::test]
async fn a_stop_while_claude_reports_its_version_is_a_stop() {
    let p = Probe::new(&json!({}));
    let mut cfg = p.config(&["mcp", "permission"]);
    cfg.parent_env
        .push(("FAKE_CLAUDE_VERSION_MS".into(), "20000".into()));
    let log = p.log.clone();
    let stop = async move {
        while !holds_pid(&log.join("version.pid")) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        "SIGINT".to_owned()
    };
    let r = within(
        Duration::from_secs(10),
        "the stopped probe",
        probe::run_until(cfg, stop),
    )
    .await
    .unwrap();
    assert_eq!(r.stopped.as_deref(), Some("SIGINT"));
    assert!(!r.passed());
    assert_eq!(r.claude_version, None);
    assert_eq!(r.checks.len(), 2);
    for c in &r.checks {
        assert_eq!(c.verdict.status, Status::Untested);
        assert!(
            c.verdict.why.contains("stopped by SIGINT"),
            "{}",
            c.verdict.why
        );
    }
    let pid: i32 = fs::read_to_string(p.log.join("version.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    within(Duration::from_secs(5), "the version step's end", async {
        while alive(pid) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn a_check_stopped_before_it_records_a_run_costs_nothing_not_minus_zero() {
    // schema records its run only when its call returns: stopped while the call hangs, as
    // QA's Ctrl-C did, it has none.
    let p = Probe::new(&json!({"inference": ["hang"], "turns": []}));
    let cfg = p.config(&["schema", "mcp"]);
    let log = p.log.clone();
    let stop = async move {
        while !log.join("stdin.txt").exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        "SIGINT".to_owned()
    };
    let r = within(
        Duration::from_secs(20),
        "the stopped probe",
        probe::run_until(cfg, stop),
    )
    .await
    .unwrap();
    assert_eq!(r.stopped.as_deref(), Some("SIGINT"));
    let whys: Vec<&str> = r.checks.iter().map(|c| c.verdict.why.as_str()).collect();
    assert_eq!(r.checks.len(), 1, "{whys:?} {:?}", r.claude_version);
    let c = &r.checks[0];
    assert_eq!(c.verdict.why, "stopped by SIGINT");
    assert!(c.evidence.runs.is_empty(), "{:?}", c.evidence.runs);
    assert!(c.cost_usd.is_sign_positive(), "{}", c.cost_usd);
    assert_eq!(format!("{:.4}", c.cost_usd), "0.0000");
    assert!(!c.priced());
    assert!(r.cost_usd.is_sign_positive());
}
