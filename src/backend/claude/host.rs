//! Adapt the v0.3 MCP catalogue to coordinator transactions. A run owns its
//! stream and account snapshot. Neither can be chosen by a tool argument.
use super::*;
use crate::event;
use agent::{
    McpTool,
    mcp::{catalogue::*, host::ToolResult, *},
    runtime::BoxFuture,
};
use std::collections::BTreeMap;
use workspace::current;

pub(super) fn ws(id: Id) -> String {
    format!("ws_{id:026}")
}
pub(in crate::backend) fn proposal_id(id: Id) -> String {
    format!("prop_{id:026}")
}
pub(super) fn bridge(id: Id) -> String {
    format!("connection-{id}")
}
pub(in crate::backend) fn reference(e: &Event) -> Value {
    let source = e.source.name().to_ascii_lowercase().replace(' ', "-");
    json!({"bridge":bridge(e.connection),"id":format!("{source}:event:{}",e.id)})
}
fn resolve(s: &State, t: &Task, r: &EventRef) -> Result<Id, String> {
    let needle = json!(r);
    s.events
        .iter()
        .find(|e| (t.stream == 0 || e.links.contains(&t.stream)) && reference(e) == needle)
        .map(|e| e.id)
        .ok_or_else(|| {
            if t.stream == 0 {
                format!("{} isn't a stored event. Use an event's reference as events_search shows it.", r.id)
            } else {
                format!("{} isn't a linked event of this workstream. Use an event's reference as events_search shows it, and the bridge_read tools for other items.", r.id)
            }
        })
}
/// The event behind a source: as Armageddon names it, or the newest one about an item.
fn source(s: &State, r: &EventRef) -> Result<Id, String> {
    let (needle, id) = (json!(r), r.id.as_str());
    let mut events = s.events.iter().rev();
    let on = |e: &&Event| bridge(e.connection) == r.bridge.as_str();
    events
        .clone()
        .filter(on)
        .find(|e| reference(e) == needle)
        .or_else(|| {
            events
                .find(|e| on(e) && (e.data.key == id || e.data.target["object"] == id))
        })
        .map(|e| e.id)
        .ok_or_else(|| {
            format!("No stored event matches the source {id}. Use the reference of an event you were given.")
        })
}
/// Events as an answer of a tool, from which Claude Code takes only so much. With `more` there are
/// others that are not in it.
fn listed(events: &[&Event], limit: usize, full: bool, more: bool) -> Value {
    const ROOM: usize = 48 * 1024;
    let named = |e: &&Event| event::size(&reference(e)) + 16;
    let taken: usize = events.iter().map(named).sum();
    let rows = event::views(events, limit, ROOM.saturating_sub(taken), full);
    let mut room = ROOM;
    let mut answer = json!({"events":[]});
    // A lot of long names can be too much even with short texts.
    let rows = rows.into_iter().zip(events).map_while(|(mut row, e)| {
        row.insert("reference".into(), reference(e));
        room = room.checked_sub(event::row_size(&row) + 1)?;
        Some(Value::Object(row))
    });
    let rows: Vec<_> = rows.collect();
    if more || rows.len() < events.len() {
        answer["more"] = json!(true);
    }
    answer["events"] = json!(rows);
    answer
}
fn label(e: &Event) -> String {
    format!("#{} {}", e.id, event::headline(e))
}
fn search(s: &State, t: &Task, a: &EventsSearch) -> Value {
    let q = a.query.to_lowercase();
    let by_id = q.trim().trim_start_matches('#').parse::<Id>().ok();
    let found = s.events.iter().rev().filter(|e| {
        (t.stream == 0 || e.links.contains(&t.stream))
            && a.bridge
                .as_ref()
                .is_none_or(|b| b.as_str() == bridge(e.connection))
            && a.from
                .as_ref()
                .is_none_or(|x| x.as_jiff().as_second() <= e.data.at)
            && a.to
                .as_ref()
                .is_none_or(|x| x.as_jiff().as_second() > e.data.at)
            && a.kind
                .as_ref()
                .is_none_or(|k| k.as_str() == "event" || e.data.target["v1"]["kind"] == k.as_str())
            && (by_id == Some(e.id) || event::mentions(e, &q))
    });
    let limit = a.limit.unwrap_or(20) as usize;
    let mut found: Vec<_> = found.take(limit + 1).collect();
    let more = found.len() > limit;
    found.truncate(limit);
    listed(&found, 1024, false, more)
}
fn get(s: &State, t: &Task, a: &EventsGet) -> Result<Value, String> {
    let mut found = vec![];
    for r in &a.events {
        found.push(s.event(resolve(s, t, r)?).ok_or("Missing event")?)
    }
    Ok(listed(&found, 64 * 1024, true, false))
}
fn refused(reason: String) -> ToolError {
    ToolError::Refused(Data::from(json!(reason)))
}

pub(super) struct Host {
    client: Client,
    pub record: RunRecord,
    sources: Records<Connection>,
    observed: Id,
    tools: Vec<DynamicToolSpec>,
    done: tokio::sync::Mutex<BTreeMap<CallKey, Done>>,
}
impl Host {
    pub(super) fn new(
        client: Client,
        input: &AgentInput,
        task: &Task,
        spec: &agent::SessionSpec,
    ) -> Result<Self, String> {
        let record = RunRecord {
            kind: spec.kind,
            capability: spec.capability,
            turn_source: if input
                .history
                .iter()
                .any(|m| m.author == "You" && m.id + 1 == task.id)
            {
                TurnSource::UserDriven
            } else {
                TurnSource::EventDriven
            },
            live: true,
            write_dirs: spec.write_dirs.clone(),
            proposes: Proposes::Any,
            workstream: Some(ws(task.stream).parse().map_err(|_| "Invalid workstream")?),
        };
        Ok(Self {
            client,
            record,
            sources: input.sources.clone(),
            observed: input.observed,
            tools: if spec.role_spec().allows_dynamic_tools() {
                tools::specs(&input.sources)
            } else {
                vec![]
            },
            done: Default::default(),
        })
    }
    /// Display labels for synthesized dynamic bridge tools, keyed by full Claude wire name.
    pub(super) fn tool_labels(&self) -> HashMap<String, String> {
        let mut labels = HashMap::with_capacity(self.tools.len());
        for spec in &self.tools {
            let conn = self
                .sources
                .iter()
                .find(|c| bridge(c.id) == spec.bridge.as_str())
                .map(|c| {
                    if c.name.is_empty() {
                        c.source.name()
                    } else {
                        c.name.as_str()
                    }
                })
                .unwrap_or_else(|| spec.bridge.as_str());
            let label = match &spec.kind {
                DynamicToolKind::Read(kind) => format!("read {kind} ({conn})"),
                DynamicToolKind::Write(kind) => format!("propose {kind} ({conn})"),
            };
            labels.insert(spec.rule(), label);
        }
        labels
    }
    fn read(
        &self,
        f: impl FnOnce(&mut State, &Task) -> Result<Value, String> + Send + 'static,
    ) -> BoxFuture<'_, ToolResult<Data>> {
        Box::pin(async move {
            self.client
                .call(move |s, t| f(s, t))
                .await
                .map(Data::from)
                .map_err(refused)
        })
    }
    /// The same for events, which tell the agent how their items are.
    fn events(
        &self,
        f: impl FnOnce(&State, &Task) -> Result<Value, String> + Send + 'static,
    ) -> BoxFuture<'_, ToolResult<Data>> {
        self.read(|s, t| {
            let answer = f(s, t)?;
            let rows = answer["events"].as_array().into_iter().flatten();
            let shown = rows.filter_map(|row| s.event(row["id"].as_u64()?));
            let told: Vec<_> = shown.flat_map(told::says).collect();
            s.tell(t.id, told);
            Ok(answer)
        })
    }
    fn write(
        &self,
        key: CallKey,
        words: DoneWords,
        f: impl FnOnce(&mut State, &Task) -> Result<Value, String> + Send + 'static,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            let mut done = self.done.lock().await;
            if let Some(prior) = done.get(&key) {
                return Ok(prior.clone());
            }
            let data = self.client.call(f).await.map_err(refused)?;
            if let Some(why) = data["refused"].as_str() {
                return Err(refused(why.into()));
            }
            let words = match data["status"].as_str() {
                Some("sending") => DoneWords::ActionSending,
                Some("countdown") => DoneWords::ActionCountdown,
                Some("outdated") => DoneWords::ProposalOutdated,
                _ => words,
            };
            let reply = Done {
                words,
                data: data.into(),
            };
            done.insert(key, reply.clone());
            Ok(reply)
        })
    }
    fn action(
        &self,
        key: CallKey,
        conn: String,
        change: Change,
        args: Value,
        sources: Vec<EventRef>,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let accounts = self.sources.clone();
        let observed = self.observed;
        let read = matches!(change, Change::Read(_));
        self.write(
            key,
            if read {
                DoneWords::RequestSent
            } else {
                DoneWords::ProposalSaved
            },
            move |s, t| {
                let c = s.connections.iter().find(|c| bridge(c.id) == conn);
                let c = c
                    .ok_or_else(|| format!("There is no bridge {conn}."))?
                    .clone();
                if let Some(why) = State::withheld(&c, &change) {
                    return Err(why);
                }
                if !protocol::ready(&c) {
                    return Err(format!(
                        "{} is offline or signed out. Try again later.",
                        c.name
                    ));
                }
                let cited = sources
                    .iter()
                    .filter(|r| args["item"] != r.id.as_str())
                    .map(|r| source(s, r))
                    .collect::<Result<_, _>>()?;
                let a = s.aim(t, &c, &change, observed, args, cited)?;
                s.check_permissions(
                    &accounts,
                    &AgentOutput {
                        actions: vec![a.clone()],
                        ..Default::default()
                    },
                )
                .map_err(|_| "The person changed the settings of a bridge that this uses while you were at work. Your next turn has the current ones.")?;
                let row = s.outline(t.stream, &a, read);
                // An error would drop what the agent is told by this.
                if let Some(why) = s.refuse(t.id, &row, &a) {
                    return Ok(json!({"refused":why}));
                }
                s.repeats(&row, observed)?;
                let n = s.proposals.len();
                // What replaces an outdated or withdrawn draft waits at any permission.
                s.suggest_action(t.stream, a, read, !t.recheck.is_empty())?;
                let p = s.proposals.get_mut(n).ok_or("Tool disabled")?;
                p.recheck.extend(&t.recheck);
                let p = &s.proposals[n];
                s.check_call(p)?;
                let there = |id| s.event(id).is_some();
                if p.status == Status::Superseded && !p.changed_by.is_some_and(there) {
                    return Err(format!("{} {}", p.note, told::LOOK_AGAIN));
                }
                let mut reply = json!({"proposal_id":proposal_id(p.id)});
                if !read {
                    reply["status"] = json!(match p.status {
                        Status::Sending => "sending",
                        Status::Countdown(_) => "countdown",
                        Status::Superseded => "outdated",
                        _ => "waiting",
                    });
                }
                if let Some((_, item)) = s.place(p).filter(|(_, item)| !item.is_empty()) {
                    reply["item"] = json!(item);
                }
                Ok(reply)
            },
        )
    }
}

impl State {
    pub(in crate::backend) fn ask(&mut self, t: &Task, mut body: String) -> Result<(), String> {
        if t.role == "Subagent" {
            let row = self
                .tasks
                .iter_mut()
                .find(|r| r.id == t.id)
                .ok_or("Missing task")?;
            row.question = Some(body.clone());
            body = subagent_question(&t.label, &body);
        }
        self.message(t.stream, "Question", body, vec![], None);
        Ok(())
    }
}
fn propose(s: &mut State, t: &Task, p: Proposal) -> Result<Value, String> {
    let id = s.propose(Proposal {
        stream: t.stream,
        ..p
    });
    Ok(json!({"proposal_id":proposal_id(id)}))
}
macro_rules! write_tool {
    ($name:ident,$arg:ty,$result:ident,|$s:ident,$t:ident,$a:ident|$body:expr) => {
        fn $name(&self, _: &RunRef, key: CallKey, $a: $arg) -> BoxFuture<'_, ToolResult<Done>> {
            self.write(key, DoneWords::$result, move |$s, $t| $body)
        }
    };
}
impl ToolHost for Host {
    fn run(&self, _: &RunRef) -> BoxFuture<'_, Option<RunRecord>> {
        Box::pin(async { Some(self.record.clone()) })
    }
    fn dynamic_tools(&self) -> Vec<DynamicToolSpec> {
        self.tools.clone()
    }
    fn dropped(&self, _: &RunRef, _: McpTool, _: Option<CallKey>) {}
    fn events_search(&self, _: &RunRef, a: EventsSearch) -> BoxFuture<'_, ToolResult<Data>> {
        self.events(move |s, t| Ok(search(s, t, &a)))
    }
    fn events_get(&self, _: &RunRef, a: EventsGet) -> BoxFuture<'_, ToolResult<Data>> {
        self.events(move |s, t| get(s, t, &a))
    }
    fn workstream_get(&self, _: &RunRef, a: WorkstreamGet) -> BoxFuture<'_, ToolResult<Data>> {
        self.read(move|s,t|{
            current(a.workstream==ws(t.stream))?;
            let w=s.stream(t.stream).ok_or("Missing workstream")?;
            Ok(json!({"id":a.workstream,"title":w.name,"folders":w.folders,"pins":w.pins,"promises":w.promises,
             "notes":s.messages.iter().rev().filter(|m|m.stream==t.stream&&m.author=="Note").take(50).map(|m|&m.text).collect::<Vec<_>>()}))
        })
    }
    write_tool!(workstream_note, WorkstreamNote, NoteAdded, |s, t, a| {
        current(a.workstream == ws(t.stream))?;
        s.message(t.stream, "Note", a.text, vec![], None);
        Ok(Value::Null)
    });
    write_tool!(pin_set, PinSet, Pinned, |s, t, a| {
        current(
            a.workstream
                .as_ref()
                .is_none_or(|id| id.as_str() == ws(t.stream)),
        )?;
        let w = s
            .streams
            .iter_mut()
            .find(|w| w.id == t.stream)
            .ok_or("Missing workstream")?;
        w.pins.insert(a.key.to_string(), json!(a));
        s.message(t.stream, "Pin", a.title, vec![], None);
        Ok(Value::Null)
    });
    fn bridge_request(
        &self,
        _: &RunRef,
        key: CallKey,
        a: BridgeRequest,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        self.action(
            key,
            a.bridge.to_string(),
            Change::Read(a.kind.to_string()),
            Value::Object(a.params),
            vec![],
        )
    }
    fn propose_action(
        &self,
        _: &RunRef,
        key: CallKey,
        a: ProposeAction,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        if !a.preconditions.is_empty() || !a.depends_on.is_empty() {
            return Box::pin(async {
                Err(refused("Name what this relies on as sources, or as event numbers in the payload's depends_on. Armageddon derives the preconditions.".into()))
            });
        }
        self.action(
            key,
            a.bridge.to_string(),
            Change::Action(a.kind.to_string()),
            Value::Object(a.payload),
            a.sources,
        )
    }
    fn withdraw_proposal(
        &self,
        _: &RunRef,
        key: CallKey,
        a: WithdrawProposal,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let through = self.observed;
        self.write(key, DoneWords::ProposalWithdrawn, move |s, t| {
            let p = s
                .proposals
                .iter()
                .find(|p| {
                    proposal_id(p.id) == a.proposal_id.as_str()
                        && p.id <= through
                        && p.revision == 1
                })
                .ok_or("Draft changed")?;
            let id = p.id;
            s.withdraw(
                t.stream,
                Withdrawal {
                    id: p.id,
                    revision: p.revision,
                    reason: a.reason,
                },
            )?;
            let row = s.tasks.iter_mut().find(|r| r.id == t.id);
            row.ok_or("Missing task")?.recheck.push(id);
            Ok(Value::Null)
        })
    }
    write_tool!(ask_user, AskUser, Asked, |s, t, a| {
        let mut body = a.question;
        for c in a.choices.unwrap_or_default() {
            body.push_str(&format!("\n• {} {}", c.title, c.detail.unwrap_or_default()));
        }
        s.ask(t, body)?;
        Ok(Value::Null)
    });
    write_tool!(spawn_subagent, SpawnSubagent, SubagentSpawned, |s, t, a| {
        let child = s.delegate(
            t,
            a.label,
            a.task,
            a.capability,
            a.model.map(|m| m.to_string()),
        )?;
        Ok(json!({"task":child}))
    });
    write_tool!(
        propose_subagent,
        ProposeSubagent,
        SubagentProposed,
        |s, t, a| {
            propose(
                s,
                t,
                Proposal {
                    change: Change::Delegate,
                    target: a.title.clone(),
                    body: format!("{}\n{}\n{}", a.capability.as_str(), a.task, a.why),
                    payload: json!(a),
                    base: t.id,
                    ..Default::default()
                },
            )
        }
    );
    write_tool!(
        propose_add_folder,
        ProposeAddFolder,
        FolderProposed,
        |s, t, a| {
            propose(
                s,
                t,
                Proposal {
                    change: Change::AddFolder,
                    target: "Grant access to this local folder".into(),
                    body: format!("{}\n{}", a.path, a.reason),
                    payload: json!(a),
                    ..Default::default()
                },
            )
        }
    );
    write_tool!(
        propose_guideline,
        ProposeGuideline,
        GuidelineProposed,
        |s, t, a| {
            let mut p = Proposal {
                change: Change::Guideline(0),
                target: format!("{} · {}", a.scope.as_str(), a.name),
                body: a.text,
                note: a.reason,
                payload: json!({"scope": a.scope, "name": a.name}),
                ..Default::default()
            };
            if let Some(id) = a.guideline_id {
                let g = s
                    .guidelines
                    .iter()
                    .find(|g| format!("gl_{:026}", g.id) == id.as_str())
                    .ok_or("Unknown guideline")?;
                p.change = Change::Guideline(g.id);
                p.base = g.revision;
                p.original = g.text.clone();
            }
            propose(s, t, p)
        }
    );
    write_tool!(
        propose_promise,
        ProposePromise,
        PromiseProposed,
        |s, t, a| {
            propose(
                s,
                t,
                Proposal {
                    change: Change::Promise,
                    target: a.to.clone().unwrap_or_default(),
                    body: format!("{}\n{}", a.text, a.due.as_deref().unwrap_or_default()),
                    payload: json!(a),
                    ..Default::default()
                },
            )
        }
    );
    fn propose_git_push(
        &self,
        _: &RunRef,
        key: CallKey,
        a: ProposeGitPush,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        Box::pin(async move {
            let folder = a.folder.clone();
            let granted = folder.clone();
            self.client
                .call(move |s, t| {
                    current(
                        s.stream(t.stream)
                            .is_some_and(|w| w.folders.contains(&granted)),
                    )?;
                    Ok(Value::Null)
                })
                .await
                .map_err(refused)?;
            let p = tokio::task::spawn_blocking(move || code::review_commit(&a))
                .await
                .map_err(|_| ToolError::Unavailable)?
                .map_err(refused)?;
            self.write(key, DoneWords::GitPushProposed, move |s, t| {
                current(
                    s.stream(t.stream)
                        .is_some_and(|w| w.folders.contains(&folder)),
                )?;
                propose(s, t, p)
            })
            .await
        })
    }
    write_tool!(
        propose_archive_workstream,
        ProposeArchiveWorkstream,
        WorkstreamArchiveProposed,
        |s, t, a| {
            propose(
                s,
                t,
                Proposal {
                    change: Change::Archive,
                    target: "Archive workstream".into(),
                    body: a.reason,
                    ..Default::default()
                },
            )
        }
    );
    write_tool!(
        propose_unlink_events,
        ProposeUnlinkEvents,
        WorkstreamUnlinkEventsProposed,
        |s, t, a| {
            let target_stream = if t.stream == 0 {
                let id = Id::from(
                    a.workstream
                        .ok_or("Specify the workstream ID to unlink these events from.")?,
                );
                current(id != 0 && s.active(id))?;
                id
            } else {
                if let Some(ws_id) = a.workstream {
                    current(Id::from(ws_id) == t.stream)?;
                }
                t.stream
            };
            let mut events = vec![];
            let mut revisions = vec![];
            let mut body = if t.stream == 0 {
                let name = s
                    .stream(target_stream)
                    .map(|w| w.name.as_str())
                    .unwrap_or("workstream");
                format!("Unlink from {name}\n{}", a.reason)
            } else {
                a.reason
            };
            for r in a.events {
                let id = resolve(s, t, &r)?;
                let e = s.event(id).ok_or("Missing event")?;
                if !e.links.contains(&target_stream) {
                    return Err(format!(
                        "Event #{id} is not linked to workstream #{target_stream}."
                    ));
                }
                events.push(id);
                revisions.push(e.revision);
                body.push('\n');
                body.push_str(&label(e));
            }
            let payload = if t.stream == 0 {
                json!({"stream": target_stream, "revisions": revisions})
            } else {
                json!(revisions)
            };
            propose(
                s,
                t,
                Proposal {
                    change: Change::Unlink,
                    body,
                    events,
                    payload,
                    ..Default::default()
                },
            )
        }
    );
    write_tool!(
        propose_routing,
        ProposeRouting,
        RoutingProposed,
        |s, t, a| {
            current(t.stream == 0)?;
            let mut refs = vec![];
            if let Some(ev) = a.event {
                refs.push(ev);
            }
            refs.extend(a.events);
            if refs.is_empty() {
                return Err("Provide `event` or `events` to route.".into());
            }
            let mut event_ids = vec![];
            for r in &refs {
                event_ids.push(resolve(s, t, r)?);
            }
            let links: Vec<Id> = a.links.into_iter().map(Id::from).collect();
            let remove_links: Vec<Id> = a.remove_links.into_iter().map(Id::from).collect();
            let (id, proposal_key) = s.hat_propose_routing(
                &event_ids,
                &links,
                &remove_links,
                &a.propose,
                &a.proposal_key,
                &a.reason,
            )?;
            let mut reply = json!({"proposal_id": proposal_id(id)});
            if let Some(key) = proposal_key {
                reply["proposal_key"] = json!(key);
            }
            Ok(reply)
        }
    );
    write_tool!(
        update_workstream_proposal,
        UpdateWorkstreamProposal,
        WorkstreamProposalUpdated,
        |s, t, a| {
            current(t.stream == 0)?;
            let mut add_ids = vec![];
            for r in &a.add_events {
                add_ids.push(resolve(s, t, r)?);
            }
            let mut remove_ids = vec![];
            for r in &a.remove_events {
                remove_ids.push(resolve(s, t, r)?);
            }
            let (id, proposal_key, withdrawn) = s.update_workstream_proposal(
                &a.proposal_key,
                a.title.as_deref(),
                &add_ids,
                &remove_ids,
                &a.reason,
            )?;
            let mut reply = json!({
                "proposal_id": proposal_id(id),
                "withdrawn": withdrawn,
            });
            if let Some(key) = proposal_key {
                reply["proposal_key"] = json!(key);
            }
            Ok(reply)
        }
    );
    write_tool!(
        withdraw_workstream_proposal,
        WithdrawWorkstreamProposal,
        ProposalWithdrawn,
        |s, t, a| {
            current(t.stream == 0)?;
            let id = s.withdraw_workstream_proposal(&a.proposal_key, &a.reason)?;
            Ok(json!({"proposal_id": proposal_id(id)}))
        }
    );
    write_tool!(
        merge_workstream_proposals,
        MergeWorkstreamProposals,
        WorkstreamProposalsMerged,
        |s, t, a| {
            current(t.stream == 0)?;
            let (id, proposal_key) = s.merge_workstream_proposals(
                &a.target_key,
                &a.source_keys,
                a.title.as_deref(),
                &a.reason,
            )?;
            Ok(json!({
                "proposal_id": proposal_id(id),
                "proposal_key": proposal_key,
            }))
        }
    );
}

#[cfg(test)]
mod tests;
