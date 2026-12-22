//! The session task still owns the record during a terminal run. The app
//! owns the process. Neither the endpoint going away nor a missed deadline
//! transfers ownership back to the host.

use super::*;
use crate::host::launch::Launch;
use crate::host::tools::Serving;
use crate::spec::LiveSettings;
use armageddon_proto::local_api::agents::live::LiveHandover;
use armageddon_proto::local_api::ids::LiveId;

struct Terminal {
    launch: Launch,
    settings: LiveSettings,
    model: String,
    served: HostRun,
    serving: Option<Serving>,
    asks: mpsc::UnboundedReceiver<RunAsk>,
    child: Option<live::Child>,
}

impl Terminal {
    /// Check even when a slow store write used up the launch deadline.
    async fn ready(&mut self) -> bool {
        tokio::select! {
            biased;
            _ = &mut self.launch.ended => false,
            () = std::future::ready(()) => self.launch.parent.as_ref().is_some_and(|p|p.available()),
        }
    }

    fn register(&mut self, shared: &Shared, pid: u32, app_pid: u32) -> Result<(), HostError> {
        if self.child.is_some() {
            return Err(HostError::Conflict("a live process is already registered"));
        }
        if self.serving.is_none() {
            return Err(HostError::Gone);
        }
        let parent = self.launch.parent.as_ref().ok_or(HostError::Gone)?;
        self.child = Some(live::Child::register(shared, parent, pid, app_pid)?);
        Ok(())
    }
}

impl Task {
    async fn terminal(&self, rec: &SessionRecord) -> Result<(Terminal, LiveHandover), HostError> {
        // Reuse the store's ULID source. Live ids and run ids are never
        // derived from a reusable conversation id.
        let new = self.shared.parts.store.new_id()?;
        let ulid = new.as_str().strip_prefix("ses_").ok_or(HostError::Gone)?;
        let live = LiveId::try_from(format!("live_{ulid}")).map_err(|_| HostError::Gone)?;
        let run = RunRef(format!("{}/{}", rec.id, RunId::random().as_str()));
        let live_cfg = self
            .shared
            .parts
            .store
            .live_session_config(rec.id.clone())
            .await
            .ok()
            .flatten();
        let mut live_rec = rec.clone();
        let cfg_model = if let Some(c) = live_cfg {
            live_rec.setup.write_dirs = c.write_dirs;
            live_rec.setup.deny_read = c.deny_read;
            live_rec.setup.sandbox_dir = c.sandbox_dir;
            live_rec.setup.tool_policy = c.tool_policy;
            live_rec.setup.active_mcps = c.active_mcps;
            c.model
        } else {
            None
        };
        let served = Self::host_run(&live_rec, run.clone());
        let (tx, asks) = mpsc::unbounded_channel();
        let serving = self.shared.tools.serve(served.clone(), tx);
        let launch = self
            .launch_for(&live_rec, run, true)
            .await
            .map_err(|_| HostError::Gone)?;
        let write_dirs = launch.write_dirs.clone();
        let deny_read = launch.deny_read.clone();
        let sandbox_dir = live_rec.setup.sandbox_dir.clone();
        let model = cfg_model
            .or_else(|| self.shared.snapshot(live_rec.setup.kind).map(|(m, _)| m))
            .or_else(|| live_rec.setup.model.clone());
        let spec = SessionSpec {
            disabled: vec![],
            ask_reads: false,
            kind: live_rec.setup.kind,
            capability: live_rec.setup.capability,
            id: live_rec.claude.clone(),
            cwd: live_rec.setup.cwd.clone(),
            model,
            prompt: live_rec.setup.prompt.clone(),
            budget: None,
            mcp_config: launch.mcp_config.clone(),
            hook: launch.hook.clone(),
            write_dirs,
            deny_read,
            sandbox_dir: sandbox_dir.clone(),
            tool_policy: launch.tool_policy.clone(),
            active_mcps: launch.active_mcps.clone(),
        };
        let command = self
            .shared
            .parts
            .runtime
            .live_launch(&spec)
            .map_err(|_| HostError::Gone)?;
        let (handover, settings) =
            live::prepare(command, live, &rec.claude, sandbox_dir.as_deref())?;
        let mut terminal = Terminal {
            launch,
            settings,
            model: spec.model().to_owned(),
            served,
            serving: Some(serving),
            asks,
            child: None,
        };
        if !terminal.ready().await {
            return Err(HostError::Gone);
        }
        Ok((terminal, handover))
    }

    /// Called at rest or after the old driver's exit and transcript drain.
    pub(super) async fn open_terminal(
        &mut self,
        rec: SessionRecord,
        open: live::Open,
        park: bool,
    ) -> After {
        if !park
            && (!rec.claude_started
                || rec.running_since.is_some()
                || matches!(
                    rec.state,
                    SessionState::Queued { .. }
                        | SessionState::Working { .. }
                        | SessionState::Live { .. }
                ))
        {
            open.refuse(HostError::Conflict("no parked conversation available"));
            return After::Rest(rec);
        }
        let prepared = if open.cancelled() {
            Err(HostError::Gone)
        } else {
            tokio::time::timeout_at(open.until, self.terminal(&rec))
                .await
                .unwrap_or(Err(HostError::Gone))
        };
        let (mut terminal, handover) = match prepared {
            Ok(pair) if !open.cancelled() => pair,
            other => {
                open.refuse(other.err().unwrap_or(HostError::Gone));
                if !park {
                    return After::Rest(rec);
                }
                return self
                    .fail_run(rec, couldnt_start("could not open the terminal"), true)
                    .await;
            }
        };
        let id = handover.live.clone();
        let mut next = rec.clone();
        next.state = SessionState::Live {
            since: self.now(),
            live: id.clone(),
        };
        next.model.clone_from(&terminal.model);
        next.ended_at = None;
        next.running_since = None;
        if next.question.take().is_some() {
            // An already full queue takes priority over this notice. The
            // withdrawal itself is recorded in the transcript either way.
            let notice = Turn::of(QUESTION_WITHDRAWN, TurnKind::Withdrawn);
            if next.holds(&notice) {
                hold(&mut next, notice);
            }
        }
        if park {
            // End and withdraw all the old driver's prompts atomically.
            if let Err(e) = self.end_run(&next, RunOutcome::Parked).await {
                open.refuse(e.into());
                return After::Lost;
            }
        }
        let store = self.shared.parts.store.clone();
        if let Err(e) = store
            .start_run(self.id.clone(), terminal.served.run.clone(), self.now())
            .await
        {
            open.refuse(e.into());
            if park {
                return self.return_to_host(next, None, false).await;
            }
            return After::Rest(rec);
        }
        if !park {
            if open.cancelled() {
                open.refuse(HostError::Gone);
                return self.cancel_terminal(rec).await;
            }
            match store.save(next.clone(), self.now()).await {
                Ok(changes) => {
                    if let Err(e) = self.ended_asks(&changes.removed).await {
                        tracing::warn!(error = %e, "could not record a withdrawn ask");
                    }
                }
                Err(e) => {
                    open.refuse(e.into());
                    return self.cancel_terminal(rec).await;
                }
            }
        }
        if !terminal.ready().await || *self.shared.closing.borrow() {
            open.refuse(HostError::Gone);
        } else if open.deliver(handover).await {
            terminal.settings.accepted();
            return self.terminal_loop(next, id, terminal).await;
        }
        // Nobody took the offer, hence no app process can be using it.
        drop(terminal);
        self.return_to_host(next, None, true).await
    }

    // The live run was registered, but the session never moved to Live.
    // No transition is required (e.g. Done -> Done would be illegal).
    async fn cancel_terminal(&mut self, rec: SessionRecord) -> After {
        match self.finish_run(None, RunOutcome::Failed, Vec::new()).await {
            Ok(()) => After::Rest(rec),
            Err(_) => After::Lost,
        }
    }

    async fn terminal_loop(
        &mut self,
        mut rec: SessionRecord,
        id: LiveId,
        mut terminal: Terminal,
    ) -> After {
        let mut closing = self.shared.closing.subscribe();
        let mut back: Option<live::Back> = None;
        loop {
            if back.is_some() && terminal.serving.is_none() {
                if terminal.child.as_ref().is_some_and(live::Child::running) {
                    // The app must reap its child. A closed MCP connection
                    // alone doesn't imply the interactive process ended.
                    if let Some(tx) = back.take() {
                        let _ = tx.send(Err(HostError::Gone));
                    }
                } else {
                    drop(terminal);
                    return self.return_to_host(rec, back, true).await;
                }
            }
            tokio::select! {
                biased;
                _ = async { let _ = closing.wait_for(|stop| *stop).await; } => return After::Lost,
                _ = &mut terminal.launch.ended, if terminal.serving.is_some() => {
                    terminal.serving.take();
                    terminal.asks.close();
                }
                Some(cmd) = self.rx.recv() => match cmd {
                    Cmd::Live(LiveCommand::Started { id: given, pid, app_pid, reply })
                        if given == id && back.is_none() =>
                    {
                        let _ = reply.send(terminal.register(&self.shared, pid, app_pid));
                    }
                    Cmd::Live(LiveCommand::Back(given, reply)) if given == id && back.is_none() => {
                        // Even before live_started, wait for the listener to
                        // close. No late pid can be installed from here on.
                        back = Some(reply);
                    }
                    Cmd::More(turn, through, reply) => {
                        let _ = reply.send(self.hold_more(&mut rec, turn, through).await);
                    }
                    Cmd::Bridge(key, data, reply) => {
                        let _ = reply.send(self.held_bridge(&mut rec, &key, data.as_ref()).await);
                    }
                    Cmd::Press(told, reply) => {
                        let _ = reply.send(self.hold_press(&mut rec, &told).await);
                    }
                    Cmd::Answer(ask, _, _, reply) => {
                        let _ = reply.send(self.ended_ask(&ask).await);
                    }
                    c => c.reply(Err(HostError::Conflict("the session is live"))),
                },
                Some(ask) = terminal.asks.recv(), if terminal.serving.is_some() => match ask {
                    RunAsk::Bridge(a, key, reply) => {
                        self.bridge_request(&mut rec, &terminal.served, *a, key, reply).await;
                    }
                    RunAsk::Question(_, _, reply) => {
                        let words = serde_json::json!("Ask the person directly in the terminal.");
                        let _ = reply.send(Err(ToolError::Refused(Data::from(words))));
                    }
                    _ => {} // Interactive permission prompts are local to the terminal.
                }
            }
        }
    }

    /// A restart has already interrupted the old store run. Otherwise end
    /// it together with the queued turn, before headless admission.
    pub(super) async fn return_to_host(
        &mut self,
        mut rec: SessionRecord,
        reply: Option<live::Back>,
        end: bool,
    ) -> After {
        let SessionState::Live { live, .. } = &rec.state else {
            return After::Lost;
        };
        let live = live.clone();
        let has_turn = rec.queued_turn.is_some();
        rec.resumed_after_restart = false;
        rec.state = if has_turn {
            SessionState::Queued {
                why: Held::AtOnce,
                since: self.now(),
            }
        } else {
            SessionState::Idle
        };
        let saved = if end {
            self.end_run(&rec, RunOutcome::Rested).await
        } else {
            self.write(&rec).await
        };
        match saved {
            Ok(()) => {
                if let Some(tx) = reply {
                    LiveSettings::finish_in(rec.setup.sandbox_dir.as_deref(), &rec.claude, &live);
                    let _ = tx.send(Ok(rec.clone()));
                }
                if has_turn {
                    After::Again(rec)
                } else {
                    After::Rest(rec)
                }
            }
            Err(e) => {
                if let Some(tx) = reply {
                    let _ = tx.send(Err(e.into()));
                }
                After::Lost
            }
        }
    }
}
