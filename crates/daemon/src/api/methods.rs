//! The methods (plan §3.3), each answered from the registry, Links, the supervisor, the store or
//! the topics task. `hello`, `subscribe`, `unsubscribe` and `search.query` belong to the connection
//! (`super::conn`).
//!
//! **The order of refusals.** After `hello`, a request is refused for its method, then for its
//! caller, and only then for its params, as any API does:
//!
//! 1. a method proto doesn't name, or one this daemon doesn't serve ([`serves`]):
//!    `unknown_method`, whatever its params and whoever asks;
//! 2. a method that needs a capability the connection wasn't granted: `forbidden`;
//! 3. params that don't fit the method's type: `invalid_params`, at their path;
//! 4. then the call's own refusals, below.
//!
//! **Refusals and their paths.** `invalid_params` names the field it is about in `path`, a
//! contract the app builds its forms on:
//!
//! | Path | Method | Why |
//! | --- | --- | --- |
//! | `id` | `bridges.register` | not in SPEC §6.3's grammar |
//! | `id` | `bridges.token` | a command-mode bridge: its token is never shown |
//! | `id` | `bridges.restart` | a URL-mode bridge: whoever runs it restarts it |
//! | `mode` | `edit_connection` | changing between a URL and a command |
//! | `name` | `register`, `update`, `edit_connection` | empty |
//! | `mode.program` | `register`, `update`, `edit_connection` | empty, relative, not on the daemon's PATH, or NUL |
//! | `mode.args[i]` | `register`, `update`, `edit_connection` | holds NUL |
//! | `mode.cwd` | `register`, `update`, `edit_connection` | relative, or `~/` with no HOME |
//! | `mode.env[i].name` | `register`, `update`, `edit_connection` | empty, `=` or NUL, `ARMAGEDDON_*`, or given twice |
//! | `mode.env[i].value` | `register`, `update`, `edit_connection` | NUL; or no value, with none to keep |
//! | `mode.base_url` | `register`, `update`, `edit_connection` | not a loopback URL (the params' own check) |
//! | `scopes[i]` | `bridges.scan_now` | not one of the bridge's scopes |
//! | `from` | `coverage` | not before `to` |
//! | `revision` | `events.get` | zero |
//! | `text`, `to`, `before` | `search.query` | no words or overlong, invalid interval, or a cursor outside this section and query |
//! | `attention.…` | `attention.set` | invalid settings, as checked by proto |
//! | `minutes` | `focus.start` | outside 1 to 720 minutes |
//!
//! Proposals (`super::proposals`), from core's and proto's checks:
//!
//! | Path | Method | Why |
//! | --- | --- | --- |
//! | `payload`, `payload.…`, `payload[i]…` | `dev.propose`, `save_draft`, `edit_and_approve` | the kind's payload check (`crate::payload`): a standard kind's by proto's types, a vendor kind's by its hello's `payload_schema`; `payload` alone when the daemon has no hello of the bridge it accepts |
//! | `payload.<field>` | `dev.propose` | the kind's target field holds no ref |
//! | `kind` | `dev.propose` | not declared in the bridge's hello, or set to Never |
//! | `change.kind` | `autonomy.apply` | not a kind of the bridge with a level of its own |
//! | `change.scope` | `autonomy.apply` | setting an undeclared scope |
//! | `change.confirmed` | `autonomy.apply` | confirmation missing or inapplicable |
//! | `change.seconds` | `autonomy.apply` | a countdown of 0 or over 3,600 s |
//! | `base_revision` | `save_draft`, `edit_and_approve` | no revision follows it |
//! | `id` | `approve`, `edit_and_approve`, `answer_unknown`, `save_draft`, `reject` | a suggestion: it sends nothing, and is dismissed rather than rejected |
//! | `items[i].id` | `approve_group` | a suggestion |
//! | `items` | `approve_workstream` | wrong number of cards or a repeated id |
//! | `key` | `defer_suggestions`, `suggestion_deferral` | blank, or both id and key for receipt lookup |
//! | `id` | `suggestions.accept` | an action: it is approved, not accepted |
//! | `before` | `proposals.list`, `workstreams.timeline`, `activity.list`, `bridges.recent` | not a cursor this daemon gave |
//! | `context`, `context.events[i]` | `dev.propose` | over its bounds, or an event the store hasn't |
//! | `text` | `workstreams.note`, `commitments.add` | empty |
//! | `key`, `title`, `goal`, `links`, `links[i].ref` | `workstreams.create` | invalid input or duplicate ref |
//! | `watch.…`, `until.…` | `workstreams.watch`, `proposals.defer` | a watch's subject, kinds or `by` refused |
//!
//! Besides, `not_found` for an id the store hasn't (for `bridges.recent` and
//! `bridges.check_action`, a bridge not registered; for `bridges.check_action`, a key that isn't
//! an action of that bridge which reached it), `conflict` for a state or revision moved on (core's words say which; for
//! `suggestions.accept`, any state but pending), and `unavailable` for `bridges.check_action` on
//! a bridge that can't be called now (nothing asked, nothing recorded). For
//! `proposals.approve_workstream` a stale review is `conflict`. A participating bridge whose
//! current account or endpoint isn't published is `unavailable`. Neither approves any card.
//! For `workstreams.create`, reusing a key for different input or choosing a stale link
//! returns `conflict`. An identical retry returns the current head.
//!
//! A refusal's `message` never holds a value: a secret's least of all. One exception: a
//! payload's problem (`payload.…`) may quote a part of the payload its caller sent, cut as the
//! schema's check cuts it. It is answered only to that caller and logged nowhere.

use std::time::Duration;

use armageddon_core::store::{CallError, SearchQuery, Store, StoredEvent};
use armageddon_proto::local_api::bridges::{
    BridgeList, BridgeToken, LogPage, RegisterBridge, ScanStarted, TokenReveal, UpdateBridge,
};
use armageddon_proto::local_api::coverage::{CoverageReport, DEFAULT_RANGE};
use armageddon_proto::local_api::events::{FoundEvent, SearchResult};
use armageddon_proto::local_api::status::Status;
use armageddon_proto::local_api::{
    API_VERSION, ApiError, ApiErrorCode, Empty, ErrorDetails, MAX_LINE, Method, NewMode, Params,
    RegenerationRecovery,
};
use armageddon_proto::{BridgeId, Timestamp};
use serde::Serialize;
use serde_json::Value;

use super::Ctx;
use super::view;
use crate::registry::{Changed, NewBridge, NewMode as RegistryMode, NewVar, RegistryError};
use crate::store::StoreCallError;
use crate::supervisor::RunState;

/// How long `bridges.register`, `update` and `set_enabled` wait for a command bridge's process
/// to start, so their answer has `process_started_at`, as their goldens do.
const SPAWN_WAIT: Duration = Duration::from_secs(2);

/// What a page of a list may take of a line: the rest is the answer around it.
const PAGE_BUDGET: usize = MAX_LINE - 64 * 1024;

/// Whether this daemon serves `method`; `dev` is `--dev`. A method it doesn't serve is answered
/// `unknown_method`, as one proto doesn't name, before its caller or its params are looked at.
///
/// Every method is named, so a method added to proto stops the build here until it is said
/// whether it is served.
pub const fn serves(method: Method, dev: bool) -> bool {
    match method {
        // Only with `--dev`.
        Method::DevPropose => dev,
        // An id alone cannot tell us which arrivals the person saw.
        Method::WorkstreamsMarkLooked => false,
        Method::Hello
        | Method::BriefingsGet
        | Method::BriefingsSeen
        | Method::AttentionGet
        | Method::FocusStop
        | Method::FocusStart
        | Method::AttentionSet
        | Method::FirstRunDone
        | Method::AgentsList
        | Method::AgentsAssistant
        | Method::AgentsAsk
        | Method::AgentsAskDetails
        | Method::AgentsGet
        | Method::AgentsWaiting
        | Method::AgentsTranscript
        | Method::AgentsSettingsGet
        | Method::AgentsStop
        | Method::AgentsAnswerPermission
        | Method::AgentsAnswerQuestion
        | Method::AgentsMessage
        | Method::AgentsOpenLive
        | Method::AgentsLiveStarted
        | Method::AgentsHandBack
        | Method::AgentsRetry
        | Method::AgentsSettingsPut
        | Method::AgentsInvestigate
        | Method::Status
        | Method::BridgesList
        | Method::BridgesGet
        | Method::BridgesRegister
        | Method::BridgesEditConnection
        | Method::BridgesUpdate
        | Method::BridgesSetEnabled
        | Method::BridgesRegenerateToken
        | Method::BridgesRemove
        | Method::BridgesToken
        | Method::BridgesTest
        | Method::BridgesScanNow
        | Method::BridgesRestart
        | Method::BridgesLog
        | Method::BridgesSettingsGet
        | Method::BridgesSettingsPut
        | Method::Coverage
        | Method::EventsSearch
        | Method::EventsGet
        | Method::EventsTriage
        | Method::TriageList
        | Method::TriageDismissEvent
        | Method::TriageReplay
        | Method::PlaybooksList
        | Method::PlaybooksGet
        | Method::PlaybooksCreate
        | Method::PlaybooksUpdate
        | Method::PlaybooksDelete
        | Method::Search
        | Method::Subscribe
        | Method::Unsubscribe
        | Method::WorkstreamsList
        | Method::WorkstreamsGet
        | Method::WorkstreamsTimeline
        | Method::ProposalsGet
        | Method::ProposalsList
        | Method::ActivityList
        | Method::AutonomyGet
        | Method::BridgesRecent
        | Method::ProposalsPreviewDeferSuggestions
        | Method::ProposalsDeferSuggestions
        | Method::ProposalsUndoDefer
        | Method::ProposalsSuggestionDeferral
        | Method::ProposalsDefer
        | Method::ProposalsReject
        | Method::ProposalsDismiss
        | Method::ProposalsRestore
        | Method::ProposalsFeedback
        | Method::ProposalsCancelCountdown
        | Method::ProposalsSaveDraft
        | Method::ProposalsRecheck
        | Method::WorkstreamsCreate
        | Method::WorkstreamsNote
        | Method::WorkstreamsWatch
        | Method::WorkstreamsMarkShown
        | Method::WorkstreamsSetState
        | Method::WorkstreamsMove
        | Method::CommitmentsAdd
        | Method::BridgesCheckAction
        | Method::ProposalsApprove
        | Method::ProposalsEditAndApprove
        | Method::ProposalsApproveGroup
        | Method::ProposalsApproveWorkstream
        | Method::ProposalsAnswerUnknown
        | Method::SuggestionsAccept
        | Method::AutonomyApply
        | Method::AutonomySet
        | Method::AutonomyRemoveOverride
        | Method::PinsList
        | Method::PinsUnpin
        | Method::PinsPress
        | Method::RulesList
        | Method::RulesHistory
        | Method::RulesAdd
        | Method::RulesEdit
        | Method::RulesSetEnabled
        | Method::RulesRemove
        | Method::RulesUndo
        | Method::MemoriesHistory
        | Method::MemoriesAdd
        | Method::MemoriesEdit
        | Method::MemoriesRemove
        | Method::MemoriesUndo => true,
    }
}

/// What a method [`serves`] refuses answers if it ever reaches a call: the connection refuses
/// it first, so this is a bug's answer, never a client's.
pub fn not_served(method: Method) -> ApiError {
    ApiError::new(
        ApiErrorCode::Internal,
        format!(
            "`{}` isn't served: it is refused before the call",
            method.as_str()
        ),
    )
}

/// Answers one call.
pub(super) async fn call(
    ctx: &Ctx,
    params: Params,
    caller: Option<super::agents::Caller>,
    peer: super::peer::Verdict,
) -> Result<Value, ApiError> {
    match params {
        Params::Hello(_) | Params::Subscribe(_) | Params::Unsubscribe(_) | Params::Search(_) => {
            Err(ApiError::new(
                ApiErrorCode::Internal,
                "answered by the connection",
            ))
        }
        Params::WorkstreamsMarkLooked(_) => Err(not_served(Method::WorkstreamsMarkLooked)),
        // The pins' writes go through the executor, which queues their pushes in the same job.
        Params::PinsList(_) => {
            let list = ctx
                .store
                .call(|s| Ok(s.pins()))
                .await
                .map_err(store_error)?
                .map_err(store_detail_error)?;
            ok(&list)
        }
        Params::PinsUnpin(p) => {
            ctx.executor.unpin_pin(p).await.map_err(executor_refusal)?;
            ok(&Empty {})
        }
        Params::PinsPress(p) => wrote(ctx.executor.press_pin(p).await),
        // Rules and memory: reads from the store, writes through the executor, which carries
        // what each changes in its job.
        Params::RulesList(_) => ok(&read(ctx, |s| Ok(s.rules_book()?)).await?),
        Params::RulesHistory(p) => ok(&read(ctx, move |s| s.rule_history(&p)).await?),
        Params::MemoriesHistory(p) => ok(&read(ctx, move |s| s.memory_history(&p)).await?),
        Params::RulesAdd(p) => wrote(ctx.executor.add_rule(p).await),
        Params::RulesEdit(p) => wrote(ctx.executor.edit_rule(p).await),
        Params::RulesSetEnabled(p) => wrote(ctx.executor.set_rule_enabled(p).await),
        Params::RulesRemove(p) => wrote(ctx.executor.remove_rule(p).await),
        Params::RulesUndo(p) => wrote(ctx.executor.undo_rule(p).await),
        Params::MemoriesAdd(p) => wrote(ctx.executor.add_memory(p).await),
        Params::MemoriesEdit(p) => wrote(ctx.executor.edit_memory(p).await),
        Params::MemoriesRemove(p) => wrote(ctx.executor.remove_memory(p).await),
        Params::MemoriesUndo(p) => wrote(ctx.executor.undo_memory(p).await),
        // Proposal and workstream methods (`super::proposals`). Each is named, so
        // a method added to proto stops the build here.
        params @ (Params::WorkstreamsList(_)
        | Params::WorkstreamsGet(_)
        | Params::WorkstreamsTimeline(_)
        | Params::ProposalsGet(_)
        | Params::ProposalsList(_)
        | Params::ActivityList(_)
        | Params::AutonomyGet(_)
        | Params::BridgesRecent(_)
        | Params::ProposalsPreviewDeferSuggestions(_)
        | Params::ProposalsDeferSuggestions(_)
        | Params::ProposalsUndoDefer(_)
        | Params::ProposalsSuggestionDeferral(_)
        | Params::ProposalsDefer(_)
        | Params::ProposalsReject(_)
        | Params::ProposalsDismiss(_)
        | Params::ProposalsRestore(_)
        | Params::ProposalsFeedback(_)
        | Params::ProposalsCancelCountdown(_)
        | Params::ProposalsSaveDraft(_)
        | Params::ProposalsRecheck(_)
        | Params::WorkstreamsCreate(_)
        | Params::WorkstreamsNote(_)
        | Params::WorkstreamsWatch(_)
        | Params::WorkstreamsMarkShown(_)
        | Params::WorkstreamsSetState(_)
        | Params::WorkstreamsMove(_)
        | Params::CommitmentsAdd(_)
        | Params::BridgesCheckAction(_)
        | Params::DevPropose(_)
        | Params::ProposalsApprove(_)
        | Params::ProposalsEditAndApprove(_)
        | Params::ProposalsApproveGroup(_)
        | Params::ProposalsApproveWorkstream(_)
        | Params::ProposalsAnswerUnknown(_)
        | Params::SuggestionsAccept(_)
        | Params::AutonomyApply(_)
        | Params::AutonomySet(_)
        | Params::AutonomyRemoveOverride(_)) => super::proposals::call(ctx, params).await,
        params @ (Params::AgentsList(_)
        | Params::AgentsAssistant(_)
        | Params::AgentsAsk(_)
        | Params::AgentsAskDetails(_)
        | Params::AgentsGet(_)
        | Params::AgentsWaiting(_)
        | Params::AgentsTranscript(_)
        | Params::AgentsSettingsGet(_)
        | Params::AgentsStop(_)
        | Params::AgentsAnswerPermission(_)
        | Params::AgentsAnswerQuestion(_)
        | Params::AgentsMessage(_)
        | Params::AgentsOpenLive(_)
        | Params::AgentsLiveStarted(_)
        | Params::AgentsHandBack(_)
        | Params::AgentsRetry(_)
        | Params::AgentsSettingsPut(_)
        | Params::AgentsInvestigate(_)) => super::agents::call(ctx, params, caller, peer).await,
        params @ (Params::AttentionGet(_)
        | Params::BriefingsGet(_)
        | Params::BriefingsSeen(_)
        | Params::FocusStop(_)
        | Params::FocusStart(_)
        | Params::AttentionSet(_)
        | Params::FirstRunDone(_)) => super::attention::call(ctx, params, peer).await,
        Params::Status(_) => ok(&status(ctx).await?),
        Params::BridgesList(_) => ok(&BridgeList {
            bridges: ctx.topics.bridges().await.map_err(stopping)?,
        }),
        Params::BridgesGet(p) => ok(&bridge(ctx, &p.id).await?),
        Params::BridgesEditConnection(p) => {
            let change = Changed {
                id: p.id.clone(),
                name: p.name,
                mode: new_mode(p.mode),
            };
            ctx.registry
                .edit_connection(change, p.revision)
                .await
                .map_err(edit_error)?;
            spawned(ctx, &p.id).await;
            ok(&Empty {})
        }
        Params::BridgesRegister(p) => {
            let id = register(ctx, p).await?;
            ok(&bridge(ctx, &id).await?)
        }
        Params::BridgesUpdate(p) => {
            let id = p.id.clone();
            ctx.registry
                .update(changed(p))
                .await
                .map_err(registry_error("bridges.update"))?;
            spawned(ctx, &id).await;
            ok(&bridge(ctx, &id).await?)
        }
        Params::BridgesSetEnabled(p) => {
            ctx.registry
                .set_enabled(&p.id, p.enabled)
                .await
                .map_err(registry_error("bridges.set_enabled"))?;
            spawned(ctx, &p.id).await;
            ok(&bridge(ctx, &p.id).await?)
        }
        Params::BridgesRegenerateToken(p) => {
            ctx.registry
                .regenerate(&p.id)
                .await
                .map_err(registry_error("bridges.regenerate_token"))?;
            ok(&Empty {})
        }
        Params::BridgesRemove(p) => {
            ctx.registry
                .remove(&p.id)
                .await
                .map_err(registry_error("bridges.remove"))?;
            ctx.status_board.forget(&p.id);
            ok(&Empty {})
        }
        Params::BridgesToken(p) => {
            let token = ctx
                .registry
                .token(&p.id)
                .await
                .map_err(registry_error("bridges.token"))?;
            ok(&TokenReveal {
                token: BridgeToken::new(token.expose()),
            })
        }
        Params::BridgesTest(p) => {
            known(ctx, &p.id)?;
            ok(&ctx.registry.links().test(&p.id).await?)
        }
        Params::BridgesScanNow(p) => {
            known(ctx, &p.id)?;
            let request_id = ctx.registry.links().scan_now(&p.id, p.scopes).await?;
            ok(&ScanStarted { request_id })
        }
        Params::BridgesRestart(p) => {
            ctx.registry
                .restart(&p.id)
                .await
                .map_err(registry_error("bridges.restart"))?;
            ok(&Empty {})
        }
        Params::BridgesLog(p) => {
            known(ctx, &p.id)?;
            let limit = usize::try_from(p.limit()).unwrap_or(usize::MAX);
            let (mut lines, mut more) = ctx.supervisor.log_before(&p.id, p.before, limit);
            // The newest lines are kept: a page is read back from the end.
            let fits = fitting(lines.iter().rev());
            if fits < lines.len() {
                lines.drain(..lines.len() - fits);
                more = true;
            }
            ok(&LogPage { lines, more })
        }
        Params::BridgesSettingsGet(p) => {
            known(ctx, &p.id)?;
            ok(&ctx.registry.links().settings(&p.id).await?)
        }
        Params::BridgesSettingsPut(p) => {
            known(ctx, &p.id)?;
            ok(&ctx.registry.links().put_settings(&p.id, &p.put).await?)
        }
        Params::Coverage(p) => {
            if let Some(id) = &p.bridge {
                known(ctx, id)?;
            }
            let now = ctx.timer.now();
            let to = p.to.unwrap_or_else(|| now.into());
            let range = jiff::SignedDuration::try_from(DEFAULT_RANGE).unwrap_or_default();
            let from = p
                .from
                .unwrap_or_else(|| to.as_jiff().checked_sub(range).map_or(to, Timestamp::from));
            if from >= to {
                return Err(ApiError::invalid_params(
                    Some("from".into()),
                    "`from` must be before `to`",
                ));
            }
            let (bridge, scope) = (p.bridge, p.scope);
            let scopes = ctx
                .store
                .call(move |s| s.coverage_report(bridge.as_ref(), scope.as_ref(), from, to, now))
                .await
                .map_err(store_error)?;
            ok(&CoverageReport { from, to, scopes })
        }
        Params::EventsGet(p) => {
            p.check()
                .map_err(|e| ApiError::invalid_params(Some(e.path), e.message))?;
            let revision = p.revision;
            let mut item = ctx
                .store
                .call(move |s| s.event(&p.bridge, &p.id))
                .await
                .map_err(store_error)?
                .filter(|e| !e.event.deleted)
                .ok_or_else(|| ApiError::new(ApiErrorCode::NotFound, "Event unavailable."))?;
            if item.revision != revision {
                return Err(ApiError::new(
                    ApiErrorCode::Conflict,
                    "The cited event changed.",
                ));
            }
            item.event.raw = None;
            let found = found_event(item);
            if fitting(std::iter::once(&found)) == 0 {
                return Err(ApiError::new(
                    ApiErrorCode::Unavailable,
                    "Event too large to display.",
                ));
            }
            ok(&found)
        }
        Params::EventsSearch(p) => {
            let limit = usize::try_from(p.limit()).unwrap_or(usize::MAX);
            let query = SearchQuery {
                text: p.text,
                bridge: p.bridge,
                scope: p.scope,
                kind: p.kind,
                from: p.from,
                to: p.to,
                include_deleted: p.include_deleted,
                limit,
            };
            let (found, more) = ctx
                .store
                .call(move |s| s.search_page(&query))
                .await
                .map_err(store_error)?;
            let mut events: Vec<_> = found.into_iter().map(found_event).collect();
            let fits = fitting(events.iter());
            let more = more || fits < events.len();
            events.truncate(fits);
            ok(&SearchResult { events, more })
        }
        Params::EventsTriage(p) => {
            use super::permissions::PermissionView;
            let detail = ctx
                .store
                .call(move |s| s.event_triage(&p))
                .await
                .map_err(store_error)?
                .for_peer(peer);
            ok(&detail)
        }
        Params::TriageList(p) => {
            let mut list = ctx
                .store
                .call(move |s| s.list_triage_events(&p))
                .await
                .map_err(store_error)?;
            let fits = fitting(list.items.iter());
            if fits < list.items.len() {
                list.items.truncate(fits);
                list.more = true;
            }
            ok(&list)
        }
        Params::TriageDismissEvent(p) => {
            let now: Timestamp = ctx.timer.now().into();
            let changes = ctx.changes.clone();
            ctx.store
                .call(move |s| {
                    if s.dismiss_triage_event(&p, now)? {
                        changes.proposals();
                    }
                    Ok(())
                })
                .await
                .map_err(store_error)?;
            ok(&Empty {})
        }
        Params::TriageReplay(p) => super::replay::call(ctx, p).await,
        Params::PlaybooksList(_) => {
            let list = ctx
                .store
                .call(|s| s.list_playbooks())
                .await
                .map_err(store_error)?;
            ok(&list)
        }
        Params::PlaybooksGet(p) => ok(&read(ctx, move |s| s.get_playbook(&p.id)).await?),
        Params::PlaybooksCreate(p) => {
            let now: Timestamp = ctx.timer.now().into();
            let created = ctx
                .store
                .call(move |s| Ok(s.create_playbook(&p, now)))
                .await
                .map_err(store_error)?
                .map_err(super::proposals::call_error)?;
            ok(&created)
        }
        Params::PlaybooksUpdate(p) => {
            let now: Timestamp = ctx.timer.now().into();
            let updated = ctx
                .store
                .call(move |s| Ok(s.update_playbook(&p, now)))
                .await
                .map_err(store_error)?
                .map_err(super::proposals::call_error)?;
            ok(&updated)
        }
        Params::PlaybooksDelete(p) => {
            ctx.store
                .call(move |s| Ok(s.delete_playbook(&p.id)))
                .await
                .map_err(store_error)?
                .map_err(super::proposals::call_error)?;
            ok(&Empty {})
        }
    }
}

fn found_event(e: StoredEvent) -> FoundEvent {
    FoundEvent {
        bridge: e.bridge,
        event: e.event,
        observed_at: e.observed_at,
        received_at: e.received_at,
        revised_at: e.revised_at,
        revision: e.revision,
        late: e.late,
    }
}

/// Core's refusal of an executor write as it is; its database failing is `internal`.
fn executor_refusal(e: crate::executor::ExecutorError) -> ApiError {
    use crate::executor::ExecutorError as E;
    match e {
        E::Call(e) => super::proposals::call_error(e),
        E::Store(e) => store_error(e),
        E::Uncallable(refused) => refused,
    }
}

/// An executor write's answer, or core's refusal of it as it is.
fn wrote<T: Serialize>(
    answer: Result<T, crate::executor::ExecutorError>,
) -> Result<Value, ApiError> {
    ok(&answer.map_err(executor_refusal)?)
}

/// A read of the store core may refuse: its refusal as it is, its database failing `internal`.
async fn read<T, F>(ctx: &Ctx, job: F) -> Result<T, ApiError>
where
    T: Send + 'static,
    F: FnOnce(&Store) -> Result<T, CallError> + Send + 'static,
{
    ctx.store
        .call(move |s| Ok(job(s)))
        .await
        .map_err(store_error)?
        .map_err(super::proposals::call_error)
}

fn ok<T: Serialize>(value: &T) -> Result<Value, ApiError> {
    serde_json::to_value(value).map_err(|e| ApiError::new(ApiErrorCode::Internal, e.to_string()))
}

/// How many of `items`, in order, fit in a page's share of a line.
fn fitting<'a, T: Serialize + 'a>(items: impl Iterator<Item = &'a T>) -> usize {
    let mut used = 0usize;
    let mut n = 0;
    for item in items {
        let len = serde_json::to_vec(item).map_or(usize::MAX, |v| v.len().saturating_add(1));
        used = used.saturating_add(len);
        if used > PAGE_BUDGET {
            break;
        }
        n += 1;
    }
    n
}

async fn status(ctx: &Ctx) -> Result<Status, ApiError> {
    let bridges = ctx.topics.bridges().await.map_err(stopping)?;
    let scopes = ctx.topics.scopes().await.map_err(stopping)?;
    let (events, first_run_done_at) = ctx
        .store
        .call(|s| Ok((s.event_count()?, s.first_run_done_at()?)))
        .await
        .map_err(store_error)?;
    Ok(Status {
        daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
        api_version: API_VERSION,
        started_at: ctx.info.started_at,
        data_dir: ctx.info.data_dir.display().to_string(),
        socket: ctx.info.socket.display().to_string(),
        port: ctx.info.port,
        bridges: view::bridge_counts(&bridges),
        scopes: view::scope_counts(&scopes),
        events,
        first_run_done_at,
    })
}

/// The bridge as the topics task has it now.
async fn bridge(ctx: &Ctx, id: &BridgeId) -> Result<armageddon_proto::local_api::Bridge, ApiError> {
    ctx.topics
        .bridge(id)
        .await
        .map_err(stopping)?
        .ok_or_else(|| not_found(id))
}

/// `not_found` unless the registry has the bridge.
fn known(ctx: &Ctx, id: &BridgeId) -> Result<(), ApiError> {
    ctx.registry
        .get(id)
        .map(|_| ())
        .ok_or_else(|| not_found(id))
}

fn not_found(id: &BridgeId) -> ApiError {
    ApiError::new(ApiErrorCode::NotFound, format!("no bridge {id}"))
}

async fn register(ctx: &Ctx, p: RegisterBridge) -> Result<BridgeId, ApiError> {
    let new = NewBridge {
        id: p.id.map(|id| id.as_str().to_owned()),
        name: p.name,
        mode: new_mode(p.mode),
        enabled: p.enabled,
    };
    let bridge = ctx
        .registry
        .register(new)
        .await
        .map_err(registry_error("bridges.register"))?;
    let id = bridge.registration.id;
    spawned(ctx, &id).await;
    Ok(id)
}

/// Waits, up to [`SPAWN_WAIT`], for a command bridge that should run to have its process (or
/// to have ended it already).
async fn spawned(ctx: &Ctx, id: &BridgeId) {
    let runs = ctx
        .registry
        .get(id)
        .is_some_and(|b| b.registration.enabled && b.registration.mode.is_managed());
    let Some(mut state) = ctx.supervisor.watch(id).filter(|_| runs) else {
        return;
    };
    let _ = tokio::time::timeout(
        SPAWN_WAIT,
        state.wait_for(|s| matches!(s, RunState::Running { .. } | RunState::Exited { .. })),
    )
    .await;
}

fn changed(p: UpdateBridge) -> Changed {
    Changed {
        id: p.id,
        name: p.name,
        mode: new_mode(p.mode),
    }
}

fn new_mode(mode: NewMode) -> RegistryMode {
    match mode {
        NewMode::Url { base_url } => RegistryMode::Url {
            url: base_url.as_str().to_owned(),
        },
        NewMode::Builtin { builtin } => RegistryMode::Builtin { builtin },
        NewMode::Command(c) => RegistryMode::Command {
            program: c.program,
            args: c.args,
            cwd: c.cwd,
            env: c
                .env
                .into_iter()
                .map(|v| NewVar {
                    name: v.name,
                    value: v.value.map(|s| s.expose().to_owned()),
                    secret: v.secret,
                })
                .collect(),
        },
    }
}

/// No backend text, command, environment name or value goes into an edit
/// response or log. The app can act on the path and typed keyring failure.
fn edit_error(error: RegistryError) -> ApiError {
    use ApiErrorCode as C;
    if let Some(failure) = error.keyring_failure() {
        return ApiError::keyring(failure, "The keyring could not complete this edit.");
    }
    match error {
        RegistryError::Invalid { path, .. } => {
            ApiError::invalid_params(Some(path), "Check the connection details.")
        }
        RegistryError::Unknown(_) | RegistryError::Changed | RegistryError::Removing(_) => {
            ApiError::new(
                C::Conflict,
                "The connection changed. Reload it before editing.",
            )
        }
        RegistryError::SecretMissing(_) => incomplete_command(),
        RegistryError::TokenMissing(_) => ApiError::new(
            C::Unavailable,
            "Restore the missing keyring item before saving.",
        ),
        RegistryError::Store(StoreCallError::Store(
            armageddon_core::store::StoreError::KeyringFull,
        )) => ApiError::new(
            C::Unavailable,
            "The keyring needs to finish clearing old entries.",
        ),
        _ => ApiError::new(
            C::Internal,
            "The connection edit could not be confirmed. Reload the bridge.",
        ),
    }
}

fn incomplete_command() -> ApiError {
    ApiError::keyring(
        armageddon_proto::local_api::KeyringFailure::Incomplete,
        "A secret is missing. Edit the connection to replace or remove it.",
    )
}

/// A registry error on the wire, for `method`: its code, and for a refusal the field's path; for
/// one the keyring caused, what it did, logged at warn with why. The message is for logs and
/// armctl, and never holds a value.
pub fn registry_error(method: &'static str) -> impl Fn(RegistryError) -> ApiError {
    move |e| {
        use ApiErrorCode as C;
        let message = e.to_string();
        if let Some(failure) = e.keyring_failure() {
            tracing::warn!(
                method,
                keyring = %failure,
                error = %message,
                "a call failed for the keyring"
            );
            return ApiError::keyring(failure, message);
        }
        let code = match e {
            RegistryError::Invalid { path, .. } => {
                return ApiError::invalid_params(Some(path), message);
            }
            RegistryError::NotRevealed(_) | RegistryError::NotCommand(_) => {
                return ApiError::invalid_params(Some("id".into()), message);
            }
            RegistryError::Exists(_) | RegistryError::Removing(_) | RegistryError::Changed => {
                C::Conflict
            }
            RegistryError::Unknown(_) => C::NotFound,
            RegistryError::SecretMissing(_) => return incomplete_command(),
            RegistryError::IncompleteSecrets | RegistryError::LostSecrets => {
                let recovery = if matches!(e, RegistryError::IncompleteSecrets) {
                    RegenerationRecovery::ReenterSecrets
                } else {
                    RegenerationRecovery::RestoreItem
                };
                return ApiError::with(
                    C::Unavailable,
                    message,
                    ErrorDetails {
                        regeneration_recovery: Some(recovery),
                        ..ErrorDetails::default()
                    },
                );
            }
            RegistryError::Store(StoreCallError::Store(
                armageddon_core::store::StoreError::KeyringFull,
            ))
            | RegistryError::Disabled(_)
            | RegistryError::TokenMissing(_)
            | RegistryError::Keyring(_)
            | RegistryError::KeyringTimeout
            | RegistryError::BadItem(_) => C::Unavailable,
            RegistryError::Random(_)
            | RegistryError::Store(_)
            | RegistryError::Supervisor(_)
            | RegistryError::StateDir(_) => C::Internal,
        };
        ApiError::new(code, message)
    }
}

pub(super) fn store_error(e: StoreCallError) -> ApiError {
    store_detail_error(e)
}

pub(super) fn store_detail_error(e: impl std::fmt::Display) -> ApiError {
    tracing::warn!(error = %e, "local API store call failed");
    ApiError::new(
        ApiErrorCode::Internal,
        "The store could not complete the request.",
    )
}

fn stopping(e: super::topics::Stopping) -> ApiError {
    ApiError::new(ApiErrorCode::Unavailable, e.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::io::{self, Write};
    use std::sync::{Arc, Mutex};

    use armageddon_core::secrets::{BridgeSecrets, SecretsError};
    use armageddon_proto::local_api::KeyringFailure;

    use super::*;

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// The error `registry_error` gives for `bridges.token`, and what it logged.
    fn answered(e: RegistryError) -> (ApiError, String) {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer({
                let capture = capture.clone();
                move || capture.clone()
            })
            .with_ansi(false)
            .finish();
        let error =
            tracing::subscriber::with_default(subscriber, || registry_error("bridges.token")(e));
        let logged = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        (error, logged)
    }

    #[test]
    fn a_call_the_keyring_failed_says_what_it_did_and_is_logged_at_warn() {
        let bad_item = BridgeSecrets::from_json("not an item").unwrap_err();
        let cases = [
            (
                RegistryError::Keyring(SecretsError::Absent("no secret service".into())),
                KeyringFailure::Absent,
            ),
            (
                RegistryError::Keyring(SecretsError::NoAccess("dismissed".into())),
                KeyringFailure::Refused,
            ),
            (
                RegistryError::Keyring(SecretsError::Failed("odd".into())),
                KeyringFailure::Failed,
            ),
            (RegistryError::KeyringTimeout, KeyringFailure::NoAnswer),
            (RegistryError::BadItem(bad_item), KeyringFailure::Unreadable),
        ];
        for (e, failure) in cases {
            let why = e.to_string();
            let (error, logged) = answered(e);
            assert_eq!(error.code, ApiErrorCode::Unavailable);
            assert_eq!(error.keyring_failure(), Some(&failure), "{why}");
            assert!(logged.contains("WARN"), "{logged}");
            assert!(logged.contains("a call failed for the keyring"), "{logged}");
            assert!(logged.contains("method=\"bridges.token\""), "{logged}");
            assert!(logged.contains(&format!("keyring={failure}")), "{logged}");
            assert!(logged.contains(&why), "the reason: {logged}");
        }
    }

    #[test]
    fn a_missing_command_variable_reports_incomplete_without_disclosing_its_name() {
        let (error, logged) = answered(RegistryError::SecretMissing("SLACK_TOKEN".into()));
        assert_eq!(error.code, ApiErrorCode::Unavailable);
        assert_eq!(error.keyring_failure(), Some(&KeyringFailure::Incomplete));
        assert!(
            !serde_json::to_string(&error)
                .unwrap()
                .contains("SLACK_TOKEN")
        );
        assert!(!logged.contains("SLACK_TOKEN"));
        assert!(!logged.contains("keyring="), "{logged}");
    }

    #[test]
    fn a_gone_item_or_disabled_bridge_is_no_keyring_failure() {
        let slack: BridgeId = "slack".parse().unwrap();
        for e in [
            RegistryError::TokenMissing(slack.clone()),
            RegistryError::Disabled(slack),
        ] {
            let (error, logged) = answered(e);
            assert_eq!(error.code, ApiErrorCode::Unavailable);
            assert_eq!(error.keyring_failure(), None);
            assert!(!logged.contains("keyring="), "{logged}");
        }
    }

    #[test]
    fn store_error_logs_detail_at_warn_and_hides_sqlite_internals() {
        let capture = Capture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer({
                let capture = capture.clone();
                move || capture.clone()
            })
            .with_ansi(false)
            .finish();
        let raw = armageddon_core::store::StoreError::Sqlite(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
            Some("database disk image is malformed: secret_table_xyz".into()),
        ));
        let error = tracing::subscriber::with_default(subscriber, || {
            store_error(StoreCallError::Store(raw))
        });
        let logged = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
        assert_eq!(error.code, ApiErrorCode::Internal);
        assert!(
            !error.message.contains("secret_table_xyz"),
            "{}",
            error.message
        );
        assert!(!error.message.contains("malformed"), "{}", error.message);
        assert!(logged.contains("WARN"), "{logged}");
        assert!(logged.contains("secret_table_xyz"), "{logged}");
    }
}
