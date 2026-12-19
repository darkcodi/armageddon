//! The local API's contract against `fixtures/local_api/`, the examples the daemon and the app
//! both build against; the capability table; and the line limits.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use armageddon_proto::Revision;
use armageddon_proto::local_api::agents::SessionState;
use armageddon_proto::local_api::agents::asks::AskRow;
use armageddon_proto::local_api::agents::transcript::Entry;
use armageddon_proto::local_api::attention::{
    Attention, BreakThrough, FocusOn, SetAttention, Show, StartFocus,
};
use armageddon_proto::local_api::bridges::{
    BridgeStatus, DaemonEvent, Event, LogLine, NewCommand, NewEnvVar, NewMode, PutSettings,
};
use armageddon_proto::local_api::briefings::{Briefing, BriefingKind, BriefingsDue, NeedsYou};
use armageddon_proto::local_api::method::Call;
use armageddon_proto::local_api::search::{SearchHits, SearchQuery};
use armageddon_proto::local_api::wire::{LineError, encode_line_capped};
use armageddon_proto::local_api::{
    API_VERSION, ApiError, ApiErrorCode, BridgeToken, Capability, ClientHello, ClientKind, Inbox,
    Incoming, KeyringFailure, LineSplitter, MAX_LINE, Method, Params, Proposal, ProposalBrief,
    Push, RegenerationRecovery, Request, Response, ServerLine, Subscribed, encode_line, read_line,
    read_line_capped,
};
use armageddon_proto::settings::{Secret, SettingsPut};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local_api")
}

fn read(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Every `.json` in `dir`, by its name without `.json`.
fn files(dir: &str) -> Vec<(String, Value)> {
    let mut found: Vec<_> = fs::read_dir(fixtures().join(dir))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .map(|path| {
            let stem = path.file_stem().unwrap().to_string_lossy().into_owned();
            (stem, read(&path))
        })
        .collect();
    found.sort_by(|a, b| a.0.cmp(&b.0));
    found
}

/// `value` read as `T` and written back: what a fixture must survive unchanged.
fn again<T: Serialize + DeserializeOwned>(value: &Value) -> Value {
    let typed: T = serde_json::from_value(value.clone())
        .unwrap_or_else(|e| panic!("{e}\n{}", serde_json::to_string_pretty(value).unwrap()));
    serde_json::to_value(&typed).unwrap()
}

fn same<T: Serialize + DeserializeOwned>(value: &Value, what: &str) {
    let back = again::<T>(value);
    assert_eq!(
        &back,
        value,
        "{what} doesn't survive a round trip: got\n{}",
        serde_json::to_string_pretty(&back).unwrap()
    );
}

/// A result, through its method's result type.
fn result_again(method: Method, value: &Value) -> Value {
    fn of<C: Call>(value: &Value) -> Value {
        again::<C::Result>(value)
    }
    use armageddon_proto::local_api::activity::ListActivity;
    use armageddon_proto::local_api::agents::asks::{
        AnswerPermission, AnswerQuestion, GetWaitingAsk,
    };
    use armageddon_proto::local_api::agents::assistant::{Ask, GetAskDetails, GetAssistant};
    use armageddon_proto::local_api::agents::coder::{ApplyCoderProject, GetCoderProjects};
    use armageddon_proto::local_api::agents::incident::{
        ApplyIncidentSettings, GetIncidentSettings,
    };
    use armageddon_proto::local_api::agents::live::{HandBack, LiveStarted, OpenLive};
    use armageddon_proto::local_api::agents::review::{ApplyReviewProject, GetReviewProjects};
    use armageddon_proto::local_api::agents::settings::{GetAgentSettings, PutAgentSettings};
    use armageddon_proto::local_api::agents::transcript::{GetTranscript, SendMessage};
    use armageddon_proto::local_api::agents::{
        GetAgent, Investigate, ListAgents, RetryAgent, StopAgent,
    };
    use armageddon_proto::local_api::attention::*;
    use armageddon_proto::local_api::autonomy::{
        ApplyAutonomy, GetAutonomy, RemoveOverride, SetAutonomy,
    };
    use armageddon_proto::local_api::bridges::*;
    use armageddon_proto::local_api::briefings::{GetBriefing, SeenBriefing};
    use armageddon_proto::local_api::coverage::GetCoverage;
    use armageddon_proto::local_api::dev::DevPropose;
    use armageddon_proto::local_api::events::{GetEvent, SearchEvents};
    use armageddon_proto::local_api::pins::{ListPins, PressPin, UnpinPin};
    use armageddon_proto::local_api::proposals::*;
    use armageddon_proto::local_api::recent::{CheckAction, GetRecent};
    use armageddon_proto::local_api::rules::{
        AddMemory, AddRule, EditMemory, EditRule, GetMemoryHistory, GetRuleHistory, ListRules,
        RemoveMemory, RemoveRule, SetRuleEnabled, UndoMemory, UndoRule,
    };
    use armageddon_proto::local_api::search::SearchQuery;
    use armageddon_proto::local_api::status::GetStatus;
    use armageddon_proto::local_api::topics::{Subscribe, Unsubscribe};
    use armageddon_proto::local_api::triage::{
        DismissTriageEvent, GetEventTriage, ListTriageEvents,
    };
    use armageddon_proto::local_api::workstreams::*;
    match method {
        Method::Hello => of::<ClientHello>(value),
        Method::Status => of::<GetStatus>(value),
        Method::BridgesList => of::<ListBridges>(value),
        Method::BridgesGet => of::<GetBridge>(value),
        Method::BridgesRegister => of::<RegisterBridge>(value),
        Method::BridgesUpdate => of::<UpdateBridge>(value),
        Method::BridgesEditConnection => of::<EditConnection>(value),
        Method::BridgesSetEnabled => of::<SetBridgeEnabled>(value),
        Method::BridgesRegenerateToken => of::<RegenerateToken>(value),
        Method::BridgesRemove => of::<RemoveBridge>(value),
        Method::BridgesToken => of::<RevealToken>(value),
        Method::BridgesTest => of::<TestBridge>(value),
        Method::BridgesScanNow => of::<ScanNow>(value),
        Method::BridgesRestart => of::<RestartBridge>(value),
        Method::BridgesLog => of::<GetBridgeLog>(value),
        Method::BridgesSettingsGet => of::<GetSettings>(value),
        Method::BridgesSettingsPut => of::<PutSettings>(value),
        Method::Coverage => of::<GetCoverage>(value),
        Method::EventsSearch => of::<SearchEvents>(value),
        Method::EventsGet => of::<GetEvent>(value),
        Method::EventsTriage => of::<GetEventTriage>(value),
        Method::TriageList => of::<ListTriageEvents>(value),
        Method::TriageDismissEvent => of::<DismissTriageEvent>(value),
        // The snapshot is a `Value` until it is read as its topic's type.
        Method::Subscribe => {
            let _: fn(&Value) -> Value = of::<Subscribe>;
            let subscribed: Subscribed = serde_json::from_value(value.clone()).unwrap();
            let snapshot = subscribed.snapshot().unwrap();
            serde_json::to_value(Subscribed::new(subscribed.seq, &snapshot).unwrap()).unwrap()
        }
        Method::Unsubscribe => of::<Unsubscribe>(value),
        Method::WorkstreamsList => of::<ListWorkstreams>(value),
        Method::WorkstreamsGet => of::<GetWorkstream>(value),
        Method::WorkstreamsTimeline => of::<GetTimeline>(value),
        Method::ProposalsGet => of::<GetProposal>(value),
        Method::ProposalsList => of::<ListProposals>(value),
        Method::ActivityList => of::<ListActivity>(value),
        Method::AutonomyGet => of::<GetAutonomy>(value),
        Method::BridgesRecent => of::<GetRecent>(value),
        Method::ProposalsDefer => of::<DeferProposal>(value),
        Method::ProposalsReject => of::<RejectProposal>(value),
        Method::ProposalsDismiss => of::<DismissProposal>(value),
        Method::ProposalsRestore => of::<RestoreProposal>(value),
        Method::ProposalsFeedback => of::<SendFeedback>(value),
        Method::ProposalsCancelCountdown => of::<CancelCountdown>(value),
        Method::ProposalsSaveDraft => of::<SaveDraft>(value),
        Method::ProposalsRecheck => of::<Recheck>(value),
        Method::WorkstreamsNote => of::<AddNote>(value),
        Method::WorkstreamsWatch => of::<AddWatch>(value),
        Method::WorkstreamsMarkLooked => of::<MarkLooked>(value),
        Method::WorkstreamsMarkShown => of::<MarkShown>(value),
        Method::WorkstreamsCreate => of::<CreateWorkstream>(value),
        Method::WorkstreamsSetState => of::<SetWorkstreamState>(value),
        Method::WorkstreamsMove => of::<MoveWorkstream>(value),
        Method::CommitmentsAdd => of::<AddCommitment>(value),
        Method::BridgesCheckAction => of::<CheckAction>(value),
        Method::DevPropose => of::<DevPropose>(value),
        Method::ProposalsApprove => of::<Approve>(value),
        Method::ProposalsEditAndApprove => of::<EditAndApprove>(value),
        Method::ProposalsApproveGroup => of::<ApproveGroup>(value),
        Method::ProposalsApproveWorkstream => of::<ApproveWorkstream>(value),
        Method::ProposalsAnswerUnknown => of::<AnswerUnknown>(value),
        Method::SuggestionsAccept => of::<AcceptSuggestion>(value),
        Method::AutonomySet => of::<SetAutonomy>(value),
        Method::AutonomyRemoveOverride => of::<RemoveOverride>(value),
        Method::AutonomyApply => of::<ApplyAutonomy>(value),
        Method::AgentsList => of::<ListAgents>(value),
        Method::AgentsGet => of::<GetAgent>(value),
        Method::AgentsWaiting => of::<GetWaitingAsk>(value),
        Method::AgentsTranscript => of::<GetTranscript>(value),
        Method::AgentsSettingsGet => of::<GetAgentSettings>(value),
        Method::AgentsStop => of::<StopAgent>(value),
        Method::AgentsAnswerPermission => of::<AnswerPermission>(value),
        Method::AgentsAnswerQuestion => of::<AnswerQuestion>(value),
        Method::AgentsMessage => of::<SendMessage>(value),
        Method::AgentsOpenLive => of::<OpenLive>(value),
        Method::AgentsLiveStarted => of::<LiveStarted>(value),
        Method::AgentsHandBack => of::<HandBack>(value),
        Method::AgentsRetry => of::<RetryAgent>(value),
        Method::AgentsSettingsPut => of::<PutAgentSettings>(value),
        Method::AgentsInvestigate => of::<Investigate>(value),
        Method::AgentsAssistant => of::<GetAssistant>(value),
        Method::AgentsAsk => of::<Ask>(value),
        Method::AgentsAskDetails => of::<GetAskDetails>(value),
        Method::ProposalsPreviewDeferSuggestions => of::<PreviewDeferSuggestions>(value),
        Method::ProposalsDeferSuggestions => of::<DeferSuggestions>(value),
        Method::ProposalsUndoDefer => of::<UndoDefer>(value),
        Method::ProposalsSuggestionDeferral => of::<GetSuggestionDeferral>(value),
        Method::AgentsReviewProjects => of::<GetReviewProjects>(value),
        Method::AgentsApplyReviewProject => of::<ApplyReviewProject>(value),
        Method::AgentsIncidentSettings => of::<GetIncidentSettings>(value),
        Method::AgentsApplyIncidentSettings => of::<ApplyIncidentSettings>(value),
        Method::AgentsCoderProjects => of::<GetCoderProjects>(value),
        Method::AgentsApplyCoderProject => of::<ApplyCoderProject>(value),
        Method::Search => of::<SearchQuery>(value),
        Method::AttentionGet => of::<GetAttention>(value),
        Method::BriefingsGet => of::<GetBriefing>(value),
        Method::FocusStop => of::<StopFocus>(value),
        Method::FocusStart => of::<StartFocus>(value),
        Method::AttentionSet => of::<SetAttention>(value),
        Method::BriefingsSeen => of::<SeenBriefing>(value),
        Method::FirstRunDone => of::<FinishFirstRun>(value),
        Method::PinsList => of::<ListPins>(value),
        Method::PinsUnpin => of::<UnpinPin>(value),
        Method::PinsPress => of::<PressPin>(value),
        Method::RulesList => of::<ListRules>(value),
        Method::RulesHistory => of::<GetRuleHistory>(value),
        Method::RulesAdd => of::<AddRule>(value),
        Method::RulesEdit => of::<EditRule>(value),
        Method::RulesSetEnabled => of::<SetRuleEnabled>(value),
        Method::RulesRemove => of::<RemoveRule>(value),
        Method::RulesUndo => of::<UndoRule>(value),
        Method::MemoriesHistory => of::<GetMemoryHistory>(value),
        Method::MemoriesAdd => of::<AddMemory>(value),
        Method::MemoriesEdit => of::<EditMemory>(value),
        Method::MemoriesRemove => of::<RemoveMemory>(value),
        Method::MemoriesUndo => of::<UndoMemory>(value),
    }
}

/// A request line's params through `Params`, as the daemon reads them.
fn params_again(request: &Value) -> (Method, Value) {
    let request: Request = serde_json::from_value(request.clone()).unwrap();
    let params = Params::parse(&request).unwrap_or_else(|e| panic!("{}: {e:?}", request.method));
    (params.method(), params.to_value().unwrap())
}

fn params_of(request: &Value) -> Value {
    request.get("params").cloned().unwrap_or_else(|| json!({}))
}

#[test]
fn a_cited_event_needs_all_three_parts_of_the_reference() {
    use armageddon_proto::local_api::events::{FoundEvent, GetEvent};

    let fixture = read(&fixtures().join("methods/events.get.json"));
    let params = &fixture["request"]["params"];
    let mut get: GetEvent = serde_json::from_value(params.clone()).unwrap();
    let event: FoundEvent = serde_json::from_value(fixture["response"]["result"].clone()).unwrap();
    get.check().unwrap();
    assert_eq!(get.bridge, event.bridge);
    assert_eq!(get.id, event.event.id);
    assert_eq!(get.revision, event.revision);
    get.revision = 0;
    assert_eq!(get.check().unwrap_err().path, "revision");
    for field in ["bridge", "id", "revision"] {
        let mut bad = params.clone();
        bad.as_object_mut().unwrap().remove(field);
        assert!(serde_json::from_value::<GetEvent>(bad.clone()).is_err());
        bad[field] = json!("");
        assert!(serde_json::from_value::<GetEvent>(bad).is_err());
    }
}

#[test]
fn suggestion_deferral_requires_the_reviewed_set_and_undo_names_one_receipt() {
    let parse = |name: &str, params: Value| {
        let request =
            serde_json::from_value(json!({"method":name, "id":1, "params":params})).unwrap();
        Params::parse(&request)
    };
    let apply = "proposals.defer_suggestions";
    let p = params_in(apply);
    assert!(parse(apply, p.clone()).is_ok());
    for field in ["key", "revision", "until"] {
        let mut bad = p.clone();
        bad.as_object_mut().unwrap().remove(field);
        assert!(parse(apply, bad.clone()).is_err());
        bad[field] = json!("");
        assert!(parse(apply, bad).is_err());
    }
    for revision in ["/".to_owned(), "a".repeat(129)] {
        let mut bad = p.clone();
        bad["revision"] = json!(revision);
        assert!(parse(apply, bad).is_err());
    }
    let undo = "proposals.undo_defer";
    let receipt = params_in(undo);
    assert!(parse(undo, receipt.clone()).is_ok());
    assert!(parse(undo, json!({})).is_err());
    assert!(parse(undo, json!({"id":null})).is_err());
    assert!(parse(undo, params_in("proposals.defer")).is_err());
    let get = "proposals.suggestion_deferral";
    assert!(parse(get, receipt).is_ok());
    assert!(parse(get, json!({})).is_ok());
    assert!(parse(get, json!({"id":"def_wrong"})).is_err());
}

#[test]
fn a_lost_deferral_can_be_looked_up_by_key_without_selecting_latest() {
    use armageddon_proto::local_api::proposals::GetSuggestionDeferral;
    let key = params_in("proposals.defer_suggestions")["key"].clone();
    let get = json!({"key":key});
    assert_eq!(again::<GetSuggestionDeferral>(&get), get);
    let query: GetSuggestionDeferral = of(get);
    query.check().unwrap();
    GetSuggestionDeferral::default().check().unwrap();
    let mut both = params_in("proposals.undo_defer");
    both["key"] = key;
    let mixed: GetSuggestionDeferral = of(both);
    assert_eq!(mixed.check().unwrap_err()[0].path, "key");
    let blank: GetSuggestionDeferral = of(json!({"key":" "}));
    assert_eq!(blank.check().unwrap_err()[0].path, "key");
    for field in ["key", "id"] {
        assert!(serde_json::from_value::<GetSuggestionDeferral>(json!({field:null})).is_err());
    }
}

#[test]
fn a_deferral_receipt_preserves_the_short_reviewed_labels_and_deadline() {
    use armageddon_proto::local_api::bounds::MAX_LABEL_CHARS;
    use armageddon_proto::local_api::proposals::*;

    let mut preview: SuggestionPreview = of(result_of("proposals.preview_defer_suggestions"));
    let apply: DeferSuggestions = of(params_in("proposals.defer_suggestions"));
    let active: SuggestionReceipt = of(result_of("proposals.defer_suggestions"));
    let read: SuggestionDeferral = of(result_of("proposals.suggestion_deferral"));
    let undo: UndoDefer = of(params_in("proposals.undo_defer"));
    let restored: SuggestionReceipt = of(result_of("proposals.undo_defer"));
    preview.check().unwrap();
    active.check().unwrap();
    assert_eq!(preview.revision, apply.revision);
    assert_eq!(preview.until, apply.until);
    assert_eq!(active.until, apply.until);
    assert_eq!(active.items, preview.items);
    assert_eq!(active.id, undo.id);
    assert_eq!(active.status, DeferralStatus::Active);
    assert_eq!(read.receipt.as_ref(), Some(&active));
    assert_eq!(again::<SuggestionDeferral>(&json!({})), json!({}));
    assert_eq!(
        restored,
        SuggestionReceipt {
            status: DeferralStatus::Undone,
            ..active.clone()
        }
    );
    for status in [DeferralStatus::Changed, DeferralStatus::Expired] {
        let value = json!(SuggestionReceipt {
            status,
            ..active.clone()
        });
        assert_eq!(again::<SuggestionReceipt>(&value), value);
    }

    let mut bad = active.clone();
    bad.at = bad.until;
    assert!(bad.check().is_err());
    let mut bad = active.clone();
    bad.items.clear();
    assert!(bad.check().is_err());
    preview.too_many = true;
    assert!(preview.check().is_err());
    preview.items.clear();
    preview.check().unwrap();
    preview.too_many = false;
    preview.check().unwrap();
    for n in 0..=MAX_GROUP {
        let mut item = active.items[0].clone();
        item.id = format!("prop_{n:026}").try_into().unwrap();
        preview.items.push(item);
        assert_eq!(preview.check().is_ok(), n < MAX_GROUP);
    }
    preview.items.pop();
    preview.items[0].id = preview.items[1].id.clone();
    assert!(preview.check().is_err());
    let mut bad = active;
    let Suggestion::WorkstreamStart { goal, .. } = &mut bad.items[0].suggestion else {
        panic!()
    };
    *goal = Some("extra".to_owned());
    assert!(bad.check().is_err());
    let Suggestion::WorkstreamStart { title, goal, .. } = &mut bad.items[0].suggestion else {
        panic!()
    };
    *goal = None;
    *title = "例".repeat(MAX_LABEL_CHARS);
    bad.check().unwrap();
    let Suggestion::WorkstreamStart { title, .. } = &mut bad.items[0].suggestion else {
        panic!()
    };
    title.push('!');
    assert!(bad.check().is_err());
}

#[test]
fn every_method_has_a_fixture_that_round_trips() {
    let found = files("methods");
    let names: BTreeSet<_> = found.iter().map(|(name, _)| name.as_str()).collect();
    let methods: BTreeSet<_> = Method::ALL.iter().map(|m| m.as_str()).collect();
    assert_eq!(names, methods, "one fixture per method, named after it");

    for (name, fixture) in &found {
        let request = &fixture["request"];
        same::<Request>(request, name);
        let (method, params) = params_again(request);
        assert_eq!(method.as_str(), name);
        assert_eq!(params, params_of(request), "{name}'s params");

        let response = &fixture["response"];
        same::<Response>(response, name);
        assert_eq!(response["id"], request["id"], "{name}: the answer's id");
        let result = &response["result"];
        assert!(result.is_object(), "{name}: a result is an object");
        assert_eq!(&result_again(method, result), result, "{name}'s result");
    }
}

/// One fixture per code, named after it, and more of a code as `code.case`: a proposal's
/// `conflict`, a group's.
#[test]
fn every_error_code_has_a_fixture_that_round_trips() {
    let found = files("errors");
    let code_of = |name: &str| name.split('.').next().unwrap().to_owned();
    let names: BTreeSet<_> = found.iter().map(|(name, _)| code_of(name)).collect();
    let codes: BTreeSet<_> = ApiErrorCode::KNOWN
        .iter()
        .map(|c| c.as_str().to_owned())
        .collect();
    assert_eq!(names, codes, "a fixture per code, named after it");
    assert!(found.iter().any(|(name, _)| name == "conflict"));

    for (name, fixture) in &found {
        same::<Response>(&fixture["response"], name);
        let response: Response = serde_json::from_value(fixture["response"].clone()).unwrap();
        let error = response.outcome.unwrap_err();
        assert_eq!(error.code.as_str(), code_of(name));
        assert_ne!(error.code, ApiErrorCode::Other(code_of(name)));
        assert_eq!(
            response.id, fixture["request"]["id"],
            "{name}: the answer's id"
        );
    }
}

/// One `unavailable` per keyring value, `unavailable.keyring_<value>`: each is what
/// `ApiError::keyring` makes, and says what the keyring did through `keyring_failure`.
#[test]
fn each_keyring_value_has_its_unavailable_fixture() {
    let found: Vec<(String, Value)> = files("errors")
        .into_iter()
        .filter(|(name, _)| name.starts_with("unavailable.keyring_"))
        .collect();
    let named: BTreeSet<_> = found
        .iter()
        .map(|(name, _)| name.trim_start_matches("unavailable.keyring_").to_owned())
        .collect();
    let values: BTreeSet<_> = KeyringFailure::KNOWN
        .iter()
        .map(|v| v.as_str().to_owned())
        .collect();
    assert_eq!(named, values, "a fixture per value, named after it");
    for (name, fixture) in &found {
        let value = name.trim_start_matches("unavailable.keyring_");
        let error: ApiError = serde_json::from_value(fixture["response"]["error"].clone()).unwrap();
        assert_eq!(error.code, ApiErrorCode::Unavailable, "{name}");
        let failure = error
            .keyring_failure()
            .unwrap_or_else(|| panic!("{name}: none"));
        assert_eq!(failure.as_str(), value, "{name}");
        assert_ne!(*failure, KeyringFailure::Other(value.to_owned()), "{name}");
        assert_eq!(
            ApiError::keyring(failure.clone(), error.message.clone()),
            error,
            "{name}"
        );
    }
}

/// A keyring value this build doesn't know is kept as it came, and written back the same; one
/// under another code than `unavailable` reads, writes back, and says nothing.
#[test]
fn a_keyring_value_unknown_or_out_of_place_reads_and_says_only_what_it_may() {
    for value in &KeyringFailure::KNOWN {
        let json = serde_json::to_value(value).unwrap();
        assert_eq!(json, value.as_str());
        assert_eq!(
            &serde_json::from_value::<KeyringFailure>(json).unwrap(),
            value
        );
    }
    let newer = json!({"code": "unavailable", "message": "m", "keyring": "melted"});
    let error: ApiError = serde_json::from_value(newer.clone()).unwrap();
    assert_eq!(
        error.keyring_failure(),
        Some(&KeyringFailure::Other("melted".into()))
    );
    assert_eq!(serde_json::to_value(&error).unwrap(), newer);

    let elsewhere = json!({"code": "not_found", "message": "m", "keyring": "absent"});
    let error: ApiError = serde_json::from_value(elsewhere.clone()).unwrap();
    assert_eq!(error.keyring_failure(), None);
    assert_eq!(serde_json::to_value(&error).unwrap(), elsewhere);
    let unknown_code = json!({"code": "melted", "message": "m", "keyring": "absent"});
    let error: ApiError = serde_json::from_value(unknown_code).unwrap();
    assert_eq!(error.keyring_failure(), None);
}

#[test]
fn bridge_changes_and_sender_withdrawals_round_trip() {
    use armageddon_proto::local_api::ProposalState;
    for why in [
        "removed",
        "removing",
        "sender_changed",
        "upgrade_review",
        "newer_reason",
    ] {
        same::<ApiError>(
            &json!({"code":"conflict","message":"log only","bridge_change":why}),
            why,
        );
    }
    let mut state = json!({"state":"withdrawn","at":"2026-12-15T23:28:00Z"});
    same::<ProposalState>(&state, "older withdrawal");
    state["bridge_change"] = json!("sender_changed");
    same::<ProposalState>(&state, "sender changed");
    let mut proposal =
        read(&fixtures().join("methods/proposals.get.json"))["response"]["result"].take();
    same::<Proposal>(&proposal, "attached action");
    for cause in [
        "removed",
        "sender_changed",
        "upgrade_review",
        "future_reason",
    ] {
        proposal["action"]["bridge_change"] = json!(cause);
        same::<Proposal>(&proposal, cause);
    }
}

#[test]
fn regeneration_recovery_round_trips_only_when_present() {
    use RegenerationRecovery::{Other, ReenterSecrets, RestoreItem};

    for (recovery, expected) in [
        ("reenter_secrets", ReenterSecrets),
        ("restore_item", RestoreItem),
        ("newer_advice", Other("newer_advice".into())),
    ] {
        let wire = json!({
            "code": "unavailable", "message": "m", "regeneration_recovery": recovery
        });
        same::<ApiError>(&wire, recovery);
        let mut error: ApiError = serde_json::from_value(wire).unwrap();
        assert_eq!(error.regeneration_recovery(), Some(&expected));
        assert_eq!(error.keyring_failure(), None);
        error.code = ApiErrorCode::NotFound;
        assert_eq!(error.regeneration_recovery(), None);
    }
    for other in [
        ApiError::new(ApiErrorCode::Unavailable, "m"),
        ApiError::keyring(KeyringFailure::Unreadable, "m"),
        ApiError::hello_required(),
    ] {
        assert!(
            serde_json::to_value(other)
                .unwrap()
                .get("regeneration_recovery")
                .is_none()
        );
    }
}

/// The errors proto itself makes are exactly the fixtures' ones.
#[test]
fn the_errors_proto_makes_are_the_fixtures() {
    let error_of = |name: &str| -> ApiError {
        let fixture = read(&fixtures().join(format!("errors/{name}.json")));
        serde_json::from_value(fixture["response"]["error"].clone()).unwrap()
    };
    let request_of = |name: &str| -> Request {
        let fixture = read(&fixtures().join(format!("errors/{name}.json")));
        serde_json::from_value(fixture["request"].clone()).unwrap()
    };

    assert_eq!(
        Params::parse(&request_of("unknown_method")).unwrap_err(),
        error_of("unknown_method")
    );
    assert_eq!(ApiError::hello_required(), error_of("hello_required"));
    assert_eq!(
        ApiError::forbidden(Method::BridgesRemove, Capability::Decide),
        error_of("forbidden")
    );

    let Params::Hello(hello) = Params::parse(&request_of("unsupported_version")).unwrap() else {
        panic!("not a hello");
    };
    assert_eq!(hello.check().unwrap_err(), error_of("unsupported_version"));
    assert_eq!(ClientHello::new(ClientKind::App, "0.9.0").check(), Ok(()));

    let invalid = Params::parse(&request_of("invalid_params")).unwrap_err();
    assert_eq!(invalid.code, ApiErrorCode::InvalidParams);
    assert_eq!(
        invalid.details.path,
        error_of("invalid_params").details.path
    );
}

#[test]
fn bad_params_are_invalid_params_with_their_path() {
    let request = |params: Value| Request {
        id: 9,
        method: "bridges.register".to_owned(),
        params,
    };
    let error = Params::parse(&request(json!({
        "name": "X",
        "mode": {"mode": "command", "program": "x", "args": ["a", 7]},
    })))
    .unwrap_err();
    assert_eq!(error.code, ApiErrorCode::InvalidParams);
    assert_eq!(
        error.details.path.as_deref(),
        Some("mode.args[1]"),
        "{error:?}"
    );

    let error = Params::parse(&request(
        json!({"mode": {"mode": "url", "base_url": "http://127.0.0.1:9"}}),
    ))
    .unwrap_err();
    assert_eq!(error.code, ApiErrorCode::InvalidParams);

    // No params at all read as `{}`: fine for a method that takes none.
    let status = Request {
        id: 1,
        method: "status".to_owned(),
        params: Value::Null,
    };
    assert_eq!(Params::parse(&status).unwrap().method(), Method::Status);
}

#[test]
fn every_topic_round_trips_its_snapshot_and_pushes() {
    for (name, fixture) in files("topics") {
        if name == "lagged" {
            let line = serde_json::to_vec(&fixture["line"]).unwrap();
            let Incoming::Lagged(lagged) = ServerLine::parse(&line).unwrap() else {
                panic!("not lagged");
            };
            assert_eq!(lagged.topic.to_string(), "bridges");
            assert_eq!(lagged.missed, 1031);
            assert_eq!(serde_json::to_value(&lagged).unwrap(), fixture["line"]);
            continue;
        }
        let (method, _) = params_again(&fixture["request"]);
        assert_eq!(method, Method::Subscribe);
        let result = &fixture["response"]["result"];
        let subscribed: Subscribed = serde_json::from_value(result.clone()).unwrap();
        let snapshot = subscribed
            .snapshot()
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        let back = Subscribed::new(subscribed.seq, &snapshot).unwrap();
        assert_eq!(
            &serde_json::to_value(&back).unwrap(),
            result,
            "{name}'s snapshot"
        );

        let pushes = fixture["pushes"].as_array().unwrap();
        assert!(!pushes.is_empty(), "{name} shows its pushes");
        let mut seq = subscribed.seq;
        for push in pushes {
            let line = serde_json::to_vec(push).unwrap();
            let Incoming::Push(read) = ServerLine::parse(&line).unwrap() else {
                panic!("{name}: not a push");
            };
            assert_eq!(read.topic, subscribed.topic);
            seq += 1;
            assert_eq!(read.seq, seq, "{name}: seq rises by one per push");
            let data = read.decode().unwrap_or_else(|e| panic!("{name}: {e}"));
            let back = Push::new(read.seq, &data).unwrap();
            assert_eq!(&serde_json::to_value(&back).unwrap(), push, "{name}'s push");
        }
    }
}

#[test]
fn every_bridge_state_round_trips() {
    let states = read(&fixtures().join("objects/bridge-states.json"));
    let mut names = BTreeSet::new();
    for state in states.as_array().unwrap() {
        same::<BridgeStatus>(state, "a state");
        let status: BridgeStatus = serde_json::from_value(state.clone()).unwrap();
        assert_eq!(state["state"], status.name());
        assert_eq!(
            serde_json::to_value(status.since()).unwrap(),
            state["since"]
        );
        names.insert(status.name());
    }
    let all: BTreeSet<_> = [
        "starting",
        "ok",
        "degraded",
        "needs_settings",
        "error",
        "stopped",
        "unreachable",
        "exited",
        "blocked",
        "removing",
    ]
    .into();
    assert_eq!(names, all);
}

/// The fixtures tell the frames' story (docs/design/mock/src/pages), which M3 renders from them.
#[test]
fn the_fixtures_tell_the_frames_story() {
    let list = read(&fixtures().join("methods/bridges.list.json"));
    let bridges = list["response"]["result"]["bridges"].as_array().unwrap();
    let bridge = |id: &str| bridges.iter().find(|b| b["id"] == id).unwrap();

    // bridges: "Slack 4 scopes, all fresh Command · 1.4.2", "Jira 2 projects, fresh Command ·
    // 0.9.3", GitLab "Rate-limited until 11:40", Splunk "URL · 1.0.4", Confluence "Needs
    // settings".
    let slack = bridge("slack");
    assert_eq!(slack["hello"]["version"], "1.4.2");
    assert_eq!(slack["coverage"]["fresh"], 4);
    let jira = bridge("jira");
    assert_eq!(jira["hello"]["version"], "0.9.3");
    assert_eq!(jira["mode"]["mode"], "command");
    assert_eq!(jira["coverage"]["fresh"], 2);
    let gitlab = bridge("gitlab");
    assert_eq!(gitlab["status"]["state"], "degraded");
    assert_eq!(gitlab["status"]["until"], "2026-12-15T11:40:00Z");
    assert_eq!(gitlab["restart_required"], true);
    assert_eq!(gitlab["coverage"]["behind_since"], "2026-12-15T10:35:00Z");
    let splunk = bridge("splunk");
    assert_eq!(splunk["mode"]["mode"], "url");
    assert_eq!(splunk["hello"]["version"], "1.0.4");
    // bridge-coverage: "No complete scan for 25 min · acts as @zzz".
    assert_eq!(splunk["hello"]["account"]["name"], "zzz");
    assert_eq!(splunk["coverage"]["behind_since"], "2026-12-15T10:59:00Z");
    assert_eq!(bridge("confluence")["status"]["state"], "needs_settings");

    // bridge-coverage: checkout-p95 "No data 02:10–02:50 · 40 min", "1,204 events · 3 late";
    // payments-5xx no gap but the last minutes, "87 events · 1 failed scan".
    let coverage = read(&fixtures().join("methods/coverage.json"));
    let scopes = coverage["response"]["result"]["scopes"].as_array().unwrap();
    let scope = |id: &str| scopes.iter().find(|s| s["scope"] == id).unwrap();
    let night = json!({"from": "2026-12-15T02:10:00Z", "to": "2026-12-15T02:50:00Z"});
    let p95 = scope("saved:checkout-p95");
    assert!(p95["gaps"].as_array().unwrap().contains(&night));
    assert_eq!(
        (p95["events"].clone(), p95["late"].clone()),
        (json!(1204), json!(3))
    );
    let errors = scope("saved:payments-5xx");
    assert!(!errors["gaps"].as_array().unwrap().contains(&night));
    assert_eq!(errors["failed_scans"], 1);
    assert_eq!(errors["events"], 87);
    for scope in scopes {
        assert_eq!(scope["health"]["since"], "2026-12-15T11:14:00Z");
        assert_eq!(scope["complete_until"], "2026-12-15T10:59:00Z");
    }
}

#[test]
fn every_log_line_and_daemon_event_round_trips() {
    let lines = read(&fixtures().join("objects/log-lines.json"));
    let mut kinds = BTreeSet::new();
    let mut reasons = BTreeSet::new();
    let mut streams = BTreeSet::new();
    for line in lines.as_array().unwrap() {
        same::<LogLine>(line, "a log line");
        let read: LogLine = serde_json::from_value(line.clone()).unwrap();
        assert_eq!(line["seq"], read.seq());
        streams.insert(line["stream"].as_str().unwrap().to_owned());
        if let LogLine::Daemon(daemon) = &read {
            let Event::Known(event) = &daemon.event else {
                panic!("an unknown event in the fixtures: {line}");
            };
            kinds.insert(line["event"]["kind"].as_str().unwrap().to_owned());
            if let DaemonEvent::Stopping { reason } = event {
                reasons.insert(serde_json::to_string(reason).unwrap());
            }
        }
    }
    let known: BTreeSet<_> = DaemonEvent::KINDS.iter().map(|k| (*k).to_owned()).collect();
    assert_eq!(kinds, known, "every event, in objects/log-lines.json");
    assert_eq!(reasons.len(), 6, "every stop reason: {reasons:?}");
    assert_eq!(
        streams,
        ["daemon", "stderr", "stdout"].map(str::to_owned).into()
    );
}

#[test]
fn a_daemon_line_is_an_event_and_never_text() {
    let parse = |value: Value| serde_json::from_value::<LogLine>(value);
    let at = "2026-12-15T11:00:00Z";
    // An event this build doesn't know is kept by its kind, and doesn't break the client.
    let future = parse(json!({"stream": "daemon", "seq": 1, "at": at,
        "event": {"kind": "throttled", "for_ms": 5}}))
    .unwrap();
    let LogLine::Daemon(line) = &future else {
        panic!("not a daemon line")
    };
    assert_eq!(line.event, Event::Other("throttled".to_owned()));
    assert_eq!(
        serde_json::to_value(&future).unwrap()["event"],
        json!({"kind": "throttled"})
    );
    // Text where an event belongs, a known event that is wrong, a bridge line with no text.
    for bad in [
        json!({"stream": "daemon", "seq": 1, "at": at, "text": "exited with code 2"}),
        json!({"stream": "daemon", "seq": 1, "at": at, "event": {"kind": "exited"}}),
        json!({"stream": "daemon", "seq": 1, "at": at, "event": "started"}),
        json!({"stream": "stdout", "seq": 1, "at": at, "event": {"kind": "started"}}),
    ] {
        assert!(parse(bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn an_anomaly_is_an_error_whose_words_are_cleaned_and_cut() {
    let key: armageddon_proto::IdempotencyKey =
        serde_json::from_value(json!("act_01JFAX3K6Q0W8M9V2B7N4C5D1E")).unwrap();
    let long = format!("lost\n\t the \u{202e}key {}", "x".repeat(400));
    let made = DaemonEvent::anomaly(key.clone(), &long);
    let DaemonEvent::Anomaly { what, .. } = &made else {
        panic!("not an anomaly")
    };
    assert!(what.starts_with("lost the key xx"), "{what}");
    assert_eq!(what.chars().count(), 300);
    assert!(what.ends_with('…'));
    assert_eq!(
        made.level(),
        armageddon_proto::local_api::bridges::LogLevel::Error
    );
    assert_eq!(
        DaemonEvent::Started.level(),
        armageddon_proto::local_api::bridges::LogLevel::Info
    );
    // Read from the wire, the same words are cleaned the same way.
    let read: DaemonEvent = serde_json::from_value(
        json!({"kind": "anomaly", "key": "act_01JFAX3K6Q0W8M9V2B7N4C5D1E", "what": long}),
    )
    .unwrap();
    assert_eq!(read, made);
}

#[test]
fn a_secret_left_out_of_settings_names_three_cleaned_and_counts_the_rest() {
    use armageddon_proto::local_api::bridges::LogLevel;
    let places: Vec<String> = [
        "server.token",
        "auth\u{200B}.key",
        &"x".repeat(150),
        "db.password",
        "smtp.pass",
    ]
    .map(str::to_owned)
    .to_vec();
    let made = DaemonEvent::settings_secret_dropped(&places);
    let DaemonEvent::SettingsSecretDropped { fields, more } = &made else {
        panic!("not settings_secret_dropped")
    };
    assert_eq!(fields.len(), 3);
    assert_eq!(fields[0], "server.token");
    assert_eq!(fields[1], "auth.key");
    assert_eq!(fields[2].chars().count(), 100);
    assert_eq!(*more, 2);
    assert_eq!(made.level(), LogLevel::Warn);
    // Read from the wire: at most three, each cleaned and cut.
    let read: DaemonEvent = serde_json::from_value(json!({
        "kind": "settings_secret_dropped", "fields": places, "more": 2
    }))
    .unwrap();
    assert_eq!(read, made);
}

/// Adds `"x_unknown": 1` to every object, but not inside the maps whose keys are data.
/// Adds a key no type knows to every object, except inside the maps whose keys are data: a
/// settings' values, a schema, fields, raw, a payload or its gist, preconditions, a
/// request's params in a bridge's Recent, and a tool call's params or input in a transcript.
fn with_unknown(value: &mut Value) {
    const DATA_MAPS: [&str; 8] = [
        "values",
        "secrets",
        "schema",
        "fields",
        "raw",
        "payload",
        "gist",
        "preconditions",
    ];
    match value {
        Value::Object(object) => {
            let recent_request = object.get("type") == Some(&json!("request"));
            let tool_call = object.contains_key("tool") && !object.contains_key("chars");
            for (key, inner) in object.iter_mut() {
                let data = DATA_MAPS.contains(&key.as_str())
                    || (recent_request && key == "params")
                    || (tool_call && (key == "params" || key == "input"));
                if !data {
                    with_unknown(inner);
                }
            }
            object.insert("x_unknown".to_owned(), json!(1));
        }
        Value::Array(items) => items.iter_mut().for_each(with_unknown),
        _ => {}
    }
}

#[test]
fn unknown_fields_are_ignored_everywhere() {
    for (name, fixture) in files("methods") {
        let mut request = fixture["request"].clone();
        with_unknown(&mut request);
        let (_, params) = params_again(&request);
        assert_eq!(params, params_of(&fixture["request"]), "{name}'s params");

        let mut response = fixture["response"].clone();
        with_unknown(&mut response);
        let response: Response = serde_json::from_value(response).unwrap();
        let method = Method::parse(&name).unwrap();
        let result = response.outcome.unwrap();
        assert_eq!(
            result_again(method, &result),
            fixture["response"]["result"],
            "{name}'s result"
        );
    }
    for (name, fixture) in files("errors") {
        let mut response = fixture["response"].clone();
        with_unknown(&mut response);
        let read: Response = serde_json::from_value(response).unwrap();
        assert_eq!(
            serde_json::to_value(&read).unwrap(),
            fixture["response"],
            "{name}"
        );
    }
    for (name, fixture) in files("topics") {
        if name == "lagged" {
            continue;
        }
        let mut result = fixture["response"]["result"].clone();
        with_unknown(&mut result);
        let subscribed: Subscribed = serde_json::from_value(result).unwrap();
        let back = Subscribed::new(subscribed.seq, &subscribed.snapshot().unwrap()).unwrap();
        assert_eq!(
            serde_json::to_value(&back).unwrap(),
            fixture["response"]["result"],
            "{name}'s snapshot"
        );
        for push in fixture["pushes"].as_array().unwrap() {
            let mut with = push.clone();
            with_unknown(&mut with);
            let read: Push = serde_json::from_value(with).unwrap();
            let back = Push::new(read.seq, &read.decode().unwrap()).unwrap();
            assert_eq!(&serde_json::to_value(&back).unwrap(), push, "{name}'s push");
        }
    }
    let mut states = read(&fixtures().join("objects/bridge-states.json"));
    let plain = states.clone();
    with_unknown(&mut states);
    for (with, plain) in states
        .as_array()
        .unwrap()
        .iter()
        .zip(plain.as_array().unwrap())
    {
        assert_eq!(&again::<BridgeStatus>(with), plain);
    }
    let mut lines = read(&fixtures().join("objects/log-lines.json"));
    let plain = lines.clone();
    with_unknown(&mut lines);
    for (with, plain) in lines
        .as_array()
        .unwrap()
        .iter()
        .zip(plain.as_array().unwrap())
    {
        assert_eq!(&again::<LogLine>(with), plain);
    }
    fn each_with_unknown<T: Serialize + DeserializeOwned>(file: &str) {
        let plain = read(&fixtures().join(file));
        let mut with = plain.clone();
        with_unknown(&mut with);
        match (&with, &plain) {
            (Value::Array(with), Value::Array(plain)) => {
                for (with, plain) in with.iter().zip(plain) {
                    assert_eq!(&again::<T>(with), plain, "{file}");
                }
            }
            _ => assert_eq!(again::<T>(&with), plain, "{file}"),
        }
    }
    each_with_unknown::<Proposal>("objects/previews.json");
    each_with_unknown::<Proposal>("objects/push-preview.json");
    each_with_unknown::<ProposalBrief>("objects/proposal-states.json");
    each_with_unknown::<Inbox>("objects/inbox-many.json");
    each_with_unknown::<SessionState>("objects/agent-states.json");
    each_with_unknown::<AskRow>("objects/asks.json");
    let plain = read(&fixtures().join("objects/transcript.json"));
    for item in plain.as_array().unwrap() {
        let mut with = item["entry"].clone();
        with_unknown(&mut with);
        assert_eq!(
            again::<Entry>(&with),
            item["entry"],
            "objects/transcript.json"
        );
    }
    each_with_unknown::<armageddon_proto::local_api::activity::ActivityItem>(
        "objects/source-lapses.json",
    );
    each_with_unknown::<armageddon_proto::local_api::Briefing>("objects/briefings.json");
    each_with_unknown::<armageddon_proto::local_api::pins::Pin>("objects/pins.json");
    each_with_unknown::<armageddon_proto::local_api::pins::Block>("objects/pin-blocks.json");
    each_with_unknown::<armageddon_proto::local_api::rules::RuleBook>("objects/rules.json");
}

/// Plan §3.3's table: read for what you can see; operate for scan now, test, restart and
/// enable, and for defer, dismiss, notes, watches and what else sends nothing, stopping an
/// agent among them; decide for bridges' registration, tokens, removal and settings, for
/// approve, edit and approve, autonomy and rules, and for what lets an agent act or speaks
/// for you.
#[test]
fn every_method_needs_the_capability_of_plan_3_3() {
    use Capability::{Decide, Operate, Read};
    let table = [
        ("hello", Read),
        ("status", Read),
        ("bridges.list", Read),
        ("bridges.get", Read),
        ("bridges.register", Decide),
        ("bridges.update", Decide),
        ("bridges.edit_connection", Decide),
        ("bridges.set_enabled", Operate),
        ("bridges.regenerate_token", Decide),
        ("bridges.remove", Decide),
        ("bridges.token", Decide),
        ("bridges.test", Operate),
        ("bridges.scan_now", Operate),
        ("bridges.restart", Operate),
        ("bridges.log", Read),
        ("bridges.settings_get", Read),
        ("bridges.settings_put", Decide),
        ("coverage", Read),
        ("events.search", Read),
        ("events.get", Read),
        ("events.triage", Read),
        ("triage.list", Read),
        ("triage.dismiss_event", Operate),
        ("subscribe", Read),
        ("unsubscribe", Read),
        ("workstreams.list", Read),
        ("workstreams.get", Read),
        ("workstreams.timeline", Read),
        ("proposals.get", Read),
        ("proposals.list", Read),
        ("activity.list", Read),
        ("autonomy.get", Read),
        ("bridges.recent", Read),
        ("proposals.defer", Operate),
        ("proposals.reject", Operate),
        ("proposals.dismiss", Operate),
        ("proposals.restore", Operate),
        ("proposals.feedback", Operate),
        ("proposals.cancel_countdown", Operate),
        ("proposals.save_draft", Operate),
        ("proposals.recheck", Operate),
        ("workstreams.note", Operate),
        ("workstreams.watch", Operate),
        ("workstreams.mark_looked", Operate),
        ("workstreams.mark_shown", Operate),
        ("workstreams.create", Operate),
        ("workstreams.set_state", Operate),
        ("workstreams.move", Operate),
        ("commitments.add", Operate),
        ("bridges.check_action", Operate),
        ("dev.propose", Operate),
        ("proposals.approve", Decide),
        ("proposals.edit_and_approve", Decide),
        ("proposals.approve_group", Decide),
        ("proposals.approve_workstream", Decide),
        ("proposals.answer_unknown", Decide),
        ("suggestions.accept", Decide),
        ("autonomy.set", Decide),
        ("autonomy.remove_override", Decide),
        ("autonomy.apply", Decide),
        ("agents.list", Read),
        ("agents.get", Read),
        ("agents.waiting", Read),
        ("agents.transcript", Read),
        ("agents.settings_get", Read),
        ("agents.stop", Operate),
        ("agents.answer_permission", Decide),
        ("agents.answer_question", Decide),
        ("agents.message", Decide),
        ("agents.open_live", Decide),
        ("agents.live_started", Decide),
        ("agents.hand_back", Decide),
        ("agents.retry", Decide),
        ("agents.settings_put", Decide),
        ("agents.investigate", Decide),
        ("agents.assistant", Read),
        ("agents.ask", Decide),
        ("agents.ask_details", Read),
        ("proposals.preview_defer_suggestions", Read),
        ("proposals.defer_suggestions", Operate),
        ("proposals.undo_defer", Operate),
        ("proposals.suggestion_deferral", Read),
        ("agents.review_projects", Decide),
        ("agents.apply_review_project", Decide),
        ("agents.incident_settings", Decide),
        ("agents.apply_incident_settings", Decide),
        ("agents.coder_projects", Decide),
        ("agents.apply_coder_project", Decide),
        ("search.query", Read),
        ("attention.get", Read),
        ("briefings.get", Read),
        ("focus.stop", Operate),
        ("focus.start", Decide),
        ("attention.set", Decide),
        ("briefings.seen", Decide),
        ("first_run.done", Decide),
        ("pins.list", Read),
        ("pins.unpin", Operate),
        ("pins.press", Decide),
        ("rules.list", Read),
        ("rules.history", Read),
        ("rules.add", Decide),
        ("rules.edit", Decide),
        ("rules.set_enabled", Decide),
        ("rules.remove", Decide),
        ("rules.undo", Decide),
        ("memories.history", Read),
        ("memories.add", Decide),
        ("memories.edit", Decide),
        ("memories.remove", Decide),
        ("memories.undo", Decide),
    ];
    assert_eq!(table.len(), Method::ALL.len());
    for (name, capability) in table {
        let method = Method::parse(name).unwrap_or_else(|| panic!("no method {name}"));
        assert_eq!(method.capability(), capability, "{name}");
        assert_eq!(method.as_str(), name);
    }
    // The capability is a const, for the daemon's dispatcher and the app's buttons alike.
    const REMOVE: Capability = Method::BridgesRemove.capability();
    assert_eq!(REMOVE, Decide);
}

#[test]
fn a_request_names_its_method_by_its_params_type() {
    use armageddon_proto::local_api::bridges::GetBridge;
    let request = Request::new(
        3,
        &GetBridge {
            id: "slack".parse().unwrap(),
        },
    )
    .unwrap();
    assert_eq!(
        serde_json::to_value(&request).unwrap(),
        json!({"id": 3, "method": "bridges.get", "params": {"id": "slack"}})
    );
    let fixture = read(&fixtures().join("methods/bridges.get.json"));
    let response: Response = serde_json::from_value(fixture["response"].clone()).unwrap();
    let bridge = response.result::<GetBridge>().unwrap();
    assert_eq!(bridge.id.as_str(), "confluence");
    assert_eq!(API_VERSION, 1);
}

#[test]
fn server_lines_are_a_reply_a_push_or_lagged_and_nothing_else() {
    let parse = |value: Value| ServerLine::parse(&serde_json::to_vec(&value).unwrap());
    assert!(matches!(
        parse(json!({"id": 1, "result": {}})),
        Ok(Incoming::Reply(Response {
            id: 1,
            outcome: Ok(_)
        }))
    ));
    assert!(matches!(
        parse(json!({"id": 2, "error": {"code": "internal", "message": "m"}})),
        Ok(Incoming::Reply(Response {
            id: 2,
            outcome: Err(_)
        }))
    ));
    assert!(matches!(
        parse(json!({"topic": "coverage", "seq": 4, "data": {}})),
        Ok(Incoming::Push(Push { seq: 4, .. }))
    ));
    assert!(matches!(
        parse(json!({"topic": "lagged", "data": {"topic": "bridge_log:slack", "missed": 2}})),
        Ok(Incoming::Lagged(_))
    ));
    // Neither id nor topic; a push without seq; a topic that isn't one; a lagged notice
    // without its count.
    for bad in [
        json!({"result": {}}),
        json!({"topic": "bridges", "data": {}}),
        json!({"topic": "drafts", "seq": 1, "data": {}}),
        json!({"topic": "lagged", "data": {"topic": "bridges"}}),
    ] {
        assert!(parse(bad.clone()).is_err(), "{bad}");
    }
    assert!(ServerLine::parse(b"not json").is_err());
}

#[test]
fn secrets_never_print() {
    let token = BridgeToken::new("armb_TESTONLYnotarealtoken0000000000000000000");
    assert_eq!(
        format!("{token:?} {token}"),
        "armb_[redacted] armb_[redacted]"
    );

    let mode = NewMode::Command(NewCommand {
        program: "x".to_owned(),
        args: vec![],
        env: vec![NewEnvVar {
            name: "TOKEN".to_owned(),
            value: Some(Secret::new("test-secret-value")),
            secret: true,
        }],
        cwd: None,
    });
    let put = PutSettings {
        id: "gitlab".parse().unwrap(),
        put: SettingsPut {
            base_revision: "r9".parse::<Revision>().unwrap(),
            values: Default::default(),
            secrets: [(
                "token".parse().unwrap(),
                Some(Secret::new("test-secret-value")),
            )]
            .into(),
        },
    };
    let printed = format!("{mode:?} {put:?}");
    assert!(!printed.contains("test-secret-value"), "{printed}");
    // They still travel when sent.
    assert!(
        serde_json::to_string(&put)
            .unwrap()
            .contains("test-secret-value")
    );
}

const CHUNK: usize = 64 * 1024;

/// A line that doesn't end: [`MAX_LINE`] and four chunks more of `a`, then the end of the
/// stream, counting what was taken. A test of a limit bounds its own input, so a cap that
/// doesn't hold fails an assertion after about 16 MiB rather than reading until the host runs
/// out of memory.
struct NoNewline {
    left: usize,
    taken: usize,
}

impl NoNewline {
    fn new() -> Self {
        Self {
            left: MAX_LINE + 4 * CHUNK,
            taken: 0,
        }
    }
}

impl Read for NoNewline {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = buf.len().min(self.left);
        buf[..n].fill(b'a');
        self.left -= n;
        self.taken += n;
        Ok(n)
    }
}

#[test]
fn a_line_of_exactly_16_mib_is_read_and_one_byte_more_is_refused() {
    let mut exact = vec![b'x'; MAX_LINE];
    exact.extend_from_slice(b"\n{}\n");
    let mut reader = BufReader::with_capacity(CHUNK, exact.as_slice());
    let mut buf = Vec::new();
    assert!(read_line(&mut reader, &mut buf).unwrap());
    assert_eq!(buf.len(), MAX_LINE);
    assert!(read_line(&mut reader, &mut buf).unwrap());
    assert_eq!(buf, b"{}");
    assert!(!read_line(&mut reader, &mut buf).unwrap(), "a clean end");

    let mut over = vec![b'x'; MAX_LINE + 1];
    over.push(b'\n');
    let mut reader = BufReader::with_capacity(CHUNK, over.as_slice());
    assert!(matches!(
        read_line(&mut reader, &mut buf),
        Err(LineError::TooLong)
    ));
    assert!(buf.len() <= MAX_LINE);
}

#[test]
fn a_line_that_never_ends_is_refused_without_reading_on() {
    let mut endless = NoNewline::new();
    let mut reader = BufReader::with_capacity(CHUNK, &mut endless);
    let mut buf = Vec::new();
    assert!(matches!(
        read_line(&mut reader, &mut buf),
        Err(LineError::TooLong)
    ));
    assert!(buf.len() <= MAX_LINE);
    drop(reader);
    assert!(
        endless.taken <= MAX_LINE + CHUNK,
        "read {} bytes",
        endless.taken
    );
}

#[test]
fn a_stream_that_ends_mid_line_is_an_error() {
    let mut reader = BufReader::new(&b"{\"id\": 1"[..]);
    let mut buf = Vec::new();
    assert!(matches!(
        read_line_capped(&mut reader, &mut buf, 100),
        Err(LineError::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof
    ));
}

/// Feeds `source` to a splitter the way the daemon does: never more than `spare()`.
fn split(splitter: &mut LineSplitter, source: &mut impl BufRead) -> Result<Vec<Vec<u8>>, usize> {
    let mut lines = Vec::new();
    let mut fed = 0;
    loop {
        loop {
            match splitter.next_line() {
                Ok(Some(line)) => lines.push(line),
                Ok(None) => break,
                Err(LineError::TooLong) => return Err(fed),
                Err(e) => panic!("{e}"),
            }
        }
        let available = source.fill_buf().unwrap();
        if available.is_empty() {
            return Ok(lines);
        }
        let n = available.len().min(splitter.spare()).min(CHUNK);
        splitter.extend(&available[..n]);
        source.consume(n);
        fed += n;
        assert!(
            splitter.pending() <= MAX_LINE + 1,
            "held {}",
            splitter.pending()
        );
    }
}

#[test]
fn the_splitter_takes_exactly_16_mib_and_refuses_one_byte_more() {
    let mut data = b"{}\n".to_vec();
    data.extend(vec![b'x'; MAX_LINE]);
    data.extend_from_slice(b"\n{\"a\":1}\n");
    let lines = split(&mut LineSplitter::default(), &mut data.as_slice()).unwrap();
    assert_eq!(lines.len(), 3);
    assert_eq!(lines[0], b"{}");
    assert_eq!(lines[1].len(), MAX_LINE);
    assert_eq!(lines[2], b"{\"a\":1}");

    let mut over = vec![b'x'; MAX_LINE + 1];
    over.push(b'\n');
    assert!(split(&mut LineSplitter::default(), &mut over.as_slice()).is_err());

    let mut endless = BufReader::with_capacity(CHUNK, NoNewline::new());
    let fed = split(&mut LineSplitter::default(), &mut endless).unwrap_err();
    assert!(fed <= MAX_LINE + 1, "fed {fed}");
}

#[test]
fn the_splitter_finds_lines_across_reads_and_many_in_one() {
    let mut splitter = LineSplitter::with_cap(10);
    splitter.extend(b"ab");
    assert_eq!(splitter.next_line().unwrap(), None);
    splitter.extend(b"c\nd\n\nef");
    assert_eq!(splitter.next_line().unwrap().unwrap(), b"abc");
    assert_eq!(splitter.next_line().unwrap().unwrap(), b"d");
    assert_eq!(splitter.next_line().unwrap().unwrap(), b"");
    assert_eq!(splitter.next_line().unwrap(), None);
    assert_eq!(splitter.pending(), 2);
    assert_eq!(splitter.spare(), 9);
    splitter.extend(b"\n");
    assert_eq!(splitter.next_line().unwrap().unwrap(), b"ef");
}

/// A caller that extends past `spare()` still never gets a line over the cap.
#[test]
fn the_splitter_refuses_a_whole_line_over_the_cap_given_at_once() {
    let mut splitter = LineSplitter::with_cap(10);
    splitter.extend(b"0123456789\n01234567890\n");
    assert_eq!(splitter.next_line().unwrap().unwrap(), b"0123456789");
    assert!(matches!(splitter.next_line(), Err(LineError::TooLong)));
}

#[test]
fn nothing_is_sent_that_the_other_side_must_refuse() {
    let line = encode_line(&json!({"id": 1, "result": {}})).unwrap();
    assert_eq!(line, b"{\"id\":1,\"result\":{}}\n");
    let exactly = "x".repeat(8); // "\"xxxxxxxx\"" is 10 bytes
    assert!(encode_line_capped(&exactly, 10).is_ok());
    assert!(encode_line_capped(&exactly, 9).is_err());
}

/// Checks `payload` as `kind`'s, a standard kind's or the daemon's own, and answers the
/// preconditions it may carry.
fn payload_of(kind: &str, payload: &Value) -> Vec<&'static str> {
    use armageddon_proto::local_action::GitPush;
    use armageddon_proto::payloads::StandardPayload;
    use armageddon_proto::{LocalActionKind, StandardActionKind};

    if let Some(local) = LocalActionKind::parse(kind) {
        match local {
            LocalActionKind::GitPush => {
                let push: GitPush = of(payload.clone());
                assert_eq!(push.check(), Ok(()), "{kind}");
            }
        }
        return local.preconditions().to_vec();
    }
    let standard = StandardActionKind::parse(kind).unwrap_or_else(|| panic!("{kind}"));
    StandardPayload::parse(standard, payload).unwrap_or_else(|e| panic!("{kind}: {e:?}"));
    standard
        .preconditions()
        .iter()
        .map(|p| p.as_str())
        .collect()
}

/// The vectors the app hashes against before it approves (I1): each is a standard kind's
/// payload, or the daemon's own, with preconditions that kind may carry, and its canonical body
/// and hash are proto's.
#[test]
fn the_payload_hash_vectors_are_protos_hashes() {
    use armageddon_proto::actions::Preconditions;
    use armageddon_proto::jcs::{PayloadHash, canonical_body};

    let Value::Array(vectors) = read(&fixtures().join("objects/payload-hashes.json")) else {
        panic!("payload-hashes.json is a list");
    };
    assert!(vectors.len() >= 6);
    for vector in &vectors {
        let kind = vector["kind"].as_str().unwrap();
        let declared = payload_of(kind, &vector["payload"]);
        let preconditions: Preconditions =
            serde_json::from_value(vector["preconditions"].clone()).unwrap();
        for name in preconditions.as_map().keys() {
            assert!(
                declared.contains(&name.as_str()),
                "{kind} can't carry {name}"
            );
        }
        let canonical = canonical_body(kind, &vector["payload"], preconditions.as_map()).unwrap();
        assert_eq!(canonical, vector["canonical"].as_str().unwrap(), "{kind}");
        let hash = PayloadHash::of(kind, &vector["payload"], preconditions.as_map()).unwrap();
        assert_eq!(
            hash.to_string(),
            vector["payload_hash"].as_str().unwrap(),
            "{kind}"
        );
        let typed: PayloadHash = serde_json::from_value(vector["payload_hash"].clone()).unwrap();
        assert_eq!(typed, hash);
    }
}

// ---------------------------------------------------------------------------------------------
// M4: proposals, workstreams, the Inbox.

fn every_fixture() -> Vec<(String, Value)> {
    let mut found = Vec::new();
    for dir in ["methods", "errors", "topics", "objects"] {
        for (name, value) in files(dir) {
            found.push((format!("{dir}/{name}"), value));
        }
    }
    found
}

/// Every proposal brief inside `value`: an object with an `id` of `prop_…`, `what` and `state`.
fn briefs_in(value: &Value, out: &mut Vec<Value>) {
    match value {
        Value::Object(object) => {
            let is_brief = object.contains_key("what")
                && object.contains_key("state")
                && object
                    .get("id")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.starts_with("prop_"));
            if is_brief {
                out.push(value.clone());
            } else {
                object.values().for_each(|inner| briefs_in(inner, out));
            }
        }
        Value::Array(items) => items.iter().for_each(|inner| briefs_in(inner, out)),
        _ => {}
    }
}

fn result_of(method: &str) -> Value {
    read(&fixtures().join(format!("methods/{method}.json")))["response"]["result"].clone()
}

fn params_in(method: &str) -> Value {
    read(&fixtures().join(format!("methods/{method}.json")))["request"]["params"].clone()
}

#[test]
fn editing_a_connection_requires_the_reviewed_revision_and_keeps_secret_values_opaque() {
    let object = read(&fixtures().join("methods/bridges.edit_connection.json"));
    let mut request: Request = of(object["request"].clone());
    let mut params = params_in("bridges.edit_connection");
    let revision = params.as_object_mut().unwrap().remove("revision").unwrap();
    for invalid in [
        None,
        Some(Value::Null),
        Some(json!("")),
        Some(json!("wrong token")),
    ] {
        let mut bad = params.clone();
        if let Some(value) = invalid {
            bad["revision"] = value;
        }
        request.params = bad;
        let error = Params::parse(&request).unwrap_err();
        assert_eq!(error.code, ApiErrorCode::InvalidParams);
    }

    params["revision"] = revision;
    let keep = &params["mode"]["env"][1];
    assert_eq!(keep["secret"], true);
    assert!(keep.get("value").is_none());
    params["mode"]["env"][1]["value"] = json!("fictional-secret\r\nnext line  ");
    request.params = params;
    let parsed = Params::parse(&request).unwrap();
    assert_eq!(parsed.method().capability(), Capability::Decide);
    assert!(!format!("{parsed:?}").contains("fictional-secret"));
    assert!(parsed.to_value().unwrap() == request.params);
}

fn of<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

fn previews() -> Vec<Proposal> {
    of(read(&fixtures().join("objects/previews.json")))
}

/// Every row anywhere says it needs you exactly when its state does (I6); its payload is a
/// gist; and `fit` leaves it as it is.
#[test]
fn every_row_in_the_fixtures_is_consistent() {
    use armageddon_proto::local_api::{What, gist};
    let mut rows = 0;
    for (name, fixture) in every_fixture() {
        let mut briefs = Vec::new();
        briefs_in(&fixture, &mut briefs);
        for value in briefs {
            rows += 1;
            let brief: ProposalBrief =
                serde_json::from_value(value).unwrap_or_else(|e| panic!("{name}: {e}"));
            let id = &brief.id;
            assert_eq!(brief.needs_you, brief.state.needs_you(), "{name}: {id}");
            if let What::Action(action) = &brief.what {
                assert_eq!(
                    gist(&action.gist),
                    (action.gist.clone(), false),
                    "{name}: {id}'s gist"
                );
            }
            let mut fitted = brief.clone();
            fitted.fit();
            assert_eq!(fitted, brief, "{name}: {id} is within its bounds");
        }
    }
    assert!(rows > 100, "{rows} rows");
}

/// Each proposal's hash is its kind's, payload's and preconditions', as the app computes it
/// before approving (I1). Its payload is its kind's; its preconditions are ones the kind may
/// carry; its row's gist is its payload's; and the hash vectors are these same cards'.
#[test]
fn every_proposal_hashes_what_it_shows() {
    use armageddon_proto::jcs::PayloadHash;
    use armageddon_proto::local_api::{What, gist};

    let vectors = read(&fixtures().join("objects/payload-hashes.json"));
    let vectors = vectors.as_array().unwrap();
    let mut all = previews();
    all.push(of(result_of("proposals.get")));
    all.push(of(read(&fixtures().join("objects/push-preview.json"))));
    let mut actions = 0;
    let mut matched = 0;
    for proposal in &all {
        let id = &proposal.brief.id;
        let (What::Action(brief), Some(detail)) = (&proposal.brief.what, &proposal.action) else {
            assert!(matches!(proposal.brief.what, What::Suggestion(_)), "{id}");
            assert!(
                proposal.action.is_none(),
                "{id}: a suggestion has nothing to send"
            );
            continue;
        };
        actions += 1;
        assert_eq!(
            proposal.payload_hash().unwrap().unwrap(),
            detail.payload_hash,
            "{id}"
        );
        let declared = payload_of(brief.kind.as_str(), &detail.payload);
        for name in detail.preconditions.as_map().keys() {
            assert!(declared.contains(&name.as_str()), "{id}: {name}");
        }
        assert_eq!(
            gist(&detail.payload),
            (brief.gist.clone(), brief.gist_cut),
            "{id}"
        );
        assert_eq!(detail.revisions[0].revision, brief.revision, "{id}");
        assert_eq!(
            detail.revisions[0].payload_hash, detail.payload_hash,
            "{id}"
        );
        for revision in &detail.revisions {
            let hash = PayloadHash::of(
                brief.kind.as_str(),
                &revision.payload,
                revision.preconditions.as_map(),
            );
            assert_eq!(hash.unwrap(), revision.payload_hash, "{id}");
        }
        if let Some(draft) = &detail.draft {
            payload_of(brief.kind.as_str(), &draft.payload);
        }
        assert_eq!(detail.packet.check(), Ok(()), "{id}");
        assert_eq!(detail.context.check(), Ok(()), "{id}");
        let mut fitted = proposal.clone();
        assert!(fitted.fit());
        assert_eq!(&fitted, proposal, "{id} is within its bounds");

        let vector = vectors.iter().find(|v| {
            v["kind"] == brief.kind.as_str()
                && v["payload"] == detail.payload
                && v["preconditions"] == Value::Object(detail.preconditions.as_map().clone())
        });
        if let Some(vector) = vector {
            matched += 1;
            assert_eq!(
                vector["payload_hash"],
                detail.payload_hash.to_string(),
                "{id}"
            );
        }
    }
    assert_eq!(actions, 7);
    assert_eq!(matched, 7, "the vectors are the cards' own");
}

/// The push card's one precondition is that the branch is still at its base, and it shows the whole
/// commit it publishes: never cut, its files within their bounds.
#[test]
fn the_push_card_shows_all_it_publishes() {
    use armageddon_proto::local_action::GitPush;
    use armageddon_proto::local_api::What;

    let card: Proposal = of(read(&fixtures().join("objects/push-preview.json")));
    let What::Action(brief) = &card.brief.what else {
        panic!("an action")
    };
    assert_eq!(brief.kind, armageddon_proto::LocalActionKind::GitPush);
    let action = card.action.as_ref().unwrap();
    let push: GitPush = of(action.payload.clone());
    assert_eq!(
        Value::Object(action.preconditions.as_map().clone()),
        json!({"remote_ref_at": push.base.as_str()})
    );
    let diff = action.context.push.as_ref().unwrap();
    assert_eq!(diff.check(), Ok(()));
    assert!(!action.context.cut && diff.left_out.is_empty());
    assert!(action.context.diff.is_none() && action.context.events.is_empty());
}

/// What the approvals send is what the proposals show: anything else is `conflict`.
#[test]
fn the_approvals_send_the_hashes_shown() {
    use armageddon_proto::jcs::PayloadHash;
    use armageddon_proto::local_api::proposals::{Approve, ApproveGroup, EditAndApprove};

    let previews = previews();
    let hash_of = |id: &str| {
        previews
            .iter()
            .find(|p| p.brief.id == *id)
            .and_then(|p| p.action.as_ref())
            .map(|a| a.payload_hash)
    };
    let approve: Approve = of(params_in("proposals.approve"));
    assert_eq!(hash_of(approve.id.as_ref()), Some(approve.payload_hash));

    let group: ApproveGroup = of(params_in("proposals.approve_group"));
    assert_eq!(group.check(), Ok(()));
    let workstream: armageddon_proto::local_api::proposals::ApproveWorkstream =
        of(params_in("proposals.approve_workstream"));
    assert_eq!(group.items, workstream.items);
    let known: Vec<_> = group
        .items
        .iter()
        .filter_map(|item| hash_of(item.id.as_ref()).map(|hash| (hash, item.payload_hash)))
        .collect();
    assert_eq!(known.len(), 2);
    assert!(known.iter().all(|(shown, sent)| shown == sent));

    let edit: EditAndApprove = of(params_in("proposals.edit_and_approve"));
    let base = previews.iter().find(|p| p.brief.id == edit.id).unwrap();
    let expected = PayloadHash::of(
        "message.reply",
        &edit.payload,
        base.action.as_ref().unwrap().preconditions.as_map(),
    );
    assert_eq!(
        expected.unwrap(),
        edit.payload_hash,
        "the base revision's preconditions"
    );
}

#[test]
fn mark_shown_names_only_displayed_rows_and_bounds_the_check() {
    use armageddon_proto::local_api::workstreams::{
        MAX_SINCE_LOOKED, MarkShown, ShownEvent, Workstream,
    };
    let page: Workstream = of(result_of("workstreams.get"));
    let mut mark: MarkShown = of(params_in("workstreams.mark_shown"));
    assert_eq!(mark.id, page.head.id);
    assert_eq!(
        mark.shown,
        page.since_looked[..2]
            .iter()
            .map(ShownEvent::from)
            .collect::<Vec<_>>()
    );
    assert_eq!(mark.check(), Ok(()));
    assert!(serde_json::from_value::<MarkShown>(params_in("workstreams.mark_looked")).is_err());

    mark.shown[1].id = mark.shown[0].id.clone();
    assert_eq!(mark.check(), Ok(()), "same id on a different bridge");
    mark.shown[1].bridge = mark.shown[0].bridge.clone();
    mark.shown[1].revision += 1;
    assert_eq!(mark.check().unwrap_err()[0].path, "shown[1]");
    mark.shown.truncate(1);
    mark.shown[0].revision = 0;
    assert_eq!(mark.check().unwrap_err()[0].path, "shown[0].revision");
    mark.shown
        .resize(MAX_SINCE_LOOKED + 1, mark.shown[0].clone());
    let problems = mark.check().unwrap_err();
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].path, "shown");
    mark.shown.clear();
    assert_eq!(mark.check().unwrap_err()[0].path, "shown");
}

#[test]
fn workstream_approval_binds_the_review_and_the_authority_snapshot() {
    use armageddon_proto::local_api::proposals::{ApproveWorkstream, GroupApproved, What};
    let name = "proposals.approve_workstream";
    let review: ApproveWorkstream = of(params_in(name));
    assert_eq!(review.check(), Ok(()));
    let request = Request::new(42, &review).unwrap();
    assert_eq!(request.method, name);
    assert_eq!(request.params, params_in(name));
    assert_eq!(review.revision.as_str(), "ar_01JFW000000000000000000001");
    let approved: GroupApproved = of(result_of(name));
    assert_eq!(approved.rows.len(), review.items.len());
    for item in review.items {
        let row = approved.rows.iter().find(|row| row.id == item.id).unwrap();
        assert_eq!(row.workstream.as_ref().unwrap().id, review.workstream);
        let What::Action(action) = &row.what else {
            panic!("expected a reviewed action")
        };
        assert_eq!(action.revision, item.revision);
    }
}

#[test]
fn workstream_approval_requires_the_authority_workstream_and_each_review() {
    let name = "proposals.approve_workstream";
    let invalid = |params, path: &str| {
        let request = Request {
            id: 42,
            method: name.into(),
            params,
        };
        let error = Params::parse(&request).unwrap_err();
        assert_eq!(error.code, ApiErrorCode::InvalidParams);
        assert_eq!(error.details.path.as_deref(), Some(path), "{error:?}");
    };
    for field in ["revision", "workstream", "items"] {
        let mut p = params_in(name);
        p.as_object_mut().unwrap().remove(field);
        invalid(p, field);
    }
    for bad in [
        Value::Null,
        json!(""),
        json!("a b"),
        json!("x".repeat(129)),
        json!(1),
    ] {
        let mut p = params_in(name);
        p["revision"] = bad;
        invalid(p, "revision");
    }
    let mut p = params_in(name);
    p["workstream"] = p["items"][0]["id"].clone();
    invalid(p, "workstream");
    for (field, bad) in [
        ("id", json!("wrong")),
        ("revision", json!(-1)),
        ("payload_hash", json!("bad")),
    ] {
        let path = format!("items[1].{field}");
        let mut p = params_in(name);
        p["items"][1][field] = bad;
        invalid(p.clone(), &path);
        p["items"][1].as_object_mut().unwrap().remove(field);
        invalid(p, &path);
    }
}

/// What the person or an agent writes in the fixtures passes the daemon's checks, and the
/// packet's error is the problem `DevPropose::check` gives, at its path.
#[test]
fn the_params_pass_their_checks() {
    use armageddon_proto::local_api::autonomy::SetAutonomy;
    use armageddon_proto::local_api::dev::DevPropose;
    use armageddon_proto::local_api::pins::PressPin;
    use armageddon_proto::local_api::proposals::{
        DeferProposal, EditAndApprove, RejectProposal, SaveDraft, SendFeedback,
    };
    use armageddon_proto::local_api::rules::{AddMemory, AddRule, EditMemory, EditRule};
    use armageddon_proto::local_api::workstreams::{AddCommitment, AddNote, AddWatch};

    assert_eq!(of::<DevPropose>(params_in("dev.propose")).check(), Ok(()));
    assert_eq!(of::<PressPin>(params_in("pins.press")).check(), Ok(()));
    assert_eq!(of::<AddRule>(params_in("rules.add")).check(), Ok(()));
    assert_eq!(of::<EditRule>(params_in("rules.edit")).check(), Ok(()));
    assert_eq!(of::<AddMemory>(params_in("memories.add")).check(), Ok(()));
    assert_eq!(of::<EditMemory>(params_in("memories.edit")).check(), Ok(()));
    assert_eq!(of::<AddNote>(params_in("workstreams.note")).check(), Ok(()));
    assert_eq!(
        of::<AddWatch>(params_in("workstreams.watch")).check(),
        Ok(())
    );
    assert_eq!(
        of::<AddCommitment>(params_in("commitments.add")).check(),
        Ok(())
    );
    assert_eq!(
        of::<DeferProposal>(params_in("proposals.defer")).check(),
        Ok(())
    );
    assert_eq!(
        of::<RejectProposal>(params_in("proposals.reject")).check(),
        Ok(())
    );
    assert_eq!(
        of::<SendFeedback>(params_in("proposals.feedback")).check(),
        Ok(())
    );
    assert_eq!(
        of::<SaveDraft>(params_in("proposals.save_draft")).check(),
        Ok(())
    );
    assert_eq!(
        of::<EditAndApprove>(params_in("proposals.edit_and_approve")).check(),
        Ok(())
    );
    assert_eq!(of::<SetAutonomy>(params_in("autonomy.set")).check(), Ok(()));
    assert_eq!(
        of::<SetAttention>(params_in("attention.set")).check(),
        Ok(())
    );
    assert_eq!(of::<StartFocus>(params_in("focus.start")).check(), Ok(()));
    assert_eq!(of::<SearchQuery>(params_in("search.query")).check(), Ok(()));
    let stale = read(&fixtures().join("errors/conflict.attention.json"));
    assert_eq!(
        of::<SetAttention>(stale["request"]["params"].clone()).check(),
        Ok(()),
        "a conflict, never invalid params"
    );

    let fixture = read(&fixtures().join("errors/invalid_params.packet.json"));
    let problems = of::<DevPropose>(fixture["request"]["params"].clone())
        .check()
        .unwrap_err();
    let error: ApiError = of(fixture["response"]["error"].clone());
    assert_eq!(error.details.problems, problems);
    assert_eq!(
        error.details.path.as_deref(),
        Some(problems[0].path.as_str())
    );
    assert_eq!(
        error.message,
        format!("{}: {}", problems[0].path, problems[0].message)
    );
}

/// Each state once, in the card-states sheet's order.
#[test]
fn every_proposal_state_has_a_fixture() {
    use armageddon_proto::local_api::StateName::*;
    let states: Vec<ProposalBrief> = of(read(&fixtures().join("objects/proposal-states.json")));
    let names: Vec<_> = states.iter().map(|b| b.state.name()).collect();
    assert_eq!(
        names,
        [
            Pending,
            CountingDown,
            Sending,
            Sent,
            Failed,
            NotSent,
            Unknown,
            Expired,
            Stale,
            Deferred,
            Hidden,
            Rejected,
            Dismissed,
            Accepted,
            Withdrawn
        ]
    );
}

/// Every answer in the fixtures is within its bounds: `fit` changes nothing.
#[test]
fn every_answer_in_the_fixtures_is_within_its_bounds() {
    use armageddon_proto::local_api::activity::ActivityPage;
    use armageddon_proto::local_api::proposals::ProposalPage;
    use armageddon_proto::local_api::recent::RecentPage;
    use armageddon_proto::local_api::workstreams::{TimelinePage, Workstream, WorkstreamList};

    let mut workstream: Workstream = of(result_of("workstreams.get"));
    let before = workstream.clone();
    assert!(workstream.fit());
    assert_eq!(workstream, before);
    let mut list: WorkstreamList = of(result_of("workstreams.list"));
    let before = list.clone();
    list.fit();
    assert_eq!(list, before);

    fn page_fits<T: DeserializeOwned + PartialEq + std::fmt::Debug + Clone>(
        value: Value,
        fit: fn(&mut T) -> u32,
    ) {
        let mut page: T = of(value);
        let before = page.clone();
        assert_eq!(fit(&mut page), 0);
        assert_eq!(page, before);
    }
    page_fits(result_of("workstreams.timeline"), TimelinePage::fit);
    page_fits(result_of("activity.list"), ActivityPage::fit);
    page_fits(result_of("proposals.list"), ProposalPage::fit);
    page_fits(result_of("bridges.recent"), RecentPage::fit);
    let topic = read(&fixtures().join("topics/activity.json"));
    page_fits(
        topic["response"]["result"]["snapshot"].clone(),
        ActivityPage::fit,
    );

    let topic = read(&fixtures().join("topics/inbox.json"));
    for value in [
        topic["response"]["result"]["snapshot"].clone(),
        read(&fixtures().join("objects/inbox-many.json")),
    ] {
        let mut inbox: Inbox = of(value);
        let before = inbox.clone();
        inbox.fit();
        assert_eq!(inbox, before);
    }

    let mut hits: SearchHits = of(result_of("search.query"));
    let before = hits.clone();
    hits.fit(None);
    assert_eq!(hits, before);
    let briefings: Vec<Briefing> = of(read(&fixtures().join("objects/briefings.json")));
    for mut briefing in briefings
        .into_iter()
        .chain([of(result_of("briefings.get"))])
    {
        let before = briefing.clone();
        briefing.fit();
        assert_eq!(briefing, before);
    }
}

/// The head of workstream `id` in a method's answer.
fn heads_of(method: &str, id: &str) -> Value {
    result_of(method)["workstreams"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == id)
        .unwrap()
        .clone()
}

/// Minutes from `at` to 11:24, the frames' now.
fn age(at: &Value) -> i64 {
    let at: jiff::Timestamp = at.as_str().unwrap().parse().unwrap();
    let now: jiff::Timestamp = "2026-12-15T11:24:00Z".parse().unwrap();
    (now.as_second() - at.as_second()) / 60
}

#[test]
fn the_m4_fixtures_tell_the_frames_story() {
    let topic = read(&fixtures().join("topics/inbox.json"));
    let inbox = &topic["response"]["result"]["snapshot"];
    let rows = inbox["rows"].as_array().unwrap();
    // inbox-filter: "Deferred 2 · Hidden by rules 3 · Decided 14".
    assert_eq!(
        inbox["counts"],
        json!({"deferred": 2, "hidden": 3, "decided_today": 14})
    );
    // inbox-filter: "Needs you 8", every row and every ask that needs you.
    let asks = inbox["asks"].as_array().unwrap();
    let needing = rows.iter().filter(|r| r["needs_you"] == true).count()
        + asks.iter().filter(|a| a["needs_you"] == true).count();
    assert_eq!(inbox["needs_you"], json!(needing));
    assert_eq!(needing, 8);
    // inbox-quiet: "Watching 5 sources · checked 2 min ago".
    assert_eq!(
        inbox["watching"],
        json!({"bridges": 5, "checked_at": "2026-12-15T11:22:00Z"})
    );
    // inbox-empty-degraded: "GitLab is rate-limited and Splunk is 25 min stale", as
    // bridges.list's coverage has them.
    let list = result_of("bridges.list");
    let bridge = |id: &str| {
        list["bridges"]
            .as_array()
            .unwrap()
            .iter()
            .find(|b| b["id"] == id)
            .unwrap()
            .clone()
    };
    let behind = inbox["behind"].as_array().unwrap();
    assert_eq!(behind[0]["bridge"], "gitlab");
    assert_eq!(behind[0]["lag"], "degraded");
    assert_eq!(
        behind[0]["since"],
        bridge("gitlab")["coverage"]["behind_since"]
    );
    assert_eq!(behind[1]["bridge"], "splunk");
    assert_eq!(behind[1]["lag"], "stale");
    assert_eq!(
        behind[1]["complete_until"],
        bridge("splunk")["coverage"]["behind_since"]
    );
    // inboxlist: "React 👀 to Priya's deploy message · 0:18": it sends 18 s after 11:24, and may
    // begin until 15 min after that.
    let countdown = &rows[0]["state"];
    assert_eq!(countdown["state"], "counting_down");
    assert_eq!(countdown["sends_at"], "2026-12-15T11:24:18Z");
    assert_eq!(countdown["approval"]["deadline"], "2026-12-15T11:39:18Z");

    // inbox-post: the chart's threshold at 800 ms, the deploy marked at 10:58, 910 ms at 11:02.
    let previews = read(&fixtures().join("objects/previews.json"));
    let post = previews
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["brief"]["what"]["kind"] == "message.send")
        .unwrap();
    let chart = &post["action"]["context"]["charts"][0];
    assert_eq!(chart["threshold"], 800);
    assert_eq!(
        chart["marks"],
        json!([{"at": "2026-12-15T10:58:00Z", "label": "v2.31.0"}])
    );
    assert!(
        chart["points"]
            .as_array()
            .unwrap()
            .contains(&json!({"at": "2026-12-15T11:02:00Z", "value": 910}))
    );
    assert!(
        post["action"]["payload"].get("chart").is_none(),
        "evidence isn't sent"
    );

    // inbox-many: 54 decisions, two of them agents' asks, each once, each needing you, the
    // frame's in its order.
    let many = read(&fixtures().join("objects/inbox-many.json"));
    let many_rows = many["rows"].as_array().unwrap();
    assert_eq!(many_rows.len(), 52);
    let many_asks = many["asks"].as_array().unwrap();
    assert_eq!(many_asks.len(), 2);
    assert!(many_asks.iter().all(|a| a["needs_you"] == true));
    assert_eq!(many["needs_you"], 54);
    // "Allow a Splunk search · 3 min" and "Answer Coder: keep the old column? · 14 min".
    let asked: Vec<_> = many_asks
        .iter()
        .map(|a| (a["role"].as_str().unwrap(), age(&a["asked_at"])))
        .collect();
    assert_eq!(asked, [("investigator", 3), ("coder", 14)]);
    let ids: BTreeSet<_> = many_rows
        .iter()
        .map(|r| r["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 52);
    assert!(many_rows.iter().all(|r| r["needs_you"] == true));
    let seen: Vec<_> = many_rows[..10]
        .iter()
        .map(|r| (r["what"]["kind"].as_str().unwrap(), age(&r["created_at"])))
        .collect();
    assert_eq!(
        seen,
        [
            ("message.send", 9),
            ("message.reply", 6),
            ("ticket.transition", 6),
            ("change.comment", 12),
            ("change.comment", 38),
            ("change.comment", 40),
            ("ticket.transition", 40),
            ("message.reply", 60),
            ("change.approve", 120),
            ("message.send", 120)
        ]
    );

    // The people as the frames name them.
    let previews = crate::previews();
    let reply = previews
        .iter()
        .find(|p| p.brief.id == *"prop_01JFP000000000000000000001");
    let reply = serde_json::to_value(reply.unwrap()).unwrap();
    let thread = &reply["action"]["context"]["events"];
    // inbox: Sam Patel at 09:12, then Dana Kim at 09:21; her row reads "Dana waiting 2 h".
    assert_eq!(thread[0]["event"]["actor"]["display_name"], "Sam Patel");
    assert_eq!(thread[0]["event"]["occurred_at"], "2026-12-15T09:12:00Z");
    let dana = &thread[1]["event"];
    assert_eq!(dana["actor"]["display_name"], "Dana Kim");
    assert_eq!(dana["occurred_at"], "2026-12-15T09:21:00Z");
    assert_eq!(reply["brief"]["cause"]["at"], dana["occurred_at"]);
    assert_eq!(age(&dana["occurred_at"]) / 60, 2, "Dana waiting 2 h");
    assert_eq!(
        reply["action"]["preconditions"]["not_replied_since"],
        dana["occurred_at"]
    );
    // inbox-full: "Dana in #team-payments 09:21".
    assert_eq!(
        reply["action"]["packet"]["sources"][0]["at"],
        dana["occurred_at"]
    );

    // inbox-countdown: Priya Nair's 11:20 message in #infra-deploys, with 🚀 3 and 👀 1.
    let react = previews
        .iter()
        .find(|p| p.brief.id == *"prop_01JFP000000000000000000005");
    let react = serde_json::to_value(react.unwrap()).unwrap();
    let priya = &react["action"]["context"]["events"][0]["event"];
    assert_eq!(priya["actor"]["display_name"], "Priya Nair");
    assert_eq!(priya["occurred_at"], "2026-12-15T11:20:00Z");
    assert_eq!(priya["location"]["label"], "#infra-deploys");
    assert_eq!(react["brief"]["place"]["label"], "#infra-deploys");
    assert_eq!(
        priya["text"],
        "v2.31.1 is rolling out to prod. Watch #checkout-oncall for the next 15 min"
    );
    assert_eq!(priya["fields"]["reactions"], json!(["rocket:3", "eyes:1"]));
    assert_eq!(react["action"]["payload"]["on"], priya["id"]);

    // board: Checkout latency's "2 decisions", its post and its Splunk search.
    let checkout = heads_of("workstreams.list", "ws_01JFW000000000000000CHK231");
    assert_eq!(checkout["needs_you"], 2);

    // workstream: PAY-42 "2 decisions"; board: "Needs you 3".
    let workstream = result_of("workstreams.get");
    assert_eq!(workstream["head"]["needs_you"], 2);
    assert_eq!(workstream["decisions"].as_array().unwrap().len(), 2);
    let heads = result_of("workstreams.list");
    let needing = heads["workstreams"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|h| h.get("needs_you").is_some())
        .count();
    assert_eq!(needing, 3);

    // settings-autonomy: "Add a reaction · Countdown 30 s", and "Reply in #team-payments ·
    // Countdown 30 s" as an override.
    let autonomy = result_of("autonomy.get");
    assert!(autonomy["kinds"].as_array().unwrap().contains(&json!(
        {"bridge": "slack", "kind": "message.react", "level": "countdown", "seconds": 30}
    )));
    assert_eq!(
        autonomy["overrides"],
        json!([{"bridge": "slack", "kind": "message.reply", "scope": "channel:C0123",
            "level": "countdown", "seconds": 30}])
    );
}

// ---------------------------------------------------------------------------------------------
// M6: the agents.

fn glyph_name(glyph: armageddon_proto::local_api::agents::transcript::ToolGlyph) -> &'static str {
    use armageddon_proto::local_api::agents::transcript::ToolGlyph;
    match glyph {
        ToolGlyph::Search => "search",
        ToolGlyph::Compare => "compare",
        ToolGlyph::Read => "read",
        ToolGlyph::Run => "run",
        ToolGlyph::Edit => "edit",
        ToolGlyph::Other => "other",
    }
}

/// Every value under `value` that has `key`, depth first.
fn having<'a>(value: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match value {
        Value::Object(object) => {
            if object.contains_key(key) {
                out.push(value);
            }
            object.values().for_each(|v| having(v, key, out));
        }
        Value::Array(items) => items.iter().for_each(|v| having(v, key, out)),
        _ => {}
    }
}

fn tags(values: &[Value], tag: &str) -> BTreeSet<String> {
    values
        .iter()
        .map(|v| v[tag].as_str().unwrap().to_owned())
        .collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

/// The agents' objects: every session state, failure, entry, tool call, ask, call, ask state
/// and answer, each read and written back the same; each tool row with the glyph its frame
/// draws.
#[test]
fn every_agent_object_round_trips() {
    use armageddon_proto::local_api::agents::transcript::{EntryWhat, ToolCall};

    let states = read(&fixtures().join("objects/agent-states.json"));
    let states = states.as_array().unwrap();
    for state in states {
        same::<SessionState>(state, "agent-states");
    }
    assert_eq!(
        tags(states, "state"),
        set(&[
            "queued",
            "working",
            "needs_you",
            "idle",
            "live",
            "done",
            "failed",
            "stopped"
        ])
    );
    let failures: Vec<_> = states
        .iter()
        .filter_map(|s| s.get("why").filter(|w| w.is_object()).cloned())
        .collect();
    assert_eq!(
        tags(&failures, "failure"),
        set(&["error", "budget", "exited", "tools_lost", "interrupted"])
    );
    let held: BTreeSet<_> = states.iter().filter_map(|s| s["why"].as_str()).collect();
    assert_eq!(held, BTreeSet::from(["at_once", "day_budget"]));

    let transcript = read(&fixtures().join("objects/transcript.json"));
    let mut entries = Vec::new();
    let mut calls = Vec::new();
    for item in transcript.as_array().unwrap() {
        same::<Entry>(&item["entry"], "transcript");
        let entry: Entry = of(item["entry"].clone());
        let glyph = match &entry.what {
            EntryWhat::Tool { call, .. } => {
                calls.push(serde_json::to_value(call).unwrap());
                Some(glyph_name(call.glyph()))
            }
            _ => None,
        };
        assert_eq!(glyph, item["glyph"].as_str(), "{}", item["entry"]);
        entries.push(item["entry"]["what"].clone());
    }
    assert_eq!(
        tags(&entries, "entry"),
        set(&["words", "tool", "diff", "you", "ask", "resumed"])
    );
    let outcomes: BTreeSet<_> = entries
        .iter()
        .filter_map(|e| e["outcome"]["status"].as_str())
        .collect();
    assert_eq!(outcomes, BTreeSet::from(["ok", "error", "denied", "cut"]));
    assert_eq!(
        tags(&calls, "tool"),
        set(&[
            "bash",
            "read",
            "grep",
            "glob",
            "edit",
            "write",
            "bridge",
            "events_search",
            "events_get",
            "workstream_get",
            "workstream_note",
            "pin_set",
            "propose_action",
            "other"
        ])
    );
    let _: fn(&ToolCall) -> _ = ToolCall::glyph;

    let asks = read(&fixtures().join("objects/asks.json"));
    let asks = asks.as_array().unwrap();
    let mut whats = Vec::new();
    let mut ask_calls = Vec::new();
    let mut answer_states = Vec::new();
    let mut answers = Vec::new();
    for value in asks {
        same::<AskRow>(value, "asks");
        whats.push(value["what"].clone());
        if let Some(call) = value["what"].get("call") {
            ask_calls.push(call.clone());
        }
        answer_states.push(value["state"].clone());
        if let Some(answer) = value["state"].get("answer") {
            answers.push(
                answer
                    .get("choice")
                    .or(answer.get("answer"))
                    .unwrap()
                    .clone(),
            );
        }
    }
    assert_eq!(tags(&whats, "ask"), set(&["permission", "question"]));
    assert_eq!(
        tags(&ask_calls, "call"),
        set(&["bash", "file", "bridge", "other"])
    );
    assert_eq!(
        tags(&answer_states, "state"),
        set(&["waiting", "answered", "withdrawn", "expired"])
    );
    let answers: BTreeSet<_> = answers.iter().map(|a| a.as_str().unwrap()).collect();
    assert_eq!(
        answers,
        BTreeSet::from([
            "allow_once",
            "always_allow",
            "deny",
            "deny_and_explain",
            "choice",
            "words"
        ])
    );
    let rules: Vec<_> = whats
        .iter()
        .filter_map(|w| w.get("always_allow").cloned())
        .collect();
    assert_eq!(
        tags(&rules, "rule"),
        set(&["bash", "edit", "write", "bridge_request"])
    );
}

/// Every ask anywhere needs you exactly while it waits (I6), every question keeps to what
/// `ask_user` may ask, and every ask and session is within its bounds.
#[test]
fn every_ask_and_session_in_the_fixtures_is_consistent() {
    use armageddon_proto::local_api::agents::SessionBrief;
    use armageddon_proto::local_api::agents::asks::AskWhat;
    let (mut asks, mut sessions) = (0, 0);
    for (name, fixture) in every_fixture() {
        let mut found = Vec::new();
        having(&fixture, "asked_at", &mut found);
        for value in found {
            asks += 1;
            let ask: AskRow = of(value.clone());
            assert_eq!(ask.needs_you, ask.state.needs_you(), "{name}: {}", ask.id);
            if let AskWhat::Question(question) = &ask.what {
                assert_eq!(question.check(), Ok(()), "{name}: {}", ask.id);
            }
            let mut fitted = ask.clone();
            fitted.fit();
            assert_eq!(fitted, ask, "{name}: {} is within its bounds", ask.id);
        }
        let mut found = Vec::new();
        having(&fixture, "ran_ms", &mut found);
        // A bridge's exit has its `ran_ms` too; a session has its model.
        for value in found.into_iter().filter(|v| v.get("model").is_some()) {
            sessions += 1;
            let session: SessionBrief = of(value.clone());
            let mut fitted = session.clone();
            fitted.fit();
            assert_eq!(
                fitted, session,
                "{name}: {} is within its bounds",
                session.id
            );
        }
    }
    assert!(asks > 20, "{asks} asks");
    assert!(sessions > 15, "{sessions} sessions");
}

/// The agents' answers are within their bounds: `fit` leaves out and changes nothing.
#[test]
fn every_agents_answer_is_within_its_bounds() {
    use armageddon_proto::local_api::agents::transcript::TranscriptPage;
    use armageddon_proto::local_api::agents::{AgentList, AgentPage, AgentSession};

    let topic = read(&fixtures().join("topics/agents.json"));
    let mut list: AgentList = of(topic["response"]["result"]["snapshot"].clone());
    let before = list.clone();
    assert_eq!(list.fit(), 0);
    assert_eq!(list, before);

    let topic = read(&fixtures().join("topics/agent.json"));
    for value in [
        topic["response"]["result"]["snapshot"].clone(),
        result_of("agents.get"),
    ] {
        let mut session: AgentSession = of(value);
        let before = session.clone();
        assert_eq!(session.fit(), 0);
        assert_eq!(session, before);
    }
    let mut page: TranscriptPage = of(result_of("agents.transcript"));
    let before = page.clone();
    assert_eq!(page.fit(), 0);
    assert_eq!(page, before);
    let mut page: AgentPage = of(result_of("agents.list"));
    let before = page.clone();
    assert_eq!(page.fit(), 0);
    assert_eq!(page, before);
}

/// What the person writes, and what the daemon hands over, pass their checks.
#[test]
fn the_agents_params_pass_their_checks() {
    use armageddon_proto::local_api::agents::asks::{AnswerPermission, AnswerQuestion};
    use armageddon_proto::local_api::agents::live::{LiveHandover, LiveStarted};
    use armageddon_proto::local_api::agents::settings::PutAgentSettings;
    use armageddon_proto::local_api::agents::transcript::SendMessage;

    assert_eq!(
        of::<AnswerPermission>(params_in("agents.answer_permission")).check(),
        Ok(())
    );
    assert_eq!(
        of::<AnswerQuestion>(params_in("agents.answer_question")).check(),
        Ok(())
    );
    assert_eq!(
        of::<SendMessage>(params_in("agents.message")).check(),
        Ok(())
    );
    assert_eq!(
        of::<LiveStarted>(params_in("agents.live_started")).check(),
        Ok(())
    );
    assert_eq!(
        of::<PutAgentSettings>(params_in("agents.settings_put")).check(),
        Ok(())
    );
    assert_eq!(
        of::<LiveHandover>(result_of("agents.open_live")).check(),
        Ok(())
    );
    // Back from settings_get, as read, the settings pass too.
    let settings = result_of("agents.settings_get");
    assert_eq!(
        of::<PutAgentSettings>(json!({ "settings": settings })).check(),
        Ok(())
    );
}

/// Minutes a session has run at 11:24: its finished runs, and the one going.
fn ran(session: &Value) -> i64 {
    let finished = session["ran_ms"].as_i64().unwrap() / 60_000;
    finished + session.get("running_since").map_or(0, age)
}

#[test]
fn the_m6_fixtures_tell_the_frames_story() {
    // agents: the current sessions, then "Earlier today".
    let topic = read(&fixtures().join("topics/agents.json"));
    let list = &topic["response"]["result"]["snapshot"];
    let row = |s: &Value| {
        (
            s["role"].as_str().unwrap().to_owned(),
            s["workstream"]["title"].as_str().unwrap_or("").to_owned(),
            s["state"]["state"].as_str().unwrap().to_owned(),
            ran(s),
            s["cost_micros"].as_u64(),
        )
    };
    let current: Vec<_> = list["current"]
        .as_array()
        .unwrap()
        .iter()
        .map(row)
        .collect();
    let owned = |r: &str, w: &str, s: &str, m: i64, c: u64| {
        (r.to_owned(), w.to_owned(), s.to_owned(), m, Some(c))
    };
    assert_eq!(
        current[..2],
        [
            owned(
                "investigator",
                "Checkout latency after v2.31.0",
                "needs_you",
                12,
                380_000
            ),
            owned(
                "coder",
                "Billing: move to minor units",
                "working",
                8,
                420_000
            ),
        ]
    );
    assert_eq!(
        (current[2].0.as_str(), current[2].2.as_str()),
        ("assistant", "idle")
    );
    assert_eq!(current[2].4, Some(60_000));
    let earlier: Vec<_> = list["earlier"]
        .as_array()
        .unwrap()
        .iter()
        .map(row)
        .collect();
    assert_eq!(
        earlier,
        [
            owned(
                "reviewer",
                "Review: pay/api!118 retry budget",
                "done",
                4,
                210_000
            ),
            owned("drafter", "PAY-42 Refund rounding", "done", 1, 30_000),
            owned(
                "coder",
                "Billing: move to minor units",
                "failed",
                6,
                350_000
            ),
            owned(
                "investigator",
                "OPS-7 Rotate staging certificates",
                "stopped",
                2,
                40_000
            ),
        ]
    );
    let earlier = list["earlier"].as_array().unwrap();
    assert_eq!(
        earlier[0]["state"]["summary"],
        "1 finding, 2 nitpicks held back"
    );
    assert_eq!(earlier[1]["state"]["summary"], "drafted the reply to Dana");
    assert_eq!(
        earlier[2]["state"],
        json!({"state": "failed", "why": {"failure": "error",
            "text": "the build broke after a rebase"}, "retry": true})
    );
    // "Needs you · wants to run a Splunk search"; "Working · running `cargo test -p billing`".
    let current = list["current"].as_array().unwrap();
    let wants = &current[0]["state"]["ask"]["what"]["call"];
    assert_eq!(
        (&wants["bridge"], &wants["kind"]),
        (&json!("splunk"), &json!("search"))
    );
    assert_eq!(
        current[1]["state"]["doing"],
        json!({"tool": "bash", "command": "cargo test -p billing"})
    );

    // The sessions that prepared the Inbox's cards are these.
    let previews = read(&fixtures().join("objects/previews.json"));
    let by = |kind: &str| {
        previews
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["brief"]["what"]["kind"] == kind)
            .unwrap()["action"]["packet"]["provenance"]["session"]
            .clone()
    };
    assert_eq!(by("message.reply"), earlier[1]["id"]);
    assert_eq!(by("change.comment"), earlier[0]["id"]);
    assert_eq!(by("message.send"), current[0]["id"]);

    // agent-session: Opus 5.5, needs you; the transcript as the frame draws it, oldest first.
    let session = result_of("agents.get");
    assert_eq!(session["head"]["model"], "claude-opus-5-5");
    let mut entries = session["entries"].as_array().unwrap().clone();
    entries.reverse();
    let kinds: Vec<_> = entries
        .iter()
        .map(|e| e["what"]["entry"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "words", "tool", "tool", "tool", "words", "diff", "tool", "words"
        ]
    );
    // "Ran saved search checkout-p95 · 1,204 events 2.1 s", "· 3 files 0.6 s", "0.1 s".
    let tools: Vec<_> = entries[1..4]
        .iter()
        .map(|e| {
            (
                e["what"]["outcome"]["count"].as_u64(),
                e["what"]["took_ms"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(tools, [(Some(1204), 2100), (Some(3), 600), (None, 100)]);
    assert_eq!(
        entries[1]["what"]["call"]["params"]["scope"],
        "saved:checkout-p95"
    );
    assert_eq!(entries[3]["what"]["call"]["path"], "src/db/pool.rs");
    // The pool's diff from pay/api!121: 14 context, 15 removed, 15 added, 16 context.
    let diff = &entries[5]["what"];
    assert_eq!(diff["path"], "src/db/pool.rs");
    assert_eq!(diff["source"]["label"], "pay/api!121");
    let numbers: Vec<_> = diff["hunks"][0]["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["old"].as_u64(), l["new"].as_u64()))
        .collect();
    assert_eq!(
        numbers,
        [
            (Some(14), Some(14)),
            (Some(15), None),
            (None, Some(15)),
            (Some(16), Some(16))
        ]
    );
    // "Investigator wants to run a Splunk search · 3 min": the same ask in the Inbox and in a
    // notice, with Always allow offered.
    let ask = &result_of("agents.waiting");
    let request = params_in("agents.waiting");
    assert_eq!(request["session"], session["head"]["id"]);
    assert_eq!(request["ask"], session["head"]["state"]["ask"]["id"]);
    assert_eq!(ask["session"], request["session"]);
    assert_eq!(ask["id"], request["ask"]);
    assert_eq!(age(&ask["asked_at"]), 3);
    assert_eq!(ask["state"]["state"], "waiting");
    assert_eq!(
        ask["what"]["always_allow"],
        json!({"rule": "bridge_request", "bridge": "splunk", "kind": "search"})
    );
    let params: Value =
        serde_json::from_str(ask["what"]["call"]["params"].as_str().unwrap()).unwrap();
    assert_eq!(
        params["query"],
        "index=checkout earliest=-1h | stats p95(duration) by endpoint"
    );
    let inbox = read(&fixtures().join("topics/inbox.json"));
    assert_eq!(&inbox["response"]["result"]["snapshot"]["asks"][0], ask);
    let notices = read(&fixtures().join("topics/notifications.json"));
    let asked = notices["pushes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["data"]["what"] == "asked")
        .unwrap();
    assert_eq!(&asked["data"]["ask"], ask);

    // agent-question: the coder's question, its two choices each a title and a line.
    let asks = read(&fixtures().join("objects/asks.json"));
    let question = asks
        .as_array()
        .unwrap()
        .iter()
        .find(|a| {
            a["what"]["question"]
                .as_str()
                .is_some_and(|q| q.starts_with("Round once"))
        })
        .unwrap();
    assert_eq!(
        question["what"]["choices"],
        json!([
            {"title": "Round once on the total",
                "detail": "Line items may not add up to the total by a cent"},
            {"title": "Add a correction line",
                "detail": "Every line adds up; invoices get one extra line"}
        ])
    );

    // Settings → Agents: the governor's defaults, and no budget anywhere (16 Dec).
    let settings = result_of("agents.settings_get");
    let at_once: Vec<_> = settings["roles"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| (r["role"].as_str().unwrap(), r["at_once"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        at_once,
        [
            ("triage", 1),
            ("summarize", 1),
            ("drafter", 3),
            ("assistant", 1),
            ("investigator", 2),
            ("reviewer", 2),
            ("coder", 1)
        ]
    );
    assert_eq!(settings["total"], json!({"at_once": 6}));
    let mut budgets = Vec::new();
    having(&settings, "per_run_micros", &mut budgets);
    having(&settings, "per_day_micros", &mut budgets);
    assert!(budgets.is_empty(), "no budget unless set");

    // Open live hands over no secret: the MCP config is a file, named by its path.
    let live = result_of("agents.open_live");
    let args: Vec<_> = live["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a.as_str().unwrap())
        .collect();
    let at = args.iter().position(|a| *a == "--mcp-config").unwrap();
    assert!(args[at + 1].starts_with('/') && args[at + 1].ends_with(".json"));
    assert!(
        args.windows(2)
            .any(|w| w == ["--permission-mode", "default"])
    );
    // Its environment is the headless runs': the person's own (LANG, USER, CARGO_HOME), with
    // nothing credential-like and no CLAUDE* but CLAUDE_CONFIG_DIR and what the daemon sets.
    let names: Vec<_> = live["env"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p[0].as_str().unwrap())
        .collect();
    for kept in ["PATH", "HOME", "USER", "LANG", "TMPDIR", "CARGO_HOME"] {
        assert!(names.contains(&kept), "{kept} in {names:?}");
    }
    for name in &names {
        let upper = name.to_ascii_uppercase();
        let credential = [
            "_TOKEN",
            "_SECRET",
            "_SECRET_KEY",
            "_PASSWORD",
            "_API_KEY",
            "_ACCESS_KEY",
            "_CREDENTIALS",
        ]
        .iter()
        .any(|s| upper.ends_with(s))
            || [
                "ANTHROPIC_",
                "OLO_ARMADA_",
                "ARMAGEDDON_",
                "AWS_",
                "AZURE_",
                "GOOGLE_APPLICATION_CREDENTIALS",
            ]
            .iter()
            .any(|p| upper.starts_with(p))
            || ["SSH_AUTH_SOCK", "GPG_AGENT_INFO"].contains(&upper.as_str());
        assert!(!credential, "{name} is stripped");
        assert!(
            !upper.starts_with("CLAUDE")
                || upper == "CLAUDE_CONFIG_DIR"
                || upper.starts_with("CLAUDE_CODE_DISABLE_"),
            "{name} is stripped"
        );
    }

    // `agents.list` pages on from the snapshot's `next`.
    assert_eq!(params_in("agents.list")["before"], list["next"]);
}

/// The Inbox's pushes replayed on its snapshot: the needs-you count is pushed whenever a row
/// or an ask changes it, and every summary pushed holds the rows and asks that need you.
#[test]
fn the_inbox_pushes_its_count_whenever_it_changes() {
    let topic = read(&fixtures().join("topics/inbox.json"));
    let snapshot = &topic["response"]["result"]["snapshot"];
    let mut needing: BTreeSet<String> = snapshot["rows"]
        .as_array()
        .unwrap()
        .iter()
        .chain(snapshot["asks"].as_array().unwrap())
        .filter(|r| r["needs_you"] == true)
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(snapshot["needs_you"], json!(needing.len()));
    let mut owed = None;
    let mut counts = Vec::new();
    for push in topic["pushes"].as_array().unwrap() {
        let data = &push["data"];
        let before = needing.len();
        match data["change"].as_str().unwrap() {
            "summary" => {
                assert_eq!(data["summary"]["needs_you"], json!(needing.len()), "{push}");
                counts.push(needing.len());
                owed = None;
                continue;
            }
            "row" | "ask" => {
                let row = data.get("row").or(data.get("ask")).unwrap();
                let id = row["id"].as_str().unwrap().to_owned();
                if row["needs_you"] == true {
                    needing.insert(id);
                } else {
                    needing.remove(&id);
                }
            }
            "removed" | "ask_removed" => {
                let row = data.get("row").or(data.get("ask")).unwrap();
                needing.remove(row["id"].as_str().unwrap());
            }
            other => panic!("{other}"),
        }
        assert_eq!(owed, None, "a summary follows a change of the count");
        if needing.len() != before {
            owed = Some(needing.len());
        }
    }
    assert_eq!(owed, None, "a summary follows a change of the count");
    // Dana's reply goes out (7), the Splunk search is answered (6), the rounding question
    // comes (7); focus begins, and holds what needs you without counting it less (7).
    assert_eq!(counts, [8, 7, 6, 7, 7]);
}

/// Every ask anywhere ends at or after it was asked, and an ask's entry is at its `asked_at`.
/// Each topic's notices come in time order. A session that failed on its budget says what it
/// spent.
#[test]
fn the_agents_times_hold_together() {
    for (name, fixture) in every_fixture() {
        let mut asks = Vec::new();
        having(&fixture, "asked_at", &mut asks);
        for ask in asks {
            if let Some(at) = ask["state"].get("at") {
                let at: jiff::Timestamp = at.as_str().unwrap().parse().unwrap();
                let asked: jiff::Timestamp = ask["asked_at"].as_str().unwrap().parse().unwrap();
                assert!(
                    at >= asked,
                    "{name}: {} ends before it was asked",
                    ask["id"]
                );
            }
        }
        let mut entries = Vec::new();
        having(&fixture, "n", &mut entries);
        for entry in entries {
            if entry["what"]["entry"] == "ask" {
                assert_eq!(
                    entry["at"], entry["what"]["ask"]["asked_at"],
                    "{name}: entry {}",
                    entry["n"]
                );
            }
        }
        let mut sessions = Vec::new();
        having(&fixture, "ran_ms", &mut sessions);
        for session in sessions {
            if let Some(most) = session["state"]["why"].get("most_micros") {
                assert!(
                    session["cost_micros"].as_u64() >= most.as_u64(),
                    "{name}: {} says what it spent",
                    session["id"]
                );
            }
        }
    }
    let notices = read(&fixtures().join("topics/notifications.json"));
    let times: Vec<jiff::Timestamp> = notices["pushes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["data"]["at"].as_str().unwrap().parse().unwrap())
        .collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]), "{times:?}");
}

/// The seconds from `from` to `to`.
fn secs(from: armageddon_proto::Timestamp, to: armageddon_proto::Timestamp) -> i64 {
    to.as_jiff().as_second() - from.as_jiff().as_second()
}

/// The M5 frames, from the fixtures: the palette's "pay-42", the Inbox in focus with one shown
/// and six held until 15:56, Settings → Attention, and the 08:45 and 17:30 briefings.
#[test]
fn the_m5_fixtures_tell_the_frames_story() {
    use armageddon_proto::local_api::topics::PushData;
    use armageddon_proto::local_api::{InboxChange, Notice, StateName};

    // palette: each section in its order, and every hit's `matched` is in what it shows.
    let hits: SearchHits = of(result_of("search.query"));
    assert_eq!(params_in("search.query"), json!({"text": "pay-42"}));
    let titles: Vec<_> = hits
        .workstreams
        .iter()
        .map(|h| h.item.title.as_str())
        .collect();
    assert_eq!(titles, ["PAY-42 Refund rounding"]);
    let kinds: Vec<_> = hits
        .decisions
        .iter()
        .map(|h| match &h.item.what {
            armageddon_proto::local_api::What::Action(a) => a.kind.to_string(),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(kinds, ["message.reply", "ticket.transition"]);
    assert!(hits.decisions.iter().all(|h| h.item.needs_you));
    let events: Vec<_> = hits
        .events
        .iter()
        .map(|h| h.item.event.occurred_at)
        .collect();
    assert!(events.is_sorted_by(|a, b| a >= b), "newest first");
    assert_eq!(hits.events.len(), 3);
    assert_eq!(hits.refs[0].r#ref.to_string(), "jira:issue:PAY-42");
    assert!(
        hits.refs[0].workstream.is_some(),
        "Watch PAY-42 has a workstream"
    );
    assert!(hits.more.is_empty() && hits.people.is_empty());
    let shown = serde_json::to_value(&hits).unwrap();
    for section in ["workstreams", "decisions", "events", "refs"] {
        for hit in shown[section].as_array().unwrap() {
            let item = hit.get("item").unwrap_or(hit).to_string().to_lowercase();
            for piece in hit["matched"].as_array().unwrap() {
                let piece = piece.as_str().unwrap();
                assert!(item.contains(&piece.to_lowercase()), "{section}: {piece}");
                assert_eq!(piece, "PAY-42", "as the source writes it");
            }
        }
    }

    // settings-attention: the defaults, but for whose DMs break through.
    let attention: Attention = of(result_of("attention.get"));
    let mut defaults = Attention {
        revision: attention.revision,
        ..Attention::default()
    };
    defaults.focus.people.people = attention.focus.people.people.clone();
    assert_eq!(attention, defaults);
    let people: Vec<_> = attention
        .focus
        .people
        .people
        .iter()
        .map(|p| p.actor.display_name.clone().unwrap_or_default())
        .collect();
    assert_eq!(people, ["Dana Kim", "Priya Nair"]);
    let set: Attention = of(result_of("attention.set"));
    assert_eq!(set.revision, attention.revision + 1);
    assert!(set.focus.promises_due);

    // focus: from 13:56 for its 2 h; the post in #checkout-oncall breaks through on Splunk's
    // high alert, and every other row or ask that needs you is held, still counted.
    let started: FocusOn = of(result_of("focus.start"));
    assert_eq!(
        secs(started.started_at, started.until),
        i64::from(attention.focus.minutes) * 60
    );
    let topic = read(&fixtures().join("topics/inbox.json"));
    let mut inbox: Inbox = of(topic["response"]["result"]["snapshot"].clone());
    let mut focus = None;
    for push in topic["pushes"].as_array().unwrap() {
        let push: armageddon_proto::local_api::Push = of(push.clone());
        let PushData::Inbox(change) = push.decode().unwrap() else {
            panic!()
        };
        match change {
            InboxChange::Row { row } => match inbox.rows.iter_mut().find(|r| r.id == row.id) {
                Some(known) => *known = *row,
                None => inbox.rows.push(*row),
            },
            InboxChange::Removed { row } => inbox.rows.retain(|r| r.id != row.id),
            InboxChange::Summary { summary } => {
                focus = summary.focus.clone();
                inbox.summary = summary;
            }
            InboxChange::Ask { ask } => match inbox.asks.iter_mut().find(|a| a.id == ask.id) {
                Some(known) => *known = *ask,
                None => inbox.asks.push(*ask),
            },
            InboxChange::AskRemoved { ask } => inbox.asks.retain(|a| a.id != ask.id),
            InboxChange::Event { event } => match inbox
                .events
                .iter_mut()
                .find(|e| e.bridge == event.bridge && e.event_id == event.event_id)
            {
                Some(known) => *known = *event,
                None => inbox.events.push(*event),
            },
            InboxChange::EventRemoved { event } => inbox
                .events
                .retain(|e| !(e.bridge == event.bridge && e.event_id == event.event_id)),
        }
    }
    assert_eq!(focus.as_ref(), Some(&started));
    assert_eq!(started.until.to_string(), "2026-12-15T15:56:00Z");
    let never_held =
        |r: &ProposalBrief| matches!(r.state.name(), StateName::CountingDown | StateName::Sending);
    let through: Vec<_> = inbox
        .rows
        .iter()
        .filter(|r| r.breaks_through.is_some() || never_held(r))
        .collect();
    assert_eq!(through.len(), 1);
    assert_eq!(
        through[0].breaks_through,
        Some(BreakThrough::Alert {
            severity: armageddon_proto::events::Severity::High
        })
    );
    let held = inbox
        .rows
        .iter()
        .filter(|r| r.breaks_through.is_none() && !never_held(r))
        .count()
        + inbox.asks.len();
    assert_eq!(held, 6);
    assert_eq!(started.held as usize, held);
    assert_eq!(inbox.summary.needs_you, 7, "held rows still need you");
    assert!(
        inbox.rows.iter().all(|r| r.needs_you),
        "only what needs you is left"
    );

    // notifications: each shown as Attention says for its kind.
    let topic = read(&fixtures().join("topics/notifications.json"));
    let mut health = 0;
    for push in topic["pushes"].as_array().unwrap() {
        let notice: Notice = of(push["data"].clone());
        let wanted = match &notice {
            Notice::About { .. } => attention.notifications.actions,
            Notice::Asked { .. } => attention.notifications.asks,
            Notice::Health { .. } => {
                health += 1;
                attention.notifications.bridge_health
            }
        };
        assert_eq!(notice.show(), wanted, "{push}");
    }
    assert_eq!(health, 1);

    // briefing: Tuesday 08:45, since 18:10 yesterday; 3 need you, 31 new events, Splunk's
    // gap; the promise to Dana, what Priya owes.
    let briefings: Vec<Briefing> = of(read(&fixtures().join("objects/briefings.json")));
    let [morning, end_of_day] = &briefings[..] else {
        panic!("{}", briefings.len())
    };
    assert_eq!(morning, &of::<Briefing>(result_of("briefings.get")));
    assert_eq!(morning.kind, BriefingKind::Morning);
    assert_eq!(morning.at.to_string(), "2026-12-15T08:45:00Z");
    assert_eq!(morning.since.to_string(), "2026-12-14T18:10:00Z");
    assert_eq!(morning.needs_you.total(), 3);
    assert!(morning.needs_you.rows.iter().all(|row| match row {
        NeedsYou::Proposal { proposal } => proposal.needs_you,
        NeedsYou::Ask { ask } => ask.needs_you,
    }));
    assert_eq!(morning.new_events, 31);
    assert_eq!(morning.changed.total(), 2);
    let gap = &morning.gaps.rows[0];
    assert_eq!(gap.bridge.to_string(), "splunk");
    assert_eq!(secs(gap.from, gap.to), 40 * 60);
    assert!(morning.since <= gap.from && gap.to <= morning.at);
    let promise = &morning.promises.rows[0].commitment;
    assert_eq!(promise.text, "!123 merged");
    assert_eq!(
        promise.due.map(|d| d.to_string()).as_deref(),
        Some("2026-12-16")
    );
    assert!(morning.done.is_empty());

    // briefing-eod: 17:30, since the morning's 08:45; done oldest first, each sent; two
    // waited on, the longest first; the promise due tomorrow.
    assert_eq!(end_of_day.kind, BriefingKind::EndOfDay);
    assert_eq!(end_of_day.since, morning.at);
    assert!(
        end_of_day
            .done
            .rows
            .iter()
            .all(|b| b.state.name() == StateName::Sent && !b.needs_you)
    );
    let sent_at: Vec<_> = end_of_day
        .done
        .rows
        .iter()
        .map(|b| match &b.state {
            armageddon_proto::local_api::ProposalState::Sent { at, .. } => *at,
            other => panic!("{other:?}"),
        })
        .collect();
    assert!(sent_at.is_sorted(), "oldest first");
    assert!(
        sent_at
            .iter()
            .all(|at| end_of_day.since <= *at && *at <= end_of_day.at)
    );
    let waited: Vec<_> = end_of_day
        .waiting_on
        .rows
        .iter()
        .map(|w| w.watch.created_at)
        .collect();
    assert!(waited.is_sorted(), "the longest waiting first");
    assert_eq!(end_of_day.waiting_on.total(), 2);
    assert_eq!(end_of_day.promises.total(), 1);
    assert!(end_of_day.needs_you.is_empty() && end_of_day.gaps.is_empty());

    // briefings: the morning's due, seen, then the end of day's.
    let topic = read(&fixtures().join("topics/briefings.json"));
    let due: BriefingsDue = of(topic["response"]["result"]["snapshot"].clone());
    let at = |due: &BriefingsDue| due.due.as_ref().map(|d| (d.kind, d.at));
    assert_eq!(at(&due), Some((BriefingKind::Morning, morning.at)));
    let seen = params_in("briefings.seen");
    assert_eq!(
        seen,
        json!({"kind": "morning", "at": "2026-12-15T08:45:00Z"})
    );
    let pushes: Vec<BriefingsDue> = topic["pushes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| of(p["data"].clone()))
        .collect();
    assert_eq!(
        pushes.iter().map(at).collect::<Vec<_>>(),
        [None, Some((BriefingKind::EndOfDay, end_of_day.at))]
    );

    // first-run: not kept until the daemon serves `first_run.done` (the README's differences).
    assert!(result_of("status").get("first_run_done_at").is_none());
}

/// M5's fields are additive: what an M4 or M6 daemon sends reads with them at their defaults,
/// and so as today's Inbox, and what M5 sends at its defaults is what M4 sent.
#[test]
fn m5s_fields_are_additive() {
    use armageddon_proto::local_api::Notice;
    use armageddon_proto::local_api::status::Status;

    fn strip(value: &mut Value, keys: &[&str]) {
        match value {
            Value::Object(map) => {
                for key in keys {
                    map.remove(*key);
                }
                map.values_mut().for_each(|v| strip(v, keys));
            }
            Value::Array(items) => items.iter_mut().for_each(|v| strip(v, keys)),
            _ => {}
        }
    }
    let topic = read(&fixtures().join("topics/inbox.json"));
    let mut old = topic["response"]["result"]["snapshot"].clone();
    strip(&mut old, &["focus", "breaks_through"]);
    let inbox: Inbox = of(old.clone());
    assert_eq!(inbox.summary.focus, None);
    assert!(inbox.rows.iter().all(|r| r.breaks_through.is_none()));
    assert_eq!(serde_json::to_value(&inbox).unwrap(), old);

    let topic = read(&fixtures().join("topics/notifications.json"));
    for push in topic["pushes"].as_array().unwrap() {
        let mut old = push["data"].clone();
        strip(&mut old, &["show"]);
        let notice: Notice = of(old.clone());
        assert_eq!(notice.show(), Show::Banner);
        assert_eq!(serde_json::to_value(&notice).unwrap(), old);
    }
    let mut old = result_of("status");
    strip(&mut old, &["first_run_done_at"]);
    let status: Status = of(old.clone());
    assert_eq!(status.first_run_done_at, None);
    assert_eq!(serde_json::to_value(&status).unwrap(), old);
}

mod autonomy_apply {
    use super::*;
    use armageddon_proto::local_api::autonomy::{
        AppliedAutonomy, ApplyAutonomy, ApplyError, Autonomy, AutonomyRevision, Level,
    };

    fn request(change: Value) -> ApplyAutonomy {
        let params = json!({"revision":"r1","change":change});
        let call: ApplyAutonomy = of(params.clone());
        let line = Request::new(17, &call).unwrap();
        assert_eq!(line.method, "autonomy.apply");
        assert_eq!(line.params, params);
        let Params::AutonomyApply(decoded) = Params::parse(&line).unwrap() else {
            panic!("wrong method")
        };
        assert_eq!(decoded, call);
        decoded
    }

    fn current() -> Autonomy {
        let mut a: Autonomy = of(result_of("autonomy.get"));
        a.revision = Some("r1".parse().unwrap());
        a
    }

    fn invalid_at(call: &ApplyAutonomy, a: &Autonomy, path: &str) {
        let Err(ApplyError::Invalid(p)) = call.check_against(a) else {
            panic!("expected invalid_params at {path}")
        };
        assert_eq!(p.path, path);
    }

    #[test]
    fn legacy_reads_work_but_a_guarded_request_and_its_result_need_revisions() {
        let legacy = result_of("autonomy.get");
        let read: Autonomy = of(legacy.clone());
        assert!(read.revision.is_none());
        assert_eq!(json!(read), legacy);
        assert!(serde_json::from_value::<AppliedAutonomy>(legacy).is_err());
        let mut params = params_in("autonomy.apply");
        let apply: ApplyAutonomy = of(params.clone());
        assert_eq!(apply.check_against(&read), Err(ApplyError::Conflict));
        let mut before: Autonomy = of(result_of("autonomy.remove_override"));
        before.revision = Some(apply.revision.clone());
        assert_eq!(apply.check_against(&before), Ok(()));
        let after: Autonomy = of::<AppliedAutonomy>(result_of("autonomy.apply")).into();
        assert_eq!(json!(after), result_of("autonomy.apply"));
        assert_eq!(apply.check_against(&after), Err(ApplyError::Conflict));
        params.as_object_mut().unwrap().remove("revision");
        assert!(serde_json::from_value::<ApplyAutonomy>(params.clone()).is_err());
        let mut result = result_of("autonomy.apply");
        for bad in [
            Value::Null,
            json!(""),
            json!(" "),
            json!("r\n"),
            json!("oops!"),
            json!("é"),
            json!("x".repeat(129)),
            json!(1),
        ] {
            params["revision"] = bad.clone();
            result["revision"] = bad;
            assert!(serde_json::from_value::<ApplyAutonomy>(params.clone()).is_err());
            assert!(serde_json::from_value::<AppliedAutonomy>(result.clone()).is_err());
            assert!(serde_json::from_value::<Autonomy>(result.clone()).is_err());
        }
        for good in ["0", "a-Z_9", &"X".repeat(128)] {
            let revision: AutonomyRevision = of(json!(good));
            assert_eq!(revision.as_str(), good);
            assert_eq!(json!(revision), good);
        }
    }

    #[test]
    fn bad_scope_never_widens_a_change_and_remove_always_requires_scope() {
        for op in ["set", "remove"] {
            let mut p = params_in("autonomy.apply");
            p["change"]["op"] = json!(op);
            if op == "remove" {
                p["change"] = json!({"op":"remove","bridge":"slack","kind":"message.reply"});
                assert!(serde_json::from_value::<ApplyAutonomy>(p.clone()).is_err());
            }
            for bad in [
                Value::Null,
                json!(""),
                json!("wrong id"),
                json!("x".repeat(201)),
                json!(false),
            ] {
                p["change"]["scope"] = bad;
                assert!(serde_json::from_value::<ApplyAutonomy>(p.clone()).is_err());
            }
        }
        for field in ["op", "kind", "bridge", "seconds", "level"] {
            let mut p = params_in("autonomy.apply");
            p["change"].as_object_mut().unwrap().remove(field);
            assert!(
                serde_json::from_value::<ApplyAutonomy>(p).is_err(),
                "{field}"
            );
        }
    }

    #[test]
    fn countdown_and_explicit_auto_for_both_a_kind_and_an_override() {
        let snapshot = current();
        for scope in [None, Some("channel:C0123")] {
            let mut change =
                json!({"op":"set","bridge":"slack","kind":"message.reply","level":"countdown"});
            if let Some(id) = scope {
                change["scope"] = json!(id);
            }
            for seconds in [0, 1, 3600, 3601, u32::MAX] {
                change["seconds"] = json!(seconds);
                let apply = request(change.clone());
                if (1..=3600).contains(&seconds) {
                    assert_eq!(apply.check_against(&snapshot), Ok(()));
                } else {
                    invalid_at(&apply, &snapshot, "change.seconds");
                }
            }
            change.as_object_mut().unwrap().remove("seconds");
            change["level"] = json!("auto");
            invalid_at(&request(change.clone()), &snapshot, "change.confirmed");
            change["confirmed"] = json!(true);
            assert_eq!(request(change.clone()).check_against(&snapshot), Ok(()));
            for level in ["ask", "never"] {
                change["level"] = json!(level);
                invalid_at(&request(change.clone()), &snapshot, "change.confirmed");
            }
        }
    }

    #[test]
    fn removal_checks_the_base_and_other_overrides_of_only_this_bridge_and_kind() {
        let mut a = current();
        let mut change =
            json!({"op":"remove","bridge":"slack","kind":"message.reply","scope":"channel:C0123"});
        let remove = request(change.clone());
        change["confirmed"] = json!(true);
        let confirmed = request(change);
        assert_eq!(remove.check_against(&a), Ok(()));
        invalid_at(&confirmed, &a, "change.confirmed");
        let base = a
            .kinds
            .iter_mut()
            .find(|k| k.bridge == "slack" && k.kind.as_str() == "message.reply")
            .unwrap();
        base.level = Level::Auto;
        invalid_at(&remove, &a, "change.confirmed");
        assert_eq!(confirmed.check_against(&a), Ok(()));
        let mut a = current();
        let mut other = a.overrides[0].clone();
        other.level = Level::Auto;
        a.overrides[0].level = Level::Auto;
        assert_eq!(
            remove.check_against(&a),
            Ok(()),
            "the override being removed is excluded"
        );
        other.scope = "channel:C2".parse().unwrap();
        other.bridge = "other".parse().unwrap();
        a.overrides.push(other.clone());
        other.bridge = "slack".parse().unwrap();
        other.kind = "message.react".parse().unwrap();
        a.overrides.push(other.clone());
        assert_eq!(remove.check_against(&a), Ok(()));
        other.kind = "message.reply".parse().unwrap();
        a.overrides.push(other);
        invalid_at(&remove, &a, "change.confirmed");
        assert_eq!(confirmed.check_against(&a), Ok(()));
        a.revision = Some("R1".parse().unwrap());
        for old in [remove, confirmed] {
            assert_eq!(old.check_against(&a), Err(ApplyError::Conflict));
        }
    }
}

#[test]
fn create_workstream_has_bounded_distinct_selections_and_local_defaults() {
    use armageddon_proto::local_api::bounds::{MAX_GOAL_CHARS, MAX_LABEL_CHARS};
    use armageddon_proto::local_api::workstreams::{
        CreateWorkstream, MAX_LINKS, Priority, WorkstreamHead, WorkstreamState,
    };
    let mut create: CreateWorkstream = of(params_in("workstreams.create"));
    create.check().unwrap();
    let head: WorkstreamHead = of(result_of("workstreams.create"));
    assert_eq!(head.state, WorkstreamState::Next);
    assert_eq!(head.priority, Some(Priority::Normal));
    let empty: CreateWorkstream =
        serde_json::from_value(serde_json::json!({"key":"new","title":"Local"})).unwrap();
    empty.check().unwrap();
    assert_eq!(empty.priority, Priority::Normal);
    assert!(empty.links.is_empty() && empty.goal.is_none());
    create.title = "é".repeat(MAX_LABEL_CHARS);
    create.goal = Some("星".repeat(MAX_GOAL_CHARS));
    create.check().unwrap();
    create.goal.as_mut().unwrap().push('!');
    create.title.push('!');
    create.links.push(create.links[0].clone());
    create.links[1].bridge = "other".try_into().unwrap();
    let problems = create.check().unwrap_err();
    for path in ["title", "goal", "links[1].ref"] {
        assert!(problems.iter().any(|p| p.path == path));
    }
    create.links.resize(MAX_LINKS + 1, create.links[0].clone());
    assert!(
        create
            .check()
            .unwrap_err()
            .iter()
            .any(|p| p.path == "links")
    );
    for title in [" ", "one\ntwo", "bad\u{202e}"] {
        assert!(
            CreateWorkstream {
                title: title.into(),
                ..empty.clone()
            }
            .check()
            .is_err()
        );
    }
    let mut bad = params_in("workstreams.create");
    bad["links"][0]["ref"] = "https://private.example/path".into();
    let error = serde_json::from_value::<CreateWorkstream>(bad).unwrap_err();
    assert!(!error.to_string().contains("private"));
}

#[test]
fn only_explicit_refs_can_search_one_long_exact_web_link() {
    use armageddon_proto::local_api::bounds::MAX_LINK_BYTES;
    use armageddon_proto::local_api::search::{MAX_QUERY_CHARS, SearchQuery, Section};
    let mut q = SearchQuery {
        text: format!("https://e/{}", "é".repeat((MAX_LINK_BYTES - 10) / 2)),
        ..Default::default()
    };
    assert_eq!(q.text.len(), MAX_LINK_BYTES);
    assert!(q.check().is_err());
    q.section = Some(Section::Refs);
    q.check().unwrap();
    assert_eq!(q.exact_url(), Some(q.text.as_str()));
    q.text.push('x');
    assert!(q.check().is_err());
    q.text = "x".repeat(MAX_QUERY_CHARS + 1);
    assert!(q.check().is_err());
    for url in [
        "https://private@h",
        "http:///private",
        "http://e:private",
        "file://private",
        "https://e/ private",
        "https://e/\u{202e}private",
    ] {
        q.text = url.into();
        assert!(q.exact_url().is_none());
        assert!(!format!("{:?}", q.check().unwrap_err()).contains("private"));
    }
}

#[test]
fn creating_a_workstream_requires_operate_and_never_needs_decide() {
    use armageddon_proto::local_api::HelloResult;
    let mut hello: HelloResult = of(result_of("hello"));
    let required = Method::WorkstreamsCreate.capability();
    hello.capabilities = vec![Capability::Read];
    assert!(!hello.grants(required));
    hello.capabilities.push(Capability::Operate);
    assert!(hello.grants(required));
    assert!(!hello.grants(Capability::Decide));
}

#[test]
fn local_fixes_require_separate_consent_for_the_exact_account_and_project() {
    let get = "agents.coder_projects";
    let apply = "agents.apply_coder_project";
    let parse = |method: &str, params: Value| {
        Params::parse(&of(json!({"id":1, "method":method, "params":params})))
    };
    for method in [get, apply] {
        let params = params_in(method);
        let parsed = parse(method, params.clone()).unwrap();
        assert_eq!(parsed.method().capability(), Capability::Decide);
        assert_eq!(parsed.to_value().unwrap(), params);
        let e = parse(method, json!({"bridge":{"private-place":true}})).unwrap_err();
        assert_eq!(e.code, ApiErrorCode::InvalidParams);
        assert!(!json!(e).to_string().contains("private-place"));
    }
    let enable = params_in(apply);
    let mut disable = enable.clone();
    let after = result_of(apply);
    let project = &after["projects"][0];
    disable["revision"] = after["revision"].clone();
    disable["change"] =
        json!({"op":"disable_local_fixes", "project":project["project"], "id":project["id"]});
    assert_eq!(
        parse(apply, disable.clone()).unwrap().to_value().unwrap(),
        disable
    );
    for (value, fields) in [
        (&enable, &["op", "project", "account", "directory"][..]),
        (&disable, &["op", "project", "id"][..]),
    ] {
        for field in ["bridge", "revision", "change"] {
            let mut bad = value.clone();
            bad.as_object_mut().unwrap().remove(field);
            assert!(parse(apply, bad).is_err());
        }
        for field in fields {
            let mut bad = value.clone();
            bad["change"].as_object_mut().unwrap().remove(*field);
            assert!(parse(apply, bad).is_err());
        }
    }
    for (field, wrong) in [
        ("directory", json!("relative/private-place")),
        ("op", json!("connect")),
        ("account", json!({"private-place":true})),
    ] {
        let mut bad = enable.clone();
        bad["change"][field] = wrong;
        let err = parse(apply, bad).unwrap_err();
        assert_eq!(err.code, ApiErrorCode::InvalidParams);
        assert!(!json!(err).to_string().contains("private-place"));
    }
    disable["change"]["id"] = result_of("agents.apply_review_project")["projects"][0]["id"].clone();
    assert!(parse(apply, disable).is_err());
    assert!(parse(apply, params_in("agents.apply_review_project")).is_err());
    assert!(parse("agents.apply_review_project", enable).is_err());
}

#[test]
fn coder_project_changes_require_matching_snapshots_and_leave_neighbors_alone() {
    use armageddon_proto::local_api::agents::coder::{
        ApplyCoderProject, CoderProjectChange, CoderProjects, GetCoderProjects, MAX_CODER_PROJECTS,
    };
    let get = "agents.coder_projects";
    let apply = "agents.apply_coder_project";
    let read: GetCoderProjects = of(params_in(get));
    let enable: ApplyCoderProject = of(params_in(apply));
    let mut before: CoderProjects = of(result_of(get));
    let mut after: CoderProjects = of(result_of(apply));
    read.check_result(&before).unwrap();
    enable.check_result(&before, &after).unwrap();
    let row = after.projects[0].clone();
    assert!(!format!("{row:?}").contains("Team Pay"));
    let mut other = row.clone();
    other.project = "gitlab:project:pay/web".parse().unwrap();
    other.id = "fix_01JFP000000000000000000002".parse().unwrap();
    before.projects.push(other.clone());
    after.projects.push(other.clone());
    enable.check_result(&before, &after).unwrap();
    let disable = ApplyCoderProject {
        revision: after.revision.clone(),
        change: CoderProjectChange::DisableLocalFixes {
            project: row.project.clone(),
            id: row.id.clone(),
        },
        ..enable.clone()
    };
    let mut removed = before.clone();
    removed.revision = "coder_23".parse().unwrap();
    disable.check_result(&after, &removed).unwrap();
    let stale = ApplyCoderProject {
        change: CoderProjectChange::DisableLocalFixes {
            project: row.project.clone(),
            id: other.id.clone(),
        },
        ..disable.clone()
    };
    assert!(stale.check_result(&after, &removed).is_err());
    assert!(enable.check_result(&after, &after).is_err());
    assert!(enable.check_result(&before, &before).is_err());
    for field in [
        "bridge",
        "revision",
        "order",
        "project",
        "account",
        "directory",
        "id",
        "neighbor",
        "missing",
    ] {
        let mut bad = after.clone();
        match field {
            "bridge" => bad.bridge = "other".parse().unwrap(),
            "revision" => bad.revision = before.revision.clone(),
            "order" => bad.projects.reverse(),
            "project" => bad.projects[0].project = other.project.clone(),
            "account" => bad.projects[0].account = "different".parse().unwrap(),
            "directory" => bad.projects[0].directory = of(json!("/other")),
            "id" => bad.projects[0].id = other.id.clone(),
            "neighbor" => bad.projects[1].directory = of(json!("/elsewhere")),
            _ => bad.projects.truncate(1),
        }
        assert!(enable.check_result(&before, &bad).is_err(), "{field}");
    }
    for (key, value) in [
        ("account", "   "),
        ("account", "invisible\u{202e}"),
        ("project", "gitlab:mr:pay/api!11"),
        ("project", "gitlab:project:../other"),
    ] {
        let mut bad = params_in(apply);
        bad["change"][key] = json!(value);
        assert!(of::<ApplyCoderProject>(bad).check().is_err());
    }
    after.projects = (0..=MAX_CODER_PROJECTS)
        .map(|i| {
            let mut p = row.clone();
            p.project = format!("gitlab:project:pay/{i:04}").try_into().unwrap();
            p.id = format!("fix_{i:026}").try_into().unwrap();
            p
        })
        .collect();
    assert!(read.check_result(&after).is_err());
    after.projects.pop();
    read.check_result(&after).unwrap();
}

#[test]
fn a_latched_coder_problem_stays_visible_and_only_disable_can_clear_it() {
    use armageddon_proto::local_api::agents::coder::{
        ApplyCoderProject, CoderProblem, CoderProjectChange, CoderProjects,
    };
    let apply = "agents.apply_coder_project";
    let enable: ApplyCoderProject = of(params_in(apply));
    let before: CoderProjects = of(result_of("agents.coder_projects"));
    let after: CoderProjects = of(result_of(apply));
    assert!(!json!(after).to_string().contains("problem"));
    for (problem, name) in [
        (CoderProblem::RegistrationChanged, "registration_changed"),
        (CoderProblem::AccountChanged, "account_changed"),
        (CoderProblem::MissingScope, "missing_scope"),
        (CoderProblem::MissingDeclaration, "missing_declaration"),
    ] {
        let mut kept = after.clone();
        kept.projects[0].problem = Some(problem);
        let value = json!(kept);
        assert_eq!(value["projects"][0]["problem"], name);
        assert_eq!(of::<CoderProjects>(value), kept);
        kept.check().unwrap();
        // A new selection never starts with a problem.
        assert!(enable.check_result(&before, &kept).is_err(), "{name}");
        let mut removed = before.clone();
        removed.revision = "coder_23".parse().unwrap();
        let disable = ApplyCoderProject {
            revision: kept.revision.clone(),
            change: CoderProjectChange::DisableLocalFixes {
                project: kept.projects[0].project.clone(),
                id: kept.projects[0].id.clone(),
            },
            ..enable.clone()
        };
        disable.check_result(&kept, &removed).unwrap();
    }
    for wrong in [json!(null), json!("unavailable"), json!(1)] {
        let mut value = result_of(apply);
        value["projects"][0]["problem"] = wrong;
        assert!(serde_json::from_value::<CoderProjects>(value).is_err());
    }
}

#[test]
fn only_the_app_can_read_or_change_a_review_project() {
    let get = "agents.review_projects";
    let apply = "agents.apply_review_project";
    let parse = |method: &str, params: Value| {
        let req = of(json!({"id":1, "method":method, "params":params}));
        Params::parse(&req)
    };
    for method in [get, apply] {
        let params = params_in(method);
        let parsed = parse(method, params.clone()).unwrap();
        assert_eq!(parsed.method().capability(), Capability::Decide);
        assert_eq!(parsed.to_value().unwrap(), params);
        assert!(parse(method, json!({})).is_err());
    }
    let params = params_in(apply);
    assert_eq!(result_of(get)["revision"], params["revision"]);
    let after = result_of(apply);
    assert_ne!(after["revision"], params["revision"]);
    let project = &after["projects"][0];
    let mut disconnect = params.clone();
    disconnect["revision"] = after["revision"].clone();
    disconnect["change"] =
        json!({"op":"disconnect","project":project["project"],"id":project["id"]});
    assert_eq!(
        parse(apply, disconnect.clone())
            .unwrap()
            .to_value()
            .unwrap(),
        disconnect
    );
    for (value, fields) in [
        (params.clone(), &["project", "directory"][..]),
        (disconnect, &["project", "id"][..]),
    ] {
        for field in ["bridge", "revision", "change"] {
            let mut bad = value.clone();
            bad.as_object_mut().unwrap().remove(field);
            assert!(parse(apply, bad).is_err());
        }
        for field in fields {
            let mut bad = value.clone();
            bad["change"].as_object_mut().unwrap().remove(*field);
            assert!(parse(apply, bad).is_err());
        }
    }
    for field in ["op", "directory"] {
        let mut bad = params.clone();
        bad["change"][field] = if field == "op" {
            json!("private-place")
        } else {
            json!({"private-place":true})
        };
        let e = parse(apply, bad).unwrap_err();
        assert_eq!(e.code, ApiErrorCode::InvalidParams);
        assert!(!json!(e).to_string().contains("private-place"));
    }
}

#[test]
fn review_projects_match_one_subject_under_the_same_system() {
    use armageddon_proto::local_api::agents::review::{
        ApplyReviewProject, ReviewProjects, contains_merge_request, is_review_project,
    };
    let apply = "agents.apply_review_project";
    let mut p = params_in(apply);
    let answer: ReviewProjects = of(result_of(apply));
    assert_eq!(answer.projects.len(), 1);
    let project = &answer.projects[0];
    assert_eq!(project.directory.as_str(), "/Projects/Team Pay/api.git");
    assert!(!format!("{answer:?}").contains("Team Pay"));
    assert!(contains_merge_request(
        &project.project,
        &of(json!("gitlab:mr:pay/api!118"))
    ));
    let group = of(json!("gitlab-team:project:pay/clients/api"));
    let mr = |id: &str| contains_merge_request(&group, &of(json!(id)));
    assert!(mr("gitlab-team:mr:pay/clients/api!118"));
    for id in [
        "gitlab:mr:pay/clients/api!118",
        "gitlab-team:note:pay/clients/api!118:88101",
        "gitlab-team:mr:pay/clients/Api!118",
        "gitlab-team:mr:pay/clients/api2!118",
        "gitlab-team:mr:pay/clients/api",
        "gitlab-team:mr:pay/clients/api!",
        "gitlab-team:mr:pay/clients/api!0",
        "gitlab-team:mr:pay/clients/api!01",
        "gitlab-team:mr:pay/clients/api!118!119",
        "gitlab-team:mr:pay/clients/api!118/extra",
    ] {
        assert!(!mr(id), "{id}");
    }
    assert!(is_review_project(&group));
    assert_eq!(of::<ApplyReviewProject>(p.clone()).check(), Ok(()));
    for bad in [
        "gitlab:mr:pay/api!118",
        "gitlab:project:../api",
        "gitlab:project:pay//api",
        "gitlab:project:/pay/api",
        "gitlab:project:pay/api!118",
        "gitlab:project:pay/api/",
    ] {
        p["change"]["project"] = json!(bad);
        assert!(of::<ApplyReviewProject>(p.clone()).check().is_err());
    }
}

#[test]
fn a_review_directory_is_an_absolute_local_path_and_keeps_its_bytes() {
    use armageddon_proto::local_api::agents::review::ReviewDirectory;
    let path = format!("/{}", "é".repeat(2047)) + " ";
    assert_eq!(path.len(), 4096);
    assert_eq!(again::<ReviewDirectory>(&json!(path)), json!(path));
    assert!(ReviewDirectory::try_from(path + "x").is_err());
    for bad in [
        "",
        "/",
        "./C",
        "ssh://host/pay",
        "~/api",
        "//host/pay",
        "/a/../b",
        "/a/./b",
        "/a//b",
        "/t\0x",
        "/A\nB",
        "/A\u{202e}B",
    ] {
        assert!(serde_json::from_value::<ReviewDirectory>(json!(bad)).is_err());
    }
}

#[test]
fn incident_settings_are_decide_only_and_do_not_quote_private_parameters() {
    for method in ["agents.incident_settings", "agents.apply_incident_settings"] {
        let parse =
            |params: Value| Params::parse(&of(json!({"id":1, "method":method, "params":params})));
        let params = params_in(method);
        let parsed = parse(params.clone()).unwrap();
        assert_eq!(parsed.method().capability(), Capability::Decide);
        assert_eq!(parsed.to_value().unwrap(), params);
        assert!(!format!("{parsed:?}").contains("private checkout fixture"));
        let mut bad = params;
        bad["bridge"] = json!("private checkout fixture");
        let error = parse(bad).unwrap_err();
        assert_eq!(error.code, ApiErrorCode::InvalidParams);
        assert!(
            !json!(error)
                .to_string()
                .contains("private checkout fixture")
        );
    }
}

mod incident_settings {
    use super::{of, params_in, result_of};
    use armageddon_proto::local_api::agents::asks::{MAX_CALL_CHARS, MAX_WHY_CHARS};
    use armageddon_proto::local_api::agents::incident::*;
    use armageddon_proto::local_api::bounds::MAX_PAGE_BYTES;
    use armageddon_proto::local_api::{ApiErrorCode, Params};
    use armageddon_proto::{jcs, limits::MAX_SCOPES};
    use serde_json::{Value, json};

    const READ: &str = "agents.incident_settings";
    const APPLY: &str = "agents.apply_incident_settings";

    fn replace() -> Value {
        let mut p = params_in(APPLY);
        let row = result_of(APPLY);
        p["revision"] = row["revision"].clone();
        p["change"]["replace"] = row["saved"]["id"].clone();
        p
    }

    #[test]
    fn exact_bridge_revision_mapping_and_reply() {
        let get: GetIncidentSettings = of(params_in(READ));
        let before: IncidentSettings = of(result_of(READ));
        let create: ApplyIncidentSettings = of(params_in(APPLY));
        let saved: IncidentSettings = of(result_of(APPLY));
        get.check_result(&before).unwrap();
        before.check_change(&create).unwrap();
        create.check_result(&saved).unwrap();
        let edit: ApplyIncidentSettings = of(replace());
        saved.check_change(&edit).unwrap();
        assert!(before.check_change(&edit).is_err());
        assert!(saved.check_change(&create).is_err());
        let mut wrong = before.clone();
        wrong.bridge = "another".parse().unwrap();
        assert!(get.check_result(&wrong).is_err());
        assert!(wrong.check_change(&create).is_err());

        let mut p = replace();
        p["change"].as_object_mut().unwrap().remove("replace");
        assert!(saved.check_change(&of(p)).is_err());
        let mut next = saved.clone();
        assert!(edit.check_result(&next).is_err());
        next.revision = "new".parse().unwrap();
        assert!(edit.check_result(&next).is_err());
        next.saved.as_mut().unwrap().id = "inc_01JFP000000000000000000002".parse().unwrap();
        edit.check_result(&next).unwrap();
        next.saved.as_mut().unwrap().config.query =
            IncidentQuery::try_from("changed".to_owned()).unwrap();
        assert!(edit.check_result(&next).is_err());
        next.saved = None;
        assert!(edit.check_result(&next).is_err());
    }

    #[test]
    fn overflow_and_unavailable_allow_only_exact_removal() {
        let mut p = replace();
        p["change"] = json!({"op":"remove","id":p["change"]["replace"]});
        let remove: ApplyIncidentSettings = of(p.clone());
        p["change"]["id"] = json!("inc_01JFP000000000000000000002");
        let wrong = of(p);
        let mut after: IncidentSettings = of(result_of(READ));
        after.revision = "new".parse().unwrap();
        remove.check_result(&after).unwrap();
        for state in [
            "disabled",
            "unavailable",
            "unsupported",
            "too_many_destinations",
        ] {
            let mut v = result_of(APPLY);
            v["source"] = json!(state);
            if state == "too_many_destinations" {
                assert!(of::<IncidentSettings>(v.clone()).check().is_err());
            }
            v["channels"] = json!([]);
            let settings: IncidentSettings = of(v);
            settings.check_change(&remove).unwrap();
            assert!(settings.check_change(&wrong).is_err());
            assert!(remove.check_result(&settings).is_err());
            // Even a search without a destination is blocked.
            let mut p = replace();
            p["change"]["config"]
                .as_object_mut()
                .unwrap()
                .remove("channel");
            let set = of(p);
            assert!(settings.check_change(&set).is_err());
            of::<IncidentSettings>(result_of(APPLY))
                .check_change(&set)
                .unwrap();
        }
    }

    #[test]
    fn lost_scope_or_sender_keeps_the_original_mapping_but_needs_a_problem() {
        for problem in [
            "missing_scope",
            "missing_channel",
            "destination_unavailable",
            "sender_changed",
        ] {
            let mut v = result_of(APPLY);
            match problem {
                "missing_scope" => v["scopes"] = json!([]),
                "sender_changed" => {
                    for c in v["channels"].as_array_mut().unwrap() {
                        c["account"] = json!("other");
                    }
                }
                _ => v["channels"] = json!([]),
            }
            assert!(of::<IncidentSettings>(v.clone()).check().is_err());
            v["saved"]["problem"] = json!(problem);
            let settings: IncidentSettings = of(v);
            settings.check().unwrap();
            assert!(settings.check_change(&of(replace())).is_err());
        }
        let mut row = result_of(APPLY);
        row["saved"]["problem"] = json!("registration_changed");
        let mut snapshot: IncidentSettings = of(row);
        snapshot.check().unwrap();
        snapshot.revision = "re_registered".parse().unwrap();
        assert!(snapshot.check_change(&of(replace())).is_err());
    }

    #[test]
    fn literal_subject_is_independent_of_the_watched_scope() {
        let settings: IncidentSettings = of(result_of(READ));
        let mut p = params_in(APPLY);
        p["change"]["config"]["subject"] = json!("splunk:search:Payments/Duration:P95");
        let edit: ApplyIncidentSettings = of(p.clone());
        settings.check_change(&edit).unwrap();
        assert_eq!(json!(edit), p);
        p["change"]["config"]["scope"] = json!("saved:Duration:P95");
        assert!(settings.check_change(&of(p)).is_err());
    }

    #[test]
    fn caller_and_snapshot_reject_the_same_unsafe_values() {
        for (path, bad) in [
            ("/subject", json!("splunk:fired:search/a:sid")),
            ("/subject", json!("other:search:search/a")),
            ("/subject", json!("splunk:search:search/a\u{200b}b")),
            ("/subject", json!("splunk:search:a")),
            ("/subject", json!("splunk:search:/name")),
            ("/subject", json!("splunk:search:app/")),
            ("/subject", json!("splunk:search:app/name/extra")),
            ("/scope", json!("armb_credential")),
            ("/channel/bridge", json!("splunk")),
            ("/channel/account", json!("  ")),
            ("/channel/account", json!("a\u{202e}b")),
            ("/channel/scope", json!("channel:C0457")),
            ("/channel/to", json!("slack:user:C0456")),
            ("/channel/to", json!("other:channel:C0456")),
            ("/channel", Value::Null),
            ("/metric", json!("é")),
            ("/metric", json!("A".repeat(49))),
            ("/metric", json!("9ms")),
            ("/metric", json!("name ")),
            ("/metric", json!("value|eval")),
            ("/unit", json!("seconds")),
            ("/query", json!("")),
            ("/query", json!("  ")),
            ("/query", json!("a\nb")),
            ("/query", json!("a\u{202e}b")),
            ("/query", json!("a\u{200b}b")),
            ("/query", json!("armb_[redacted]")),
            ("/query", json!("armb_demo")),
            ("/query", json!("armb_armb_")),
            ("/query", json!("é".repeat(2049))),
        ] {
            let mut p = params_in(APPLY);
            let config = &mut p["change"]["config"];
            *config.pointer_mut(path).unwrap() = bad;
            let mut row = result_of(APPLY);
            row["saved"]["config"] = config.clone();
            // An explicit problem cannot launder unsafe fields.
            row["saved"]["problem"] = json!("registration_changed");
            assert!(
                !serde_json::from_value::<ApplyIncidentSettings>(p)
                    .is_ok_and(|v| v.check().is_ok()),
                "{path}"
            );
            assert!(
                !serde_json::from_value::<IncidentSettings>(row).is_ok_and(|v| v.check().is_ok()),
                "{path}"
            );
        }
    }

    #[test]
    fn malformed_requests_never_quote_values_or_change_the_operation() {
        for (path, value) in [
            ("/change/replace", Value::Null),
            ("/change/replace", json!("repo_01JFP000000000000000000001")),
            ("/change/op", json!("private-data")),
            ("/change/config/query", json!({"private-data":true})),
            ("/change/config/unit", json!("private-data")),
            ("/change/config/subject", json!("private-data")),
            ("/revision", json!("")),
            ("/revision", json!("a".repeat(129))),
        ] {
            let mut p = replace();
            *p.pointer_mut(path).unwrap() = value;
            let error = Params::parse(&of(json!({"id":1,"method":APPLY,"params":p}))).unwrap_err();
            assert_eq!(error.code, ApiErrorCode::InvalidParams);
            assert!(!json!(error).to_string().contains("private-data"));
        }
    }

    #[test]
    fn whole_permission_and_explanation_fit_without_changing_one_byte() {
        assert_eq!(
            (MAX_WINDOW_SECONDS, SAMPLE_SECONDS, SEARCH_LIMIT),
            (1800, 60, 50)
        );
        for query in [
            "  index=\"café\" | stats count  ".to_owned(),
            "é".repeat(2048),
            "\\".repeat(4096),
            "\"".repeat(4096),
        ] {
            let mut p = params_in(APPLY);
            let config = &mut p["change"]["config"];
            config["query"] = json!(query);
            config["scope"] = json!("a".repeat(200));
            config["subject"] = json!(format!("splunk:search:a/{}", "x".repeat(496)));
            config["metric"] = json!("M".repeat(48));
            config["unit"] = json!("%");
            let before = p.clone();
            let set: ApplyIncidentSettings = of(p);
            set.check().unwrap();
            assert_eq!(json!(set), before);
            let IncidentChange::Set { config: c, .. } = set.change else {
                panic!()
            };
            assert_eq!(c.query.as_str(), query);
            assert_eq!(c.unit.as_str(), "%");
            let call =
                jcs::to_string(&json!({"query":c.query,"scope":c.scope,"limit":SEARCH_LIMIT}))
                    .unwrap();
            assert!(call.chars().count() <= MAX_CALL_CHARS);
            assert_eq!(
                serde_json::from_str::<Value>(&call).unwrap()["query"],
                query
            );
            let at = "2026-12-17T13:15:59.999999999Z";
            let why = format!(
                "Check {} for {} (ms), every {SAMPLE_SECONDS} seconds from {at} up to but excluding {at}. Saved search revision {}.",
                c.subject,
                c.metric.as_str(),
                u64::MAX
            );
            assert!(why.chars().count() <= MAX_WHY_CHARS);
        }
    }

    #[test]
    fn choices_are_ordered_unique_and_have_one_sender_per_bridge() {
        for (path, value) in [
            ("/scopes/1", json!("saved:checkout-p95")),
            ("/scopes/1", json!("a")),
            ("/channels/1/account", json!("another")),
            ("/channels/1", result_of(READ)["channels"][0].clone()),
            ("/channels/0", result_of(READ)["channels"][2].clone()),
            ("/channels/1/to", json!("slack:channel:C9999")),
        ] {
            let mut row = result_of(READ);
            *row.pointer_mut(path).unwrap() = value;
            assert!(of::<IncidentSettings>(row).check().is_err(), "{path}");
        }
        for id in ["D01", "C", "G01x", "C0-1", "G_"] {
            let mut row = result_of(READ);
            row["channels"] = json!([{"bridge":"slack","account":"sender","scope":format!("channel:{id}"),"to":format!("slack:channel:{id}")}]);
            assert!(of::<IncidentSettings>(row).check().is_err());
        }
    }

    #[test]
    fn maximum_snapshot_fits_and_neither_list_can_overflow() {
        let mut row = result_of(APPLY);
        let channels: Vec<_> = (0..MAX_CHANNELS)
            .map(|i| {
                let id = format!("G{i:0191}");
                json!({"bridge":format!("s{:039}",i/MAX_SCOPES),"account":"\"".repeat(512),
                "scope":format!("channel:{id}"),"to":format!("slack:channel:{id}")})
            })
            .collect();
        row["channels"] = json!(channels);
        row["scopes"] = json!(
            (0..MAX_SCOPES)
                .map(|i| format!("{i:0200}"))
                .collect::<Vec<_>>()
        );
        let config = &mut row["saved"]["config"];
        config["channel"] = channels[0].clone();
        config["scope"] = json!("0".repeat(200));
        config["query"] = json!("\\".repeat(4096));
        of::<IncidentSettings>(row.clone()).check().unwrap();
        let bytes = serde_json::to_vec(&row).unwrap().len();
        assert!(bytes < MAX_PAGE_BYTES);
        for list in ["scopes", "channels"] {
            let mut over = row.clone();
            over[list]
                .as_array_mut()
                .unwrap()
                .push(row[list][0].clone());
            assert!(serde_json::from_value::<IncidentSettings>(over).is_err());
        }
        row["channels"][MAX_SCOPES]["bridge"] = channels[0]["bridge"].clone();
        assert!(of::<IncidentSettings>(row).check().is_err());
    }
}

// ---------------------------------------------------------------------------------------------
// M9: pins.

/// The `pins` frame's six pins at 11:24, the same in `pins.list`, the topic and its pushes: each
/// within its bounds, waiting on you as its blocks say. Its press and unpin are what the pushes
/// show, and pressing the version already answered is `conflict`.
#[test]
fn the_pins_frame_is_one_story_across_its_fixtures() {
    use PinKind::{Agent, MyMrs, OnCall, Today};
    use armageddon_proto::local_api::pins::{
        Pin, PinKind, PinList, PinsChange, PressError, PressPin, UnpinPin,
    };

    let pins: Vec<Pin> = of(read(&fixtures().join("objects/pins.json")));
    let list = PinList { pins: pins.clone() };
    assert_eq!(list.check(), Ok(()));
    let kinds: Vec<&PinKind> = pins.iter().map(|p| &p.kind).collect();
    assert_eq!(kinds, [&OnCall, &Agent, &Agent, &MyMrs, &Today, &Agent]);
    let waits: Vec<bool> = pins.iter().map(|p| p.waits_on_you).collect();
    assert_eq!(waits, [false, false, true, false, false, true]);
    let wide: Vec<bool> = pins.iter().map(|p| p.wide).collect();
    assert_eq!(wide, [true, false, false, true, false, false]);
    assert_eq!(of::<PinList>(result_of("pins.list")), list);

    let press: PressPin = of(params_in("pins.press"));
    let mut pressed = pins.iter().find(|p| p.id == press.pin).unwrap().clone();
    pressed.press(&press).unwrap();
    assert_eq!(of::<Pin>(result_of("pins.press")), pressed);
    assert!(pressed.waits_on_you, "the flag question is still open");

    let topic = read(&fixtures().join("topics/pins.json"));
    let snapshot: PinList = of(topic["response"]["result"]["snapshot"].clone());
    assert_eq!(snapshot, list);
    let pushes: Vec<PinsChange> = topic["pushes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| of(p["data"].clone()))
        .collect();
    let unpin: UnpinPin = of(params_in("pins.unpin"));
    assert_eq!(
        pushes,
        [
            PinsChange::Changed {
                pin: Box::new(pressed.clone())
            },
            PinsChange::Removed { id: unpin.pin }
        ]
    );

    let fixture = read(&fixtures().join("errors/conflict.pin.json"));
    let stale: PressPin = of(fixture["request"]["params"].clone());
    assert_eq!(stale.version, press.version);
    assert_eq!(pressed.clone().press(&stale), Err(PressError::Conflict));
}

/// The `pins-blocks` frame: every block there is, each within its bounds, and the Coder's
/// `pin_set` for its plan is the plan pin's own blocks.
#[test]
fn the_block_library_has_every_block() {
    use armageddon_proto::local_api::pins::{Block, Pin, SetPin};

    let blocks: Vec<Value> = of(read(&fixtures().join("objects/pin-blocks.json")));
    let template = read(&fixtures().join("objects/pins.json"))[0].clone();
    let mut tags = BTreeSet::new();
    for block in &blocks {
        tags.insert(block["block"].as_str().unwrap().to_owned());
        let mut pin = template.clone();
        pin["blocks"] = json!([block]);
        let mut pin: Pin = of(pin);
        pin.waits_on_you = pin.waiting();
        assert_eq!(pin.check(), Ok(()), "{block}");
        assert_ne!(of::<Block>(block.clone()), Block::Unknown);
    }
    let every = [
        "stat",
        "progress",
        "pills",
        "table",
        "list",
        "chart",
        "facts",
        "text",
        "section",
        "input",
        "buttons",
        "choice",
        "checklist",
        "flow",
    ];
    assert_eq!(tags, every.iter().map(|t| (*t).to_owned()).collect());
    let styles: BTreeSet<&str> = blocks.iter().filter_map(|b| b["style"].as_str()).collect();
    assert_eq!(styles, ["area", "bar", "line"].into_iter().collect());

    let set: SetPin = of(read(&fixtures().join("objects/pin-set.json")));
    assert_eq!(set.check(), Ok(()));
    let pins: Vec<Pin> = of(read(&fixtures().join("objects/pins.json")));
    let plan = pins.iter().find(|p| p.title == set.title).unwrap();
    assert_eq!(plan.blocks, set.blocks);
    assert_eq!(
        plan.workstream.as_ref().map(|w| &w.id),
        set.workstream.as_ref()
    );
}

// M9: rules and memory.

/// The `settings-rules` frame's four rules and four memories, the same in `rules.list`, and each
/// write answering the item as it was listed, changed by exactly that write, one version on.
#[test]
fn the_rules_frame_is_one_story_across_its_fixtures() {
    use armageddon_proto::local_api::rules::{
        AddMemory, AddRule, Change, EditMemory, EditRule, Memory, MemoryHistory, MemoryOrigin,
        RemoveMemory, RemoveRule, Rule, RuleBook, RuleHistory, RuleOrigin, RulePart,
        SetRuleEnabled, UndoMemory, UndoRule,
    };

    let book: RuleBook = of(read(&fixtures().join("objects/rules.json")));
    assert_eq!(book.check(), Ok(()));
    assert_eq!(of::<RuleBook>(result_of("rules.list")), book);
    let names: Vec<&str> = book.rules.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Hide review findings about formatting",
            "Keep Slack replies under three sentences",
            "Never post in #random",
            "Ask before moving OPS tickets"
        ]
    );
    let parts: Vec<&str> = book
        .rules
        .iter()
        .map(|r| match r.does {
            RulePart::Hide { .. } => "hide",
            RulePart::Guide { .. } => "guide",
            RulePart::Never { .. } => "never",
            RulePart::Ask { .. } => "ask",
            RulePart::Other => "other",
        })
        .collect();
    assert_eq!(parts, ["hide", "guide", "never", "ask"]);
    let shown: Vec<(bool, u32, bool)> = book
        .rules
        .iter()
        .map(|r| {
            let learned = matches!(r.origin, RuleOrigin::Learned { .. });
            (r.enabled, r.applied, learned)
        })
        .collect();
    assert_eq!(
        shown,
        [
            (true, 9, true),
            (true, 31, false),
            (true, 2, false),
            (false, 0, false)
        ]
    );
    let origins: Vec<&str> = book
        .memories
        .iter()
        .map(|m| match &m.origin {
            MemoryOrigin::Learned { edits: 12 } => "12 edits",
            MemoryOrigin::YouSaid { .. } => "you said",
            MemoryOrigin::From { place, .. } if place.label == "#team-payments" => "channel",
            MemoryOrigin::Learned { edits: 4 } => "4 edits",
            _ => "other",
        })
        .collect();
    assert_eq!(origins, ["12 edits", "you said", "channel", "4 edits"]);

    let rule = |id: &str| book.rules.iter().find(|r| r.id.as_str() == id).unwrap();
    let memory = |id: &str| book.memories.iter().find(|m| m.id.as_str() == id).unwrap();
    let next = |was: &Rule, at: &Rule| {
        let mut r = was.clone();
        r.version += 1;
        r.updated_at = at.updated_at;
        r
    };
    let next_memory = |was: &Memory, at: &Memory| {
        let mut m = was.clone();
        m.version += 1;
        m.updated_at = at.updated_at;
        m
    };

    // Added: in your words, on, not applied yet.
    let add: AddRule = of(params_in("rules.add"));
    let added: Rule = of(result_of("rules.add"));
    assert_eq!((&added.name, &added.does), (&add.name, &add.does));
    assert!(matches!(added.origin, RuleOrigin::YouSaid { .. }));
    assert_eq!((added.enabled, added.applied, added.version), (true, 0, 1));
    assert_eq!(added.check(), Ok(()));

    // Edited, then turned on: one version each.
    let edit: EditRule = of(params_in("rules.edit"));
    let edited: Rule = of(result_of("rules.edit"));
    let was = rule(edit.id.as_str());
    assert_eq!(edit.version, was.version);
    let mut want = next(was, &edited);
    want.name = edit.name.clone().unwrap();
    assert_eq!(edited, want);
    let set: SetRuleEnabled = of(params_in("rules.set_enabled"));
    let on: Rule = of(result_of("rules.set_enabled"));
    let was = rule(set.id.as_str());
    assert_eq!(
        (set.version, was.enabled, set.enabled),
        (was.version, false, true)
    );
    let mut want = next(was, &on);
    want.enabled = true;
    // Turned on, it held the countdown already running (activity's item with `held`: 1).
    want.applied = 1;
    assert_eq!(on, want);

    // Removed, and its undo restores the version before.
    let remove: RemoveRule = of(params_in("rules.remove"));
    let removed: Rule = of(result_of("rules.remove"));
    let was = rule(remove.id.as_str());
    let mut want = next(was, &removed);
    want.removed = true;
    assert_eq!((remove.version, &removed), (was.version, &want));
    let undo: UndoRule = of(params_in("rules.undo"));
    let restored: Rule = of(result_of("rules.undo"));
    assert_eq!((&undo.id, undo.version), (&removed.id, removed.version));
    let mut want = next(&removed, &restored);
    want.removed = false;
    assert_eq!(restored, want);
    assert_eq!(
        (&restored.name, &restored.does, restored.enabled),
        (&was.name, &was.does, was.enabled)
    );

    // History: newest first, the newest the rule as listed.
    let history: RuleHistory = of(result_of("rules.history"));
    assert_eq!(history.check(), Ok(()));
    let id = params_in("rules.history")["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let now = rule(&id);
    let newest = &history.versions[0];
    assert_eq!(
        (newest.version, &newest.name, &newest.does, newest.enabled),
        (now.version, &now.name, &now.does, now.enabled)
    );
    assert_eq!(history.versions.last().unwrap().change, Change::Added);

    // Memories, the same way.
    let add: AddMemory = of(params_in("memories.add"));
    let added: Memory = of(result_of("memories.add"));
    assert_eq!(added.text, add.text);
    assert!(matches!(added.origin, MemoryOrigin::YouSaid { .. }));
    assert_eq!(added.version, 1);
    let edit: EditMemory = of(params_in("memories.edit"));
    let edited: Memory = of(result_of("memories.edit"));
    let was = memory(edit.id.as_str());
    assert_eq!(edit.version, was.version);
    let mut want = next_memory(was, &edited);
    want.text = edit.text.clone();
    assert_eq!(edited, want);
    let remove: RemoveMemory = of(params_in("memories.remove"));
    let removed: Memory = of(result_of("memories.remove"));
    let was = memory(remove.id.as_str());
    let mut want = next_memory(was, &removed);
    want.removed = true;
    assert_eq!((remove.version, &removed), (was.version, &want));
    let undo: UndoMemory = of(params_in("memories.undo"));
    let restored: Memory = of(result_of("memories.undo"));
    assert_eq!((&undo.id, undo.version), (&removed.id, removed.version));
    let mut want = next_memory(&removed, &restored);
    want.removed = false;
    assert_eq!(restored, want);
    let history: MemoryHistory = of(result_of("memories.history"));
    assert_eq!(history.check(), Ok(()));
    assert_eq!(params_in("memories.history")["id"], json!(restored.id));
    let changes: Vec<(u32, &Change, bool)> = history
        .versions
        .iter()
        .map(|v| (v.version, &v.change, v.removed))
        .collect();
    assert_eq!(
        changes,
        [
            (3, &Change::Undone { to: 1 }, false),
            (2, &Change::Removed, true),
            (1, &Change::Added, false)
        ]
    );

    // A write on a version gone is a conflict.
    let fixture = read(&fixtures().join("errors/conflict.rule.json"));
    let stale: SetRuleEnabled = of(fixture["request"]["params"].clone());
    assert!(stale.version < rule(stale.id.as_str()).version);
    assert_eq!(fixture["response"]["error"]["code"], "conflict");
}

/// BRIEF §10's suggested rule names exactly the rule accepting it adds, one a person may add;
/// a hide over correctness is refused with the fixture's words; and "Rule applied" names a
/// listed rule.
#[test]
fn a_suggested_rule_is_one_a_person_could_add() {
    use armageddon_proto::local_api::activity::{ActivityItem, Happened};
    use armageddon_proto::local_api::proposals::{Proposal, Suggestion, What};
    use armageddon_proto::local_api::rules::{AddRule, FindingCategory, Rule, RuleBook, RulePart};

    let previews: Vec<Proposal> = of(read(&fixtures().join("objects/previews.json")));
    let cards: Vec<_> = previews
        .iter()
        .filter_map(|p| match &p.brief.what {
            What::Suggestion(Suggestion::RuleAdd {
                rule: Some(rule), ..
            }) => Some(rule),
            _ => None,
        })
        .collect();
    assert_eq!(cards.len(), 1);
    let add = AddRule {
        name: cards[0].name.clone(),
        does: cards[0].does.clone(),
        enabled: true,
    };
    assert_eq!(add.check(), Ok(()));
    assert!(matches!(&add.does, RulePart::Hide { findings, .. }
        if findings == &[FindingCategory::Naming]));

    let fixture = read(&fixtures().join("errors/invalid_params.rule_hide.json"));
    let refused: AddRule = of(fixture["request"]["params"].clone());
    let problems = refused.check().unwrap_err();
    let error = &fixture["response"]["error"];
    assert_eq!(error["code"], "invalid_params");
    assert_eq!(error["problems"], serde_json::to_value(&problems).unwrap());
    assert_eq!(error["path"], json!(problems[0].path));

    let book: RuleBook = of(read(&fixtures().join("objects/rules.json")));
    let topic = read(&fixtures().join("topics/activity.json"));
    let applied: Vec<ActivityItem> = topic["pushes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| of(p["data"].clone()))
        .filter(|i: &ActivityItem| matches!(i.item, Happened::Rule { .. }))
        .collect();
    // A hide rule's re-evaluation, then the ask rule's when rules.set_enabled turned it on:
    // the countdown it covered went back to waiting for you.
    let counts: Vec<(&str, u32, u32, u32)> = applied
        .iter()
        .map(|i| {
            let Happened::Rule {
                rule,
                hidden,
                shown,
                held,
            } = &i.item
            else {
                panic!("{i:?}")
            };
            let listed = book.rules.iter().find(|r| r.id == rule.id).unwrap();
            assert_eq!(rule.name, listed.name);
            let part = match listed.does {
                RulePart::Hide { .. } => "hide",
                RulePart::Ask { .. } => "ask",
                _ => "other",
            };
            (part, *hidden, *held, *shown)
        })
        .collect();
    assert_eq!(counts, [("hide", 2, 0, 0), ("ask", 0, 1, 0)]);
    let Happened::Rule { rule, .. } = &applied[1].item else {
        panic!("{:?}", applied[1])
    };
    let on: Rule = of(result_of("rules.set_enabled"));
    assert_eq!((&on.id, on.updated_at), (&rule.id, applied[1].at));
}

// M9: the board's lines.

/// The `board` frame at 11:24: each card's one line and its agent, the same in `workstreams.list`
/// and the topic, each line the first that holds in the order the daemon gives, its facts the
/// story's own; and "12 done this week", from Monday 00:00.
#[test]
fn the_board_frame_is_one_story_across_its_fixtures() {
    use armageddon_proto::local_api::proposals::{Suggestion, What};
    use armageddon_proto::local_api::topics::WorkstreamsChange;
    use armageddon_proto::local_api::workstreams::{
        AgentState, AskOf, Line, WorkstreamHead, WorkstreamList,
    };

    let topic = read(&fixtures().join("topics/workstreams.json"));
    let list: WorkstreamList = of(topic["response"]["result"]["snapshot"].clone());
    assert_eq!(of::<WorkstreamList>(result_of("workstreams.list")), list);
    let kind = |h: &WorkstreamHead| match &h.line {
        Some(Line::Asks { .. }) => "asks",
        Some(Line::Decision { .. }) => "decision",
        Some(Line::Fixing { .. }) => "fixing",
        Some(Line::WaitingOn { .. }) => "waiting_on",
        Some(Line::Started { .. }) => "started",
        Some(Line::Other) | None => "none",
    };
    let cards: Vec<(&str, &str, Option<AgentState>)> = list
        .workstreams
        .iter()
        .map(|h| (h.title.as_str(), kind(h), h.agent.as_ref().map(|a| a.state)))
        .collect();
    assert_eq!(
        cards,
        [
            (
                "Checkout latency after v2.31.0",
                "asks",
                Some(AgentState::NeedsYou)
            ),
            (
                "Billing: move to minor units",
                "fixing",
                Some(AgentState::Working)
            ),
            ("PAY-42 Refund rounding", "decision", None),
            ("Review: pay/api!118 retry budget", "decision", None),
            ("OPS-7 Rotate staging certificates", "waiting_on", None),
        ]
    );
    // OPS-7 is on Priya's reply ("On Priya's reply since yesterday"): its kinds are a reply's,
    // and it is the briefing's own watch, since it was made.
    let Some(Line::WaitingOn { watch, since }) = &list.workstreams[4].line else {
        panic!("{:?}", list.workstreams[4])
    };
    let replies = [
        "ticket.commented",
        "change.commented",
        "message.thread_reply",
        "message.dm",
    ];
    assert!(
        !watch.kinds.is_empty() && watch.kinds.iter().all(|k| replies.contains(&k.as_str())),
        "{:?}",
        watch.kinds
    );
    let briefing: Briefing = of(result_of("briefings.get"));
    let waiting = briefing
        .waiting_on
        .rows
        .iter()
        .find(|w| w.workstream.id == list.workstreams[4].id)
        .unwrap();
    assert_eq!(
        (&waiting.watch.watch, waiting.watch.created_at),
        (watch, *since)
    );
    let checkout = &list.workstreams[0];
    assert!(
        matches!(&checkout.line, Some(Line::Asks { of: AskOf::Request { kind, .. }, .. })
        if kind.as_str() == "search")
    );

    // A decision's line is the cause of its oldest proposal needing you; Checkout has one too,
    // and its ask comes first.
    let all = previews();
    let oldest = |head: &WorkstreamHead| {
        all.iter()
            .map(|p| &p.brief)
            .filter(|b| b.workstream.as_ref().map(|w| &w.id) == Some(&head.id))
            .filter(|b| b.needs_you && b.cause.is_some())
            .min_by_key(|b| b.created_at)
            .and_then(|b| b.cause.clone())
    };
    assert!(oldest(checkout).is_some());
    for head in &list.workstreams {
        if let Some(Line::Decision { cause }) = &head.line {
            assert_eq!(Some(cause), oldest(head).as_ref(), "{}", head.title);
        }
    }

    // The failed job is a pipeline event's, never the Coder's words.
    let mut failed_jobs = Vec::new();
    for file in ["topics/activity.json", "objects/briefings.json"] {
        let text = fs::read_to_string(fixtures().join(file)).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        collect_failed_jobs(&value, &mut failed_jobs);
    }
    let Some(Line::Fixing { failed, .. }) = &list.workstreams[1].line else {
        panic!("{:?}", list.workstreams[1])
    };
    assert!(failed_jobs.contains(failed), "{failed_jobs:?}");

    // "12 done this week", from Monday 00:00; OPS-7 leaving makes it 13.
    let done = list.done.unwrap();
    let monday = jiff::tz::Offset::UTC.to_datetime(done.since.as_jiff());
    assert_eq!(
        (done.count, monday.weekday(), monday.hour(), monday.minute()),
        (12, jiff::civil::Weekday::Monday, 0, 0)
    );
    let pushes: Vec<WorkstreamsChange> = topic["pushes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| of(p["data"].clone()))
        .collect();
    assert!(
        matches!(&pushes[2], WorkstreamsChange::Removed { id } if id.as_str().ends_with("PS7"))
    );
    assert!(
        matches!(&pushes[3], WorkstreamsChange::Done { done: d } if d.count == 13 && d.since == done.since)
    );
    // PAY-57 arrives with how it started: the suggestion's own cause.
    let WorkstreamsChange::Changed { workstream: pay57 } = &pushes[0] else {
        panic!("{:?}", pushes[0])
    };
    let suggestion = all
        .iter()
        .find(|p| {
            matches!(
                &p.brief.what,
                What::Suggestion(Suggestion::WorkstreamStart { .. })
            )
        })
        .unwrap();
    assert_eq!(
        pay57.line,
        Some(Line::Started {
            cause: suggestion.brief.cause.clone().unwrap()
        })
    );
}

fn collect_failed_jobs(value: &Value, into: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            if let Some(Value::Array(jobs)) = map.get("failed_jobs") {
                into.extend(jobs.iter().filter_map(|j| j.as_str().map(str::to_owned)));
            }
            map.values().for_each(|v| collect_failed_jobs(v, into));
        }
        Value::Array(items) => items.iter().for_each(|v| collect_failed_jobs(v, into)),
        _ => {}
    }
}
