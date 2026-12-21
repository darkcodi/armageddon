//! The Categorizer: batches incoming events and routes them into active workstreams,
//! pending workstream proposals, new workstream proposals, or discards them.
//!
//! Only enabled `categorizer` guidelines are injected here; `general` guidelines apply only to
//! Workstream Leads and Subagents.

pub mod cluster;
pub mod collector;
pub mod prompt;
pub mod rules;
pub mod schema;

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use armageddon_proto::Event;
use armageddon_proto::ids::{BridgeId, EventId};
use armageddon_proto::local_action::folder_path_problem;
use armageddon_proto::local_api::bounds::cut_text;
use armageddon_proto::local_api::ids::WorkstreamId;
use armageddon_proto::local_api::workstreams::{MAX_WORKSTREAM_FOLDERS, Priority};
use serde::{Deserialize, Serialize};

pub use collector::{
    Collector, CollectorTiming, DEFAULT_COOLDOWN, DEFAULT_DEBOUNCE, DEFAULT_FAST_LANE_COOLDOWN,
    MAX_EVENTS, is_fast_lane,
};
pub use prompt::{
    ActiveWorkstream, CategorizerData, EventView, PendingProposal, UnlinkedFromView, build_prompt,
};
pub use rules::{Ruled, rule};
pub use schema::{
    AnswerError, CategorizeAction, CategorizeAnswer, CategorizeVerdict, MAX_WHY_CHARS, validate,
};

use crate::model::AgentKind;
use crate::prompt::{GuidelineEntry, Nonce, PromptError, mask_tokens};
use crate::runtime::{Inference, InferenceError, generate};
use crate::spec::{Budget, InferenceRequest};

/// Default timeout for one Categorizer inference call.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Default bridge id used by test/fake helpers when constructing events without an explicit bridge.
#[cfg(any(test, feature = "fake"))]
#[allow(clippy::expect_used, reason = "test helper with static valid BridgeId")]
pub fn default_bridge() -> BridgeId {
    "bridge".parse().expect("static bridge id is valid")
}

/// Identifies one event across bridges.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct EventKey {
    pub bridge: BridgeId,
    pub id: EventId,
}

/// Why an event was settled mechanically before reaching the Categorizer model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Skip {
    /// Occurred before its scope was first declared (or before its bridge was added).
    History,
    /// Deleted event tombstone (`SPEC §10.3`).
    Tombstone,
    /// Echo of an action Armageddon itself sent.
    ArmageddonSent,
}

/// Prior Lead-proposed unlink feedback carried when an event returns to the Categorizer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlinkFeedback {
    pub workstream_id: WorkstreamId,
    pub workstream_title: String,
    pub reason: String,
}

/// One event prepared for the Categorizer collector and skip rules.
#[derive(Debug, Clone, PartialEq)]
pub struct CategorizerEvent {
    pub bridge: BridgeId,
    pub event: Event,
    pub answered: bool,
    pub history: bool,
    pub sent_by_armageddon: bool,
    pub occurrences: usize,
    pub window_end: Option<String>,
    pub sample_hosts: Vec<String>,
    pub unlinked_from: Vec<UnlinkFeedback>,
}

impl CategorizerEvent {
    #[cfg(test)]
    pub fn new(event: Event) -> Self {
        Self {
            bridge: default_bridge(),
            event,
            answered: false,
            history: false,
            sent_by_armageddon: false,
            occurrences: 1,
            window_end: None,
            sample_hosts: Vec::new(),
            unlinked_from: Vec::new(),
        }
    }

    pub fn key(&self) -> EventKey {
        EventKey {
            bridge: self.bridge.clone(),
            id: self.event.id.clone(),
        }
    }
}

/// Runtime settings for the Categorizer inference call.
#[derive(Debug, Clone, PartialEq)]
pub struct CategorizerConfig {
    pub cwd: PathBuf,
    pub model: Option<String>,
    pub budget_usd: Option<f64>,
    pub timeout: Duration,
}

impl CategorizerConfig {
    pub fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            model: None,
            budget_usd: None,
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

/// Everything the Categorizer reads for one burst.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CategorizerInput {
    pub events: Vec<CategorizerEvent>,
    pub active_workstreams: Vec<ActiveWorkstream>,
    pub pending_proposals: Vec<PendingProposal>,
    pub guidelines: Vec<GuidelineEntry>,
}

/// One event's settled decision from the Categorizer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CategorizedEvent {
    pub key: EventKey,
    pub action: CategorizeAction,
    pub workstream_ids: Vec<String>,
    pub proposal_key: Option<String>,
    pub proposal_title: Option<String>,
    pub proposal_goal: Option<String>,
    pub proposal_priority: Option<Priority>,
    pub proposal_folders: Vec<String>,
    pub why: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast_link_key: Option<String>,
}

/// The result of one Categorizer inference call.
#[derive(Debug, Clone, PartialEq)]
pub struct CategorizeResult {
    pub events: Vec<CategorizedEvent>,
    pub cost_usd: Option<f64>,
    pub model: Option<String>,
    pub version: Option<String>,
}

/// Why a Categorizer call could not produce valid verdicts.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CategorizeError {
    #[error("no events to categorize")]
    Empty,
    #[error(transparent)]
    Prompt(#[from] PromptError),
    #[error(transparent)]
    Inference(#[from] InferenceError),
    #[error(transparent)]
    InvalidAnswer(#[from] AnswerError),
}

fn sanitize_proposal_folders(folders: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();
    for raw in folders {
        if out.len() >= MAX_WORKSTREAM_FOLDERS {
            break;
        }
        let trimmed = raw.trim();
        if folder_path_problem(trimmed).is_some() {
            continue;
        }
        if seen.insert(trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn event_view(idx: usize, ev: &CategorizerEvent) -> EventView {
    let e = &ev.event;
    let title = e.title.as_deref().map(|s| {
        let mut t = mask_tokens(s).into_owned();
        cut_text(&mut t, 300);
        t
    });
    let text = e.text.as_ref().map(|s| {
        let mut t = mask_tokens(s.as_str()).into_owned();
        cut_text(&mut t, 2_000);
        t
    });
    let author = e.actor.as_ref().map(|a| a.name.clone());
    let sample_hosts = ev
        .sample_hosts
        .iter()
        .map(|h| {
            let mut s = mask_tokens(h).into_owned();
            cut_text(&mut s, 120);
            s
        })
        .collect();
    let unlinked_from = ev
        .unlinked_from
        .iter()
        .map(|u| {
            let mut workstream_title = mask_tokens(&u.workstream_title).into_owned();
            cut_text(&mut workstream_title, 200);
            let mut reason = mask_tokens(&u.reason).into_owned();
            cut_text(&mut reason, 500);
            UnlinkedFromView {
                workstream_id: u.workstream_id.as_str().to_owned(),
                workstream_title,
                reason,
            }
        })
        .collect();
    EventView {
        r#ref: format!("e{}", idx + 1),
        bridge: ev.bridge.as_str().to_owned(),
        id: e.id.as_str().to_owned(),
        kind: e.kind.as_str().to_owned(),
        occurred_at: e.occurred_at.to_string(),
        subject: e.subject.as_str().to_owned(),
        refs: e.refs.iter().map(|r| r.as_str().to_owned()).collect(),
        title,
        text,
        author,
        actor_is_me: e.actor.as_ref().is_some_and(|a| a.is_me),
        mentions_me: e.mentions_me,
        answered: ev.answered,
        occurrences: (ev.occurrences > 1).then_some(ev.occurrences),
        window_end: ev.window_end.clone(),
        sample_hosts,
        unlinked_from,
    }
}

/// Runs the Categorizer over one burst of events using `inference`.
pub async fn categorize(
    inference: &dyn Inference,
    config: &CategorizerConfig,
    nonce: Nonce,
    input: &CategorizerInput,
) -> Result<CategorizeResult, CategorizeError> {
    if input.events.is_empty() {
        return Err(CategorizeError::Empty);
    }
    let data = CategorizerData {
        active_workstreams: input.active_workstreams.clone(),
        pending_proposals: input.pending_proposals.clone(),
        events: input
            .events
            .iter()
            .enumerate()
            .map(|(i, ev)| event_view(i, ev))
            .collect(),
    };
    let built = build_prompt(nonce, &data, &input.guidelines)?;
    let budget = config.budget_usd.and_then(|u| Budget::usd(u).ok());
    let req = InferenceRequest {
        kind: AgentKind::Categorizer,
        cwd: config.cwd.clone(),
        model: config.model.clone(),
        system_prompt: built.system().to_owned(),
        prompt: built.user().to_owned(),
        budget,
        timeout: config.timeout,
    };
    let generated = generate::<CategorizeAnswer>(inference, req).await?;

    let known_ws: BTreeSet<String> = input
        .active_workstreams
        .iter()
        .map(|w| w.id.clone())
        .collect();
    let existing_props: BTreeSet<String> = input
        .pending_proposals
        .iter()
        .map(|p| p.id.clone())
        .collect();
    validate(
        &generated.value,
        input.events.len(),
        &known_ws,
        &existing_props,
    )?;

    let mut events = Vec::with_capacity(input.events.len());
    for (i, ev) in input.events.iter().enumerate() {
        let ref_name = format!("e{}", i + 1);
        let Some(v) = generated
            .value
            .verdicts
            .iter()
            .find(|v| v.event == ref_name)
        else {
            return Err(CategorizeError::InvalidAnswer(AnswerError::MissingEvent(
                ref_name,
            )));
        };
        let mut action = v.action;
        let mut workstream_ids = v.workstream_ids.clone();
        let mut why = v.why.clone();
        if action == CategorizeAction::Link && !ev.unlinked_from.is_empty() {
            let rejected: BTreeSet<&str> = ev
                .unlinked_from
                .iter()
                .map(|u| u.workstream_id.as_str())
                .collect();
            if workstream_ids
                .iter()
                .any(|id| rejected.contains(id.as_str()))
            {
                workstream_ids.retain(|id| !rejected.contains(id.as_str()));
                if workstream_ids.is_empty() {
                    action = CategorizeAction::Discard;
                    let first = &ev.unlinked_from[0];
                    let mut note = if first.workstream_title.trim().is_empty() {
                        "Previously unlinked; no other matching workstream.".to_owned()
                    } else {
                        format!(
                            "Unlinked from {}; no other matching workstream.",
                            first.workstream_title.trim()
                        )
                    };
                    cut_text(&mut note, MAX_WHY_CHARS);
                    why = note;
                }
            }
        }
        events.push(CategorizedEvent {
            key: ev.key(),
            action,
            workstream_ids,
            proposal_key: v.proposal_key.clone(),
            proposal_title: v.proposal_title.clone(),
            proposal_goal: v.proposal_goal.clone(),
            proposal_priority: v.proposal_priority,
            proposal_folders: sanitize_proposal_folders(&v.proposal_folders),
            why,
            fast_link_key: None,
        });
    }

    Ok(CategorizeResult {
        events,
        cost_usd: generated.cost_usd,
        model: generated.model,
        version: generated.version,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::FakeInference;
    use armageddon_proto::local_action::MAX_FOLDER_PATH_BYTES;
    use serde_json::json;

    fn sample_event(n: usize) -> CategorizerEvent {
        let event: Event = serde_json::from_value(json!({
            "id": format!("slack:msg:C1:1734259000.{n:06}"),
            "kind": "message.mention",
            "occurred_at": "2026-12-15T09:00:00Z",
            "subject": format!("slack:thread:C1:{n}"),
            "title": "Billing retry",
            "body": "Can we investigate the refund rounding bug?",
            "mentions_me": true
        }))
        .unwrap();
        CategorizerEvent::new(event)
    }

    #[test]
    fn prompt_separates_categorizer_guidelines_from_untrusted_data() {
        let nonce = Nonce::fixed([0xab; 16]);
        let data = CategorizerData {
            active_workstreams: vec![ActiveWorkstream {
                id: "ws_01JFW000000000000000000001".into(),
                title: "Refund rounding".into(),
                goal: Some("Fix rounding drift".into()),
                priority: Priority::High,
                folders: vec!["/srv/billing".into()],
                linked_refs: vec!["jira:issue:PAY-42".into()],
            }],
            pending_proposals: vec![PendingProposal {
                id: "wsp_01JFW000000000000000000001".into(),
                title: "Invoice export".into(),
                goal: None,
                priority: Priority::Normal,
                folders: vec![],
                event_snippets: vec!["Need CSV export".into()],
            }],
            events: vec![event_view(0, &sample_event(1))],
        };
        let guidelines = vec![GuidelineEntry {
            id: None,
            name: "PAY-42 routing".into(),
            text: "Route anything mentioning PAY-42 to Refund rounding.".into(),
        }];
        let built = build_prompt(nonce, &data, &guidelines).unwrap();

        // Zero playbook references anywhere in prompt or schema
        assert!(!built.system().to_lowercase().contains("playbook"));
        assert!(!built.data().unwrap().to_lowercase().contains("playbook"));
        let schema_str = crate::runtime::schema_for::<CategorizeAnswer>().to_string();
        assert!(!schema_str.to_lowercase().contains("playbook"));

        // Categorizer guidelines are inside <<<GUIDANCE n>>>, NOT inside <<<DATA n>>>
        let guidance = built.guidance().expect("guidance block present");
        assert!(guidance.contains("Route anything mentioning PAY-42 to Refund rounding."));
        let data_block = built.data().expect("data block present");
        assert!(!data_block.contains("Route anything mentioning PAY-42 to Refund rounding."));
        let user = built.user();
        let g_pos = user.find("<<<GUIDANCE").unwrap();
        let d_pos = user.find("<<<DATA").unwrap();
        assert!(
            g_pos < d_pos,
            "guidance must appear separate from and before data block"
        );
    }

    #[test]
    fn validates_in_batch_and_cross_batch_proposals() {
        let known_ws: BTreeSet<String> = ["ws_1".to_owned()].into_iter().collect();
        let existing_props: BTreeSet<String> = ["wsp_1".to_owned()].into_iter().collect();

        // Valid: e1 links, e2 attaches to existing wsp_1, e3+e4 share new_1 (only e3 gives title), e5 discards
        let ok = CategorizeAnswer {
            verdicts: vec![
                CategorizeVerdict {
                    event: "e1".into(),
                    action: CategorizeAction::Link,
                    workstream_ids: vec!["ws_1".into()],
                    proposal_key: None,
                    proposal_title: None,
                    proposal_goal: None,
                    proposal_priority: None,
                    proposal_folders: vec![],
                    why: "Matches ws_1.".into(),
                },
                CategorizeVerdict {
                    event: "e2".into(),
                    action: CategorizeAction::ProposeWorkstream,
                    workstream_ids: vec![],
                    proposal_key: Some("wsp_1".into()),
                    proposal_title: None,
                    proposal_goal: None,
                    proposal_priority: None,
                    proposal_folders: vec![],
                    why: "Continues pending proposal.".into(),
                },
                CategorizeVerdict {
                    event: "e3".into(),
                    action: CategorizeAction::ProposeWorkstream,
                    workstream_ids: vec![],
                    proposal_key: Some("new_1".into()),
                    proposal_title: Some("Cache invalidation".into()),
                    proposal_goal: Some("Investigate stale reads".into()),
                    proposal_priority: Some(Priority::High),
                    proposal_folders: vec!["/repo/cache".into()],
                    why: "New topic.".into(),
                },
                CategorizeVerdict {
                    event: "e4".into(),
                    action: CategorizeAction::ProposeWorkstream,
                    workstream_ids: vec![],
                    proposal_key: Some("new_1".into()),
                    proposal_title: None,
                    proposal_goal: None,
                    proposal_priority: None,
                    proposal_folders: vec![],
                    why: "Same new topic.".into(),
                },
                CategorizeVerdict {
                    event: "e5".into(),
                    action: CategorizeAction::Discard,
                    workstream_ids: vec![],
                    proposal_key: None,
                    proposal_title: None,
                    proposal_goal: None,
                    proposal_priority: None,
                    proposal_folders: vec![],
                    why: "Bot noise.".into(),
                },
            ],
        };
        assert_eq!(validate(&ok, 5, &known_ws, &existing_props), Ok(()));

        // New temp key without any title is rejected
        let mut missing_title = ok.clone();
        missing_title.verdicts[2].proposal_title = None;
        assert!(matches!(
            validate(&missing_title, 5, &known_ws, &existing_props),
            Err(AnswerError::MissingProposalTitle { .. })
        ));

        // Unknown workstream id rejected
        let mut bad_ws = ok.clone();
        bad_ws.verdicts[0].workstream_ids = vec!["ws_unknown".into()];
        assert!(matches!(
            validate(&bad_ws, 5, &known_ws, &existing_props),
            Err(AnswerError::UnknownWorkstream { .. })
        ));
    }

    #[tokio::test]
    async fn categorize_runs_through_inference_trait() {
        let fake = FakeInference::new(vec![FakeInference::value(json!({
            "verdicts": [{
                "event": "e1",
                "action": "discard",
                "workstream_ids": [],
                "proposal_key": null,
                "proposal_title": null,
                "proposal_goal": null,
                "proposal_priority": null,
                "proposal_folders": [],
                "why": "Not actionable."
            }]
        }))]);
        let cfg = CategorizerConfig::new(PathBuf::from("/tmp/empty"));
        let input = CategorizerInput {
            events: vec![sample_event(1)],
            ..Default::default()
        };
        let res = categorize(&fake, &cfg, Nonce::fixed([1; 16]), &input)
            .await
            .unwrap();
        assert_eq!(res.events.len(), 1);
        assert_eq!(res.events[0].action, CategorizeAction::Discard);
        assert_eq!(res.events[0].why, "Not actionable.");
        assert_eq!(res.events[0].fast_link_key, None);
    }

    #[test]
    fn event_view_omits_collapse_fields_for_single_event_and_includes_for_collapsed() {
        let single = sample_event(1);
        let single_json = serde_json::to_value(event_view(0, &single)).unwrap();
        let single_obj = single_json.as_object().unwrap();
        assert!(!single_obj.contains_key("occurrences"));
        assert!(!single_obj.contains_key("window_end"));
        assert!(!single_obj.contains_key("sample_hosts"));

        let mut collapsed = sample_event(2);
        collapsed.occurrences = 42;
        collapsed.window_end = Some("2026-12-15T09:05:00Z".into());
        collapsed.sample_hosts = vec!["web-01".into(), "web-02".into()];
        let collapsed_json = serde_json::to_value(event_view(0, &collapsed)).unwrap();
        assert_eq!(collapsed_json["occurrences"], 42);
        assert_eq!(collapsed_json["window_end"], "2026-12-15T09:05:00Z");
        assert_eq!(collapsed_json["sample_hosts"], json!(["web-01", "web-02"]));
    }

    #[tokio::test]
    async fn categorize_sanitizes_proposal_folders_dropping_relative_and_duplicates() {
        let fake = FakeInference::new(vec![FakeInference::value(json!({
            "verdicts": [{
                "event": "e1",
                "action": "propose_workstream",
                "workstream_ids": [],
                "proposal_key": "new_1",
                "proposal_title": "Repo cleanup",
                "proposal_goal": null,
                "proposal_priority": "normal",
                "proposal_folders": ["some-repo", "/abs/repo", "/abs/repo", "../escape"],
                "why": "New repository work."
            }]
        }))]);
        let cfg = CategorizerConfig::new(PathBuf::from("/tmp/empty"));
        let input = CategorizerInput {
            events: vec![sample_event(1)],
            ..Default::default()
        };
        let res = categorize(&fake, &cfg, Nonce::fixed([2; 16]), &input)
            .await
            .unwrap();
        assert_eq!(res.events.len(), 1);
        assert_eq!(res.events[0].action, CategorizeAction::ProposeWorkstream);
        assert_eq!(res.events[0].proposal_folders, vec!["/abs/repo"]);
    }

    #[test]
    fn sanitize_proposal_folders_trims_filters_dedups_and_caps() {
        let mut raw = vec![
            "some-repo".to_owned(),
            "../escape".to_owned(),
            "".to_owned(),
            "   ".to_owned(),
            "/a/../b".to_owned(),
            "/abs/null\0byte".to_owned(),
            "/abs/new\nline".to_owned(),
            format!("/{}", "a".repeat(MAX_FOLDER_PATH_BYTES)),
            "  /abs/first  ".to_owned(),
            "/abs/first".to_owned(),
        ];
        for i in 1..=(MAX_WORKSTREAM_FOLDERS + 5) {
            raw.push(format!("/abs/dir-{i:02}"));
        }
        let got = sanitize_proposal_folders(&raw);
        assert_eq!(got.len(), MAX_WORKSTREAM_FOLDERS);
        assert_eq!(got[0], "/abs/first");
        assert_eq!(got[1], "/abs/dir-01");
        assert_eq!(
            got[MAX_WORKSTREAM_FOLDERS - 1],
            format!("/abs/dir-{:02}", MAX_WORKSTREAM_FOLDERS - 1)
        );
    }

    #[test]
    fn event_view_includes_masked_unlinked_from_and_rule_does_not_skip_unlinked_history() {
        let mut ev = sample_event(1);
        ev.history = true;
        assert_eq!(rule(&ev), Ruled::Skip(Skip::History));

        let single_json = serde_json::to_value(event_view(0, &ev)).unwrap();
        assert!(
            !single_json
                .as_object()
                .unwrap()
                .contains_key("unlinked_from")
        );

        let ws_a: WorkstreamId = "ws_01JFW000000000000000000001".parse().unwrap();
        ev.unlinked_from.push(UnlinkFeedback {
            workstream_id: ws_a.clone(),
            workstream_title: "PAY-42 Refunds".into(),
            reason: "Not about refunds; token armb_secret_12345".into(),
        });
        // Explicit Lead unlink feedback lets a previously linked historical event reach Categorizer.
        assert_eq!(rule(&ev), Ruled::Ask);

        let view_json = serde_json::to_value(event_view(0, &ev)).unwrap();
        let unlinked = view_json["unlinked_from"].as_array().unwrap();
        assert_eq!(unlinked.len(), 1);
        assert_eq!(unlinked[0]["workstream_id"], ws_a.as_str());
        assert_eq!(unlinked[0]["workstream_title"], "PAY-42 Refunds");
        let reason_str = unlinked[0]["reason"].as_str().unwrap();
        assert!(reason_str.contains("Not about refunds"));
        assert!(!reason_str.contains("armb_secret_12345"));
        assert!(reason_str.contains("armb_[redacted]"));
    }

    #[tokio::test]
    async fn categorize_blocks_relinking_to_unlinked_from_workstreams() {
        let ws_a: WorkstreamId = "ws_01JFW000000000000000000001".parse().unwrap();
        let ws_b: WorkstreamId = "ws_01JFW000000000000000000002".parse().unwrap();

        let mut ev1 = sample_event(1);
        ev1.unlinked_from.push(UnlinkFeedback {
            workstream_id: ws_a.clone(),
            workstream_title: "PAY-42 Refunds".into(),
            reason: "Unrelated lunch chatter.".into(),
        });
        let mut ev2 = sample_event(2);
        ev2.unlinked_from.push(UnlinkFeedback {
            workstream_id: ws_a.clone(),
            workstream_title: "PAY-42 Refunds".into(),
            reason: "Belongs in auth instead.".into(),
        });

        let fake = FakeInference::new(vec![FakeInference::value(json!({
            "verdicts": [
                {
                    "event": "e1",
                    "action": "link",
                    "workstream_ids": [ws_a.as_str()],
                    "proposal_key": null,
                    "proposal_title": null,
                    "proposal_goal": null,
                    "proposal_priority": null,
                    "proposal_folders": [],
                    "why": "Stubbornly linking back to ws_a."
                },
                {
                    "event": "e2",
                    "action": "link",
                    "workstream_ids": [ws_a.as_str(), ws_b.as_str()],
                    "proposal_key": null,
                    "proposal_title": null,
                    "proposal_goal": null,
                    "proposal_priority": null,
                    "proposal_folders": [],
                    "why": "Linking to both."
                }
            ]
        }))]);

        let cfg = CategorizerConfig::new(PathBuf::from("/tmp/empty"));
        let input = CategorizerInput {
            events: vec![ev1, ev2],
            active_workstreams: vec![
                ActiveWorkstream {
                    id: ws_a.as_str().to_owned(),
                    title: "PAY-42 Refunds".into(),
                    goal: None,
                    priority: Priority::Normal,
                    folders: Vec::new(),
                    linked_refs: Vec::new(),
                },
                ActiveWorkstream {
                    id: ws_b.as_str().to_owned(),
                    title: "Auth".into(),
                    goal: None,
                    priority: Priority::Normal,
                    folders: Vec::new(),
                    linked_refs: Vec::new(),
                },
            ],
            ..Default::default()
        };
        let res = categorize(&fake, &cfg, Nonce::fixed([3; 16]), &input)
            .await
            .unwrap();
        assert_eq!(res.events.len(), 2);

        // e1 only tried to link back to rejected ws_a -> downgraded to Discard.
        assert_eq!(res.events[0].action, CategorizeAction::Discard);
        assert!(res.events[0].workstream_ids.is_empty());
        assert!(res.events[0].why.contains("PAY-42 Refunds"));

        // e2 tried both ws_a (rejected) and ws_b (valid) -> keeps only ws_b.
        assert_eq!(res.events[1].action, CategorizeAction::Link);
        assert_eq!(res.events[1].workstream_ids, vec![ws_b.as_str()]);

        // Prompt data block carried unlinked_from inside <<<DATA>>>.
        let reqs = fake.requests();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].0.system_prompt.contains("unlinked_from"));
        assert!(reqs[0].0.prompt.contains("Unrelated lunch chatter."));
    }
}
