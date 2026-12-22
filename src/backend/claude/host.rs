//! Adapt the v0.3 MCP catalogue to coordinator transactions. A run owns its
//! stream and account snapshot. Neither can be chosen by a tool argument.
use super::*;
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
pub(super) fn proposal_id(id: Id) -> String {
    format!("prop_{id:026}")
}
fn bridge(id: Id) -> String {
    format!("connection-{id}")
}
pub(super) fn reference(e: &Event) -> Value {
    json!({"bridge":bridge(e.connection),"id":format!("{}:event:{}",e.source.name().to_ascii_lowercase(),e.id)})
}
fn resolve(s: &State, t: &Task, r: &EventRef) -> Result<Id, String> {
    let needle = json!(r);
    s.events
        .iter()
        .find(|e| e.links.contains(&t.stream) && reference(e) == needle)
        .map(|e| e.id)
        .ok_or("Event not linked to this workstream".into())
}
fn view(e: &Event) -> Value {
    json!({"reference":reference(e),"event":e.id,"title":e.data.title,"body":e.data.body,"scope":e.data.scope,"at":e.data.at,"url":e.data.url})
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
        let mut tools = vec![];
        let mut names = std::collections::BTreeSet::new();
        for e in &input.events {
            let b = bridge(e.connection);
            for key in input.capabilities.get(&e.id).into_iter().flatten() {
                let (prefix, kind, field) = if let Some(k) = key.strip_prefix("read:") {
                    let Ok(k) = k.parse() else { continue };
                    ("read", DynamicToolKind::Read(k), "params")
                } else {
                    let Ok(k) = key.parse() else { continue };
                    ("propose", DynamicToolKind::Write(k), "payload")
                };
                let name = format!(
                    "bridge_{prefix}__{b}__{}",
                    key.trim_start_matches("read:").replace('.', "_")
                );
                if name.len() > 64 || !names.insert(name.clone()) {
                    continue;
                }
                let why = if prefix == "read" { "why" } else { "why_now" };
                let schema = json!({"type":"object","required":[field,why],"properties":{
                    (field):{"type":"object","required":["event","body"],"properties":{"event":{"type":"integer"},"body":{"type":"string"},"depends_on":{"type":"array","items":{"type":"integer"}}}},
                    (why):{"type":"string"}}});
                tools.push(DynamicToolSpec{mcp_name:name,bridge:b.parse().map_err(|_|"Invalid connection")?,kind,
                    description:format!("{key} on {}. Use a linked numeric event ID. Body contains the exact text or search query. External writes require review.",e.source.name()),input_schema:schema,sensitive:true});
            }
        }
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
            tools,
            done: Default::default(),
        })
    }
    fn read(
        &self,
        f: impl FnOnce(&State, &Task) -> Result<Value, String> + Send + 'static,
    ) -> BoxFuture<'_, ToolResult<Data>> {
        Box::pin(async move {
            self.client
                .call(move |s, t| f(s, t))
                .await
                .map(Data::from)
                .map_err(refused)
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
        kind: String,
        args: Value,
        read: bool,
        sources: Vec<EventRef>,
    ) -> BoxFuture<'_, ToolResult<Done>> {
        let accounts = self.sources.clone();
        let observed = self.observed;
        self.write(
            key,
            if read {
                DoneWords::RequestSent
            } else {
                DoneWords::ProposalSaved
            },
            move |s, t| {
                let event = args["event"].as_u64().ok_or("Use a numeric event ID")?;
                let e = s.event(event).ok_or("Missing event")?;
                current(bridge(e.connection) == conn && e.links.contains(&t.stream))?;
                let mut depends_on: Vec<Id> = if let Some(ids) = args.get("depends_on") {
                    serde_json::from_value(ids.clone()).map_err(|_| "Invalid evidence")?
                } else {
                    vec![]
                };
                for r in sources {
                    let id = resolve(s, t, &r)?;
                    if id != event && !depends_on.contains(&id) {
                        depends_on.push(id)
                    }
                }
                current(
                    depends_on.len() <= 25
                        && depends_on.iter().all(|id| {
                            *id != event
                                && s.event(*id).is_some_and(|e| e.links.contains(&t.stream))
                        }),
                )?;
                let body = args["body"].as_str().unwrap_or_default();
                current(body.len() <= 16384)?;
                let a = Action {
                    event,
                    kind,
                    body: body.into(),
                    observed: Some(observed),
                    depends_on,
                };
                s.check_permissions(
                    &accounts,
                    &AgentOutput {
                        actions: vec![a.clone()],
                        ..Default::default()
                    },
                )?;
                let n = s.proposals.len();
                s.suggest_action(t.stream, a, read, true)?;
                let p = s.proposals.get_mut(n).ok_or("Tool disabled")?;
                p.recheck.clone_from(&t.recheck);
                if read {
                    p.requester = Some(t.id);
                }
                Ok(json!({"proposal_id":proposal_id(p.id)}))
            },
        )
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
        self.read(move |s, t| {
            let q = a.query.to_lowercase();
            Ok(json!(
                s.events
                    .iter()
                    .rev()
                    .filter(|e| e.links.contains(&t.stream)
                        && a.bridge
                            .as_ref()
                            .is_none_or(|b| b.as_str() == bridge(e.connection))
                        && a.from
                            .as_ref()
                            .is_none_or(|x| x.as_jiff().as_second() <= e.data.at)
                        && a.to
                            .as_ref()
                            .is_none_or(|x| x.as_jiff().as_second() > e.data.at)
                        && a.kind.as_ref().is_none_or(|k| k.as_str() == "event")
                        && (e.data.title.to_lowercase().contains(&q)
                            || e.data.body.to_lowercase().contains(&q)))
                    .take(a.limit.unwrap_or(20) as usize)
                    .map(view)
                    .collect::<Vec<_>>()
            ))
        })
    }
    fn events_get(&self, _: &RunRef, a: EventsGet) -> BoxFuture<'_, ToolResult<Data>> {
        self.read(move |s, t| {
            let mut rows = vec![];
            for r in a.events {
                rows.push(view(s.event(resolve(s, t, &r)?).ok_or("Missing event")?))
            }
            Ok(json!(rows))
        })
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
            a.kind.to_string(),
            Value::Object(a.params),
            true,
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
                Err(refused("Supply evidence as sources. Armageddon derives preconditions from linked events.".into()))
            });
        }
        self.action(
            key,
            a.bridge.to_string(),
            a.kind.to_string(),
            Value::Object(a.payload),
            false,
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
            s.withdraw(
                t.stream,
                Withdrawal {
                    id: p.id,
                    revision: p.revision,
                    reason: a.reason,
                },
            )?;
            Ok(Value::Null)
        })
    }
    write_tool!(ask_user, AskUser, Asked, |s, t, a| {
        let mut body = a.question;
        for c in a.choices.unwrap_or_default() {
            body.push_str(&format!("\n• {} {}", c.title, c.detail.unwrap_or_default()));
        }
        if t.role == "Subagent" {
            let row = s
                .tasks
                .iter_mut()
                .find(|r| r.id == t.id)
                .ok_or("Missing task")?;
            row.question = Some(body.clone());
            body = format!("{} asks\n{body}\nReply from the Agents view.", t.label);
        }
        s.message(t.stream, "Question", body, vec![], None);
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
                payload: json!(a.scope),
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
            let mut events = vec![];
            let mut revisions = vec![];
            let mut body = a.reason;
            for r in a.events {
                let id = resolve(s, t, &r)?;
                let e = s.event(id).ok_or("Missing event")?;
                events.push(id);
                revisions.push(e.revision);
                body.push_str(&format!("\n#{id} {}", e.data.title));
            }
            propose(
                s,
                t,
                Proposal {
                    change: Change::Unlink,
                    body,
                    events,
                    payload: json!(revisions),
                    ..Default::default()
                },
            )
        }
    );
}
