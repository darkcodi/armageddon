//! The host's one way into its store: every session record it writes is sealed first
//! ([`SessionRecord::sealed`]). A move off NeedsYou withdraws the session's question in the
//! store, and the record's copy of it goes in the same write, whoever built the record.

use super::{AskAdapter, AssistantFinish, AssistantPending, AssistantPreview, Submitted};
use armageddon_proto::local_api::agents::assistant::Ask;
use std::sync::Arc;

use armageddon_proto::local_api::agents::asks::{Answer, AskRow};
use armageddon_proto::local_api::agents::transcript::EntryWhat;
use armageddon_proto::local_api::ids::{AskId, RuleId, WorkstreamId};
use armageddon_proto::time::Timestamp;

use super::store::{
    AskChanges, AskSaved, HostSessionId, HostStore, Interrupted, NewAsk, RunOutcome, SessionRecord,
    StoreError, ThreadKey,
};
use crate::mcp::RunRef;
use crate::model::Role;
use crate::runtime::BoxFuture;

/// The daemon's store, each record it is given sealed.
pub(super) struct Sealed(pub(super) Arc<dyn HostStore>);

fn sealed(r: Option<SessionRecord>) -> Option<SessionRecord> {
    r.map(SessionRecord::sealed)
}

impl HostStore for Sealed {
    fn incidents(&self) -> Option<&dyn super::incident::IncidentStore> {
        self.0.incidents()
    }

    fn reviews(&self) -> Option<&dyn super::review::ReviewStore> {
        self.0.reviews()
    }

    fn submit_assistant(
        &self,
        request: Ask,
        adapter: AskAdapter,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<Submitted, StoreError>> {
        self.0.submit_assistant(request, adapter, at)
    }

    fn finish_assistant(&self, finish: AssistantFinish) -> BoxFuture<'_, Result<(), StoreError>> {
        self.0.finish_assistant(finish)
    }

    fn preview_assistant(
        &self,
        preview: AssistantPreview,
    ) -> BoxFuture<'_, Result<u64, StoreError>> {
        self.0.preview_assistant(preview)
    }

    fn assistant(&self) -> BoxFuture<'_, Result<Option<HostSessionId>, StoreError>> {
        self.0.assistant()
    }

    fn pending_assistant(&self) -> BoxFuture<'_, Result<Option<AssistantPending>, StoreError>> {
        self.0.pending_assistant()
    }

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

    fn save_with_guides(
        &self,
        record: SessionRecord,
        guides: Vec<RuleId>,
        at: Timestamp,
    ) -> BoxFuture<'_, Result<AskChanges, StoreError>> {
        self.0.save_with_guides(record.sealed(), guides, at)
    }

    fn append(
        &self,
        id: HostSessionId,
        at: Timestamp,
        what: EntryWhat,
    ) -> BoxFuture<'_, Result<u64, StoreError>> {
        // An ask enters the transcript when it ends, including on restart.
        // Its entry marks the start. The answer or withdrawal has its own time.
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

    fn drafter_of(
        &self,
        thread: ThreadKey,
    ) -> BoxFuture<'_, Result<Option<HostSessionId>, StoreError>> {
        self.0.drafter_of(thread)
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
        role: Role,
    ) -> BoxFuture<'_, Result<Vec<String>, StoreError>> {
        self.0.agent_rules(workstream, role)
    }
}
