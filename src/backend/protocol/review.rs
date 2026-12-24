//! On-demand context for a person's review. These reads share the bridge's
//! request and outcome protocol but never go through agent dispatch.
use super::*;
use armageddon_bridge::client::PreparedRequest;
use p::{
    ErrorCode,
    requests::{ChangeDiffResult, RequestStatus},
};

const KIND: &str = "change.diff";
const CACHE_SIZE: usize = 16;

impl State {
    pub(crate) fn review_target(&self, q: &Proposal) -> Option<ReviewTarget> {
        if !matches!(&q.change, Change::Action(k) if k == "change.comment" || k == RESOLVE) {
            return None;
        }
        let (bridge, subject) = self.place(q)?;
        let basis = &q.payload["binding"]["basis"];
        let event = q.target_event();
        let fields = event.map_or(&basis["item"], |id| &basis[id.to_string()]);
        let head_sha = fields["head_sha"]
            .as_str()
            .or_else(|| self.event(event?)?.data.target["v1"]["fields"]["head_sha"].as_str())
            .filter(|sha| !sha.is_empty())
            .map(str::to_owned);
        Some(ReviewTarget {
            bridge,
            base: q.base,
            subject,
            head_sha,
        })
    }

    pub(crate) fn review_permission(&self, q: &Proposal) -> Option<Policy> {
        if self.demo
            || !(matches!(q.status, Status::Pending | Status::Countdown(_)) || q.failed_send())
        {
            return None;
        }
        let c = self.connection(self.carrier(q)?)?;
        if c.revision != q.base
            || c.wire.is_none()
            || !ready(c)
            || !c.reads.iter().any(|k| k == KIND)
        {
            return None;
        }
        match c.policy(KIND, true) {
            policy @ (Policy::Always | Policy::Ask) => Some(policy),
            _ => None,
        }
    }
}

impl Engine {
    pub(in crate::backend) fn review_diff(&mut self, id: Id, revision: u64, explicit: bool) {
        let s = &self.state;
        let Some(q) = s.proposal(id).filter(|q| q.revision == revision) else {
            return;
        };
        let Some(target) = s.review_target(q) else {
            return;
        };
        let Some(policy) = s.review_permission(q) else {
            return;
        };
        if self.halted
            || self.closing.load(Ordering::Acquire)
            || policy == Policy::Ask && !explicit
            || s.check_dispatch(q).is_err()
        {
            return;
        }
        if q.reply.is_none() {
            let position = calls::form(&q.body)
                .ok()
                .and_then(|mut form| form.remove("position"));
            if position
                .and_then(|v| serde_json::from_value::<p::payloads::Position>(v).ok())
                .is_none()
            {
                return;
            }
        }
        let at = now();
        let busy = |d: &ReviewDiff| matches!(d.state, DiffState::Loading { until } if until > at);
        let mut next = (**s).clone();
        let cache = &mut next.review_diffs;
        if let Some(i) = cache.iter().position(|d| d.target == target) {
            if !explicit
                || busy(&cache[i])
                || matches!(cache[i].state, DiffState::Ready(_) | DiffState::HeadChanged)
            {
                return;
            }
            cache.remove(i);
        } else if cache.len() >= CACHE_SIZE {
            let Some(i) = cache.iter().position(|d| !busy(d)) else {
                return;
            };
            cache.remove(i);
        }

        let bridge = target.bridge;
        let Some(c) = s.connection(bridge) else {
            return;
        };
        let Some(hello) = c.wire.as_ref().and_then(|w| w.hello.as_ref()) else {
            return;
        };
        let Ok(call) = calls::declared_request(hello, KIND, json!({"ref":target.subject})) else {
            return;
        };
        if target::problem(c, &json!({"request":call})).is_some() {
            return;
        }
        let (Ok(client), Ok(req)) = (self.protocol.client(c), PreparedRequest::new(&call)) else {
            return;
        };
        let request = call.request_id;
        cache.push(ReviewDiff {
            target,
            request: request.clone(),
            state: DiffState::Loading { until: at + 120 },
        });
        self.publish(next);
        self.protocol.schedule(bridge, async move {
            Push::ReviewReply(request, calls::read(client, req).await)
        });
    }
}

pub(super) fn failed(s: &mut State, id: Id, request: &p::RequestId) {
    if let Some(entry) = s
        .review_diffs
        .iter_mut()
        .find(|d| d.target.bridge == id && &d.request == request)
        && matches!(entry.state, DiffState::Loading { .. })
    {
        entry.state = DiffState::Unavailable;
    }
}

pub(super) fn outcome(
    s: &mut State,
    id: Id,
    r: &p::RequestOutcome,
) -> Option<Result<(), ErrorCode>> {
    let i = s
        .review_diffs
        .iter()
        .position(|d| d.target.bridge == id && d.request == r.request_id)?;
    let entry = &s.review_diffs[i];
    if !matches!(entry.state, DiffState::Loading { .. }) {
        return Some(Ok(()));
    }
    let state = if r.status == RequestStatus::Failed {
        DiffState::Unavailable
    } else if let Some(diff) = checked(s, &entry.target, r) {
        if !entry.target.matches_head(diff.head_sha.as_str()) {
            DiffState::HeadChanged
        } else if p::review_diff::Index::new(&diff.files).is_err() {
            DiffState::Unavailable
        } else {
            DiffState::Ready(Arc::new(diff))
        }
    } else {
        s.review_diffs[i].state = DiffState::Unavailable;
        return Some(Err(ErrorCode::InvalidField));
    };
    s.review_diffs[i].state = state;
    Some(Ok(()))
}

fn checked(s: &State, target: &ReviewTarget, r: &p::RequestOutcome) -> Option<ChangeDiffResult> {
    let c = s
        .connection(target.bridge)
        .filter(|c| c.revision == target.base)?;
    let hello = c.wire.as_ref()?.hello.as_ref()?;
    let decl = hello
        .request_kinds
        .iter()
        .find(|d| d.kind.as_str() == KIND)?;
    calls::validate(decl.result_schema.as_ref(), r.result.as_ref()?.as_value()).ok()?;
    r.result_as().and_then(Result::ok)
}
