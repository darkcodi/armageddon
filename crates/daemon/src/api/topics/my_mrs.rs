//! The built-in My MRs pin (M9-pins-mymrs): one wide table pin per bridge that declares
//! `change.*` event kinds and has open MRs of yours, built strictly from stored events (plus
//! local `coder_jobs` state for `Waiting on: Coder`; no bridge object reads).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use armageddon_core::store::{BuiltinKind, BuiltinPin, CallError, MyMrsSource, Store};
use armageddon_proto::events::ChangeState;
use armageddon_proto::hello::Account;
use armageddon_proto::local_api::pins::{
    Align, Block, Cell, Column, Glyph, MAX_LEAD_CHARS, MAX_LINE_CHARS, MAX_ROWS, PinKind, Table,
};
use armageddon_proto::text::cleaned;
use armageddon_proto::{BridgeId, Event, Ref, Timestamp};
use jiff::civil::Date;
use jiff::tz::TimeZone;

use crate::changes::Changes;
use crate::store::StoreHandle;
use crate::timer::Timer;

/// The pin's title, as the `pins` frame names it.
const TITLE: &str = "My MRs";

/// What the topics task remembers of My MRs across refreshes.
#[derive(Clone, Debug, Default)]
pub(super) struct MyMrs {
    /// Bridges whose My MRs pin is currently shown: `dirty.agents` only refreshes these.
    shown: BTreeSet<BridgeId>,
    /// Bridges where `set_builtin_pin` returned `Ok(None)` on this local day (unpinned, or a
    /// full page with nothing resting): skipped for the rest of that day so bursts don't spam.
    refused: BTreeMap<BridgeId, Date>,
}

impl MyMrs {
    /// Bridges whose My MRs pin is currently shown.
    pub(super) fn shown(&self) -> impl Iterator<Item = &BridgeId> {
        self.shown.iter()
    }

    /// Drops a removed bridge from in-memory state (`forget_bridge` already rests its pin).
    pub(super) fn forget(&mut self, id: &BridgeId) {
        self.shown.remove(id);
        self.refused.remove(id);
    }

    /// Refreshes every bridge in `bridges` in one store job, queueing any pin changes into
    /// `changes` inside that job so they stay in commit order. Returns whether any pin change
    /// was queued.
    pub(super) async fn refresh(
        &mut self,
        store: &StoreHandle,
        timer: &Arc<dyn Timer>,
        changes: &Arc<Changes>,
        bridges: BTreeSet<BridgeId>,
    ) -> bool {
        if bridges.is_empty() {
            return false;
        }
        let timer = timer.clone();
        let changes = changes.clone();
        let state = self.clone();
        match store
            .call(move |s| {
                let now = timer.now();
                let zone = TimeZone::system();
                Ok(refresh_all(s, &changes, now, &zone, state, bridges))
            })
            .await
        {
            Ok((next, changed)) => {
                *self = next;
                changed
            }
            Err(e) => {
                tracing::error!(error = %e, "couldn't refresh My MRs pins");
                false
            }
        }
    }
}

fn refresh_all(
    store: &mut Store,
    changes: &Changes,
    now: jiff::Timestamp,
    zone: &TimeZone,
    mut state: MyMrs,
    bridges: BTreeSet<BridgeId>,
) -> (MyMrs, bool) {
    let day = now.to_zoned_datetime(zone.clone()).date();
    let shown_blocks: BTreeMap<BridgeId, Vec<Block>> = match store.pins() {
        Ok(list) => list
            .pins
            .into_iter()
            .filter(|p| p.kind == PinKind::MyMrs)
            .filter_map(|p| Some((p.bridge?, p.blocks)))
            .collect(),
        Err(e) => {
            tracing::error!(error = %e, "couldn't read shown pins for My MRs");
            return (state, false);
        }
    };
    let mut changed = false;
    for bridge in bridges {
        match refresh_one(
            store,
            changes,
            now,
            day,
            &bridge,
            shown_blocks.get(&bridge),
            &mut state,
        ) {
            Ok(pushed) => changed |= pushed,
            Err(e) => {
                tracing::error!(
                    bridge = bridge.as_str(),
                    error = %e,
                    "couldn't refresh My MRs pin"
                );
            }
        }
    }
    (state, changed)
}

fn refresh_one(
    store: &mut Store,
    changes: &Changes,
    now: jiff::Timestamp,
    day: Date,
    bridge: &BridgeId,
    shown: Option<&Vec<Block>>,
    state: &mut MyMrs,
) -> Result<bool, CallError> {
    let blocks = store
        .my_mrs_source(bridge)?
        .and_then(|source| build_blocks(&source));
    let Some(blocks) = blocks else {
        let mut changed = false;
        if let Some(removed) = store.rest_builtin_pin(&BuiltinKind::MyMrs(bridge.clone()), now)? {
            changes.pins([removed]);
            changed = true;
        }
        state.shown.remove(bridge);
        state.refused.remove(bridge);
        return Ok(changed);
    };

    if state.refused.get(bridge) == Some(&day) {
        return Ok(false);
    }

    if shown.is_some_and(|existing| *existing == blocks) {
        state.shown.insert(bridge.clone());
        return Ok(false);
    }

    let pin = BuiltinPin {
        kind: BuiltinKind::MyMrs(bridge.clone()),
        title: TITLE.to_owned(),
        wide: true,
        blocks,
    };
    match store.set_builtin_pin(&pin, now)? {
        Some(pushed) => {
            let changed = !pushed.is_empty();
            if changed {
                changes.pins(pushed);
            }
            state.shown.insert(bridge.clone());
            state.refused.remove(bridge);
            Ok(changed)
        }
        None => {
            tracing::warn!(
                bridge = bridge.as_str(),
                %day,
                "My MRs pin wasn't set: unpinned or the Pins page is full with nothing resting"
            );
            state.refused.insert(bridge.clone(), day);
            state.shown.remove(bridge);
            Ok(false)
        }
    }
}

fn build_blocks(source: &MyMrsSource) -> Option<Vec<Block>> {
    let mut by_subject: BTreeMap<&Ref, Vec<&Event>> = BTreeMap::new();
    for event in &source.changes {
        by_subject.entry(&event.subject).or_default().push(event);
    }
    let mut rows: Vec<(Timestamp, &Ref, Vec<Cell>)> = Vec::new();
    for (subject, events) in by_subject {
        let pipeline = source.pipelines.get(subject);
        let coder_active = source.coder_active.contains(subject);
        if let Some((last_at, cells)) = fold_mr(
            subject,
            &events,
            pipeline,
            source.account.as_ref(),
            coder_active,
        ) {
            rows.push((last_at, subject, cells));
        }
    }
    if rows.is_empty() {
        return None;
    }
    // Newest activity first; tie-break by subject for deterministic order.
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.as_str().cmp(b.1.as_str())));
    rows.truncate(MAX_ROWS);

    Some(vec![Block::Table(Table {
        columns: vec![
            Column {
                label: "MR".to_owned(),
                align: Align::Start,
                sortable: false,
            },
            Column {
                label: "Pipeline".to_owned(),
                align: Align::Start,
                sortable: false,
            },
            Column {
                label: "Approvals".to_owned(),
                align: Align::End,
                sortable: false,
            },
            Column {
                label: "Waiting on".to_owned(),
                align: Align::Start,
                sortable: true,
            },
        ],
        sort: None,
        rows: rows.into_iter().map(|(_, _, cells)| cells).collect(),
    })])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PipelineKind {
    Passed,
    Failed,
    Running,
    Other,
    None,
}

fn fold_mr(
    subject: &Ref,
    events: &[&Event],
    pipeline_event: Option<&Event>,
    account: Option<&Account>,
    coder_active: bool,
) -> Option<(Timestamp, Vec<Cell>)> {
    let mut explicit_author: Option<bool> = None;
    let mut opened_by_me = false;
    let mut state = ChangeState::Opened;
    let mut title: Option<&str> = None;
    let mut draft = false;
    let mut head_sha: Option<String> = None;
    let mut head_sha_at: Option<Timestamp> = None;
    let mut change_pipeline: Option<(Timestamp, String)> = None;
    let mut approvals: Option<u64> = None;
    let mut approvals_required: Option<u64> = None;
    let mut approvers: BTreeSet<String> = BTreeSet::new();
    let mut approver_ids: BTreeSet<String> = BTreeSet::new();
    let mut saw_approval_event = false;
    let mut reviewers: Vec<String> = Vec::new();
    let mut last_at: Option<Timestamp> = None;

    for event in events {
        last_at = Some(last_at.map_or(event.occurred_at, |a| a.max(event.occurred_at)));
        let cf = event.fields.change().unwrap_or_default();

        // Ownership: `fields.author` is authoritative; never infer ownership from an ordinary
        // event's actor. Without `fields.author`, only `change.opened`'s actor identifies you.
        if let Some(author) = cf.author.as_ref() {
            explicit_author = Some(account.is_some_and(|a| is_account(author.as_str(), a)));
        }
        if event.kind.as_str() == "change.opened"
            && let Some(actor) = &event.actor
        {
            opened_by_me =
                actor.is_me || account.is_some_and(|a| actor.id.as_str() == a.id.as_str());
        }

        // Lifecycle state (supports reopen if a later `change.opened` or `state = opened` arrives).
        match (event.kind.as_str(), cf.state) {
            ("change.merged", _) | (_, Some(ChangeState::Merged)) => state = ChangeState::Merged,
            ("change.closed", _) | (_, Some(ChangeState::Closed)) => state = ChangeState::Closed,
            ("change.opened", _) | (_, Some(ChangeState::Opened)) => state = ChangeState::Opened,
            _ => {}
        }

        if let Some(st) = event
            .subject_title
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        {
            title = Some(st);
        } else if event.kind.as_str() == "change.opened"
            && let Some(t) = event.title.as_deref().filter(|s| !s.trim().is_empty())
        {
            title = Some(t);
        }

        if let Some(d) = cf.draft {
            draft = d;
        }

        // Track head_sha transitions: a new head_sha without its own pipeline_status clears
        // any earlier pipeline status from the previous commit.
        if let Some(sha) = cf.head_sha.as_ref() {
            let sha = sha.as_str();
            if head_sha.as_deref() != Some(sha) {
                head_sha = Some(sha.to_owned());
                head_sha_at = Some(event.occurred_at);
                if cf.pipeline_status.is_none() {
                    change_pipeline = None;
                }
            }
        }
        if let Some(status) = cf.pipeline_status.as_ref() {
            change_pipeline = Some((event.occurred_at, status.as_str().to_owned()));
        }

        if let Some(n) = cf.approvals {
            approvals = Some(n);
        }
        if let Some(n) = cf.approvals_required {
            approvals_required = Some(n);
        }
        if event.fields.get("reviewers").is_some() {
            reviewers = cf.reviewers.iter().map(|r| r.as_str().to_owned()).collect();
        }
        match event.kind.as_str() {
            "change.approved" => {
                saw_approval_event = true;
                if let Some(actor) = &event.actor {
                    approver_ids.insert(actor.id.as_str().to_owned());
                    approvers.insert(actor.id.as_str().to_owned());
                    approvers.insert(actor.name.clone());
                    if let Some(dn) = &actor.display_name {
                        approvers.insert(dn.clone());
                    }
                }
            }
            "change.unapproved" => {
                if let Some(actor) = &event.actor {
                    approver_ids.remove(actor.id.as_str());
                    approvers.remove(actor.id.as_str());
                    approvers.remove(&actor.name);
                    if let Some(dn) = &actor.display_name {
                        approvers.remove(dn);
                    }
                }
            }
            _ => {}
        }
    }

    let is_mine = explicit_author.unwrap_or(opened_by_me);
    if !is_mine || state != ChangeState::Opened {
        return None;
    }

    // Fold in the latest `pipeline.*` event unless a newer `head_sha` made it stale.
    let mut pipeline_status: Option<(Timestamp, String)> = change_pipeline;
    if let Some(pe) = pipeline_event {
        let pf = pe.fields.pipeline().unwrap_or_default();
        let p_sha = pf.sha.as_ref().map(|s| s.as_str());
        let stale = head_sha
            .as_deref()
            .zip(p_sha)
            .is_some_and(|(head, pipe)| head != pipe)
            || (p_sha.is_none() && head_sha_at.is_some_and(|h_at| h_at > pe.occurred_at));
        if !stale
            && let Some(status) = pf
                .status
                .as_ref()
                .map(|s| s.as_str().to_owned())
                .or_else(|| match pe.kind.as_str() {
                    "pipeline.succeeded" => Some("success".to_owned()),
                    "pipeline.failed" => Some("failed".to_owned()),
                    _ => None,
                })
        {
            last_at = Some(last_at.map_or(pe.occurred_at, |a| a.max(pe.occurred_at)));
            let newer = pipeline_status
                .as_ref()
                .is_none_or(|(c_at, _)| pe.occurred_at >= *c_at);
            if newer {
                pipeline_status = Some((pe.occurred_at, status));
            }
        }
    }

    let mr_cell = mr_cell(subject, title);
    let (pipeline_cell, pipeline_kind) =
        pipeline_cell(pipeline_status.as_ref().map(|(_, s)| s.as_str()));

    let got = approvals.or_else(|| {
        saw_approval_event.then(|| u64::try_from(approver_ids.len()).unwrap_or(u64::MAX))
    });
    let approvals_text = match (got, approvals_required) {
        (Some(g), Some(r)) => format!("{g} of {r}"),
        (Some(g), None) => format!("{g}"),
        (None, Some(r)) => format!("0 of {r}"),
        (None, None) => "—".to_owned(),
    };
    let approvals_cell = Cell {
        lead: None,
        text: approvals_text,
        glyph: None,
    };

    let next_reviewer = reviewers
        .iter()
        .find(|r| {
            !approvers.contains(r.as_str()) && !account.is_some_and(|a| is_account(r.as_str(), a))
        })
        .and_then(|r| display_reviewer(r));

    let waiting_text = if draft {
        "You".to_owned()
    } else if pipeline_kind == PipelineKind::Failed {
        if coder_active {
            "Coder".to_owned()
        } else {
            "You".to_owned()
        }
    } else if pipeline_kind == PipelineKind::Running {
        "Pipeline".to_owned()
    } else if approvals_required.is_some_and(|req| req > 0 && got.unwrap_or(0) < req) {
        next_reviewer.unwrap_or_else(|| "Review".to_owned())
    } else if approvals_required.is_some_and(|req| got.unwrap_or(0) >= req)
        && pipeline_kind == PipelineKind::Passed
    {
        "You".to_owned()
    } else if got.unwrap_or(0) == 0 {
        next_reviewer.unwrap_or_else(|| "—".to_owned())
    } else {
        "—".to_owned()
    };

    let waiting_cell = Cell {
        lead: None,
        text: waiting_text,
        glyph: None,
    };

    Some((
        last_at?,
        vec![mr_cell, pipeline_cell, approvals_cell, waiting_cell],
    ))
}

fn is_account(value: &str, account: &Account) -> bool {
    value == account.id.as_str() || account.name.as_deref().is_some_and(|name| value == name)
}

fn extract_lead(subject: &Ref) -> Option<String> {
    let s = subject.as_str();
    let idx = s.rfind(['!', '#'])?;
    let suffix = s.get(idx..)?;
    let digits = suffix.get(1..)?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    (suffix.chars().count() <= MAX_LEAD_CHARS).then(|| suffix.to_owned())
}

fn mr_cell(subject: &Ref, title: Option<&str>) -> Cell {
    let lead = extract_lead(subject);
    let raw = title.unwrap_or(subject.as_str());
    let text = match &lead {
        Some(prefix) => raw
            .strip_prefix(prefix.as_str())
            .filter(|rest| rest.starts_with(char::is_whitespace))
            .map(|rest| cleaned(rest, MAX_LINE_CHARS))
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| cleaned(raw, MAX_LINE_CHARS)),
        None => cleaned(raw, MAX_LINE_CHARS),
    };
    let text = if text.is_empty() {
        cleaned(subject.as_str(), MAX_LINE_CHARS)
    } else {
        text
    };
    Cell {
        lead,
        text,
        glyph: None,
    }
}

fn pipeline_cell(status: Option<&str>) -> (Cell, PipelineKind) {
    let Some(raw) = status
        .map(|s| cleaned(s, MAX_LINE_CHARS))
        .filter(|s| !s.is_empty())
    else {
        return (
            Cell {
                lead: None,
                text: "—".to_owned(),
                glyph: None,
            },
            PipelineKind::None,
        );
    };
    let lower = raw.to_ascii_lowercase();
    let (text, glyph, kind) = match lower.as_str() {
        "success" | "passed" => ("Passed".to_owned(), Some(Glyph::Ok), PipelineKind::Passed),
        "failed" => (
            "Failed".to_owned(),
            Some(Glyph::Failed),
            PipelineKind::Failed,
        ),
        "running" | "pending" | "created" | "queued" | "preparing" | "waiting_for_resource" => (
            "Running".to_owned(),
            Some(Glyph::Working),
            PipelineKind::Running,
        ),
        "canceled" | "cancelled" => ("Canceled".to_owned(), None, PipelineKind::Other),
        "skipped" => ("Skipped".to_owned(), None, PipelineKind::Other),
        "manual" => ("Manual".to_owned(), None, PipelineKind::Other),
        _ => (title_case_if_lower(&raw), None, PipelineKind::Other),
    };
    (
        Cell {
            lead: None,
            text,
            glyph,
        },
        kind,
    )
}

fn display_reviewer(raw: &str) -> Option<String> {
    let clean = cleaned(raw, MAX_LINE_CHARS);
    if clean.is_empty() {
        return None;
    }
    Some(title_case_if_lower(&clean))
}

fn title_case_if_lower(s: &str) -> String {
    if !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase()) {
        let mut chars = s.chars();
        if let Some(first) = chars.next() {
            let mut out = String::with_capacity(s.len());
            out.push(first.to_ascii_uppercase());
            out.push_str(chars.as_str());
            return out;
        }
    }
    s.to_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;
    use serde_json::json;

    fn account() -> Account {
        serde_json::from_value(json!({"id": "U0ZZZ", "name": "zzz", "display_name": "Zed"}))
            .unwrap()
    }

    fn event(v: serde_json::Value) -> Event {
        serde_json::from_value(v).unwrap()
    }

    fn table(source: &MyMrsSource) -> Table {
        let blocks = build_blocks(source).unwrap();
        let [Block::Table(t)] = blocks.as_slice() else {
            panic!("expected one table block: {blocks:?}");
        };
        t.clone()
    }

    #[test]
    fn ownership_uses_fields_author_and_never_an_ordinary_actor() {
        let source = MyMrsSource {
            account: Some(account()),
            changes: vec![
                // Someone else opened !118, then you commented on it: NOT yours.
                event(json!({
                    "id": "gl:mr:118:open",
                    "kind": "change.opened",
                    "occurred_at": "2026-12-15T08:00:00Z",
                    "scope": "project:pay/api",
                    "subject": "gitlab:mr:pay/api!118",
                    "title": "!118 Sam's MR",
                    "actor": {"id": "U0SAM", "name": "sam"},
                })),
                event(json!({
                    "id": "gl:mr:118:cmt",
                    "kind": "change.commented",
                    "occurred_at": "2026-12-15T08:10:00Z",
                    "scope": "project:pay/api",
                    "subject": "gitlab:mr:pay/api!118",
                    "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
                })),
                // Pre-history MR !120 with no `change.opened`, identified by `fields.author`: YOURS.
                event(json!({
                    "id": "gl:mr:120:upd",
                    "kind": "change.updated",
                    "occurred_at": "2026-12-15T08:20:00Z",
                    "scope": "project:pay/api",
                    "subject": "gitlab:mr:pay/api!120",
                    "subject_title": "!120 Billing minor units",
                    "actor": {"id": "U0BOT", "name": "bot"},
                    "fields": {"author": "zzz", "approvals": 0, "approvals_required": 2},
                })),
            ],
            pipelines: BTreeMap::new(),
            coder_active: BTreeSet::new(),
        };
        let t = table(&source);
        assert_eq!(t.rows.len(), 1);
        assert_eq!(t.rows[0][0].lead.as_deref(), Some("!120"));
        assert_eq!(t.rows[0][0].text, "Billing minor units");
        assert_eq!(t.rows[0][2].text, "0 of 2");
        assert_eq!(t.rows[0][3].text, "Review");
    }

    #[test]
    fn a_later_head_sha_without_pipeline_status_clears_a_stale_pipeline() {
        let mr: Ref = "gitlab:mr:pay/api!123".try_into().unwrap();
        let pipe = event(json!({
            "id": "gl:pipe:1",
            "kind": "pipeline.succeeded",
            "occurred_at": "2026-12-15T08:30:00Z",
            "scope": "project:pay/api",
            "subject": "gitlab:pipeline:pay/api#1",
            "refs": ["gitlab:mr:pay/api!123"],
            "fields": {"status": "success", "sha": "aaa"},
        }));
        let source = MyMrsSource {
            account: Some(account()),
            changes: vec![
                event(json!({
                    "id": "gl:mr:123:open",
                    "kind": "change.opened",
                    "occurred_at": "2026-12-15T08:00:00Z",
                    "scope": "project:pay/api",
                    "subject": "gitlab:mr:pay/api!123",
                    "title": "!123 Fix rounding",
                    "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
                    "fields": {"head_sha": "aaa", "pipeline_status": "success", "approvals": 2, "approvals_required": 2},
                })),
                event(json!({
                    "id": "gl:mr:123:upd",
                    "kind": "change.updated",
                    "occurred_at": "2026-12-15T09:00:00Z",
                    "scope": "project:pay/api",
                    "subject": "gitlab:mr:pay/api!123",
                    "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
                    "fields": {"head_sha": "bbb"},
                })),
            ],
            pipelines: BTreeMap::from([(mr, pipe)]),
            coder_active: BTreeSet::new(),
        };
        let t = table(&source);
        assert_eq!(t.rows[0][1].text, "—");
        assert_eq!(t.rows[0][1].glyph, None);
    }

    #[test]
    fn waiting_on_matches_frame_rules_and_reopen_keeps_mr_open() {
        let mr_failed: Ref = "gitlab:mr:pay/api!120".try_into().unwrap();
        let mr_sam: Ref = "gitlab:mr:pay/api!123".try_into().unwrap();
        let mr_ready: Ref = "gitlab:mr:pay/api!125".try_into().unwrap();
        let source = MyMrsSource {
            account: Some(account()),
            changes: vec![
                // !120: failed with live Coder job -> Coder
                event(json!({
                    "id": "gl:mr:120:open",
                    "kind": "change.opened",
                    "occurred_at": "2026-12-15T08:00:00Z",
                    "scope": "project:pay/api",
                    "subject": mr_failed.as_str(),
                    "title": "!120 Billing minor units",
                    "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
                    "fields": {"approvals": 0, "approvals_required": 2},
                })),
                // !123: closed then reopened, marco approved, sam still owed -> Sam
                event(json!({
                    "id": "gl:mr:123:open",
                    "kind": "change.opened",
                    "occurred_at": "2026-12-15T08:05:00Z",
                    "scope": "project:pay/api",
                    "subject": mr_sam.as_str(),
                    "title": "!123 Fix rounding",
                    "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
                    "fields": {"reviewers": ["marco", "sam"], "approvals": 0, "approvals_required": 2, "pipeline_status": "success"},
                })),
                event(json!({
                    "id": "gl:mr:123:close",
                    "kind": "change.closed",
                    "occurred_at": "2026-12-15T08:06:00Z",
                    "scope": "project:pay/api",
                    "subject": mr_sam.as_str(),
                })),
                event(json!({
                    "id": "gl:mr:123:reopen",
                    "kind": "change.opened",
                    "occurred_at": "2026-12-15T08:07:00Z",
                    "scope": "project:pay/api",
                    "subject": mr_sam.as_str(),
                })),
                event(json!({
                    "id": "gl:mr:123:app",
                    "kind": "change.approved",
                    "occurred_at": "2026-12-15T08:08:00Z",
                    "scope": "project:pay/api",
                    "subject": mr_sam.as_str(),
                    "actor": {"id": "U0MARCO", "name": "marco"},
                    "fields": {"approvals": 1, "approvals_required": 2},
                })),
                // !125: approvals met and passed -> You
                event(json!({
                    "id": "gl:mr:125:open",
                    "kind": "change.opened",
                    "occurred_at": "2026-12-15T08:10:00Z",
                    "scope": "project:pay/api",
                    "subject": mr_ready.as_str(),
                    "title": "!125 Ready to merge",
                    "actor": {"id": "U0ZZZ", "name": "zzz", "is_me": true},
                    "fields": {"approvals": 2, "approvals_required": 2, "pipeline_status": "success"},
                })),
            ],
            pipelines: BTreeMap::from([(
                mr_failed.clone(),
                event(json!({
                    "id": "gl:pipe:5520",
                    "kind": "pipeline.failed",
                    "occurred_at": "2026-12-15T08:01:00Z",
                    "scope": "project:pay/api",
                    "subject": "gitlab:pipeline:pay/api#5520",
                    "refs": [mr_failed.as_str()],
                    "fields": {"status": "failed"},
                })),
            )]),
            coder_active: BTreeSet::from([mr_failed]),
        };
        let t = table(&source);
        // Ordered newest activity first: !125 (08:10), !123 (08:08), !120 (08:01).
        assert_eq!(t.rows.len(), 3);
        assert_eq!(
            (t.rows[0][0].lead.as_deref(), t.rows[0][3].text.as_str()),
            (Some("!125"), "You")
        );
        assert_eq!(
            (t.rows[1][0].lead.as_deref(), t.rows[1][3].text.as_str()),
            (Some("!123"), "Sam")
        );
        assert_eq!(
            (t.rows[2][0].lead.as_deref(), t.rows[2][3].text.as_str()),
            (Some("!120"), "Coder")
        );
    }
}
