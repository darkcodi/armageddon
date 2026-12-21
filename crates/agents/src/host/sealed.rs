//! The host's one way into its store: every session record it writes is sealed first.

use std::sync::Arc;

use armageddon_proto::local_api::agents::asks::{Answer, AskRow};
use armageddon_proto::local_api::agents::transcript::EntryWhat;
use armageddon_proto::local_api::ids::{AskId, WorkstreamId};
use armageddon_proto::time::Timestamp;

use super::store::{
    AskChanges, AskSaved, HostSessionId, HostStore, Interrupted, LiveSessionConfig, NewAsk,
    RunOutcome, SessionRecord, StoreError,
};
use crate::mcp::RunRef;
use crate::model::AgentKind;
use crate::runtime::BoxFuture;

pub(super) struct Sealed(pub(super) Arc<dyn HostStore>);

fn sealed(r: Option<SessionRecord>) -> Option<SessionRecord> {
    r.map(SessionRecord::sealed)
}

impl HostStore for Sealed {
    fn new_id(&self) -> Result<HostSessionId, StoreError> {
        self.0.new_id()
    }

    fn session(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<SessionRecord>, StoreError>> {
        self.0.session(id)
    }

    fn save(
        &self,
        record: SessionRecord,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        self.0.save(record.sealed(), at)
    }

    fn append(
        &self,
        id: HostSessionId,
        at: Timestamp,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<u64, StoreError>> {
        let at = match &what {
            EntryWhat::Ask { ask } => ask.asked_at,
            _ => at,
        };
        self.0.append(id, at, what)
    }

    fn update(
        &self,
        id: HostSessionId,
        n: u64,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<(), StoreError>> {
        self.0.update(id, n, what)
    }

    fn open_sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StoreError>> {
        self.0.open_sessions()
    }

    fn live_session_config(
        &self,
        id: HostSessionId,
    ) -> BoxFuture<'_, Result<Option<LiveSessionConfig>, StoreError>> {
        self.0.live_session_config(id)
    }

    fn start_run(
        &self,
        session: HostSessionId,
        run: RunRef,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<u32, StoreError>> {
        self.0.start_run(session, run, at)
    }

    fn end_run(
        &self,
        session: HostSessionId,
        outcome: RunOutcome,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        self.0.end_run(session, outcome, at, sealed(next))
    }

    fn interrupt_runs(&self) -> BoxFuture<'_, Result<Interrupted, StoreError>> {
        self.0.interrupt_runs()
    }

    fn new_ask_id(&self) -> Result<AskId, StoreError> {
        self.0.new_ask_id()
    }

    fn ask(
        &self,
        a: NewAsk,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        self.0.ask(a, sealed(next))
    }

    fn answer_ask(
        &self,
        id: AskId,
        answer: Answer,
        at: Timestamp,
        next: SessionRecord,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        self.0.answer_ask(id, answer, at, next.sealed())
    }

    fn withdraw_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        self.0.withdraw_ask(id, at, sealed(next))
    }

    fn expire_ask(
        &self,
        id: AskId,
        at: Timestamp,
        next: Option<SessionRecord>,
    ) -> BoxFuture<'_, Result<AskSaved, StoreError>> {
        self.0.expire_ask(id, at, sealed(next))
    }

    fn ask_row(&self, id: AskId) -> BoxFuture<'_, Result<Option<AskRow>, StoreError>> {
        self.0.ask_row(id)
    }

    fn agent_rules(
        &self,
        workstream: WorkstreamId,
        kind: AgentKind,
    ) -> BoxFuture<'_, Result<Vec<String>, StoreError>> {
        self.0.agent_rules(workstream, kind)
    }
}
