// Headless rendering of the same egui frames as the native app.
use super::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::BufWriter;
const WIDTH: usize = 1220;
const HEIGHT: usize = 850;
const SCALE: usize = 2;

pub fn generate() -> Result<(), Box<dyn std::error::Error>> {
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
    for dark in [false, true] {
        state.settings.dark = dark;
        let ctx = Context::default();
        setup(&ctx);
        let mut app = Live::new(&ctx);
        app.sync(&state);
        let mut textures = HashMap::new();
        for (name, screen) in [
            ("workstream", Chat(checkout)),
            ("workstream-settings", Workspace(checkout)),
            ("sorting-hat", Chat(0)),
            ("failed-turn", Chat(checkout)),
            ("sdk-release", Chat(sdk)),
            ("proposals", Queue),
            ("linked-events", Events(Some(checkout))),
            ("reference", Attach(checkout)),
            ("answer", Chat(sdk)),
            ("answer-events", Events(Some(sdk))),
            ("agents", Agents(checkout)),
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
            ("mcp-tools", Tools),
            ("models-sessions", Models),
            ("bridge-coverage", connection(Source::GitLab)?),
            ("bridge-settings", connection(Source::Slack)?),
            ("bridge-projects", connection(Source::GitLab)?),
            ("bridge-actions", connection(Source::GitLab)?),
            ("bridge-requests", connection(Source::Splunk)?),
            ("new", New),
            ("guideline-proposal", review(Change::Guideline(0))?),
            ("push", review(Change::Push)?),
            ("suggestion", review(Change::Create)?),
            ("guideline-update", review(Change::Guideline(guideline))?),
            ("reply-unlinked", Review(state.next + 1)),
            ("mr-comment", Review(state.next + 1)),
            ("slack-reply", Review(state.next + 1)),
            ("slack-react", Review(state.next + 1)),
            ("permission", Review(state.next + 1)),
            ("waiting", Queue),
            ("waiting-narrow", Queue),
            ("undelivered", Review(reply.id)),
            ("edit", Chat(checkout)),
            ("sidebar-wide", Chat(checkout)),
            ("sidebar-min", Chat(checkout)),
            ("start-error", Home),
        ] {
            app.go(screen);
            let start = (name == "start-error").then(|| {
                let why = "This workspace is already open. Close the other window first.";
                Phase::Failed(why.into())
            });
            let mut preview = state.clone();
            app.small = name == "waiting-narrow";
            app.side = match name {
                "sidebar-wide" => SIDE_MAX,
                "sidebar-min" => SIDE_MIN,
                _ => SIDE,
            };
            if name.starts_with("waiting") || name == "undelivered" {
                needs_you(&mut preview, checkout, reply.id);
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
            if name.starts_with("answer") {
                app.expanded = Some(discussion(&mut preview, sdk));
            }
            if name == "bridge-list" || screen == Bridge(0) {
                preview.demo = false;
                preview.connections.clear();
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
            if let Guideline(id) = screen
                && let Some(g) = state.guidelines.iter().find(|g| g.id == id)
            {
                app.rule_name = g.name.clone();
                app.rule_scope = g.scope;
                app.rule = TextEditState {
                    revision: g.revision,
                    body: g.text.clone(),
                };
            }
            if screen == Bridge(0) {
                app.bridge = match name {
                    "bridge-gitlab" => BridgeEdit::create(Source::GitLab),
                    "bridge-slack" => BridgeEdit::create(Source::Slack),
                    "bridge-jira" => BridgeEdit::create(Source::Jira),
                    "bridge-sentry" => BridgeEdit::create(Source::Sentry),
                    "bridge-splunk" => BridgeEdit::create(Source::Splunk),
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
            if name == "reply-unlinked"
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
                    },
                    ..Default::default()
                };
                let cause = state.events.iter().find(|e| e.links.contains(&checkout));
                preview.proposals.push(Proposal {
                    id: state.next + 1,
                    stream: checkout,
                    change: Change::Action("change.comment".into()),
                    reply: Some(domain::Reply {
                        id: note.into(),
                        title: "Reply to Dana Kim on Keep one connection per attempt".into(),
                    }),
                    target: format!(
                        "{} · {} · {}\n{title}\n{}/web/-/merge_requests/312#note_40718\n{note}\n{sha}",
                        c.name, c.address, c.account, c.address
                    ),
                    payload: serde_json::json!({
                        "binding": { "basis": { (state.next + 2).to_string(): { "head_sha": sha } } }
                    }),
                    body: "Yes, on purpose. Two attempts that share a connection also share its timeout, which is what caused the errors at checkout.".into(),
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
                let cause = state.events.iter().find(|e| e.links.contains(&checkout));
                preview.proposals.push(Proposal {
                    id: state.next + 1,
                    stream: checkout,
                    change: Change::Action("change.comment".into()),
                    item: Some(domain::Item {
                        connection: gitlab,
                        id: mr_ref.into(),
                        title: title.into(),
                        url: format!("{}/acme/web/-/merge_requests/312", c.address),
                    }),
                    target: format!(
                        "{} · {} · {}\n{title}\n{}/acme/web/-/merge_requests/312\n{mr_ref}\n{sha}",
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
                    },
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
                    },
                );
            }
            let last = if name == "relink" { 18 } else { 2 };
            for round in 0..=last {
                let mut input = RawInput {
                    screen_rect: Some(rect(0., 0., WIDTH as f32, HEIGHT as f32)),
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
                    input.events.push(Event::PointerGone);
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
                if round == last {
                    let primitives = ctx.tessellate(out.shapes, out.pixels_per_point);
                    let theme = if dark { "-dark" } else { "" };
                    paint(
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

fn offline(c: &mut Connection) {
    c.wire = Some(Box::default());
}

/// Questions, a comment that didn't go through and two bridges with a problem.
fn needs_you(s: &mut State, stream: Id, reply: Id) {
    let mut ask = |stream, text: &str| {
        s.next += 1;
        s.messages.push(domain::Message {
            id: s.next,
            stream,
            at: domain::now(),
            author: "Question".into(),
            text: text.into(),
            events: vec![],
            proposal: None,
        });
    };
    ask(
        stream,
        "Should I reply in the thread now or wait for the fix to land?",
    );
    let question = "Which release branch should I compare against?";
    ask(stream, &domain::subagent_question("Trace review", question));
    s.tasks.push(domain::Task {
        id: s.next,
        stream,
        role: "Subagent".into(),
        label: "Trace review".into(),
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

/// A merge request as the GitLab bridge reports it, and the answer to a lookup of its
/// discussion. Returns the remark that this was about.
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
            },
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
    let mut ids = vec![];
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
        ids.push(add(item, item, who, text));
    }
    let id = ids.last().copied().unwrap_or_default();
    let events: Vec<_> = ids.iter().filter_map(|id| s.event(*id)).collect();
    let rows = crate::event::views(&events, 4096, 65536, true);
    s.next += 1;
    let answer = domain::Message {
        id: s.next,
        stream,
        at,
        author: "Bridge".into(),
        text: json!({"events":rows}).to_string(),
        events: vec![id],
        proposal: None,
    };
    s.messages.push(answer);
    id
}

fn paint(
    textures: &HashMap<TextureId, ColorImage>,
    shapes: Vec<epaint::ClippedPrimitive>,
    file: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let w = WIDTH * SCALE;
    let h = HEIGHT * SCALE;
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
            .intersect(rect(0., 0., WIDTH as f32, HEIGHT as f32));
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
