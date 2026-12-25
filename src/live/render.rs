// Headless rendering of the same egui frames as the native app.
use super::*;
use armageddon_agents::mcp::catalogue::Choice;
use std::collections::HashMap;
use std::fs::File;
use std::io::BufWriter;

mod first_run;

const SIZE: [usize; 2] = [1220, 850];
/// The smallest that the window gets.
const SMALL: [usize; 2] = [960, 650];
const SCALE: usize = 2;

/// What somebody does on a page before its picture is taken.
enum Act {
    Click(&'static str),
    /// The last of the texts that read so, such as the one in the header and not in the sidebar.
    ClickLast(&'static str),
    Write(String),
    /// To the end of the page.
    Scroll,
    /// From one text to another, without letting go.
    Drag(&'static str, &'static str),
}

impl Act {
    /// One takes four frames, so that the page can follow.
    fn events(&self, frame: usize, shapes: &[(String, Pos2)]) -> Vec<Event> {
        let middle = pos2(740., 500.);
        match (self, frame) {
            (Self::Click(name) | Self::ClickLast(name), 0 | 1) => {
                let mut all = shapes.iter().filter(|(text, _)| text == name);
                let shown = match self {
                    Self::ClickLast(_) => all.next_back(),
                    _ => all.next(),
                };
                let Some((_, pos)) = shown else {
                    return vec![];
                };
                vec![
                    Event::PointerMoved(*pos),
                    Event::PointerButton {
                        pos: *pos,
                        button: PointerButton::Primary,
                        pressed: frame == 0,
                        modifiers: Modifiers::NONE,
                    },
                ]
            }
            (Self::Click(_) | Self::ClickLast(_), 2) => vec![Event::PointerGone],
            (Self::Write(text), 0) => vec![Event::Text(text.clone())],
            (Self::Drag(from, to), 0 | 1) => {
                let name = if frame == 0 { from } else { to };
                let Some((_, pos)) = shapes.iter().find(|(text, _)| text == name) else {
                    return vec![];
                };
                let mut events = vec![Event::PointerMoved(*pos)];
                if frame == 0 {
                    events.push(Event::PointerButton {
                        pos: *pos,
                        button: PointerButton::Primary,
                        pressed: true,
                        modifiers: Modifiers::NONE,
                    });
                }
                events
            }
            (Self::Scroll, 0) => vec![Event::PointerMoved(middle)],
            (Self::Scroll, 1) => vec![Event::MouseWheel {
                source: MouseWheelSource::Wheel,
                unit: MouseWheelUnit::Point,
                delta: vec2(0., -5000.),
                phase: TouchPhase::Move,
                modifiers: Modifiers::NONE,
            }],
            _ => vec![],
        }
    }
}

/// The demo after a few seconds of an import.
fn importing() -> Result<State, Box<dyn std::error::Error>> {
    use crate::{backend::demo::Demo, history::Lookback};
    let mut demo = Demo::new()?;
    let bridges = demo.state().connections.iter();
    let mut gitlab = bridges.filter(|c| c.source == Source::GitLab);
    let id = gitlab.next().ok_or("Missing preview bridge")?.id;
    let at = domain::now();
    demo.submit(Command::Import(id, Lookback::Days(90)));
    (0..8).for_each(|second| demo.tick(at + second));
    Ok(demo.state().clone())
}

/// Draws every page in both themes, or only those that have `only` in their names.
pub fn generate(only: &str) -> Result<(), Box<dyn std::error::Error>> {
    use crate::backend::{demo::Demo, start::Phase};
    use bridge::Tab;
    std::fs::create_dir_all("previews")?;
    let mut state = Demo::new()?.state().clone();
    let stream = |name: &str| {
        state
            .streams
            .iter()
            .find(|w| w.name == name)
            .map(|w| w.id)
            .ok_or_else(|| format!("Missing preview workstream {name}"))
    };
    let checkout = stream("Checkout timeouts")?;
    let sdk = stream("SDK release 2.4")?;
    let connection = |source| {
        state
            .connections
            .iter()
            .find(|c| c.source == source)
            .map(|c| Bridge(c.id))
            .ok_or("Missing preview bridge")
    };
    let review = |change| {
        state
            .proposals
            .iter()
            .find(|p| p.change == change)
            .map(|p| Review(p.id))
            .ok_or("Missing preview proposal")
    };
    let guideline = state
        .guidelines
        .last()
        .ok_or("Missing preview guideline")?
        .id;
    let reply = state
        .proposals
        .iter()
        .find(|p| matches!(p.change, Change::Action(_)))
        .ok_or("Missing preview reply")?;
    let mut found = searches()?;
    let first_run = first_run::states(&found)?;
    let setups: Vec<_> = first_run.iter().map(|(name, _)| (*name, Home)).collect();
    found.extend(first_run);
    for dark in [false, true] {
        state.settings.dark = dark;
        let ctx = Context::default();
        setup(&ctx);
        let mut app = Live::new(&ctx);
        app.sync(&state);
        let mut textures = HashMap::new();
        let pages = [
            ("workstream", Chat(checkout)),
            ("workstream-settings", Workspace(checkout)),
            ("sorting-hat", Chat(0)),
            ("failed-turn", Chat(checkout)),
            ("lead-working", Chat(checkout)),
            ("mcp-calls", Chat(sdk)),
            ("message-long", Chat(checkout)),
            ("message-long-small", Chat(checkout)),
            ("question", Chat(sdk)),
            ("questions-approval", Chat(checkout)),
            ("sdk-release", Chat(sdk)),
            ("links", Chat(sdk)),
            ("proposals", Queue),
            ("linked-events", Events(Some(checkout))),
            ("reference", Attach(checkout)),
            ("discussion", Events(Some(sdk))),
            ("agents", Agents(checkout)),
            ("notes", Notes(sdk)),
            ("notes-edit", Notes(sdk)),
            ("notes-delete", Notes(sdk)),
            ("notes-small", Notes(sdk)),
            ("waiting-agents", Agents(checkout)),
            ("events", Events(None)),
            ("events-bridge", Events(None)),
            ("bulk-events", Events(None)),
            ("bulk-unlink", Events(Some(checkout))),
            ("relink", Events(None)),
            ("guidelines", Guidelines),
            ("guideline-edit", Guideline(guideline)),
            ("bridges", Bridges),
            ("bridge-list", Bridges),
            ("bridge-custom", Bridge(0)),
            ("bridge-gitlab", Bridge(0)),
            ("bridge-slack", Bridge(0)),
            ("bridge-jira", Bridge(0)),
            ("bridge-sentry", Bridge(0)),
            ("bridge-splunk", Bridge(0)),
            ("bridge-period", Bridge(0)),
            ("bridge-date", Bridge(0)),
            ("bridge-date-error", Bridge(0)),
            ("mcp-tools", Tools),
            ("models-sessions", Models),
            ("bridge-coverage", connection(Source::GitLab)?),
            ("history", connection(Source::GitLab)?),
            ("history-running", connection(Source::GitLab)?),
            ("history-gap", connection(Source::Jira)?),
            ("history-older", connection(Source::GitLab)?),
            ("bridges-importing", Bridges),
            ("bridge-settings", connection(Source::Slack)?),
            ("bridge-projects", connection(Source::GitLab)?),
            ("bridge-actions", connection(Source::GitLab)?),
            ("bridge-requests", connection(Source::Splunk)?),
            ("new", New),
            ("guideline-proposal", review(Change::Guideline(0))?),
            ("push", review(Change::Push)?),
            ("suggestion", review(Change::Create)?),
            ("rename", Chat(checkout)),
            ("rename-proposal", Review(state.next + 1)),
            ("rename-queue", Queue),
            ("groups", Chat(checkout)),
            ("groups-narrow", Chat(checkout)),
            ("group-picker", Chat(checkout)),
            ("group-drag", Chat(checkout)),
            ("group-drag-out", Chat(checkout)),
            ("group-reorder", Chat(checkout)),
            ("group-reorder-last", Chat(checkout)),
            ("group-proposal", Review(state.next + 1)),
            ("group-new", New),
            ("guideline-update", review(Change::Guideline(guideline))?),
            ("guideline-rename", Review(state.next + 1)),
            ("guideline-scope", Review(state.next + 1)),
            ("guideline-scope-edit", Review(state.next + 1)),
            ("reply-unlinked", Review(state.next + 1)),
            ("mr-comment", Review(state.next + 1)),
            ("mr-resolve", Review(state.next + 1)),
            ("slack-reply", Review(state.next + 1)),
            ("slack-react", Review(state.next + 1)),
            ("permission", Review(state.next + 1)),
            ("waiting", Queue),
            ("waiting-narrow", Queue),
            ("undelivered", Review(reply.id)),
            ("edit", Chat(checkout)),
            ("sidebar-wide", Chat(checkout)),
            ("sidebar-min", Chat(checkout)),
            ("home", Home),
            ("discover", Discover),
            ("discover-checking", Discover),
            ("discover-signed-out", Discover),
            ("discovering", Drafts(0)),
            ("review", Drafts(0)),
            ("review-message-long", Drafts(0)),
            ("review-open", Drafts(0)),
            ("review-matches", Drafts(0)),
            ("review-refined", Drafts(0)),
            ("review-mixed", Drafts(0)),
            ("review-working", Drafts(0)),
            ("review-nothing", Drafts(0)),
            ("review-left-out", Drafts(0)),
            ("review-lookup", Drafts(0)),
            ("review-saved", Drafts(0)),
            ("review-open-proposals", Queue),
            ("related-field", Events(Some(sdk))),
            ("related-searching", Chat(sdk)),
            ("related-lookup", Chat(sdk)),
            ("related-nothing", Chat(sdk)),
            ("related-events", Drafts(0)),
            ("related-card", Chat(0)),
            ("related-done", Chat(0)),
            ("start-error", Home),
        ];
        for (name, screen) in pages.into_iter().chain(setups.iter().copied()) {
            if !name.contains(only) {
                continue;
            }
            let size = if name.ends_with("-small") {
                SMALL
            } else {
                SIZE
            };
            app.go(screen);
            // What the last picture had open stays there.
            Popup::close_all(&ctx);
            let start = (name == "start-error").then(|| {
                let why = "This workspace is already open. Close the other window first.";
                Phase::Failed(why.into())
            });
            let mut preview = match name {
                "history-running" | "bridges-importing" => importing()?,
                _ => state.clone(),
            };
            preview.settings.dark = dark;
            let drafts = match name {
                "review-message-long" => "review",
                _ => name,
            };
            if let Some((_, state)) = found.iter().find(|(of, _)| *of == drafts) {
                preview = state.clone();
                preview.settings.dark = dark;
            }
            if screen == Drafts(0) {
                app.go(Drafts(preview.reviews.last().map_or(0, |d| d.id)));
            }
            let acts = match name {
                "bridge-period" => vec![Act::Click("From now on")],
                "bridge-date" => vec![Act::Click("From now on"), Act::Click("Custom date")],
                "bridge-date-error" => vec![
                    Act::Click("From now on"),
                    Act::Click("Custom date"),
                    Act::Write("2126-11-01".into()),
                ],
                "history-older" => vec![Act::Scroll, Act::Click("Import older events")],
                "review-left-out" => vec![Act::Click("Slack has nothing from before Dec 9.")],
                _ if name.starts_with("history") => vec![Act::Scroll],
                "setup-tools" => ["GitLab", "Slack", "Jira"].map(Act::Click).into(),
                "setup-connect" => vec![Act::Click("From now on"), Act::Click("Last 30 days")],
                "group-picker" => vec![Act::ClickLast("Payments")],
                "group-drag" => vec![Act::Drag("Auth migration", "Webhook retries")],
                "group-drag-out" => vec![Act::Drag("Webhook retries", "Workstreams")],
                "group-reorder" => vec![Act::Drag("Platform", "Auth migration")],
                "group-reorder-last" => vec![Act::Drag("Payments", "CI cache misses")],
                "review-message-long" => vec![
                    Act::Click("Tell me what you’d like to change…"),
                    Act::Write("Put the payment retries and the OAuth migration together, because Priya works on both of them this week. Leave out what is only about the weekly report, and call the rest Payments follow-ups.".into()),
                ],
                _ => vec![],
            };
            if matches!(name, "notes-edit" | "notes-delete") {
                let note = preview.notes(sdk).nth(1).ok_or("Missing demo note")?;
                app.note = Some(notes::NoteEdit {
                    id: note.id,
                    text: (name == "notes-edit").then(|| note.text.clone()),
                    begun: false,
                    sent: false,
                });
            }
            app.small = name == "waiting-narrow" || name == "groups-narrow";
            app.side = match name {
                "sidebar-wide" => SIDE_MAX,
                "sidebar-min" => SIDE_MIN,
                _ => SIDE,
            };
            if name.starts_with("waiting") || name == "undelivered" {
                needs_you(&mut preview, checkout, reply.id);
                let asks = preview.tasks.iter().filter(|t| t.question.is_some());
                app.tasks.extend(asks.map(|t| t.id));
            }
            if name.starts_with("waiting") {
                for stream in [checkout, sdk] {
                    preview.next += 1;
                    preview.tasks.push(domain::Task {
                        id: preview.next,
                        stream,
                        role: "Lead".into(),
                        status: "Running".into(),
                        ..Default::default()
                    });
                }
            }
            if name == "undelivered" {
                preview.connections.iter_mut().for_each(offline);
                preview.troubled = preview.connections.iter().map(|c| c.id).collect();
            }
            if name == "discussion" {
                app.expanded = Some(discussion(&mut preview, sdk));
            }
            if name == "bridge-list" || screen == Bridge(0) {
                preview.demo = false;
                preview.connections.clear();
            }
            if name == "sorting-hat" {
                preview.tasks.push(domain::Task {
                    id: preview.next + 1,
                    role: "Sort".into(),
                    status: "Completed".into(),
                    cost: Some(3.27),
                    ..Default::default()
                });
            }
            if name == "failed-turn" {
                let task = domain::Task {
                    id: preview.next + 1,
                    stream: checkout,
                    role: "Lead".into(),
                    status: "Failed".into(),
                    result: "You've hit your limit · resets 9pm (Europe/Berlin)".into(),
                    ..Default::default()
                };
                preview.notice = task.failure();
                preview.tasks.push(task);
            }
            // The text of a message stays with its workstream.
            app.composers.clear();
            if name.starts_with("message-long") {
                let lines = if name.ends_with("-small") { 20 } else { 1 };
                let text = "The checkout times out again, but only for carts with more than forty items. Compare the retry budget on main with the one in release/2.4, and look at whether the payment service still answers within two seconds. If it does, draft a reply for Priya that says what we know so far.";
                let text = std::iter::repeat_n(text, lines).collect::<Vec<_>>();
                preview.drafts.insert(checkout, text.join("\n"));
            }
            if name == "question" {
                let choices = [
                    ("Reply now", "Say that the fix is in review and lands today"),
                    (
                        "Wait for the fix",
                        "Reply once !118 is merged and on staging",
                    ),
                ];
                let text = "Priya asks whether 2.4 still ships today. Should I **reply in the thread** now or wait for the fix to land?";
                let old = "Is the retry budget meant to differ between main and 2.4?";
                asked(&mut preview, sdk, &[(old, &[])]);
                if let Some(ask) = preview.messages.last_mut().and_then(|m| m.ask.as_mut()) {
                    let why = "!118 sets the same budget on both branches";
                    ask.state = domain::Asked::Withdrawn(why.into());
                }
                asked(&mut preview, sdk, &[(text, &choices)]);
            }
            if name == "links" {
                let to = "https://gitlab.com/acme/sdk/-/merge_requests";
                let said = [
                    ("You", format!("Is {to}/118 what fixes the retries?")),
                    (
                        "Lead",
                        format!(
                            "Yes. [!118]({to}/118) opens a connection for each attempt, and [`retry.rs`]({to}/118/diffs) has the change.\n\n- Pipeline: {to}/118/pipelines?ref=release_2_4&status=success&source=merge_request_event\n- Docs: [https://docs.acme.dev/retries]({to}/121)"
                        ),
                    ),
                ];
                for (author, text) in said {
                    preview.next += 1;
                    preview.messages.push(domain::Message {
                        id: preview.next,
                        stream: sdk,
                        at: domain::now(),
                        author: author.into(),
                        text,
                        events: vec![],
                        proposal: None,
                        ask: None,
                    });
                }
            }
            if name == "questions-approval" {
                let branches = ["main", "release/2.4", "release/2.3"].map(|name| (name, ""));
                let tests = [("Yes", ""), ("No, only the retry budget", "")];
                let questions: [(&str, &[_]); 2] = [
                    ("Which release branch should I compare against?", &branches),
                    ("Should the subagent run the slow tests too?", &tests),
                ];
                asked(&mut preview, checkout, &questions);
            }
            if name == "lead-working" {
                preview.tasks.push(domain::Task {
                    id: preview.next + 1,
                    stream: checkout,
                    role: "Lead".into(),
                    status: "Using Read".into(),
                    ..Default::default()
                });
            }
            if let Guideline(id) = screen
                && let Some(g) = state.guidelines.iter().find(|g| g.id == id)
            {
                app.rule_name = g.name.clone();
                app.rule_scope = g.scope;
                app.rule = TextEditState {
                    revision: g.revision,
                    body: g.text.clone(),
                    scope: None,
                };
            }
            if screen == Bridge(0) {
                app.bridge = match name {
                    "bridge-gitlab" => BridgeEdit::create(Source::GitLab),
                    "bridge-slack" => BridgeEdit::create(Source::Slack),
                    "bridge-jira" => BridgeEdit::create(Source::Jira),
                    "bridge-sentry" => BridgeEdit::create(Source::Sentry),
                    "bridge-splunk" => BridgeEdit::create(Source::Splunk),
                    _ if name.starts_with("bridge-period") || name.starts_with("bridge-date") => {
                        BridgeEdit::create(Source::GitLab)
                    }
                    _ => BridgeEdit::protocol(),
                };
            } else if let Bridge(id) = screen {
                app.bridge = BridgeEdit::from_connection(
                    state.connection(id).ok_or("Missing preview connection")?,
                );
                app.bridge.tab = match name {
                    "bridge-settings" | "bridge-projects" => Tab::Settings,
                    "bridge-actions" => Tab::Actions,
                    "bridge-requests" => Tab::Requests,
                    _ => Tab::Coverage,
                };
            }
            if matches!(name, "reply-unlinked" | "mr-resolve")
                && let Bridge(gitlab) = connection(Source::GitLab)?
            {
                let c = state
                    .connection(gitlab)
                    .ok_or("Missing preview connection")?;
                let sha = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
                let mr_ref = "gitlab:mr:acme/web!312";
                let (title, note) = (
                    "!312 Keep one connection per attempt",
                    "gitlab:note:acme/web!312:40718",
                );
                let diff = concat!(
                    "@@ -38,6 +38,6 @@ fn send() {\n",
                    " fn send(req: Request) -> Result<Response> {\n",
                    "-    let conn = pool.get()?;\n",
                    "     for attempt in 0..MAX_RETRIES {\n",
                    "+        let conn = pool.connect(timeout)?;\n",
                    "         match try_once(&conn, &req) {\n",
                    "             Ok(resp) => return Ok(resp),\n",
                    "             Err(err) if attempt + 1 < MAX_RETRIES => continue,\n",
                );
                preview.proposals.push(Proposal {
                    id: state.next + 3,
                    stream: checkout,
                    change: Change::Read("change.diff".into()),
                    status: Status::Sent,
                    payload: serde_json::json!({
                        "wire": {
                            "bridge": gitlab,
                            "request": { "kind": "change.diff", "params": { "ref": mr_ref } },
                            "outcome": {
                                "result": {
                                    "head_sha": sha,
                                    "base_sha": "0000000000000000000000000000000000000000",
                                    "files": [{
                                        "path": "src/checkout/retry.rs",
                                        "old_path": null,
                                        "status": "modified",
                                        "diff": diff
                                    }]
                                }
                            }
                        }
                    }),
                    ..Default::default()
                });
                let comment = domain::Event {
                    id: state.next + 2,
                    connection: gitlab,
                    source: Source::GitLab,
                    data: domain::Delivery {
                        key: note.into(),
                        url: format!("{}/web/-/merge_requests/312#note_40718", c.address),
                        title: title.into(),
                        body: "Is it intentional that each retry opens a fresh connection instead of reusing the pooled one?".into(),
                        target: serde_json::json!({
                            "v1": {
                                "id": note,
                                "kind": "change.commented",
                                "subject": mr_ref,
                                "actor": { "name": "Dana Kim", "handle": "dana" },
                                "fields": {
                                    "head_sha": sha,
                                    "path": "src/checkout/retry.rs",
                                    "line": 40
                                }
                            }
                        }),
                        ..Default::default()
                    }.into(),
                    ..Default::default()
                };
                let cause = state.events.iter().find(|e| e.links.contains(&checkout));
                let (kind, reply, body) = if name == "mr-resolve" {
                    let reply = "Resolve Dana Kim’s thread on Keep one connection per attempt";
                    (gitlab_bridge::actions::RESOLVE, reply, "resolve")
                } else {
                    let reply = "Reply to Dana Kim on Keep one connection per attempt";
                    (
                        "change.comment",
                        reply,
                        "Yes, on purpose. Two attempts that share a connection also share its timeout, which is what caused the errors at checkout.",
                    )
                };
                preview.proposals.push(Proposal {
                    id: state.next + 1,
                    stream: checkout,
                    change: Change::Action(kind.into()),
                    reply: Some(domain::Reply {
                        id: note.into(),
                        title: reply.into(),
                    }),
                    target: format!(
                        "{} · {} · {}\n{title}\n{}/web/-/merge_requests/312#note_40718\n{note}\n{sha}",
                        c.name, c.address, c.account, c.address
                    ),
                    payload: serde_json::json!({
                        "binding": { "basis": { (state.next + 2).to_string(): { "head_sha": sha } } }
                    }),
                    body: body.into(),
                    note: "Not linked to this workstream.".into(),
                    events: [Some(&comment), cause].into_iter().flatten().map(|e| e.id).collect(),
                    ..Default::default()
                });
                preview.events.push(comment);
            }
            if name == "mr-comment"
                && let Bridge(gitlab) = connection(Source::GitLab)?
            {
                let c = state
                    .connection(gitlab)
                    .ok_or("Missing preview connection")?;
                let sha = "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e";
                let mr_ref = "gitlab:mr:acme/web!312";
                let title = "!312 Keep one connection per attempt";
                let diff = concat!(
                    "@@ -38,6 +38,6 @@ fn send() {\n",
                    " fn send(req: Request) -> Result<Response> {\n",
                    "-    let deadline = Instant::now() + Duration::from_secs(5);\n",
                    "     for attempt in 0..MAX_RETRIES {\n",
                    "+        let deadline = Instant::now() + Duration::from_secs(5);\n",
                    "         match try_once(&req, deadline) {\n",
                    "             Ok(resp) => return Ok(resp),\n",
                    "             Err(err) if attempt + 1 < MAX_RETRIES => continue,\n",
                );
                // This card loaded the diff itself. The reply preview above uses a past lookup.
                let result = serde_json::from_value(serde_json::json!({
                    "head_sha": sha,
                    "base_sha": "0000000000000000000000000000000000000000",
                    "files": [{
                        "path": "src/checkout/retry.rs",
                        "status": "modified",
                        "diff": diff
                    }]
                }))?;
                preview.review_diffs.push(domain::ReviewDiff {
                    target: domain::ReviewTarget {
                        bridge: gitlab,
                        base: 0,
                        subject: mr_ref.into(),
                        head_sha: Some(sha.into()),
                    },
                    request: "req_01JFAX7Z9Y8X7W6V5U4T3S2R1Q".parse()?,
                    state: domain::DiffState::Ready(std::sync::Arc::new(result)),
                });
                let cause = state.events.iter().find(|e| e.links.contains(&checkout));
                preview.proposals.push(Proposal {
                    id: state.next + 1,
                    stream: checkout,
                    change: Change::Action("change.comment".into()),
                    item: Some(domain::Item {
                        connection: gitlab,
                        id: mr_ref.into(),
                        title: title.into(),
                        url: format!("{}/web/-/merge_requests/312", c.address),
                    }),
                    target: format!(
                        "{} · {} · {}\n{title}\n{}/web/-/merge_requests/312\n{mr_ref}\n{sha}",
                        c.name, c.address, c.account, c.address
                    ),
                    payload: serde_json::json!({
                        "binding": { "basis": { "item": { "head_sha": sha } } }
                    }),
                    body: serde_json::json!({
                        "position": {
                            "path": "src/checkout/retry.rs",
                            "line": 40,
                            "side": "new"
                        },
                        "text": "Good move giving each attempt its own deadline. Should we also cap total wall time across retries so a slow upstream cannot stall checkout for 15 seconds?"
                    })
                    .to_string(),
                    events: cause.into_iter().map(|e| e.id).collect(),
                    ..Default::default()
                });
            }
            if matches!(name, "slack-reply" | "slack-react")
                && let Bridge(slack_id) = connection(Source::Slack)?
            {
                let c = state
                    .connection(slack_id)
                    .ok_or("Missing preview connection")?;
                let now = domain::now();
                let msg = domain::Event {
                    id: state.next + 2,
                    connection: slack_id,
                    source: Source::Slack,
                    received: now - 180,
                    links: vec![checkout],
                    data: domain::Delivery {
                        key: "slack:msg:C01PAY:1700000180.000200".into(),
                        scope: "#payments".into(),
                        at: now - 180,
                        title: "Maya Chen in #payments".into(),
                        body: "Is the fix ready to ship, or should we roll back 3.18?".into(),
                        target: serde_json::json!({
                            "v1": {
                                "id": "slack:msg:C01PAY:1700000180.000200",
                                "kind": "message.thread_reply",
                                "subject": "slack:msg:C01PAY:1700000000.000100",
                                "actor": { "id": "U2", "name": "Maya Chen", "is_me": false, "is_bot": false },
                                "location": { "ref": "slack:channel:C01PAY", "label": "#payments" },
                                "fields": { "reactions": ["eyes:2", "warning:1"] },
                                "context": [
                                    {
                                        "id": "slack:msg:C01PAY:1700000000.000100",
                                        "text": "Seeing timeouts on checkout since the 3.18 deploy. Does anyone know what changed?",
                                        "actor": { "id": "U2", "name": "Maya Chen", "is_me": false, "is_bot": false },
                                        "occurred_at": now - 600
                                    },
                                    {
                                        "id": "slack:msg:C01PAY:1700000090.000150",
                                        "text": "Confirmed in Splunk — p95 jumped from 820 ms to 5.2 s on the retry path.",
                                        "actor": { "id": "U3", "name": "Sam Patel", "is_me": false, "is_bot": false },
                                        "occurred_at": now - 420
                                    }
                                ]
                            }
                        }),
                        ..Default::default()
                    }.into(),
                    ..Default::default()
                };
                let (kind, body) = if name == "slack-react" {
                    ("message.react", "eyes")
                } else {
                    (
                        "message.reply",
                        "Found the cause: both retries share one 5-second timeout. I have a local fix with a passing regression test — ready for review before deploy.",
                    )
                };
                preview.proposals.push(Proposal {
                    id: state.next + 1,
                    stream: checkout,
                    change: Change::Action(kind.into()),
                    events: vec![msg.id],
                    target: format!(
                        "{} · {} · {}\n#payments: Seeing timeouts on checkout since the 3.18 deploy.",
                        c.name, c.address, c.account
                    ),
                    body: body.into(),
                    ..Default::default()
                });
                preview.events.push(msg);
            }
            app.naming = (name == "rename").then(|| Naming {
                stream: checkout,
                text: "Checkout timeouts".into(),
                begun: false,
                sent: false,
            });
            if name == "rename-proposal" || name == "rename-queue" {
                preview.proposals.push(Proposal {
                    id: state.next + 1,
                    stream: checkout,
                    change: Change::Rename(checkout),
                    original: "Checkout timeouts".into(),
                    body: "Checkout retries".into(),
                    note: "The timeouts are fixed. What is left is how often it retries.".into(),
                    ..Default::default()
                });
            }
            if name.starts_with("group") {
                for w in preview.streams.iter_mut() {
                    w.group = match w.name.as_str() {
                        "Checkout timeouts" | "Webhook retries" | "Billing exports" => "Payments",
                        "SDK release 2.4" | "CI cache misses" => "Platform",
                        _ => "",
                    }
                    .into();
                }
            }
            app.folded = match name {
                "groups" | "groups-narrow" => ["Platform".to_owned()].into(),
                _ => Default::default(),
            };
            if name == "group-proposal" {
                let auth = preview.streams.iter().find(|w| w.name == "Auth migration");
                let auth = auth.ok_or("Missing preview workstream Auth migration")?.id;
                preview.proposals.push(Proposal {
                    id: state.next + 1,
                    change: Change::Group(auth),
                    target: "Auth migration".into(),
                    body: "Platform".into(),
                    note: "It moves the SDK and CI onto the new tokens, like the rest of Platform."
                        .into(),
                    ..Default::default()
                });
            }
            if name == "guideline-rename" {
                let text = "Fold failed pipelines into the workstream of their project.";
                preview.proposals.push(Proposal {
                    id: state.next + 1,
                    change: Change::Guideline(guideline),
                    target: "Pipelines → CI noise".into(),
                    payload: serde_json::json!({"scope": GuidelineScope::sorting_hat()}),
                    original: text.into(),
                    body: text.into(),
                    note: "You asked for a shorter name.".into(),
                    ..Default::default()
                });
            }
            if name.starts_with("guideline-scope") {
                let g = preview.guidelines.iter().find(|g| g.id == guideline);
                let g = g.ok_or("Missing preview guideline")?;
                let mut scope = g.scope;
                scope.sorting_hat = false;
                let card = Proposal {
                    id: state.next + 1,
                    stream: checkout,
                    change: Change::Guideline(guideline),
                    target: g.name.clone(),
                    original: g.text.clone(),
                    body: g.text.clone(),
                    note: "It is about writing reports, which the Sorting Hat never does.".into(),
                    payload: serde_json::json!({"scope": scope, "name": g.name}),
                    ..Default::default()
                };
                if name != "guideline-scope" {
                    app.edits.insert(
                        card.id,
                        TextEditState {
                            revision: card.revision,
                            body: card.body.clone(),
                            scope: Some(scope),
                        },
                    );
                }
                preview.proposals.push(card);
            }
            if name == "mcp-calls" {
                mcp_calls(&mut preview, sdk, &mut app);
            }
            if name == "permission" {
                preview.proposals.push(Proposal {
                    id: state.next + 1,
                    stream: checkout,
                    change: Change::Permission(0),
                    target: "Subagent · Bash".into(),
                    body: "{\n  \"command\": \"rm -r build/\u{202e}gol 日本\"\n}".into(),
                    ..Default::default()
                });
            }
            if name == "events-bridge" {
                app.from = preview
                    .connections
                    .iter()
                    .find(|c| c.source == Source::GitLab)
                    .map(|c| c.id);
            }
            if name.starts_with("bulk") {
                let stream = if name == "bulk-unlink" {
                    Some(checkout)
                } else {
                    None
                };
                let newest =
                    events::newest(&preview, |e| stream.is_none_or(|id| e.links.contains(&id)));
                app.selected = newest.iter().skip(1).take(4).map(|e| e.id).collect();
            }
            if name == "edit" {
                app.edits.insert(
                    reply.id,
                    TextEditState {
                        revision: reply.revision,
                        body: reply.body.clone(),
                        scope: None,
                    },
                );
            }
            if name == "discover" {
                preview.readiness = crate::setup::Readiness::Ready;
            }
            if name == "discover-checking" {
                preview.readiness = crate::setup::Readiness::Checking;
            }
            if name == "discover-signed-out" {
                let why = "Claude Code isn’t signed in. Run `claude` in a terminal and sign in.";
                preview.readiness = crate::setup::Readiness::Not(why.into());
            }
            if name == "related-field" {
                app.finding = Some(Default::default());
            }
            app.shape = Default::default();
            app.wizard = Default::default();
            if name.starts_with("related") {
                app.tray_collapsed.insert(0);
            }
            if matches!(name, "review-open" | "review-matches" | "review-refined") {
                app.shape.show(&preview, name == "review-refined");
            }
            let last = match name {
                "relink" | "review-matches" => 18,
                _ if !acts.is_empty() => 20,
                _ => 2,
            };
            let mut labels = vec![];
            for round in 0..=last as usize {
                let mut input = RawInput {
                    screen_rect: Some(rect(0., 0., size[0] as f32, size[1] as f32)),
                    ..Default::default()
                };
                input
                    .viewports
                    .entry(ViewportId::ROOT)
                    .or_default()
                    .native_pixels_per_point = Some(SCALE as f32);
                if name == "linked-events" {
                    input.events.push(Event::PointerMoved(pos2(568., 202.)));
                } else if round == 0 {
                    // The page before may have left something dragged.
                    input.events.push(Event::PointerButton {
                        pos: Pos2::ZERO,
                        button: PointerButton::Primary,
                        pressed: false,
                        modifiers: Modifiers::NONE,
                    });
                    input.events.push(Event::PointerGone);
                }
                if name == "review-matches" && round == 1 {
                    input.events = vec![
                        Event::PointerMoved(pos2(740., 400.)),
                        Event::MouseWheel {
                            unit: MouseWheelUnit::Point,
                            delta: vec2(0., -760.),
                            phase: TouchPhase::Move,
                            source: MouseWheelSource::Unknown,
                            modifiers: Modifiers::NONE,
                        },
                    ];
                }
                if name == "relink" && (round == 1 || round == 2) {
                    let pos = pos2(1040., 333.);
                    input.events = vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed: round == 1,
                            modifiers: Modifiers::NONE,
                        },
                    ];
                }
                if let Some(act) = round.checked_sub(2).and_then(|n| acts.get(n / 4)) {
                    input.events = act.events((round - 2) % 4, &labels);
                }
                let mut out = ctx.run_ui(input, |ui| match &start {
                    Some(phase) => _ = start::page(ui, phase, dark),
                    None => app.show(ui, &preview, &mut |_| {}),
                });
                for (&id, deltas) in &out.textures_delta.set {
                    for delta in deltas {
                        let ImageData::Color(im) = &delta.image;
                        if let Some([x, y]) = delta.pos {
                            let tex: &mut ColorImage = textures
                                .get_mut(&id)
                                .ok_or("Missing texture for preview update")?;
                            for j in 0..im.height() {
                                for i in 0..im.width() {
                                    tex[(x + i, y + j)] = im[(i, j)];
                                }
                            }
                        } else {
                            textures.insert(id, (**im).clone());
                        }
                    }
                }
                out.textures_delta.clear();
                let texts = out.shapes.iter().filter_map(|s| match &s.shape {
                    Shape::Text(t) => {
                        Some((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.))
                    }
                    _ => None,
                });
                labels = texts.collect();
                if round == last {
                    let primitives = ctx.tessellate(out.shapes, out.pixels_per_point);
                    let theme = if dark { "-dark" } else { "" };
                    paint(
                        size,
                        &textures,
                        primitives,
                        &format!("previews/{name}{theme}.png"),
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Calls of a turn to two MCP servers, with one card and one input open.
fn mcp_calls(s: &mut State, stream: Id, app: &mut Live) {
    let id = |s: &mut State| {
        s.next += 1;
        s.next
    };
    let task = id(s);
    s.tasks.push(domain::Task {
        id: task,
        stream,
        role: "Lead".into(),
        status: "Running".into(),
        ..Default::default()
    });
    let mut add = |server: &str, tool: &str, input, ok| {
        let id = id(s);
        s.calls.push(domain::Call {
            id,
            stream,
            task,
            server: server.into(),
            tool: tool.into(),
            input: format!("{input:#}"),
            ok,
            ..Default::default()
        });
        id
    };
    let none = || serde_json::json!({});
    for tool in ["get_team", "list_issues", "get_issue"] {
        add("linear", tool, none(), Some(true));
    }
    add("notes", "search", none(), Some(true));
    let first = add("linear", "list_issues", none(), Some(true));
    let fields = serde_json::json!({"id": "PAY-42", "comments": true});
    let open = add("linear", "get_issue", fields, Some(false));
    add("linear", "list_comments", none(), Some(true));
    add("notes", "add", none(), None);
    app.expanded_cards.insert(first);
    app.call_inputs.insert(open);
}

/// The first draft of the demo with a possible match taken in, and an event of another workstream.
fn matches(demo: &crate::backend::demo::Demo) -> Result<State, Box<dyn std::error::Error>> {
    let mut s = demo.state().clone();
    let stream = s.streams.first().map(|w| w.id);
    let d = s.reviews.last_mut().ok_or("Missing preview review")?;
    let rows = d.drafts.first_mut().map(|d| &mut d.evidence);
    for row in rows.into_iter().flatten().rev().take(3) {
        row.included = true;
        if row.sure {
            row.moves = row.event % 2 == 0;
        }
        row.links = stream.into_iter().collect();
    }
    Ok(s)
}

/// A search that has ended without a draft, with what the Sorting Hat says about that.
fn nothing(mut s: State) -> State {
    if let Some(d) = s.reviews.last_mut() {
        d.stage = crate::discovery::Stage::Ready;
        d.drafts.clear();
        d.talk = vec![crate::discovery::Remark {
            at: domain::now(),
            mine: false,
            text: "I looked in **#payments** and at your merge requests. Do you remember who you talked to, or in which channel?".into(),
        }];
        d.missing = [
            "Slack has nothing from before Dec 9.",
            "Jira has a gap from Dec 12 to Dec 14 in PAY: The server didn't answer.",
            "You declined to look up the discussion of acme/web!298 in GitLab.",
        ]
        .map(Into::into)
        .into();
    }
    s
}

/// The demo at each step of a search, by the picture that shows it.
fn searches() -> Result<Vec<(&'static str, State)>, Box<dyn std::error::Error>> {
    use crate::{backend::demo::Demo, discovery::Change as Edit};
    let now = domain::now();
    let mut found = vec![];
    let mut keep = |name, state: &State| found.push((name, state.clone()));
    let mut demo = Demo::new()?;
    let sources: Vec<_> = demo.state().connections.iter().map(|c| c.id).collect();
    let from = now - 14 * 86_400;
    demo.submit(Command::FindWork {
        sources: sources.clone(),
        from,
    });
    demo.tick(now + 3);
    keep("discovering", demo.state());
    demo.tick(now + 10);
    keep("review", demo.state());
    keep("review-lookup", &first_run::lookup(demo.state().clone())?);
    keep("review-open", demo.state());
    keep("review-open-proposals", demo.state());
    keep("review-matches", &matches(&demo)?);
    let last = |demo: &Demo| {
        let d = demo.state().reviews.last();
        d.map(|d| (d.id, d.revision)).unwrap_or_default()
    };
    let (id, _) = last(&demo);
    let text = "Always call other people’s merge requests “Review !298 for Jon”.";
    demo.submit(Command::AskReview {
        id,
        text: text.into(),
    });
    keep("review-working", demo.state());
    demo.tick(now + 20);
    keep("review-refined", demo.state());
    let d = demo
        .state()
        .reviews
        .last()
        .ok_or("Missing preview review")?;
    let rule = d.rules.first().map(|r| Edit::SelectRule {
        rule: r.id,
        on: true,
    });
    let (id, revision) = last(&demo);
    demo.submit(Command::EditReview {
        id,
        revision,
        changes: rule.into_iter().collect(),
    });
    keep("review-mixed", demo.state());
    let (id, revision) = last(&demo);
    demo.submit(Command::ConfirmReview { id, revision });
    keep("review-saved", demo.state());

    let mut demo = Demo::new()?;
    demo.submit(Command::FindWork {
        sources: sources.into_iter().rev().take(1).collect(),
        from: now - 86_400,
    });
    demo.tick(now + 10);
    keep("review-nothing", &nothing(demo.state().clone()));
    keep("review-left-out", &nothing(demo.state().clone()));

    let mut demo = Demo::new()?;
    let streams = &demo.state().streams;
    let sdk = streams.iter().find(|w| w.name == "SDK release 2.4");
    let sdk = sdk.map(|w| w.id);
    demo.submit(Command::FindRelated {
        stream: sdk,
        text: "PAY-448 double charges".into(),
    });
    demo.tick(now + 2);
    keep("related-searching", demo.state());
    keep("related-lookup", &first_run::lookup(demo.state().clone())?);
    let mut empty = demo.state().clone();
    empty.tasks.retain(|t| t.review.is_none());
    keep("related-nothing", &nothing(empty));
    demo.tick(now + 10);
    keep("related-events", demo.state());

    let mut demo = Demo::new()?;
    demo.submit(Command::FindRelated {
        stream: None,
        text: "Customers were charged twice, I talked about it with Maya".into(),
    });
    demo.tick(now + 10);
    keep("related-card", demo.state());
    let (id, revision) = last(&demo);
    demo.submit(Command::ConfirmReview { id, revision });
    keep("related-done", demo.state());
    Ok(found)
}

/// What a Lead asks in one turn, before it goes on writing: each question with its choices.
fn asked(s: &mut State, stream: Id, questions: &[(&str, &[(&str, &str)])]) {
    let mut add = |author: &str, text: String, ask| {
        s.next += 1;
        s.messages.push(domain::Message {
            id: s.next,
            stream,
            at: domain::now(),
            author: author.into(),
            text,
            events: vec![],
            proposal: None,
            ask,
        });
    };
    add(
        "Lead",
        "Meanwhile I’m reading the pipeline logs.".into(),
        None,
    );
    for (text, choices) in questions {
        let choices = choices.iter().map(|(title, detail)| Choice {
            title: (*title).into(),
            detail: Some((*detail).into()),
        });
        let choices: Vec<_> = choices.collect();
        let text = (*text).to_owned() + &domain::choice_list(&choices);
        let state = domain::Asked::Open;
        add("Question", text, Some(domain::Ask { choices, state }));
    }
}

fn offline(c: &mut Connection) {
    c.wire = Some(Box::default());
}

/// Questions, a comment that didn't go through and two bridges with a problem.
fn needs_you(s: &mut State, stream: Id, reply: Id) {
    let mut ask = |stream, text: &str, state| {
        s.next += 1;
        s.messages.push(domain::Message {
            id: s.next,
            stream,
            at: domain::now(),
            author: "Question".into(),
            text: text.into(),
            events: vec![],
            proposal: None,
            ask: Some(domain::Ask {
                state,
                ..Default::default()
            }),
        });
    };
    ask(
        stream,
        "Should I reply in the thread now or wait for the fix to land?",
        domain::Asked::Open,
    );
    let question = "Which release branch should I compare against?";
    let said = domain::subagent_question("Trace review", question);
    ask(stream, &said, Default::default());
    s.tasks.push(domain::Task {
        id: s.next,
        stream,
        role: "Subagent".into(),
        label: "Trace review".into(),
        at: domain::now(),
        status: "Completed".into(),
        question: Some(question.into()),
        session: Some(domain::LeadSession {
            id: uuid::Uuid::nil(),
            through: 0,
        }),
        ..Default::default()
    });
    for p in s.proposals.iter_mut().filter(|p| p.id == reply) {
        p.status = Status::Failed;
        p.undelivered = true;
        p.note = "Bridge failed or refused this action".into();
    }
    for c in &mut s.connections {
        match c.source {
            Source::GitLab => offline(c),
            Source::Jira => (c.enabled, c.status) = (false, "Reconnect".into()),
            _ => continue,
        }
        s.troubled.insert(c.id);
    }
}

/// A merge request and its discussion as the GitLab bridge reports them. Returns the last remark.
fn discussion(s: &mut State, stream: Id) -> Id {
    use serde_json::json;
    let at = domain::now();
    let mut add = |title: &str, item: &str, who: &str, body: &str| {
        s.next += 1;
        let v1 = json!({"subject":"gitlab:mr:pay/api!118","subject_title":item,
            "actor":{"name":who},"location":{"label":"pay/api"},
            "fields":if body.starts_with("nit") {json!({"path":"src/client.rs","line":118})} else {json!({})}});
        s.events.push(domain::Event {
            id: s.next,
            source: Source::GitLab,
            links: vec![stream],
            received: at,
            data: domain::Delivery {
                title: title.into(),
                body: body.into(),
                at,
                url: "https://gitlab.example.com/pay/api/-/merge_requests/118".into(),
                target: json!({"v1":v1}),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });
        s.next
    };
    let item = "!118 Retry budget for the payment client";
    add("Merged", "!121 Remove the old retry flag", "Sam Patel", "");
    add(
        "Pipeline failed: lint, test_proration",
        "Pipeline #77 of !118 Retry budget for the payment client",
        "",
        "",
    );
    let mut last = 0;
    for (who, text) in [
        ("Dana Kim", "Can you look at this before the release?"),
        (
            "Priya Nair",
            "Sure. Why does one budget cover all attempts, and what happens to a request that has used it up?",
        ),
        (
            "Dana Kim",
            "It fails at once and says so. Before this, five retries could take 25 seconds.",
        ),
        ("Priya Nair", "Makes sense."),
        ("Dana Kim", "Added a test for a slow first attempt."),
        ("Sam Patel", "Works on staging."),
        ("Priya Nair", "nit: call it `budget`"),
    ] {
        last = add(item, item, who, text);
    }
    last
}

fn paint(
    [width, height]: [usize; 2],
    textures: &HashMap<TextureId, ColorImage>,
    shapes: Vec<epaint::ClippedPrimitive>,
    file: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let w = width * SCALE;
    let h = height * SCALE;
    let mut canvas = vec![0_u8; w * h * 3];
    for shape in shapes {
        let epaint::Primitive::Mesh(m) = shape.primitive else {
            continue;
        };
        let tex = textures
            .get(&m.texture_id)
            .ok_or("Missing preview texture")?;
        let clip = shape
            .clip_rect
            .intersect(rect(0., 0., width as f32, height as f32));
        for tri in m.indices.as_chunks::<3>().0 {
            let [a, b, c] = [0, 1, 2].map(|j| m.vertices[tri[j] as usize]);
            let u = b.pos - a.pos;
            let v = c.pos - a.pos;
            let cross = |a: Vec2, b: Vec2| a.x * b.y - b.x * a.y;
            let d = cross(u, v);
            if d.abs() < 0.00001 {
                continue;
            }
            let r = Rect::from_two_pos(a.pos, b.pos)
                .union(Rect::from_two_pos(a.pos, c.pos))
                .intersect(clip);
            let scale = SCALE as f32;
            let colors = [a, b, c].map(|v| v.color.to_array());
            for y in (r.top() * scale) as usize..(r.bottom() * scale).ceil() as usize {
                for x in (r.left() * scale) as usize..(r.right() * scale).ceil() as usize {
                    let pt = pos2((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale) - a.pos;
                    let s = cross(pt, v) / d;
                    let t = cross(u, pt) / d;
                    let l = 1. - s - t;
                    if l < -0.00001 || s < -0.00001 || t < -0.00001 {
                        continue;
                    }
                    let uv = a.uv + (b.uv - a.uv) * s + (c.uv - a.uv) * t;
                    let pixel = tex[(
                        ((uv.x * tex.width() as f32) as usize).min(tex.width() - 1),
                        ((uv.y * tex.height() as f32) as usize).min(tex.height() - 1),
                    )]
                        .to_array();
                    let channel = |i: usize| {
                        (l * colors[0][i] as f32
                            + s * colors[1][i] as f32
                            + t * colors[2][i] as f32)
                            * pixel[i] as f32
                            / 255.
                    };
                    let opacity = channel(3) / 255.;
                    let offset = 3 * (y * w + x);
                    for i in 0..3 {
                        canvas[offset + i] =
                            (channel(i) + (1. - opacity) * canvas[offset + i] as f32).round() as u8;
                    }
                }
            }
        }
    }
    let mut encoder = png::Encoder::new(BufWriter::new(File::create(file)?), w as u32, h as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&canvas)?;
    writer.finish()?;
    Ok(())
}
