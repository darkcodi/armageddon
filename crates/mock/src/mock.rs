//! The mock as a [`Bridge`]: configure, scans, actions and requests, all from its world.

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use armageddon_bridge::sdk::{
    Acted, Answered, Bridge, CheckOutcome, Configured, Ctx, Describe, Level, Options, Scanned,
    Settings, SettleError,
};
use armageddon_proto::actions::{ActionRequest, Receipt};
use armageddon_proto::check::{CheckRequest, CheckResponse};
use armageddon_proto::error::{ErrorDetail, Problem};
use armageddon_proto::hello::{PreconditionDecl, Scope};
use armageddon_proto::requests::{ChangeDiffResult, ObjectResult, RequestCall};
use armageddon_proto::{
    ErrorCode, Event, IdempotencyKey, PreconditionName, ScanReport, ScanStatus, Timestamp, Window,
};
use jiff::SignedDuration;
use serde_json::{Map, Value, json};

use crate::outcome::{self, Outcome};
use crate::scenario::{Item, ObjectDef, Scenario, Story, later};
use crate::world::World;

/// The longest window a history report covers, as the SDK's own scans.
const HISTORY_STEP: SignedDuration = SignedDuration::from_hours(1);

/// A bridge that plays a [`Scenario`]. Give it to the SDK like any bridge:
/// `Sdk::new(Mock::new(scenario), env)`.
#[derive(Clone)]
pub struct Mock {
    story: Arc<crate::scenario::Story>,
    sticky: Arc<HashMap<String, Outcome>>,
    world: Arc<Mutex<Option<World>>>,
    /// Held while an execution is counted.
    counting: Arc<Mutex<()>>,
    /// Set once a health `until` has passed and configure was asked to run again.
    recovered: Arc<AtomicBool>,
    options: Options,
    /// The unstable-ids fault: each scan's ids end with its number, so the same happening comes
    /// with another id each time. `None` without it.
    unstable_ids: Option<Arc<std::sync::atomic::AtomicU64>>,
    /// The story's now, when it is given (`--now`): else the clock's at the first start.
    story_at: Option<Timestamp>,
    /// Open precondition declarations exposed in `hello.preconditions`.
    extra_preconditions: Vec<PreconditionDecl>,
}

impl Mock {
    pub fn new(scenario: Scenario) -> Self {
        Self {
            story: scenario.0,
            sticky: Arc::default(),
            world: Arc::default(),
            counting: Arc::default(),
            recovered: Arc::default(),
            options: Options::default(),
            unstable_ids: None,
            story_at: None,
            extra_preconditions: Vec::new(),
        }
    }

    /// Declares open preconditions in `hello.preconditions` (SPEC §8.1, §12.4).
    pub fn with_preconditions(mut self, preconditions: Vec<PreconditionDecl>) -> Self {
        self.extra_preconditions = preconditions;
        self
    }

    /// Declares `<system>.exists` and `<system>.thread_quiet_since` in `hello.preconditions`.
    pub fn with_standard_preconditions(mut self) -> Self {
        let sys = &self.story.system;
        let mut decls = Vec::new();
        if let Ok(name) = PreconditionName::try_from(format!("{sys}.exists").as_str()) {
            decls.push(PreconditionDecl {
                name,
                for_actions: Default::default(),
                params: Some(json!({
                    "type": "object",
                    "required": ["ref"],
                    "properties": {"ref": {"type": "string"}}
                })),
                about: "The target still exists".into(),
                default: true,
            });
        }
        if let Ok(name) = PreconditionName::try_from(format!("{sys}.thread_quiet_since").as_str()) {
            decls.push(PreconditionDecl {
                name,
                for_actions: Default::default(),
                params: Some(json!({
                    "type": "object",
                    "required": ["thread", "since"],
                    "properties": {
                        "thread": {"type": "string"},
                        "since": {"type": "string"}
                    }
                })),
                about: "No new replies in this thread since drafting".into(),
                default: false,
            });
        }
        self.extra_preconditions = decls;
        self
    }

    /// Plays the story with its now at `at`, exactly, whatever the clock says by the time the
    /// world first opens: every time before it is the story's own. What is still to come
    /// follows the clock. What `--now` sets, with a clock that starts at `at`
    /// ([`StoryClock`](crate::StoryClock)).
    pub fn story_at(mut self, at: Timestamp) -> Self {
        self.story_at = Some(at);
        self
    }

    /// How the SDK runs the mock: a small outbox, say, to see what a full one does.
    pub fn options(mut self, options: Options) -> Self {
        self.options = options;
        self
    }

    /// Every call of action `kind` ends as `outcome`, unless one is queued
    /// ([`queue`](crate::queue)): what `--outcome KIND=SPEC` sets.
    /// The unstable-ids fault (plan M1): each scan gives its events ids of its own, which
    /// `armctl bridge check`'s check 13 must catch.
    pub fn unstable_ids(mut self) -> Self {
        self.unstable_ids = Some(Arc::default());
        self
    }

    pub fn outcome(mut self, kind: impl Into<String>, outcome: Outcome) -> Self {
        Arc::make_mut(&mut self.sticky).insert(kind.into(), outcome);
        self
    }

    /// Runs `f` on the world, opening it first: the first start sets the story's now to the
    /// clock's. Blocks on the disk, briefly.
    fn with_world<R>(&self, ctx: &Ctx, f: impl FnOnce(&mut World) -> R) -> io::Result<R> {
        let mut world = self.world.lock().unwrap_or_else(PoisonError::into_inner);
        if world.is_none() {
            let now = self.story_at.unwrap_or_else(|| ctx.now());
            *world = Some(World::open(ctx.state_dir(), &self.story, now)?);
        }
        match world.as_mut() {
            Some(world) => Ok(f(world)),
            None => Err(io::Error::other("the world isn't open")),
        }
    }

    fn scope(&self, id: &str) -> Option<&crate::scenario::ScopeDef> {
        self.story.scopes.iter().find(|s| s.scope.id.as_str() == id)
    }

    /// Pushes the first start's history, then marks it played. Pushed is queued in the SDK's
    /// durable outbox, which delivers it at least once from there, across restarts; a restart
    /// before the last push plays it again, with the same scan ids.
    async fn play_history(&self, ctx: &Ctx) {
        let reports = match self.with_world(ctx, |w| history(&self.story, w, ctx.now())) {
            Ok(Ok(reports)) => reports,
            Ok(Err(e)) => {
                ctx.log(
                    Level::Error,
                    format!("mock: the history can't be made: {e}"),
                );
                return;
            }
            Err(e) => {
                ctx.log(Level::Error, format!("mock: the world can't be read: {e}"));
                return;
            }
        };
        for (events, report) in reports {
            if let Err(e) = ctx.push_scan(events, report).await {
                ctx.log(
                    Level::Warn,
                    format!("mock: the history can't be queued ({e}); it plays at the next start"),
                );
                return;
            }
        }
        match self.with_world(ctx, World::set_played) {
            Ok(Ok(())) => {}
            Ok(Err(e)) | Err(e) => ctx.log(
                Level::Warn,
                format!("mock: the history is queued, but that can't be saved ({e})"),
            ),
        }
    }

    /// The outcome for this call of `kind`: one queued, else the sticky one, else the
    /// scenario's.
    fn outcome_for(&self, kind: &str, ctx: &Ctx) -> Outcome {
        match outcome::take(ctx.state_dir(), kind) {
            Ok(Some(Ok(outcome))) => return outcome,
            Ok(Some(Err(e))) => ctx.log(
                Level::Warn,
                format!("mock: a queued outcome for {kind} can't be read ({e}); it is dropped"),
            ),
            Ok(None) => {}
            Err(e) => ctx.log(
                Level::Warn,
                format!("mock: the queued outcomes for {kind} can't be read ({e})"),
            ),
        }
        if let Some(outcome) = self.sticky.get(kind) {
            return outcome.clone();
        }
        self.story
            .actions
            .iter()
            .find(|a| a.kind == kind)
            .map_or(Outcome::Succeeded, |a| a.outcome.clone())
    }

    /// `Err` with the rejection when a precondition doesn't hold in the world. One the mock
    /// can't read, in its value or in the payload's target, is refused too: a precondition a
    /// bridge declared is never passed unchecked (SPEC §12.4). Boxed: a rejection is rare, and
    /// large.
    fn check_preconditions(&self, action: &ActionRequest, world: &World) -> Result<(), Box<Acted>> {
        let story = &self.story;
        let target = |field: &str| action.payload.get(field).and_then(Value::as_str);
        let unread = |name: &str, what: String| {
            Acted::Rejected(
                ErrorDetail::new(
                    ErrorCode::PreconditionFailed,
                    format!("{name}: the mock can't read {what}, so it can't hold"),
                )
                .with_field(format!("preconditions.{name}")),
            )
        };
        let no_target = |name: &str, field: &str| unread(name, format!("the payload's {field}"));
        let preconditions = action.preconditions.as_map();
        // A target that is gone fails `exists` where it is declared, before any other (SPEC
        // §12.4): its status or head is then not "changed", but not there.
        if let Some(expected) = preconditions.get("exists") {
            let name = "exists";
            if expected != &Value::Bool(true) {
                return Err(unread(name, format!("{expected}: it takes true")).into());
            }
            let fields = ["in", "on", "ticket", "change", "to", "project"];
            let target = fields
                .iter()
                .find_map(|f| target(f))
                .ok_or_else(|| no_target(name, "target"))?;
            if world.item(story, target).is_none() && world.object(story, target).is_none() {
                return Err(Acted::precondition_failed_finding_nothing(name).into());
            }
        }
        for (name, expected) in preconditions {
            match name.as_str() {
                "not_replied_since" => {
                    let since = expected
                        .as_str()
                        .and_then(|t| Timestamp::parse(t).ok())
                        .ok_or_else(|| unread(name, format!("{expected} as a time")))?;
                    let target = target("in").ok_or_else(|| no_target(name, "in"))?;
                    let root = world.item(story, target).map_or(target, Item::subject);
                    let me = story.account.as_ref().map(|a| a.id.as_str());
                    let replied = world
                        .items(story)
                        .filter(|i| i.subject() == root && i.actor_id() == me && me.is_some())
                        .map(|i| world.real(i.at))
                        .filter(|at| *at > since)
                        .max();
                    if let Some(at) = replied {
                        return Err(Acted::precondition_failed(name, at).into());
                    }
                }
                "ticket_status" | "change_head_sha" => {
                    let (field, holder) = if name == "ticket_status" {
                        ("status", "ticket")
                    } else {
                        ("head_sha", "change")
                    };
                    if !expected.is_string() {
                        return Err(unread(name, format!("{expected} as a {field}")).into());
                    }
                    let target = target(holder).ok_or_else(|| no_target(name, holder))?;
                    let found = world
                        .object(story, target)
                        .and_then(|o| o.body.get("fields")?.get(field).cloned());
                    if found.as_ref() != Some(expected) {
                        return Err(Box::new(refusal(name, found.as_ref())));
                    }
                }
                // Checked above, before the rest.
                "exists" => {}
                // The loader lets no other name into hello, so the SDK sends none.
                other => return Err(unread(other, "this precondition".to_owned()).into()),
            }
        }
        Ok(())
    }

    /// What the action does to the world: the happening it adds, as its receipt names it.
    fn apply(
        &self,
        action: &ActionRequest,
        world: &mut World,
        now: Timestamp,
    ) -> io::Result<Receipt> {
        let story = &self.story;
        let payload = &action.payload;
        let text = |field: &str| payload.get(field).and_then(Value::as_str);
        // The account's own: what it did comes back as its own (SPEC §21.3).
        let me = story.account.as_ref().map(|a| {
            let mut me = json!(a);
            me["is_me"] = json!(true);
            me
        });
        let at = world.story(now);
        let n = 1000 + world.added();
        let added = match action.kind.as_str() {
            "message.reply" => text("in").map(|target| {
                let root_id = world
                    .item(story, target)
                    .map_or(target, Item::subject)
                    .to_owned();
                // The conversation's root, or what was replied to when the root is no message
                // (a page): where the reply shows, and what it is about.
                let anchor = world
                    .item(story, &root_id)
                    .or_else(|| world.item(story, target))
                    .cloned();
                let ts = now.as_jiff();
                let (secs, micros) = (ts.as_second(), ts.subsec_microsecond());
                // Slack names a message by its channel and time; the others number comments.
                let id = if story.system == "slack" {
                    let prefix = root_id
                        .rsplit_once(':')
                        .map_or(root_id.as_str(), |(p, _)| p);
                    format!("{prefix}:{secs}.{micros:06}")
                } else {
                    format!("{}:comment:{n}", story.system)
                };
                let mut body = Map::new();
                body.insert("kind".into(), json!("message.thread_reply"));
                body.insert("subject".into(), json!(root_id));
                if let Some(anchor) = &anchor {
                    for field in ["subject_title", "location"] {
                        if let Some(value) = anchor.body.get(field) {
                            body.insert(field.into(), value.clone());
                        }
                    }
                }
                let url = anchor.as_ref().and_then(|a| {
                    let place = a.body.get("location")?.get("url")?.as_str()?;
                    Some(match story.system.as_str() {
                        // Slack's link to a message: its channel's, `p`, and its ts's digits.
                        "slack" => format!("{place}/p{secs}{micros:06}"),
                        "confluence" | "jira" => format!("{place}?focusedCommentId={n}"),
                        _ => place.to_owned(),
                    })
                });
                let scopes = anchor.map_or_else(Vec::new, |a| self.watching(&a));
                (id, scopes, body, url)
            }),
            "ticket.comment" | "change.comment" => {
                let (field, kind, type_) = if action.kind.as_str() == "ticket.comment" {
                    ("ticket", "ticket.commented", "comment")
                } else {
                    ("change", "change.commented", "note")
                };
                text(field).map(|target| {
                    let key = target.splitn(3, ':').nth(2).unwrap_or(target);
                    let id = format!("{}:{type_}:{key}:{n}", story.system);
                    let mut body = Map::new();
                    body.insert("kind".into(), json!(kind));
                    body.insert("subject".into(), json!(target));
                    let object = world.object(story, target);
                    if let Some(title) = object.as_ref().and_then(|o| o.body.get("title")) {
                        body.insert("subject_title".into(), title.clone());
                    }
                    if let Some(Value::Object(position)) = payload.get("position") {
                        let mut fields = Map::new();
                        for name in ["path", "line"] {
                            if let Some(value) = position.get(name) {
                                fields.insert(name.into(), value.clone());
                            }
                        }
                        body.insert("fields".into(), Value::Object(fields));
                    }
                    let url = object
                        .as_ref()
                        .and_then(|o| o.body.get("url")?.as_str())
                        .map(|page| match story.system.as_str() {
                            "jira" => format!("{page}?focusedCommentId={n}"),
                            "gitlab" => format!("{page}#note_{n}"),
                            _ => page.to_owned(),
                        });
                    let scopes = object.and_then(|o| o.scope).into_iter().collect();
                    (id, scopes, body, url)
                })
            }
            "message.send" => text("to").and_then(|to| {
                // Where the story's own messages in that channel are: its scopes and location.
                let place = world
                    .items(story)
                    .find(|i| {
                        i.body
                            .get("location")
                            .and_then(|l| l.get("ref"))
                            .is_some_and(|r| r == to)
                    })?
                    .clone();
                let ts = now.as_jiff();
                let (secs, micros) = (ts.as_second(), ts.subsec_microsecond());
                let channel = to.rsplit_once(':').map_or(to, |(_, c)| c);
                let id = format!("{}:msg:{channel}:{secs}.{micros:06}", story.system);
                let mut body = Map::new();
                body.insert("kind".into(), json!("message.channel"));
                // A message that starts a conversation is its own subject.
                body.insert("subject".into(), json!(id));
                let location = place.body.get("location").cloned();
                let url = location
                    .as_ref()
                    .and_then(|l| l.get("url")?.as_str())
                    .map(|url| format!("{url}/p{secs}{micros:06}"));
                if let Some(location) = location {
                    body.insert("location".into(), location);
                }
                Some((id, self.watching(&place), body, url))
            }),
            "ticket.transition" | "ticket.assign" => {
                let made = text("ticket").and_then(|target| {
                    let object = world.object(story, target)?;
                    ticket_change(story, action.kind.as_str(), payload, target, object, n)
                });
                match made {
                    Some((made, set)) => {
                        let target = text("ticket").unwrap_or_default();
                        for (name, value) in set {
                            world.set_field(target, name, value)?;
                        }
                        Some(made)
                    }
                    None => None,
                }
            }
            "change.approve" => match text("change") {
                Some(target) => {
                    let mut fields = Map::new();
                    if let Some(object) = world.object(story, target) {
                        let field = |name: &str| {
                            object
                                .body
                                .get("fields")
                                .and_then(|f| f.get(name))
                                .and_then(Value::as_u64)
                        };
                        let approvals = field("approvals").unwrap_or(0) + 1;
                        world.set_field(target, "approvals", json!(approvals))?;
                        fields.insert("approvals".into(), json!(approvals));
                        if let Some(required) = field("approvals_required") {
                            fields.insert("approvals_required".into(), json!(required));
                        }
                    }
                    let key = target.splitn(3, ':').nth(2).unwrap_or(target);
                    let who = story.account.as_ref().map_or("me", |a| a.id.as_str());
                    let id = format!("{}:approval:{key}:{who}", story.system);
                    let mut body = Map::new();
                    body.insert("kind".into(), json!("change.approved"));
                    body.insert("subject".into(), json!(target));
                    body.insert("fields".into(), Value::Object(fields));
                    let object = world.object(story, target);
                    let url = object
                        .as_ref()
                        .and_then(|o| Some(o.body.get("url")?.as_str()?.to_owned()));
                    let scopes = object.and_then(|o| o.scope).into_iter().collect();
                    Some((id, scopes, body, url))
                }
                None => None,
            },
            _ => None,
        };
        let Some((id, scopes, mut body, url)) = added else {
            return Ok(Receipt::default());
        };
        // A bridge emits only the kinds its hello declares: GitLab's approval shows on the MR
        // and in nothing else.
        let declared = body
            .get("kind")
            .and_then(Value::as_str)
            .is_some_and(|kind| story.event_kinds.iter().any(|k| k == kind));
        if !declared {
            return Ok(Receipt {
                url: url.and_then(|u| u.parse().ok()),
                ..Receipt::default()
            });
        }
        body.insert("id".into(), json!(id));
        if let Some(url) = &url {
            body.insert("url".into(), json!(url));
        }
        if let Some(text) = text("text") {
            body.insert("text".into(), json!(text));
        }
        if let Some(format) = text("text_format") {
            body.insert("text_format".into(), json!(format));
        }
        if let Some(me) = me {
            body.insert("actor".into(), me);
        }
        world.add(Item {
            id: id.clone(),
            scopes,
            at,
            body,
        })?;
        Ok(Receipt {
            external_id: id
                .rsplit_once(':')
                .and_then(|(_, last)| last.to_owned().try_into().ok()),
            r#ref: id.as_str().try_into().ok(),
            url: url.and_then(|u| u.parse().ok()),
        })
    }

    /// The scopes a reply in `root`'s conversation shows in: the root's, but for the
    /// searches (a mention scope finds only mentions).
    fn watching(&self, root: &Item) -> Vec<String> {
        root.scopes
            .iter()
            .filter(|s| self.scope(s).is_some_and(|d| d.scope.kind != "search"))
            .cloned()
            .collect()
    }

    /// The events of `items`, each in `scope` or its first, at their real times.
    fn events<'a>(
        world: &World,
        items: impl Iterator<Item = &'a Item>,
        scope: Option<&str>,
        now: Timestamp,
    ) -> Vec<Event> {
        items
            .filter_map(|item| {
                let scope = scope.or(item.scopes.first().map(String::as_str))?;
                item.event(scope, world.real(item.at), now).ok()
            })
            .collect()
    }
}

/// A value precondition's refusal for what the target holds: nothing, for a field that is
/// absent or JSON `null`; a string as it is; anything else as its JSON.
fn refusal(name: &str, found: Option<&Value>) -> Acted {
    match found {
        None | Some(Value::Null) => Acted::precondition_failed_finding_nothing(name),
        Some(Value::String(s)) => Acted::precondition_failed(name, s),
        Some(other) => Acted::precondition_failed(name, other),
    }
}

/// The first start's reports: each scope's history from `now − history`, in steps of at most
/// an hour, cut at the edges of its spans. A gap sends nothing.
fn history(
    story: &Story,
    world: &World,
    now: Timestamp,
) -> Result<Vec<(Vec<Event>, ScanReport)>, String> {
    let mut reports = Vec::new();
    for (index, def) in story.scopes.iter().enumerate() {
        if def.scope.interval_seconds.is_none() {
            continue;
        }
        let scope = def.scope.id.as_str();
        let mut from = later(story.now, -story.history);
        let mut n = 0;
        for segment in &def.history {
            let Some((status, error)) = &segment.reported else {
                from = segment.until;
                continue;
            };
            while from < segment.until {
                let to = later(from, HISTORY_STEP).min(segment.until);
                n += 1;
                let finished = world.real(later(to, SignedDuration::from_secs(2))).min(now);
                let events = if *status == ScanStatus::Failed {
                    Vec::new()
                } else {
                    let found = world.items(story).filter(|i| {
                        i.scopes.iter().any(|s| s == scope) && i.at >= from && i.at < to
                    });
                    Mock::events(world, found, Some(scope), finished)
                };
                let report = serde_json::from_value(json!({
                    "scan_id": format!("h{index}-{n}"),
                    "scope": scope,
                    "window": {"from": world.real(from), "to": world.real(to)},
                    "status": status,
                    "events": events.len(),
                    "started_at": world.real(to).min(now),
                    "finished_at": finished,
                    "error": error,
                }))
                .map_err(|e| format!("{scope}: {e}"))?;
                reports.push((events, report));
                from = to;
            }
        }
    }
    Ok(reports)
}

/// What a ticket's transition or assignment adds, and the fields it sets on the ticket.
#[allow(clippy::type_complexity)]
fn ticket_change(
    story: &Story,
    kind: &str,
    payload: &Value,
    target: &str,
    object: ObjectDef,
    n: usize,
) -> Option<(
    (String, Vec<String>, Map<String, Value>, Option<String>),
    Vec<(&'static str, Value)>,
)> {
    let text = |field: &str| payload.get(field).and_then(Value::as_str);
    let field = |name: &str| {
        object
            .body
            .get("fields")
            .and_then(|f| f.get(name))
            .and_then(Value::as_str)
            .map(str::to_owned)
    };
    let mut body = Map::new();
    let mut fields = Map::new();
    let set = if kind == "ticket.transition" {
        let to = text("to_status")?;
        let from = field("status");
        body.insert("kind".into(), json!("ticket.transitioned"));
        let words = from
            .as_deref()
            .map_or_else(|| to.to_owned(), |f| format!("{f} → {to}"));
        body.insert("text".into(), json!(words));
        if let Some(from) = from {
            fields.insert("from_status".into(), json!(from));
        }
        fields.insert("to_status".into(), json!(to));
        vec![("status", json!(to))]
    } else {
        // `me` is the account; anyone else as the source names them.
        let who = match text("assignee")? {
            "me" => story.account.as_ref()?.name.clone()?,
            name => name.to_owned(),
        };
        body.insert("kind".into(), json!("ticket.assigned"));
        body.insert("text".into(), json!(format!("Assigned to {who}")));
        fields.insert("assignee".into(), json!(who));
        vec![("assignee", json!(who))]
    };
    body.insert("text_format".into(), json!("plain"));
    body.insert("subject".into(), json!(target));
    if let Some(title) = object.body.get("title") {
        body.insert("subject_title".into(), title.clone());
    }
    body.insert("fields".into(), Value::Object(fields));
    let key = target.splitn(3, ':').nth(2).unwrap_or(target);
    let id = format!("{}:changelog:{key}:{n}", story.system);
    let url = object
        .body
        .get("url")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let scopes = object.scope.into_iter().collect();
    Some(((id, scopes, body, url), set))
}

/// After `seconds` on the SDK's clock, settles `key`'s `unknown` as `settled`. A task of the
/// running mock: a settle still waiting when it stops is lost.
fn settle_later(ctx: Ctx, key: IdempotencyKey, seconds: u64, settled: Acted) {
    tokio::spawn(async move {
        ctx.sleep(Duration::from_secs(seconds)).await;
        // `act` returned `unknown` before this began, but its outcome may not be kept yet.
        for _ in 0..200 {
            match ctx.settle(&key, settled.clone()).await {
                Err(SettleError::NotFinal) => tokio::time::sleep(Duration::from_millis(10)).await,
                Ok(()) => return,
                Err(e) => {
                    ctx.log(Level::Error, format!("mock: {key} can't be settled: {e}"));
                    return;
                }
            }
        }
        ctx.log(
            Level::Error,
            format!("mock: {key} never finished, so it isn't settled"),
        );
    });
}

impl Bridge for Mock {
    fn options(&self) -> Options {
        self.options.clone()
    }

    fn describe(&self) -> Describe {
        let story = &self.story;
        let mut describe = Describe::new(&story.name, &story.version, &story.system)
            .settings_schema(story.schema.clone())
            .event_kinds(story.event_kinds.iter().cloned());
        if let Some(starting) = &story.starting {
            describe = describe.starting_settings(
                starting.revision,
                starting.values.clone(),
                starting
                    .secrets
                    .iter()
                    .map(|(name, value)| (name.clone(), armageddon_proto::Secret::new(value))),
            );
        }
        for action in &story.actions {
            describe = describe.action(
                action.kind.clone(),
                action.label.clone(),
                action.preconditions.iter().cloned(),
            );
        }
        for (kind, label) in &story.requests {
            describe = match label {
                Some(label) => describe.request_labelled(kind.clone(), label.clone()),
                None => describe.request(kind.clone()),
            };
        }
        let preconditions = if !self.extra_preconditions.is_empty() {
            self.extra_preconditions.clone()
        } else if story.system == "mock" {
            self.clone()
                .with_standard_preconditions()
                .extra_preconditions
        } else {
            Vec::new()
        };
        for decl in preconditions {
            describe = describe.precondition(decl);
        }
        describe
    }

    async fn check_preconditions(&self, req: &CheckRequest, ctx: &Ctx) -> CheckOutcome {
        if req.preconditions.is_empty() {
            return CheckOutcome::ok();
        }
        let ignore: HashSet<&str> = req.ignore_receipts.iter().map(|r| r.as_str()).collect();
        let story = &self.story;
        let prefix = format!("{}.", story.system);
        let checked = self.with_world(ctx, |world| {
            for (name, expected) in req.preconditions.as_map() {
                let Ok(precondition) = PreconditionName::try_from(name.as_str()) else {
                    return CheckOutcome::error(
                        ErrorCode::InvalidPayload,
                        format!("invalid precondition name {name}"),
                        None,
                    );
                };
                let suffix = name
                    .strip_prefix(&prefix)
                    .or_else(|| name.strip_prefix("mock."));
                match suffix {
                    Some("exists") => {
                        let target = expected
                            .as_str()
                            .or_else(|| expected.get("ref").and_then(Value::as_str))
                            .or_else(|| expected.get("target").and_then(Value::as_str));
                        let Some(target) = target else {
                            return CheckOutcome::failed(
                                precondition,
                                "missing target",
                                Some("expected a ref string or {\"ref\": ...}".into()),
                            );
                        };
                        if world.item(story, target).is_none()
                            && world.object(story, target).is_none()
                        {
                            return CheckOutcome::failed(
                                precondition,
                                "absent",
                                Some(format!("{target} does not exist")),
                            );
                        }
                    }
                    Some("thread_quiet_since") => {
                        let thread = expected
                            .get("thread")
                            .or_else(|| expected.get("ref"))
                            .or_else(|| expected.get("in"))
                            .and_then(Value::as_str);
                        let since = expected
                            .get("since")
                            .and_then(Value::as_str)
                            .and_then(|t| Timestamp::parse(t).ok());
                        let (Some(thread), Some(since)) = (thread, since) else {
                            return CheckOutcome::failed(
                                precondition,
                                "invalid params",
                                Some("expected {\"thread\": ..., \"since\": <RFC3339>}".into()),
                            );
                        };
                        let root = world.item(story, thread).map_or(thread, Item::subject);
                        let latest = world
                            .items(story)
                            .filter(|i| i.subject() == root && !ignore.contains(i.id.as_str()))
                            .map(|i| world.real(i.at))
                            .filter(|at| *at > since)
                            .max();
                        if let Some(at) = latest {
                            return CheckOutcome::failed(
                                precondition,
                                at.to_string(),
                                Some(format!("new message in {root} at {at}")),
                            );
                        }
                    }
                    _ => {
                        return CheckOutcome::Reply(CheckResponse::Unsupported {
                            precondition,
                            message: format!("mock bridge does not support precondition {name}"),
                        });
                    }
                }
            }
            CheckOutcome::ok()
        });
        match checked {
            Ok(outcome) => outcome,
            Err(e) => CheckOutcome::error(
                ErrorCode::Internal,
                format!("mock world can't be read: {e}"),
                None,
            ),
        }
    }

    /// Each value against its property in the scenario's schema: its type, an integer's
    /// `minimum`, and a name the schema has.
    fn validate(&self, settings: &Settings) -> Vec<Problem> {
        let properties = self
            .story
            .schema
            .get("properties")
            .and_then(Value::as_object);
        let mut problems = Vec::new();
        for (name, value) in settings.values() {
            let Some(property) = properties.and_then(|p| p.get(name)) else {
                problems.push(Problem::new(name.clone(), "isn't a setting of this bridge"));
                continue;
            };
            if value.is_null() {
                continue;
            }
            let fits = match property.get("type").and_then(Value::as_str) {
                Some("string") => value.is_string(),
                Some("integer") => value.is_i64() || value.is_u64(),
                Some("number") => value.is_number(),
                Some("boolean") => value.is_boolean(),
                Some("array") => value.is_array(),
                Some("object") => value.is_object(),
                _ => true,
            };
            if !fits {
                let wanted = property
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("value");
                problems.push(Problem::new(name.clone(), format!("must be a {wanted}")));
                continue;
            }
            // Out of range: in the bridge's own words where the scenario gives them.
            let bound = |key: &str| property.get(key).and_then(Value::as_f64);
            let said = |words: String| {
                Problem::new(
                    name.clone(),
                    self.story.out_of_range.get(name).cloned().unwrap_or(words),
                )
            };
            if let Some(n) = value.as_f64() {
                if let Some(minimum) = bound("minimum")
                    && n < minimum
                {
                    problems.push(said(format!("at least {minimum}")));
                } else if let Some(maximum) = bound("maximum")
                    && n > maximum
                {
                    problems.push(said(format!("at most {maximum}")));
                }
            }
        }
        problems
    }

    /// A change to one of the scenario's `restart_required` values.
    fn restart_required(&self, old: &Settings, new: &Settings) -> bool {
        self.story
            .restart_required
            .iter()
            .any(|name| old.values().get(name) != new.values().get(name))
    }

    async fn configure(&self, settings: &Settings, ctx: &Ctx) -> Configured {
        let story = &self.story;
        let unset = |name: &String| {
            settings.secret(name).is_none()
                && settings
                    .value::<Value>(name)
                    .is_none_or(|v| v.is_null() || v == "")
        };
        if story.needs.iter().any(unset) {
            return Configured::needs_settings(story.needs_message.clone());
        }
        let now = ctx.now();
        let read = self.with_world(ctx, |w| {
            let until = story.health.as_ref().and_then(|h| h.until);
            (w.story(now), until.map(|u| w.real(u)), w.played())
        });
        let (story_now, real_until, played) = match read {
            Ok(read) => read,
            Err(e) => return Configured::error(format!("The mock's state can't be read: {e}")),
        };
        let mut configured = match &story.health {
            Some(health) if health.until.is_none_or(|until| story_now < until) => {
                let degraded = Configured::degraded(health.message.clone());
                match real_until {
                    Some(until) => degraded.until(until),
                    None => degraded,
                }
            }
            Some(_) => {
                // Over already: no scan needs to configure again.
                self.recovered.store(true, Ordering::SeqCst);
                Configured::ok()
            }
            None => Configured::ok(),
        };
        if let Some(account) = &story.account {
            configured = configured.account(account.clone());
        }
        for def in &story.scopes {
            configured = configured.scope(def.scope.clone());
        }
        if !played {
            self.play_history(ctx).await;
        }
        configured
    }

    async fn scan(&self, scope: &Scope, window: Window, ctx: &Ctx) -> Scanned {
        let story = &self.story;
        let Some(def) = self.scope(scope.id.as_str()) else {
            return Scanned::failed(ErrorCode::Internal, "the mock has no such scope");
        };
        let now = ctx.now();
        let found = self.with_world(ctx, |w| {
            let (from, to) = (w.story(window.from()), w.story(window.to()));
            let id = scope.id.as_str();
            let items = w
                .items(story)
                .filter(|i| i.scopes.iter().any(|s| s == id) && i.at >= from && i.at < to);
            (Self::events(w, items, Some(id), now), w.story(now))
        });
        let (mut events, story_now) = match found {
            Ok(found) => found,
            Err(e) => {
                return Scanned::failed(ErrorCode::Internal, format!("the mock's state: {e}"));
            }
        };
        if let Some(scans) = &self.unstable_ids {
            let n = scans.fetch_add(1, Ordering::SeqCst) + 1;
            for event in &mut events {
                if let Ok(id) = armageddon_proto::Ref::try_from(format!("{}:s{n}", event.id)) {
                    event.id = id;
                }
            }
        }
        let health_ended = story
            .health
            .as_ref()
            .and_then(|h| h.until)
            .is_some_and(|until| story_now >= until);
        if health_ended && !self.recovered.swap(true, Ordering::SeqCst) {
            ctx.reconfigure();
        }
        // A scan made while the live rule holds ends as it says.
        match &def.live {
            Some(live)
                if story_now >= live.from && live.until.is_none_or(|until| story_now < until) =>
            {
                let (code, message) = (live.error.code.clone(), live.error.message.clone());
                if live.status == ScanStatus::Failed {
                    Scanned::failed(code, message)
                } else {
                    Scanned::partial(events, code, message)
                }
            }
            _ => Scanned::complete(events),
        }
    }

    async fn act(&self, action: &ActionRequest, ctx: &Ctx) -> Acted {
        let key = action.idempotency_key.as_str();
        let counted = {
            let _counting = self.counting.lock().unwrap_or_else(PoisonError::into_inner);
            outcome::count_execution(ctx.state_dir(), key)
        };
        if let Err(e) = counted {
            ctx.log(
                Level::Error,
                format!("mock: {key}'s execution can't be counted: {e}"),
            );
            return Acted::failed(ErrorCode::Internal, "the mock can't count this execution");
        }
        match self.with_world(ctx, |w| self.check_preconditions(action, w)) {
            Ok(Ok(())) => {}
            Ok(Err(rejected)) => return *rejected,
            Err(e) => {
                return Acted::failed(ErrorCode::Internal, format!("the mock's state: {e}"));
            }
        }
        // Taken only for a call that gets this far: a rejected one leaves it queued.
        let mut outcome = self.outcome_for(action.kind.as_str(), ctx);
        loop {
            match outcome {
                Outcome::Hold { seconds, then } => {
                    ctx.sleep(Duration::from_secs(seconds)).await;
                    outcome = *then;
                }
                Outcome::Failed {
                    code,
                    message,
                    retryable,
                } => return failed(code, message, retryable),
                Outcome::Settle { seconds, then } => {
                    let settled = match *then {
                        Outcome::Failed {
                            code,
                            message,
                            retryable,
                        } => failed(code, message, retryable),
                        _ => {
                            let now = ctx.now();
                            match self.with_world(ctx, |w| self.apply(action, w, now)) {
                                Ok(Ok(receipt)) => Acted::succeeded(receipt),
                                Ok(Err(e)) | Err(e) => {
                                    ctx.log(
                                        Level::Error,
                                        format!("mock: {key} can't be applied: {e}"),
                                    );
                                    return Acted::unknown("the mock's world can't be saved");
                                }
                            }
                        }
                    };
                    settle_later(
                        ctx.clone(),
                        action.idempotency_key.clone(),
                        seconds,
                        settled,
                    );
                    return Acted::unknown(format!("the mock finds out in {seconds} s"));
                }
                Outcome::Succeeded | Outcome::Unknown { .. } => {
                    let now = ctx.now();
                    let applied = self.with_world(ctx, |w| self.apply(action, w, now));
                    let receipt = match applied {
                        Ok(Ok(receipt)) => receipt,
                        Ok(Err(e)) | Err(e) => {
                            ctx.log(Level::Error, format!("mock: {key} can't be applied: {e}"));
                            return Acted::unknown("the mock's world can't be saved");
                        }
                    };
                    return match outcome {
                        Outcome::Unknown { why } => Acted::unknown(why),
                        _ => Acted::succeeded(receipt),
                    };
                }
            }
        }
    }

    async fn request(&self, call: &RequestCall, ctx: &Ctx) -> Answered {
        let story = &self.story;
        let params = &call.params;
        let wanted = params
            .get("ref")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let now = ctx.now();
        let answer = self.with_world(ctx, |w| -> Answered {
            let story_now = w.story(now);
            let not_found = |what: &str| Answered::failed(ErrorCode::NotFound, what.to_owned());
            match call.kind.as_str() {
                "thread" => {
                    let root = w.item(story, wanted).map_or(wanted, Item::subject);
                    let mut items: Vec<&Item> = w
                        .items(story)
                        .filter(|i| (i.id == root || i.subject() == root) && i.at <= story_now)
                        .collect();
                    if items.is_empty() {
                        return not_found(&format!("there is no conversation {wanted}"));
                    }
                    items.sort_by_key(|i| i.at);
                    Answered::events(Self::events(w, items.into_iter(), None, now))
                }
                "object" => match w.object(story, wanted).and_then(|o| {
                    serde_json::from_value::<ObjectResult>(Value::Object(o.body)).ok()
                }) {
                    Some(object) => Answered::object(&object),
                    None => not_found(&format!("there is no {wanted}")),
                },
                "change.diff" => match w
                    .object(story, wanted)
                    .and_then(|o| o.diff)
                    .and_then(|d| serde_json::from_value::<ChangeDiffResult>(d).ok())
                {
                    Some(diff) => Answered::change_diff(&diff),
                    None => not_found(&format!("{wanted} has no diff")),
                },
                "search" => {
                    let query = params
                        .get("query")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_lowercase();
                    let scope = params.get("scope").and_then(Value::as_str);
                    let limit = params
                        .get("limit")
                        .and_then(Value::as_u64)
                        .and_then(|l| usize::try_from(l).ok())
                        .unwrap_or(50);
                    let matches = |item: &Item| {
                        ["text", "title", "subject_title"].iter().any(|field| {
                            item.body
                                .get(*field)
                                .and_then(Value::as_str)
                                .is_some_and(|t| t.to_lowercase().contains(&query))
                        })
                    };
                    let mut items: Vec<&Item> = w
                        .items(story)
                        .filter(|i| i.at <= story_now && matches(i))
                        .filter(|i| scope.is_none_or(|s| i.scopes.iter().any(|x| x == s)))
                        .collect();
                    items.sort_by_key(|i| std::cmp::Reverse(i.at));
                    items.truncate(limit);
                    Answered::events(Self::events(w, items.into_iter(), scope, now))
                }
                other => Answered::failed(
                    ErrorCode::UnknownKind,
                    format!("the mock answers no {other}"),
                ),
            }
        });
        answer.unwrap_or_else(|e| {
            Answered::failed(ErrorCode::Internal, format!("the mock's state: {e}"))
        })
    }
}

/// A failed action, with `retryable` said (SPEC §12.5).
fn failed(code: ErrorCode, message: String, retryable: bool) -> Acted {
    Acted::Failed(ErrorDetail::new(code, message).with_retryable(retryable))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn refused(name: &str, found: Option<Value>) -> ErrorDetail {
        match refusal(name, found.as_ref()) {
            Acted::Rejected(detail) => detail,
            other => panic!("{other:?}"),
        }
    }

    /// A status that is JSON `null` is no status: "found nothing", as an absent one, with no
    /// `found`; a string is said as it is, and anything else as its JSON.
    #[test]
    fn a_null_value_is_nothing_found() {
        for found in [None, Some(Value::Null)] {
            let detail = refused("ticket_status", found.clone());
            assert_eq!(detail.message, "ticket_status: found nothing", "{found:?}");
            assert_eq!(detail.found, None, "{found:?}");
            assert_eq!(detail.field.as_deref(), Some("preconditions.ticket_status"));
        }
        let detail = refused("ticket_status", Some(json!("In Progress")));
        assert_eq!(detail.found.as_deref(), Some("In Progress"));
        let detail = refused("change_head_sha", Some(json!(7)));
        assert_eq!(detail.found.as_deref(), Some("7"));
    }
}
