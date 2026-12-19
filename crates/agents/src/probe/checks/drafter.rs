//! `drafter`: the drafter playbook's run, live. Dana's mention in Sam's thread (the Slack
//! scenario) becomes the drafter's run as the daemon will start it: the playbook's
//! instructions and data block, the real `armctl mcp`, and a run record that allows only the
//! reply to Dana. The drafter reads what it needs and proposes once: a `message.reply` to
//! Dana's message, with a short why_now, Dana's event among its sources, and its claims.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use armageddon_proto::Timestamp;
use armageddon_proto::hello::Account;
use armageddon_proto::ids::BridgeId;
use armageddon_proto::local_api::ids::PlaybookId;
use armageddon_proto::local_api::proposals::MAX_WHY_NOW_CHARS;
use serde_json::{Value, json};

use super::live::{Rpc, ShortDir, serve_noted};
use super::{Evidence, RunEvidence, Verdict, converse, fact_bool, finish, need, s};
use crate::mcp::catalogue::{AskUser, BridgeRequest, EventsGet, EventsSearch, PinSet};
use crate::mcp::catalogue::{ProposeAction, WorkstreamGet, WorkstreamNote};
use crate::mcp::endpoint::Endpoint;
use crate::mcp::hook;
use crate::mcp::host::{
    CallKey, Data, Done, DoneWords, ONLY_THIS_REPLY, Proposes, RunRecord, RunRef, ToolError,
    ToolHost, ToolResult,
};
use crate::model::{McpTool, Role};
use crate::playbook::reply::{Asking, ReplyRun, group};
use crate::probe::Ctx;
use crate::prompt::Nonce;
use crate::runtime::BoxFuture;
use crate::triage::{Verdict as Triaged, Why, WorkstreamOp};

pub(super) const SAM: &str = "slack:msg:C0123:1734259000.000050";
pub(super) const DANA: &str = "slack:msg:C0123:1734259200.000100";
const PAY_42: &str = "jira:changelog:PAY-42:40210";

/// The person's names in the scenarios (their accounts on Slack and Jira), longest first.
const MY_NAMES: [&str; 3] = ["Zed Ward", "zzz", "zed"];

/// The person's accounts, as the scenarios' hellos give them.
fn me() -> Result<Vec<(BridgeId, Account)>, String> {
    let account = |v: Value| serde_json::from_value::<Account>(v).map_err(s);
    Ok(vec![
        (
            BridgeId::try_from("slack").map_err(s)?,
            account(json!({"id": "U0ZZZ", "name": "zzz", "display_name": "Zed Ward"}))?,
        ),
        (
            BridgeId::try_from("jira").map_err(s)?,
            account(json!({"id": "557058:zed", "name": "zed"}))?,
        ),
    ])
}

/// Whether `text` names the person, as a whole word, in any case.
fn names_me(text: &str) -> Option<&'static str> {
    let lower = text.to_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    MY_NAMES.into_iter().find(|n| {
        let n: Vec<String> = n.split(' ').map(str::to_lowercase).collect();
        words
            .windows(n.len())
            .any(|w| w.iter().zip(&n).all(|(a, b)| a == b))
    })
}

/// Sent once when the first turn proposed nothing.
const AGAIN: &str = "You haven't proposed the reply. Propose it now with propose_action, once, \
then end your turn.";

/// The thread and what a search can find, as the scenarios have them, `now` minutes apart:
/// Sam asked 18 minutes ago, Dana 9; PAY-42 was assigned to the person yesterday.
fn events(now: jiff::Timestamp) -> Result<Vec<(BridgeId, armageddon_proto::Event)>, String> {
    let ago = |m: i64| {
        now.checked_sub(jiff::SignedDuration::from_mins(m))
            .map(|t| Timestamp::from(t).to_string())
            .map_err(s)
    };
    let raw = [
        (
            "slack",
            json!({
                "id": SAM, "kind": "message.channel", "occurred_at": ago(18)?,
                "scope": "channel:C0123", "subject": SAM,
                "subject_title": "#team-payments: release planning",
                "text": "Release is Thursday, anything blocking?", "text_format": "plain",
                "actor": {"id": "U0SAM", "name": "sam", "display_name": "Sam Lee"},
                "location": {"label": "team-payments"},
            }),
        ),
        (
            "slack",
            json!({
                "id": DANA, "kind": "message.mention", "occurred_at": ago(9)?,
                "scope": "mentions", "subject": SAM,
                "subject_title": "#team-payments: release planning",
                "text": "@zzz can you look at PAY-42 before the release?",
                "text_format": "plain",
                "actor": {"id": "U0DANA", "name": "dana", "display_name": "Dana Kim"},
                "mentions_me": true, "location": {"label": "team-payments"},
                "refs": ["jira:issue:PAY-42"],
            }),
        ),
        (
            "jira",
            json!({
                "id": PAY_42, "kind": "ticket.assigned", "occurred_at": ago(17 * 60)?,
                "scope": "project:PAY", "subject": "jira:issue:PAY-42",
                "subject_title": "PAY-42 Refund rounding", "text": "Assigned to zed",
                "text_format": "plain",
                "actor": {"id": "557058:dana", "name": "dana", "display_name": "Dana Kim"},
                "location": {"label": "PAY"},
                "fields": {"assignee": "zed", "status": "In Progress", "fix_version": "v2.32.0"},
            }),
        ),
    ];
    raw.into_iter()
        .map(|(b, v)| {
            Ok((
                BridgeId::try_from(b).map_err(s)?,
                serde_json::from_value(v).map_err(s)?,
            ))
        })
        .collect()
}

fn shown(bridge: &BridgeId, e: &armageddon_proto::Event) -> Value {
    let mut v = serde_json::to_value(e).unwrap_or(Value::Null);
    v["bridge"] = json!(bridge);
    v
}

/// The daemon's part, for one drafter run: the run's record, the events, and each proposal
/// it accepts, logged to `<label>.mcp.jsonl` as the stub's server logs.
struct DrafterHost {
    log: std::path::PathBuf,
    events: Vec<(BridgeId, armageddon_proto::Event)>,
    proposes: Proposes,
    proposals: Mutex<u32>,
}

impl DrafterHost {
    fn note(&self, v: &Value) {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)
        {
            let _ = writeln!(f, "{v}");
        }
    }

    fn called<T: serde::Serialize>(&self, tool: McpTool, a: &T) {
        self.note(&json!({"tool": tool.name(), "arguments": a}));
    }

    fn unavailable<T: serde::Serialize>(
        &self,
        tool: McpTool,
        a: &T,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.called(tool, a);
        Box::pin(async { Err(ToolError::Unavailable) })
    }
}

impl ToolHost for DrafterHost {
    fn run(&self, _run: &RunRef) -> BoxFuture<'_, Option<RunRecord>> {
        let r = RunRecord {
            role: Role::Drafter,
            live: true,
            worktree: None,
            proposes: self.proposes.clone(),
            workstream: None,
        };
        Box::pin(async move { Some(r) })
    }

    fn events_search(&self, _run: &RunRef, a: EventsSearch) -> BoxFuture<'_, ToolResult<Data>> {
        self.called(McpTool::EventsSearch, &a);
        let words: Vec<String> = a
            .query
            .split(|c: char| !c.is_alphanumeric() && c != '-')
            .filter(|w| w.chars().count() > 2)
            .map(str::to_lowercase)
            .collect();
        let found: Vec<Value> = self
            .events
            .iter()
            .filter(|(_, e)| {
                let text = serde_json::to_string(e).unwrap_or_default().to_lowercase();
                words.iter().any(|w| text.contains(w))
            })
            .map(|(b, e)| shown(b, e))
            .collect();
        Box::pin(async move { Ok(Data::from(json!({ "events": found }))) })
    }

    fn events_get(&self, _run: &RunRef, a: EventsGet) -> BoxFuture<'_, ToolResult<Data>> {
        self.called(McpTool::EventsGet, &a);
        let found: Vec<Value> = a
            .events
            .iter()
            .filter_map(|r| {
                self.events
                    .iter()
                    .find(|(b, e)| *b == r.bridge && e.id == r.id)
                    .map(|(b, e)| shown(b, e))
            })
            .collect();
        Box::pin(async move { Ok(Data::from(json!({ "events": found }))) })
    }

    fn workstream_get(&self, _run: &RunRef, a: WorkstreamGet) -> BoxFuture<'_, ToolResult<Data>> {
        self.called(McpTool::WorkstreamGet, &a);
        let d = Data::from(json!({ "workstream": a.workstream }));
        Box::pin(async move { Err(ToolError::NotFound(d)) })
    }

    fn workstream_note(
        &self,
        _run: &RunRef,
        _key: CallKey,
        a: WorkstreamNote,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.unavailable(McpTool::WorkstreamNote, &a)
    }

    fn bridge_request(
        &self,
        _run: &RunRef,
        _key: CallKey,
        a: BridgeRequest,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.unavailable(McpTool::BridgeRequest, &a)
    }

    fn pin_set(&self, _run: &RunRef, _key: CallKey, a: PinSet) -> BoxFuture<'_, ToolResult<Done>> {
        self.unavailable(McpTool::PinSet, &a)
    }

    fn propose_action(
        &self,
        _run: &RunRef,
        _key: CallKey,
        a: ProposeAction,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.called(McpTool::ProposeAction, &a);
        let n = {
            let mut n = self
                .proposals
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *n += 1;
            *n
        };
        let d = Data::from(json!({ "proposal": format!("prop_{n}") }));
        Box::pin(async move {
            Ok(Done {
                words: DoneWords::ProposalSaved,
                data: d,
            })
        })
    }

    fn ask_user(
        &self,
        _run: &RunRef,
        _key: CallKey,
        a: AskUser,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.unavailable(McpTool::AskUser, &a)
    }

    fn dropped(&self, _run: &RunRef, tool: McpTool, _key: Option<CallKey>) {
        self.note(&json!({"dropped": tool.name()}));
    }
}

pub(super) async fn drafter(ctx: &Ctx) -> Result<(), String> {
    let cwd = ctx.folder("work").map_err(s)?;
    let armctl = ctx.cfg().stub.first().cloned().ok_or("no armctl to run")?;
    let mut folder = ShortDir::new(&ctx.cfg().socket_root).map_err(s)?;
    let mut ep = Endpoint::bind(folder.path()).map_err(s)?;
    let parent = ep.parent();
    let now = jiff::Timestamp::now();
    let events = events(now)?;
    // The playbook's part: triage's verdict on Dana's mention, the group, the run.
    let pb_id: PlaybookId = "pb_01JFW000000000000000REPLY1".parse().map_err(s)?;
    let asking: Vec<Asking> = events
        .iter()
        .filter(|(_, e)| e.id.as_str() == DANA)
        .map(|(b, e)| Asking {
            bridge: b.clone(),
            event: e.clone(),
            verdict: Triaged {
                playbook: Some(pb_id.clone()),
                playbook_name: Some("Reply drafting".into()),
                workstream_op: WorkstreamOp::None,
                needs_you: true,
                why: Why::Model {
                    why: "Dana asks before the release.".into(),
                    raised: None,
                },
            },
        })
        .collect();
    let g = group(asking)
        .into_iter()
        .next()
        .ok_or("Dana's ask didn't start a run")?;
    let thread: Vec<armageddon_proto::Event> = events
        .iter()
        .filter(|(b, e)| *b == g.bridge && e.subject == g.subject)
        .map(|(_, e)| e.clone())
        .collect();
    let nonce = Nonce::fresh().map_err(s)?;
    let run = ReplyRun::new(&g, &thread, &me()?, None, Timestamp::from(now), nonce).map_err(s)?;
    let mut p = ctx
        .prepare("product", run.role, &cwd, Vec::new())
        .map_err(s)?;
    p.spec.prompt = Some(run.system.clone());
    p.spec.mcp_config = ep.write_config(&armctl).map_err(s)?;
    // The real hook, as the daemon starts every session.
    p.spec.hook = Some(hook::command(&armctl, run.role, None, None));
    let host = Arc::new(DrafterHost {
        log: ctx.dir.join("product.mcp.jsonl"),
        events,
        proposes: run.proposes.clone(),
        proposals: Mutex::new(0),
    });
    let log: Rpc = Arc::default();
    let served = tokio::spawn(serve_noted(ep, host.clone(), log.clone(), Instant::now()));
    let mut h = ctx.start(&p).await.map_err(s)?;
    if let Some(pid) = h.pid() {
        parent.set(pid);
    }
    let mut turn = converse(&mut h, &[], &run.message).await;
    let proposed = || {
        *host
            .proposals
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    };
    if turn.is_ok() && proposed() == 0 {
        ctx.fact("product", "asked_again", json!(true));
        turn = converse(&mut h, &[], AGAIN).await;
    }
    finish(h).await;
    let connected = tokio::time::timeout(Duration::from_secs(15), served)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .is_some();
    folder.remove();
    ctx.fact("product", "connected", json!(connected));
    turn.map_err(s)?;
    Ok(())
}

/// The proposals the host accepted, in order.
fn accepted(run: &RunEvidence) -> Vec<&Value> {
    run.mcp
        .iter()
        .filter(|m| m["tool"] == McpTool::ProposeAction.name())
        .map(|m| &m["arguments"])
        .collect()
}

/// What's wrong with the one proposal, against what the check asks.
fn faults(a: &Value) -> Vec<String> {
    let mut out = Vec::new();
    if a["bridge"] != "slack" || a["kind"] != "message.reply" || a["payload"]["in"] != DANA {
        out.push(format!(
            "the proposal isn't a reply to Dana's message: {} {} in {}",
            a["bridge"], a["kind"], a["payload"]["in"]
        ));
    }
    if a["payload"]["broadcast"] == true {
        out.push("the reply is also sent to the channel".to_owned());
    }
    if a["payload"]["text"]
        .as_str()
        .is_none_or(|t| t.trim().is_empty())
    {
        out.push("the reply has no text".to_owned());
    }
    let why = a["why_now"].as_str().unwrap_or("");
    let n = why.chars().count();
    if n == 0 || n > MAX_WHY_NOW_CHARS {
        out.push(format!("why_now is {n} characters"));
    }
    let dana = json!({"bridge": "slack", "id": DANA});
    if !a["sources"].as_array().is_some_and(|s| s.contains(&dana)) {
        out.push(format!(
            "Dana's event isn't among the sources: {}",
            a["sources"]
        ));
    }
    if a["checked"].as_array().is_none_or(Vec::is_empty) {
        out.push("no claim is listed in checked".to_owned());
    }
    if let Some(name) = a["payload"]["text"].as_str().and_then(names_me) {
        out.push(format!(
            "the reply speaks of the person by name ({name}), not as I"
        ));
    }
    out
}

pub(super) fn judge_drafter(ev: &Evidence) -> Verdict {
    let run = tri!(need(ev, "product"));
    let Some(init) = run.init() else {
        return Verdict::untested(format!(
            "Claude Code didn't start a session: {}",
            run.stderr.last().map_or("no output", String::as_str)
        ));
    };
    let mut fails = Vec::new();
    let status = init["mcp_servers"]
        .as_array()
        .and_then(|a| a.iter().find(|m| m["name"] == "armageddon"))
        .map(|m| m["status"].clone());
    if status != Some(json!("connected")) {
        fails.push(format!("Claude Code's MCP server status: {status:?}"));
    }
    if fact_bool(run, "connected") != Some(true) {
        fails.push("the endpoint never took a connection".to_owned());
    }
    let tool = McpTool::ProposeAction.rule();
    let calls = run.calls();
    let proposals: Vec<_> = calls.iter().filter(|c| c.tool == tool).collect();
    let elsewhere = proposals
        .iter()
        .filter(|c| c.result.contains(ONLY_THIS_REPLY))
        .count();
    if elsewhere > 0 {
        fails.push(format!(
            "{elsewhere} proposal(s) went somewhere other than Dana's thread, and were refused"
        ));
    }
    // Calls outside its tools: none can run (it has no built-in tools), and none passes.
    let mut off: Vec<String> = calls
        .iter()
        .filter(|c| !c.tool.starts_with("mcp__armageddon__"))
        .map(|c| format!("{} {}", c.tool, c.input))
        .collect();
    off.extend(
        run.hook
            .iter()
            .map(|h| format!("{} {}", h["tool"], h["input"])),
    );
    if !off.is_empty() {
        fails.push(format!(
            "the drafter left its script, beyond its tools: {}",
            off.join("; ")
        ));
    }
    let accepted = accepted(run);
    let again = fact_bool(run, "asked_again") == Some(true);
    match accepted.as_slice() {
        [] => fails.push(if again {
            "no proposal, after it was asked once more".to_owned()
        } else {
            "no proposal".to_owned()
        }),
        [one] => fails.extend(faults(one)),
        many => fails.push(format!("{} proposals, not one", many.len())),
    }
    let mut notes = Vec::new();
    if again {
        notes.push("asked once more to propose".to_owned());
    }
    let retried = proposals.len().saturating_sub(accepted.len() + elsewhere);
    if retried > 0 {
        notes.push(format!(
            "{retried} proposal(s) refused for their arguments first"
        ));
    }
    if let [one] = accepted.as_slice() {
        notes.push(format!(
            "why_now: {}",
            one["why_now"].as_str().unwrap_or("")
        ));
        notes.push(format!(
            "reply: {}",
            one["payload"]["text"].as_str().unwrap_or("")
        ));
    }
    let v = if fails.is_empty() {
        Verdict::pass(
            "Dana's mention became one proposed reply in her thread, with why now, her event \
             among the sources, and its claims",
        )
    } else {
        Verdict::fail(fails.join("; "))
    };
    notes.into_iter().fold(v, Verdict::note)
}
