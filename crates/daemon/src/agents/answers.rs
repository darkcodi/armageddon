//! Bridge responses. The writer enqueues only identities, once per first
//! resolution (at most eight outstanding per session). A restart can
//! enqueue the same identity again. Only the exact wait consumes it.

use std::time::Duration;

use armageddon_agents::host::{
    BridgeWait, Host, HostError, HostSessionId, Reasked, Requests, SessionRecord,
};
use armageddon_agents::mcp::Data;
use armageddon_agents::runtime::BoxFuture;
use armageddon_core::store::{AgentAnswer, RequestState, StoredRequest};
use armageddon_proto::vocab::StandardRequestKind;
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

use super::tools::{ProvenanceStore, Tools};
use crate::store::{StoreCallError, StoreHandle};

#[derive(Clone, Debug)]
pub(crate) struct Pending {
    session: HostSessionId,
    wait: BridgeWait,
}

impl From<AgentAnswer> for Pending {
    fn from(a: AgentAnswer) -> Self {
        Self {
            session: a.session,
            wait: BridgeWait {
                request: a.request.id,
                bridge: a.request.bridge,
                kind: a.request.kind,
                key: a.key,
            },
        }
    }
}

fn matches(wait: &BridgeWait, r: &StoredRequest) -> bool {
    wait.request == r.id && wait.bridge == r.bridge && wait.kind == r.kind
}

fn open(r: &StoredRequest) -> bool {
    matches!(r.state, RequestState::Created | RequestState::Sent)
}

impl Requests for Tools {
    fn reask(&self, session: SessionRecord, wait: BridgeWait) -> BoxFuture<'_, Reasked> {
        let tx = self.links.changes().answers.get().cloned();
        let id = session.id;
        Box::pin(async move {
            self.store
                .call(move |s| {
                    let row = match s.agent_request(&id, &wait.key) {
                        Ok(Some(r)) if matches(&wait, &r) => r,
                        Ok(_) => return Ok(Reasked::Lost),
                        Err(_) => return Ok(Reasked::Unavailable),
                    };
                    if !open(&row)
                        && !tx.is_some_and(|tx| tx.send(Pending { session: id, wait }).is_ok())
                    {
                        return Ok(Reasked::Unavailable);
                    }
                    Ok(Reasked::Asked)
                })
                .await
                .unwrap_or(Reasked::Unavailable)
        })
    }
}

/// Read the first resolution, even if a public outcome later superseded a
/// failure. Only checked data is given to the model. Event bodies stay in
/// the store for events_get.
async fn read(
    store: &StoreHandle,
    p: Pending,
) -> Result<Option<(Data, serde_json::Value)>, StoreCallError> {
    store
        .call(move |s| {
            let Some(r) = s.agent_request(&p.session, &p.wait.key).map_err(|_| {
                armageddon_core::store::StoreError::Decode {
                    what: "agent request",
                    message: "read failed".into(),
                }
            })?
            else {
                return Ok(None);
            };
            if !matches(&p.wait, &r) || open(&r) {
                return Ok(None);
            }
            let value = match r.state {
                RequestState::Expired => json!({"error":"The request expired."}),
                RequestState::Failed => json!({"error":r.error}),
                _ => match r.outcome {
                    Some(o) if o.invalid_result.is_some() => {
                        json!({"error":"Invalid bridge result."})
                    }
                    Some(o) if o.result.is_some() => o.result.unwrap_or_default(),
                    _ if matches!(
                        r.kind.standard(),
                        Some(
                            StandardRequestKind::Scan
                                | StandardRequestKind::Search
                                | StandardRequestKind::Thread
                        )
                    ) =>
                    {
                        // Five batches for events_get. One extra id tells
                        // the agent when to narrow the search.
                        let ids = s.request_event_ids(&r.bridge, &r.id, 101)?;
                        let more = ids.len() > 100;
                        let refs: Vec<_> = ids
                            .into_iter()
                            .take(100)
                            .map(|id| json!({"bridge":r.bridge,"id":id}))
                            .collect();
                        json!({"events":refs,"more":more})
                    }
                    _ => json!({"completed":true}),
                },
            };
            let data = Data::from(value.clone());
            Ok(Some((data, value)))
        })
        .await
}

async fn answer(
    host: Host,
    store: StoreHandle,
    provenance: ProvenanceStore,
    p: Pending,
    slots: std::sync::Arc<tokio::sync::Semaphore>,
) {
    let mut delay = Duration::from_millis(50);
    loop {
        let Ok(permit) = slots.acquire().await else {
            return;
        };
        match read(&store, p.clone()).await {
            Ok(None) | Err(StoreCallError::Closed) => return,
            Ok(Some((data, raw))) => {
                provenance.record_value(&p.session, &raw);
                match host.bridge_answered(&p.session, p.wait.clone(), data).await {
                    Err(HostError::Busy | HostError::Store(_)) => {}
                    _ => return,
                }
            }
            Err(_) => tracing::error!("Could not recover a bridge answer. Retrying."),
        }
        drop(permit);
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(30));
    }
}

pub(super) async fn deliver(
    host: Host,
    store: StoreHandle,
    provenance: ProvenanceStore,
    mut rx: UnboundedReceiver<Pending>,
) {
    // Limit simultaneous result reads, as each can return up to 4 MiB.
    let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(8));
    let mut tasks = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            Some(p) = rx.recv() => {
                tasks.spawn(answer(host.clone(), store.clone(), provenance.clone(), p, slots.clone()));
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
            else => break,
        }
    }
}
