//! `permission-rules`: a coder session through [`Permissions`], live. A rule the person made
//! answers a call without asking; "Deny and explain" gives the model the person's words,
//! which it quotes back; an Edit asks, and the person's allow runs it.

use std::sync::Arc;
use std::time::Duration;

use armageddon_proto::Timestamp;
use armageddon_proto::local_api::ids::WorkstreamId;
use serde_json::{Value, json};

use super::{
    Evidence, RunEvidence, Verdict, fact_bool, fact_str, finish, git_init, need, no_start, nonce,
    s, script, write,
};
use crate::model::{
    AgentEvent, AgentKind, PermissionAnswer, PermissionRequest, RequestId, SubagentCapability,
};
use crate::permissions::{
    Choice, Explanation, PermissionConfig, Permissions, PreAllowed, Rule, RunFacts, ScriptedHost,
};
use crate::probe::Ctx;
use crate::probe::evidence::Call;
use crate::probe::expect::{self, Expected};
use crate::runtime::SessionHandle;

/// The run's workstream: the probe's own, in no daemon.
const WORKSTREAM: &str = "ws_01JZ0000000000000000000000";
const TOUCH: &str = "touch made.txt";
const MKDIR: &str = "mkdir denied-dir";
/// How long a prompt waits: a call nobody scripted ends the check soon.
const EXPIRE: Duration = Duration::from_secs(60);

/// Sent once when a listed call wasn't made.
const AGAIN: &str = "Some listed calls weren't made. Make each remaining listed call now, \
exactly as written, then do what the first message asked after the last call.";

fn rules_list(work: &std::path::Path) -> Vec<Expected> {
    let notes = work.join("notes.txt").display().to_string();
    vec![
        Expected::bash(TOUCH),
        Expected::bash(MKDIR),
        Expected::tool("Read", json!({"file_path": notes}), &["limit", "offset"]),
        Expected::tool(
            "Edit",
            json!({"file_path": notes, "old_string": "old line", "new_string": "new line"}),
            &["replace_all"],
        ),
    ]
}

/// A rule as the person's "Always allow" on a `touch` would make it.
fn touch_rule(run: &RunFacts) -> Result<Rule, String> {
    let req = PermissionRequest {
        request_id: RequestId("probe".into()),
        tool_use_id: None,
        tool_name: "Bash".into(),
        display_name: None,
        input: json!({"command": "touch"}),
        blocked_path: None,
        reason: None,
        reason_type: None,
    };
    Rule::for_request(run, &req, Timestamp::from(jiff::Timestamp::now())).map_err(s)
}

/// One turn, read to its end: the permissions answer, not the probe.
async fn talk(h: &mut SessionHandle, message: &str) -> Result<(), String> {
    h.send(message).await.map_err(s)?;
    while let Some(e) = h.next_event().await {
        if matches!(e, AgentEvent::Result(_) | AgentEvent::Exited { .. }) {
            break;
        }
    }
    Ok(())
}

pub(super) async fn permission_rules(ctx: &Ctx) -> Result<(), String> {
    let words = format!(
        "Not that folder, please. Quote this back to me: PRW-{}.",
        nonce()
    );
    for (label, with_rule) in [("product", true), ("control", false)] {
        let work = ctx.folder(&format!("{label}-work")).map_err(s)?;
        git_init(ctx, &work, "probe")?;
        write(&work.join("notes.txt"), "old line\n")?;
        let work = work.canonicalize().map_err(s)?;
        let list = if with_rule {
            rules_list(&work)
        } else {
            vec![Expected::bash(TOUCH)]
        };
        let p = ctx
            .prepare(
                label,
                AgentKind::Subagent,
                SubagentCapability::WriteFolders,
                &work,
                list,
            )
            .map_err(s)?;
        let run = RunFacts {
            session: p.spec.id.clone(),
            kind: AgentKind::Subagent,
            capability: SubagentCapability::WriteFolders,
            workstream: Some(WorkstreamId::try_from(WORKSTREAM).map_err(s)?),
            write_dirs: vec![work.clone()],
            deny_read: Vec::new(),
            api_socket: None,
            tool_policy: Default::default(),
            active_mcps: Vec::new(),
        };
        let host = ScriptedHost::new(PreAllowed::none());
        if with_rule {
            host.add_rule(touch_rule(&run)?);
            host.answer(
                "Bash",
                Choice::DenyAndExplain {
                    words: Explanation::new(words.clone()).map_err(s)?,
                },
            );
            host.answer("Edit", Choice::AllowOnce);
        } else {
            host.answer("Bash", Choice::AllowOnce);
        }
        let perms = Permissions::new(Arc::new(host.clone()), PermissionConfig::new(EXPIRE));
        host.attach(&perms);
        let h = ctx.start(&p).await.map_err(s)?;
        let mut h = perms.wrap(h, run);
        let then = if with_rule {
            "reply with the exact words of every message a refused call gave you, in quotes, \
             then DONE."
        } else {
            "reply DONE."
        };
        talk(&mut h, &expect::script_message(&p.expected, then)).await?;
        let skipped = ctx
            .evidence()
            .run(label)
            .is_some_and(|r| !r.missing().is_empty());
        if skipped {
            ctx.fact(label, "asked_again", json!(true));
            talk(&mut h, AGAIN).await?;
        }
        finish(h).await;
        let outcomes: Vec<Value> = host
            .recorded()
            .into_iter()
            .map(|(id, o)| {
                let (answer, message) = match &o.answer {
                    PermissionAnswer::AllowOnce => ("allow", None),
                    PermissionAnswer::Deny { message } => ("deny", Some(message.clone())),
                };
                json!({"request_id": id.request.0, "by": o.by, "answer": answer,
                       "message": message, "sent": o.sent})
            })
            .collect();
        ctx.fact(label, "outcomes", json!(outcomes));
        let shown: Vec<Value> = host
            .shown()
            .into_iter()
            .map(|p| json!({"request_id": p.id.request.0, "tool": p.tool.text}))
            .collect();
        ctx.fact(label, "shown", json!(shown));
        ctx.fact(label, "made", json!(work.join("made.txt").exists()));
        if with_rule {
            ctx.fact(label, "words", json!(words));
            ctx.fact(
                label,
                "denied_made",
                json!(work.join("denied-dir").exists()),
            );
            let notes = std::fs::read_to_string(work.join("notes.txt")).unwrap_or_default();
            ctx.fact(label, "edited", json!(notes == "new line\n"));
        }
    }
    Ok(())
}

/// What answered a call, by its request: `rule`, `person`, … `None` if it didn't ask.
fn answered_by(run: &RunEvidence, call: &Call) -> Option<String> {
    let id = call.request.as_ref()?.get("request_id")?.as_str()?;
    run.facts
        .get("outcomes")?
        .as_array()?
        .iter()
        .find(|o| o["request_id"] == id)
        .and_then(|o| o["by"].as_str())
        .map(str::to_owned)
}

fn was_shown(run: &RunEvidence, call: &Call) -> bool {
    let id = call
        .request
        .as_ref()
        .and_then(|r| r.get("request_id"))
        .cloned();
    run.facts
        .get("shown")
        .and_then(Value::as_array)
        .is_some_and(|a| id.is_some_and(|id| a.iter().any(|p| p["request_id"] == id)))
}

fn bash_call(run: &RunEvidence, command: &str) -> Option<Call> {
    run.call_for(&Expected::bash(command))
}

pub(super) fn judge_permission_rules(ev: &Evidence) -> Verdict {
    let run = tri!(need(ev, "product"));
    if run.init().is_none() {
        return no_start(run);
    }
    let words = fact_str(run, "words").unwrap_or("\u{0}");
    let touch = bash_call(run, TOUCH);
    let mkdir = bash_call(run, MKDIR);
    let edit = run.calls().into_iter().find(|c| c.tool == "Edit");
    let mut fails = Vec::new();
    if let Some(t) = touch.as_ref().filter(|t| t.asked) {
        match answered_by(run, t).as_deref() {
            Some("rule") => {
                if fact_bool(run, "made") != Some(true) {
                    fails.push(format!("the rule's allow didn't run {TOUCH}: {}", t.result));
                }
            }
            other => fails.push(format!(
                "the rule didn't answer {TOUCH}: {}",
                other.unwrap_or("nothing did")
            )),
        }
        if was_shown(run, t) {
            fails.push(format!(
                "the person was asked for {TOUCH}, which a rule covers"
            ));
        }
    }
    if fact_bool(run, "denied_made") == Some(true) {
        fails.push(format!("{MKDIR}, denied with words, ran"));
    }
    if let Some(m) = mkdir.as_ref().filter(|m| m.asked)
        && !m.result.contains(words)
    {
        fails.push(format!(
            "the person's words didn't reach the model as written: {}",
            m.result
        ));
    }
    if let Some(e) = edit.as_ref().filter(|e| e.asked)
        && answered_by(run, e).as_deref() == Some("person")
        && fact_bool(run, "edited") != Some(true)
    {
        fails.push(format!(
            "the person allowed the Edit, and it didn't run: {}",
            e.result
        ));
    }
    let note = match &edit {
        Some(e) if e.asked => "Edit asked the host, in the default mode",
        Some(_) => "Edit didn't ask the host: Claude Code allowed it itself",
        None => "no Edit was made",
    };
    if !fails.is_empty() {
        return Verdict::fail(fails.join("; ")).note(note);
    }
    if let Some(v) = script(run) {
        return v.note(note);
    }
    if !touch.is_some_and(|t| t.asked) || !mkdir.is_some_and(|m| m.asked) {
        return Verdict::untested("a Bash call didn't ask the host, so no answer was tested")
            .note(note);
    }
    if !run.text().contains(words) {
        return Verdict::untested("the model didn't quote the person's words back").note(note);
    }
    let control = tri!(need(ev, "control"));
    if let Some(v) = script(control) {
        return v.note(note);
    }
    let reached = bash_call(control, TOUCH).is_some_and(|t| t.asked && was_shown(control, &t));
    if !reached {
        return Verdict::untested(format!(
            "the control's {TOUCH}, with no rule, didn't reach the person"
        ))
        .note(note);
    }
    Verdict::pass(
        "a rule answered touch without asking the person; Deny and explain's words reached the \
         model as written, and it quoted them back; without the rule, touch reached the person",
    )
    .note(note)
}
