use super::*;
use domain::{Delivery, Message, Workspace};

mod approvals;
mod away;
mod calls;
mod characters;
mod composer;
mod costs;
mod discover;
mod events;
pub(crate) mod failures;
mod first_run;
mod groups;
mod imports;
mod links;
mod markdown;
mod names;
mod notes;
pub(crate) mod notices;
mod questions;
mod resize;
mod selection;
mod shape;
mod sidebar;
mod start;
mod targets;
mod turns;
mod unread;
pub(crate) mod window;

struct Harness {
    ctx: Context,
    live: Live,
    state: State,
    commands: Vec<Command>,
    opened_urls: Vec<String>,
    size: Vec2,
    /// The keys held down in each frame.
    modifiers: Modifiers,
}

impl Harness {
    fn new(state: State) -> Self {
        let ctx = Context::default();
        setup(&ctx);
        let live = Live::new(&ctx);
        let mut h = Self {
            ctx,
            live,
            state,
            commands: Vec::new(),
            opened_urls: Vec::new(),
            size: vec2(1220., 850.),
            modifiers: Modifiers::NONE,
        };
        h.frame(vec![]);
        h
    }

    fn frame(&mut self, mut events: Vec<Event>) -> Vec<(String, Pos2)> {
        events.insert(0, Event::ModifiersChanged(self.modifiers));
        let input = RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            ..Default::default()
        };
        let mut output = self.ctx.run_ui(input, |ui| {
            self.live
                .show(ui, &self.state, &mut |command| self.commands.push(command))
        });
        output.textures_delta.clear();
        for cmd in output.platform_output.commands {
            if let OutputCommand::OpenUrl(open) = cmd {
                self.opened_urls.push(open.url);
            }
        }
        output
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                Shape::Text(t) => Some((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.)),
                _ => None,
            })
            .collect()
    }

    fn label(&mut self, name: &str) {
        let labels = self.frame(vec![]);
        let (_, pos) = labels
            .iter()
            .find(|(s, _)| s == name)
            .unwrap_or_else(|| panic!("missing {name} in {labels:?}"));
        assert!(
            pos.x < self.size.x && pos.y < self.size.y,
            "{name} off screen at {pos}"
        );
        self.click(*pos);
    }

    fn click(&mut self, pos: Pos2) {
        for pressed in [true, false] {
            self.frame(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: self.modifiers,
                },
            ]);
        }
        self.frame(vec![]);
    }

    /// Turn the wheel at a point and wait until nothing moves. More than zero goes back up.
    fn wheel(&mut self, at: Pos2, by: f32) {
        let wheel = Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0., by),
            phase: TouchPhase::Move,
            source: MouseWheelSource::Wheel,
            modifiers: Modifiers::NONE,
        };
        self.frame(vec![Event::PointerMoved(at), wheel]);
        for _ in 0..30 {
            self.frame(vec![]);
        }
    }

    /// Press at one point, move to the other in a few steps and let go.
    fn drag(&mut self, from: Pos2, to: Pos2) {
        self.hold(from, to);
        self.release(to);
    }

    /// Press at one point and move to the other in a few steps.
    fn hold(&mut self, from: Pos2, to: Pos2) {
        self.frame(vec![Event::PointerMoved(from), button(from, true)]);
        for i in 1..=4 {
            let at = from + (to - from) * (i as f32 / 4.);
            self.frame(vec![Event::PointerMoved(at)]);
        }
    }

    fn release(&mut self, at: Pos2) {
        self.frame(vec![Event::PointerMoved(at), button(at, false)]);
        self.frame(vec![]);
    }
}

fn button(pos: Pos2, pressed: bool) -> Event {
    Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    }
}

fn key(key: Key) -> Event {
    Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }
}

fn state() -> State {
    State {
        next: 7,
        streams: vec![Workspace {
            id: 5,
            name: "Investigate".into(),
            ..Default::default()
        }]
        .into(),
        ..Default::default()
    }
}

#[test]
fn first_run_create_waits_for_confirmation_and_preserves_errors() {
    let mut h = Harness::new(State::default());
    h.label("Create workstream");
    assert_eq!(h.live.screen, New);
    h.live.name = "Investigate".into();
    h.live.first = "What happened?".into();
    h.label("Create workstream");
    assert!(
        matches!(h.commands.last(),Some(Command::Create{name,first,..}) if name=="Investigate" && first=="What happened?")
    );
    assert_eq!(h.live.screen, New);
    h.state.notice = "Disk full".into();
    h.frame(vec![]);
    assert_eq!(h.live.name, "Investigate");
    assert_eq!(h.live.first, "What happened?");
    h.state.notice.clear();
    h.frame(vec![]);
    h.label("Create workstream");
    h.state = state();
    h.frame(vec![]);
    assert_eq!(h.live.screen, Chat(5));
    assert!(h.live.first.is_empty());
}

fn say(s: &mut State, author: &str, text: &str) {
    let id = s.messages.last().map_or(20, |m| m.id + 1);
    s.messages.push(Message {
        id,
        stream: 5,
        author: author.into(),
        text: text.into(),
        ..Default::default()
    });
}

#[test]
fn a_chat_leaves_out_what_agents_keep_for_themselves() {
    let mut s = state();
    let shown = ["You", "Lead", "Question", "Subagent", "System"];
    for author in shown {
        say(&mut s, author, &format!("Said by {author}"));
    }
    // More than a chat shows at once. They don't push the others behind "Show earlier activity".
    for _ in 0..50 {
        for author in ["Bridge", "Note", "Pin"] {
            say(&mut s, author, &format!("Kept by {author}"));
        }
    }
    let mut h = Harness::new(s);
    h.live.go(Chat(5));
    h.frame(vec![]);
    let drawn = h.frame(vec![]);
    let has = |text: &str| drawn.iter().any(|(t, _)| t == text);
    for author in shown {
        assert!(has(&format!("Said by {author}")), "{author}: {drawn:?}");
    }
    for author in ["Bridge", "Note", "Pin"] {
        assert!(
            !has(author) && !has(&format!("Kept by {author}")),
            "{author}"
        );
    }
    assert!(!has("Show earlier activity"));
}

#[test]
fn a_chat_follows_new_messages() {
    let mut h = Harness::new(state());
    h.live.go(Chat(5));
    for n in 0..60 {
        let text = format!("Reply {n}");
        say(&mut h.state, "Lead", &text);
        for _ in 0..3 {
            h.frame(vec![]);
        }
        let drawn = h.frame(vec![]);
        let (_, at) = drawn.iter().find(|(t, _)| *t == text).expect(&text);
        // The message field covers the last 140 of the window.
        assert!((0. ..h.size.y - 140.).contains(&at.y), "{text} is at {at}");
    }
}

#[test]
fn shared_proposal_edit_and_queue_keep_revision_and_result() {
    let mut s = state();
    s.messages.push(Message {
        id: 7,
        proposal: Some(6),
        stream: 5,
        ..Default::default()
    });
    s.proposals.push(Proposal {
        id: 6,
        stream: 5,
        revision: 3,
        change: Change::Action("change.comment".into()),
        body: "First".into(),
        target: "project !1".into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.label("Edit");
    h.live.edits.get_mut(&6).unwrap().body = "Revised".into();
    h.label("Save draft");
    assert!(
        matches!(h.commands.last(),Some(Command::Edit{id:6,revision:3,body})if body=="Revised")
    );
    h.state.proposals[0].body = "Revised".into();
    h.state.proposals[0].revision = 4;
    h.label("Proposals");
    h.label("Comment on a merge request");
    h.label("Approve");
    assert!(matches!(
        h.commands.last(),
        Some(Command::Decide {
            id: 6,
            revision: 4,
            approve: true
        })
    ));
    h.state.proposals[0].status = Status::Unknown;
    h.state.proposals[0].revision += 1;
    h.label("Open workstream");
    h.label("Verified sent");
    assert!(matches!(
        h.commands.last(),
        Some(Command::Decide {
            id: 6,
            revision: 5,
            approve: true
        })
    ));
}

#[test]
fn event_reference_writes_draft_then_sends_to_correct_stream() {
    let mut s = state();
    s.events.push(domain::Event {
        id: 2,
        links: vec![5],
        data: Delivery {
            title: "Reference".into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    });
    s.drafts.insert(5, "Investigate this".into());
    let mut h = Harness::new(s);
    h.click(pos2(388., 789.));
    assert_eq!(h.live.screen, Attach(5));
    h.label("Reference");
    assert!(
        matches!(h.commands.last(),Some(Command::Draft(5,body,ids))if body=="Investigate this"&&ids==&[2])
    );
    h.label("Done");
    h.click(pos2(1087., 789.));
    assert!(
        matches!(h.commands.last(),Some(Command::Send{stream:5,text,events})if text=="Investigate this"&&events==&[2])
    );
    h.frame(vec![]);
    assert_eq!(h.live.composers[&5].text, "Investigate this");
    h.state.messages.push(Message {
        id: 8,
        author: "You".into(),
        stream: 5,
        ..Default::default()
    });
    h.frame(vec![]);
    assert!(h.live.composers[&5].text.is_empty());
}

#[test]
fn bridge_setup_masks_and_clears_the_token() {
    let mut h = Harness::new(State::default());
    h.label("Connect bridge");
    h.label("GitLab");
    h.live.bridge.secret.push_str("test-token");
    let labels = h.frame(vec![]);
    assert!(!labels.iter().any(|(s, _)| s.contains("test-token")));
    h.label("Connect and scan");
    assert!(
        matches!(h.commands.last(),Some(Command::ConnectBuiltin{source:Source::GitLab,settings,..})if settings.secrets.values().next().unwrap().as_ref().unwrap().expose()=="test-token" && !format!("{settings:?}").contains("test-token"))
    );
    h.state.notice = "Simulated error".into();
    h.frame(vec![]);
    h.label("Bridges");
    assert!(h.live.bridge.secret.is_empty());
    assert!(h.commands.len() == 1);
}

#[test]
fn agents_need_no_setup_and_sort_now_runs_directly() {
    let mut h = Harness::new(State::default());
    for screen in [Home, New, Tools, Models, Chat(0)] {
        h.live.go(screen);
        let labels = h.frame(vec![]);
        for (text, _) in labels {
            assert!(!matches!(
                text.as_str(),
                "Set up Claude Code"
                    | "Claude Code"
                    | "Automatic analysis and replies"
                    | "Claude is off"
            ));
            assert!(!text.contains("Claude Code is off"));
        }
    }
    h.state.events.push(domain::Event {
        pending: true,
        ..Default::default()
    });
    h.label("Sort now");
    assert!(matches!(h.commands.last(), Some(Command::Sort)));
}

#[test]
fn models_and_parallel_sessions_have_their_own_page_without_spending_controls() {
    let mut h = Harness::new(state());
    h.label("Settings");
    h.label("MCP & Tools");
    h.size.y = 1800.;
    let tools = h.frame(vec![]);
    h.label("Models & Sessions");
    assert_eq!(h.live.screen, Models);
    let models = h.frame(vec![]);
    for name in ["Models", "Parallel sessions"] {
        assert!(models.iter().any(|(text, _)| text == name));
        assert!(!tools.iter().any(|(text, _)| text == name));
    }
    for name in ["Built-in tools", "MCP servers", "Refresh"] {
        assert!(tools.iter().any(|(text, _)| text == name));
        assert!(!models.iter().any(|(text, _)| text == name));
    }
    for (text, _) in tools.iter().chain(&models) {
        assert!(!matches!(
            text.as_str(),
            "Spending limits" | "Budget per turn" | "All agents per day"
        ));
        assert!(!text.contains("reserved or unconfirmed"));
    }
    h.label("Back to workspace");
    assert_eq!(h.live.screen, Chat(5));
}

#[test]
fn fable_can_be_selected_independently_for_each_role() {
    for (row, role) in ["Sort", "Lead", "Subagent"].into_iter().enumerate() {
        let mut h = Harness::new(state());
        h.size = vec2(960., 650.);
        h.label("Settings");
        h.label("Models & Sessions");
        let pos = h
            .frame(vec![])
            .into_iter()
            .filter_map(|(name, pos)| (name == "Fable").then_some(pos))
            .nth(row)
            .unwrap();
        h.click(pos);
        h.label("Save changes");
        assert!(matches!(h.commands.pop(), Some(Command::ConfigureModels(s))
            if s.models.len() == 1 && s.models[role] == "fable"));
    }
}

#[test]
fn settings_saves_are_independent_before_either_is_confirmed() {
    let mut demo = crate::backend::demo::Demo::new().unwrap();
    let mut h = Harness::new(demo.state().clone());
    h.label("Settings");
    h.label("MCP & Tools");
    h.label("Ask");
    h.label("Models & Sessions");
    h.label("Haiku");
    h.label("5");
    h.label("0");
    h.label("Save changes");
    h.label("MCP & Tools");
    h.label("Save changes");
    assert_eq!(h.commands.len(), 2);

    demo.submit(h.commands.remove(0));
    h.state = demo.state().clone();
    h.frame(vec![]);
    let s = &h.state.settings;
    assert_eq!(s.models["Sort"], "haiku");
    assert_eq!((s.concurrency, s.children), (5, 0));
    assert_eq!(s.tools["Read"], Policy::Always);
    assert!(h.live.models.is_none() && h.live.tools.is_some());

    demo.submit(h.commands.pop().unwrap());
    h.state = demo.state().clone();
    h.frame(vec![]);
    let s = &h.state.settings;
    assert_eq!(s.tools["Read"], Policy::Ask);
    assert_eq!(s.models["Sort"], "haiku");
    assert_eq!((s.concurrency, s.children), (5, 0));
    assert!(h.live.models.is_none() && h.live.tools.is_none());
}

#[test]
fn discard_and_save_shortcut_only_affect_the_active_settings_page() {
    let mut h = Harness::new(state());
    h.label("Settings");
    h.label("Models & Sessions");
    h.label("Haiku");
    h.label("Sonnet");
    h.label("Save changes");
    assert!(h.commands.is_empty());
    h.label("0");
    h.label("MCP & Tools");
    h.label("Ask");
    h.label("Discard");
    assert!(h.live.tools.is_none() && h.live.models.is_some());
    h.label("Ask");
    h.label("Models & Sessions");
    h.label("Discard");
    assert!(h.live.models.is_none() && h.live.tools.is_some());
    h.label("Save changes");
    assert!(h.commands.is_empty());
    h.label("5");
    h.frame(vec![Event::Key {
        key: Key::S,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    }]);
    assert!(
        matches!(h.commands.as_slice(), [Command::ConfigureModels(s)]
        if s.concurrency == 5 && s.children == h.state.settings.children)
    );
    assert_eq!(h.live.tools.as_ref().unwrap()["Read"], Policy::Ask);
}

#[test]
fn built_in_tools_offer_only_off_ask_and_allow_before_mcp_servers() {
    let mut h = Harness::new(state());
    h.label("Settings");
    h.label("MCP & Tools");
    let labels = h.frame(vec![]);
    let y = |name: &str| labels.iter().find(|(s, _)| s == name).unwrap().1.y;
    let section = y("Built-in tools")..y("MCP servers");
    let header = labels
        .iter()
        .position(|(s, _)| s == "Built-in tools")
        .unwrap();
    assert_eq!(labels[header + 1].0, "Read, Grep, Glob");
    for name in [
        "Read, Grep, Glob",
        "Edit",
        "Write",
        "Bash",
        "WebSearch",
        "WebFetch",
    ] {
        let row = y(name);
        assert!(section.contains(&row), "{name} outside Built-in tools");
        let choices: Vec<_> = labels
            .iter()
            .filter(|(text, pos)| text != name && (pos.y - row).abs() < 2.)
            .map(|(text, _)| text.as_str())
            .collect();
        assert_eq!(choices, ["Off", "Ask", "Allow"], "{name}");
    }
}

#[test]
fn workstream_uses_off_for_missing_edit_write_and_bash_permissions() {
    let mut s = state();
    s.settings.tools.insert("WebFetch".into(), Policy::Ask);
    s.settings.tools.insert("WebSearch".into(), Policy::Always);
    let mut h = Harness::new(s);
    h.live.go(Workspace(5));
    let labels = h.frame(vec![]);
    let defaults: Vec<_> = labels
        .iter()
        .filter_map(|(label, _)| label.strip_prefix("Default · "))
        .collect();
    // Rows are ordered by tool name.
    assert_eq!(defaults, ["Off", "Off", "Allow", "Ask", "Allow", "Off"]);
}

#[test]
fn tool_changes_survive_metadata_refresh() {
    let mut h = Harness::new(state());
    h.label("Settings");
    h.label("MCP & Tools");
    h.label("Ask");
    h.label("Refresh");
    assert!(matches!(h.commands.last(), Some(Command::Discover)));
    h.state
        .settings
        .tools
        .insert("mcp:sample".into(), Policy::Never);
    h.label("Save changes");
    assert!(
        matches!(h.commands.last(),Some(Command::ConfigureTools(tools)) if tools.get("Read")==Some(&Policy::Ask) && tools.get("mcp:sample")==Some(&Policy::Never))
    );
}

#[test]
fn empty_and_missing_records_render_in_both_themes_at_minimum_size() {
    let mut h = Harness::new(State::default());
    h.size = vec2(960., 650.);
    for dark in [false, true] {
        h.state.settings.dark = dark;
        for screen in [
            Home,
            Archive,
            New,
            Chat(0),
            Chat(5),
            Agents(5),
            Attach(0),
            Attach(3),
            Wake(4, 5),
            Events(None),
            Events(Some(2)),
            Queue,
            Review(5),
            Workspace(2),
            Bridges,
            Bridge(3),
            Tools,
            Models,
            Guidelines,
            Guideline(0),
        ] {
            h.live.go(screen);
            let labels = h.frame(vec![]);
            for (text, pos) in labels {
                assert!(
                    pos.is_finite() && pos.x <= 960.,
                    "{screen:?} drew {text} at {pos:?}"
                );
            }
        }
    }
    assert!(h.commands.is_empty());
}

#[test]
fn sorting_preview_and_new_batch_follow_confirmed_state() {
    let mut h = Harness::new(state());
    h.state.events.push(domain::Event {
        id: 2,
        pending: true,
        data: Delivery {
            title: "Pending issue".into(),
            ..Default::default()
        }
        .into(),
        ..Default::default()
    });
    h.label("The Sorting Hat");
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(s, _)| s.contains("Pending issue")));
    h.label("Open Events");
    assert_eq!(h.live.screen, Events(None));
    h.state.events[0].pending = false;
    h.state.batches.push(domain::Batch {
        id: 8,
        decisions: vec![domain::Routing {
            event: 2,
            links: vec![5],
            reason: "Same thread".into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    h.label("The Sorting Hat");
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(s, _)| s.contains("Pending issue")));
    assert!(!labels.iter().any(|(s, _)| s == "Same thread"));
    h.label("#2   Pending issue");
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(s, _)| s == "Same thread"));
    h.label("1 linked   ·   0 proposed   ·   0 skipped");
    let labels = h.frame(vec![]);
    assert!(!labels.iter().any(|(s, _)| s == "Same thread"));
}

#[test]
fn sorted_events_are_slim_rows_that_lead_where_they_went() {
    let mut s = state();
    let mut b = domain::Batch {
        id: 8,
        ..Default::default()
    };
    for id in 2..5 {
        s.events.push(domain::Event {
            id,
            data: Delivery {
                title: format!("Sorted {id}"),
                body: format!("Body {id}"),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });
        b.decisions.push(domain::Routing {
            event: id,
            links: if id == 4 { vec![] } else { vec![5] },
            reason: format!("Reason {id}"),
            ..Default::default()
        });
    }
    s.batches.push(b);
    let mut h = Harness::new(s);
    h.label("The Sorting Hat");
    let labels = h.frame(vec![]);
    let at = |labels: &[(String, Pos2)], name: &str| {
        labels
            .iter()
            .find(|(s, _)| s == name)
            .map(|(_, p)| *p)
            .unwrap_or_else(|| panic!("missing {name} in {labels:?}"))
    };
    let rows: Vec<Pos2> = (2..5)
        .map(|id| at(&labels, &format!("#{id}   Sorted {id}")))
        .collect();
    // One line each, with nothing between them until a row is opened.
    assert!(
        rows.windows(2).all(|w| (w[1].y - w[0].y - 34.).abs() < 0.5),
        "{rows:?}"
    );
    assert!(
        !labels
            .iter()
            .any(|(s, _)| s.starts_with("Reason") || s.contains("Body"))
    );
    assert!(labels.iter().any(|(s, _)| s == "Skipped"));
    let to = labels
        .iter()
        .filter(|(_, p)| (p.y - rows[0].y).abs() < 0.5)
        .find(|(s, _)| s != "#2   Sorted 2")
        .map(|(_, p)| *p)
        .unwrap_or_else(|| panic!("no destination beside the row in {labels:?}"));
    h.click(to);
    assert_eq!(h.live.screen, Chat(5));
}

#[test]
fn delegated_results_display_once_in_the_expanded_task() {
    let mut s = state();
    s.tasks.push(domain::Task {
        id: 6,
        stream: 5,
        role: "Subagent".into(),
        label: "Trace spike".into(),
        status: "Completed".into(),
        result: "Found it".into(),
        ..Default::default()
    });
    s.messages.push(Message {
        id: 7,
        stream: 5,
        author: "Subagent".into(),
        text: "Found it".into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    let labels = h.frame(vec![]);
    assert!(!labels.iter().any(|(s, _)| s == "Found it"));
    assert!(labels.iter().any(|(s, _)| s.contains("Trace spike")));
    h.label("Subagent");
    let labels = h.frame(vec![]);
    assert_eq!(labels.iter().filter(|(s, _)| s == "Found it").count(), 1);
}

#[test]
fn always_allow_requires_confirmation() {
    let mut s = state();
    s.connections.push(Connection {
        id: 7,
        source: Source::Protocol,
        wire: Some(Box::new(domain::Registration {
            mode: domain::BridgeMode::Builtin(Source::GitLab),
            online: true,
            ..Default::default()
        })),
        name: "Reviews".into(),
        actions: vec!["change.comment".into()],
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.label("Settings");
    h.label("Reviews");
    h.label("Actions");
    h.label("Always allow");
    assert!(h.commands.is_empty());
    h.label("Confirm always allow");
    assert!(
        matches!(h.commands.pop(),Some(Command::Policy(7,kind,Policy::Always)) if kind=="change.comment")
    );
}

#[test]
fn requests_default_to_always_allow_in_bridge_settings() {
    let mut s = state();
    for (id, mode, name, kind) in [
        (
            7,
            domain::BridgeMode::Builtin(Source::GitLab),
            "Reviews",
            "object",
        ),
        (8, domain::BridgeMode::Command, "Custom", "x.custom.lookup"),
    ] {
        s.connections.push(Connection {
            id,
            source: Source::Protocol,
            wire: Some(Box::new(domain::Registration {
                mode,
                online: true,
                ..Default::default()
            })),
            name: name.into(),
            reads: vec![kind.into()],
            ..Default::default()
        });
    }
    let mut h = Harness::new(s);
    h.label("Settings");
    for (id, name, kind) in [(7, "Reviews", "object"), (8, "Custom", "x.custom.lookup")] {
        h.label(name);
        h.label("Requests");
        // Already Always allow by default, so clicking it does not prompt to confirm.
        h.label("Always allow");
        let labels = h.frame(vec![]);
        assert!(!labels.iter().any(|(s, _)| s == "Confirm always allow"));
        assert!(h.commands.is_empty());
        // Switching to Ask overrides the default.
        h.label("Ask");
        assert!(
            matches!(h.commands.pop(), Some(Command::Policy(cid, k, Policy::Ask)) if cid == id && k == kind)
        );
        h.label("Bridges");
    }
}

#[test]
fn staged_builtin_tool_grants_save_in_one_command() {
    let mut h = Harness::new(state());
    h.size.y = 1800.;
    h.label("Settings");
    h.label("MCP & Tools");
    let choices = h
        .frame(vec![])
        .into_iter()
        .filter_map(|(s, pos)| (s == "Ask").then_some(pos))
        .collect::<Vec<_>>();
    let expected = ["Read", "Edit", "Write", "Bash", "WebFetch", "WebSearch"];
    assert_eq!(choices.len(), expected.len());
    for pos in choices {
        h.click(pos);
    }
    assert!(h.commands.is_empty());
    h.label("Save changes");
    let Some(Command::ConfigureTools(tools)) = h.commands.pop() else {
        panic!("missing staged configuration")
    };
    for key in expected {
        assert_eq!(tools.get(key), Some(&Policy::Ask));
    }
}

#[test]
fn approved_tool_binds_exact_request_without_editing() {
    let mut s = state();
    s.proposals.push(Proposal {
        id: 7,
        stream: 5,
        revision: 9,
        change: Change::Tool("WebFetch".into()),
        target: "Read this page".into(),
        body: "https://example.invalid/".into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Review(7));
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(s, _)| s == "https://example.invalid/"));
    assert!(!labels.iter().any(|(s, _)| s == "Edit"));
    h.label("Approve");
    assert!(matches!(
        h.commands.last(),
        Some(Command::Decide {
            id: 7,
            revision: 9,
            approve: true
        })
    ));
}

#[test]
fn agents_and_permission_views_render_clean_mcp_tool_names() {
    let mut s = state();
    s.tasks.push(domain::Task {
        id: 11,
        stream: 5,
        role: "Lead".into(),
        status: "Using mcp__armageddon__propose_action".into(),
        prompt: "Investigate".into(),
        activity: vec![
            "Using mcp__armageddon__events_search".into(),
            "Using mcp__armageddon__bridge_propose__connection_1__message_reply".into(),
            "Using mcp__linear__list_issues".into(),
        ],
        ..Default::default()
    });
    s.proposals.push(Proposal {
        id: 12,
        stream: 5,
        revision: 1,
        change: Change::Permission(11),
        target: "Lead · mcp__linear__list_issues".into(),
        body: "{}".into(),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Agents(5));
    let collapsed = h.frame(vec![]);
    assert!(
        collapsed.iter().any(|(t, _)| t == "Using propose_action"),
        "{collapsed:?}"
    );
    assert!(
        !collapsed.iter().any(|(t, _)| t.contains("mcp__")),
        "{collapsed:?}"
    );
    h.label("Using propose_action");
    let expanded = h.frame(vec![]);
    assert!(
        expanded.iter().any(|(t, _)| {
            t.contains("Using events_search")
                && t.contains("Using propose message_reply (connection_1)")
                && t.contains("Using linear: list_issues")
        }),
        "{expanded:?}"
    );
    assert!(
        !expanded.iter().any(|(t, _)| t.contains("mcp__")),
        "{expanded:?}"
    );

    h.live.go(Review(12));
    let review = h.frame(vec![]);
    assert!(
        review
            .iter()
            .any(|(t, _)| t == "Lead · linear: list_issues"),
        "{review:?}"
    );
    assert!(
        !review.iter().any(|(t, _)| t.contains("mcp__")),
        "{review:?}"
    );
}

#[test]
fn grouped_proposal_can_merge_from_review_and_hat_chat() {
    for screen in [Review(8), Chat(0)] {
        let mut s = state();
        s.streams.push(Workspace {
            id: 7,
            archived: true,
            name: "Old".into(),
            ..Default::default()
        });
        s.proposals.push(Proposal {
            id: 8,
            events: vec![2, 3],
            body: "Outage".into(),
            revision: 4,
            change: Change::Create,
            ..Default::default()
        });
        s.messages.push(Message {
            id: 9,
            proposal: Some(8),
            ..Default::default()
        });
        let mut h = Harness::new(s);
        h.size = vec2(960., 650.);
        h.live.go(screen);
        h.frame(vec![]);
        h.label("Merge into…");
        let labels = h.frame(vec![]);
        assert!(labels.iter().any(|(s, _)| s == "2 related events"));
        assert!(!labels.iter().any(|(s, _)| s == "Old"));
        let pos = labels
            .iter()
            .rev()
            .find(|(s, _)| s == "Investigate")
            .unwrap()
            .1;
        h.click(pos);
        assert!(matches!(
            h.commands.last(),
            Some(Command::Merge {
                id: 8,
                revision: 4,
                stream: 5
            })
        ));
    }
}

#[test]
fn unlinked_event_can_be_sent_back_for_sorting() {
    let mut s = state();
    s.events.push(domain::Event {
        id: 9,
        revision: 5,
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.live.go(Events(None));
    h.label("Unlinked");
    h.label("Send to Sorting Hat");
    assert!(matches!(
        h.commands.last(),
        Some(Command::Resort {
            event: 9,
            revision: 5
        })
    ));
}

#[test]
fn hat_shows_one_splunk_representative_and_keeps_other_rows() {
    let mut s = state();
    let mut b = domain::Batch {
        id: 15,
        ..Default::default()
    };
    for id in 8..12 {
        let log = id != 10;
        s.events.push(domain::Event {
            id,
            source: if log { Source::Splunk } else { Source::Slack },
            data: Delivery {
                title: format!("Sample {id}"),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });
        b.decisions.push(domain::Routing {
            event: id,
            log_group: log.then_some(8),
            reason: "Timeout".into(),
            ..Default::default()
        });
    }
    s.batches.push(b);
    let mut h = Harness::new(s);
    h.label("The Sorting Hat");
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(s, _)| s == "×3"));
    assert!(labels.iter().any(|(s, _)| s.contains("Sample 10")));
    assert_eq!(
        labels.iter().filter(|(s, _)| s.contains("Sample ")).count(),
        2
    );
}

#[test]
fn coverage_distinguishes_a_stale_watch_from_historical_failures() {
    let mut s = state();
    let mut c = Connection {
        id: 6,
        name: "Log feed".into(),
        source: Source::Splunk,
        scopes: vec!["errors=index=app".into()],
        interval: 1,
        enabled: true,
        status: "Complete · 0 new".into(),
        ..Default::default()
    };
    let at = domain::now() - 300;
    c.prepare_scans(at, false);
    let window = c.scan_windows(at)[0].1;
    c.record_scans(
        vec![domain::Coverage {
            scope: c.scopes[0].clone(),
            window: Some(window),
            at,
            ..Default::default()
        }],
        at,
    );
    c.source = Source::Protocol;
    c.wire = Some(Box::new(domain::Registration {
        mode: domain::BridgeMode::Builtin(Source::Splunk),
        online: true,
        ..Default::default()
    }));
    s.connections.push(c);
    let mut h = Harness::new(s);
    h.size.y = 1400.;
    h.label("Settings");
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(s, _)| s == "Behind schedule"));
    h.label("Log feed");
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(s, _)| s == "Last 24 hours"));
    assert!(labels.iter().any(|(s, _)| s == "24h ago"));
    assert!(labels.iter().any(|(s, _)| s == "Now"));
    assert!(labels.iter().any(|(s, _)| s == "Last scan partial"));
    let c = h.state.connections.iter_mut().find(|c| c.id == 6).unwrap();
    let now = domain::now();
    let window = c.scan_windows(now)[0].1;
    let report = domain::Coverage {
        scope: c.scopes[0].clone(),
        window: Some(window),
        at: now,
        ..Default::default()
    };
    c.record_scans(
        vec![
            domain::Coverage {
                error: Some("Timeout".into()),
                ..report.clone()
            },
            report,
        ],
        now,
    );
    let labels = h.frame(vec![]);
    assert!(
        labels
            .iter()
            .any(|(s, _)| s.starts_with("Failed") && s.contains("Timeout"))
    );
    assert!(labels.iter().any(|(s, _)| s == "Last scan complete"));
    assert!(!labels.iter().any(|(s, _)| s == "Behind schedule"));
}

#[test]
fn bridge_coverage_shows_up_to_date_when_complete_report_arrives_after_window_end() {
    let now = domain::now();
    let hello: armageddon_proto::Hello = serde_json::from_value(serde_json::json!({
        "protocol": "1.0",
        "bridge": {"name": "GitLab", "version": "1"},
        "base_url": "http://127.0.0.1:8888",
        "system": "gitlab",
        "state": "ok",
        "scopes": [{"id": "mine", "kind": "author", "label": "My merge requests", "interval_seconds": 300}],
        "event_kinds": [],
        "action_kinds": [{"kind": "test.echo", "label": "Test"}],
        "request_kinds": [{"kind": "scan"}, {"kind": "test.ping"}]
    }))
    .unwrap();
    let mut c = Connection {
        id: 6,
        name: "GitLab".into(),
        source: Source::Protocol,
        scopes: vec!["mine".into()],
        interval: 5,
        enabled: true,
        status: "Ready".into(),
        wire: Some(Box::new(domain::Registration {
            mode: domain::BridgeMode::Builtin(Source::GitLab),
            hello: Some(hello),
            online: true,
            ..Default::default()
        })),
        ..Default::default()
    };
    c.prepare_scans(now - 3, false);
    // Window started 1 s after (hello - 300) and report arrived 2 s after window.to.
    c.record_scans(
        vec![domain::Coverage {
            scope: "mine".into(),
            window: Some(crate::scans::Window {
                from: now - 302,
                to: now - 2,
            }),
            at: now,
            ..Default::default()
        }],
        now,
    );
    let mut s = state();
    s.connections.push(c);
    let mut h = Harness::new(s);
    h.size.y = 1400.;
    h.label("Settings");
    h.frame(vec![]);
    h.label("GitLab");
    let labels = h.frame(vec![]);
    assert!(
        labels.iter().any(|(s, _)| s == "Last scan complete"),
        "{labels:?}"
    );
    assert!(!labels.iter().any(|(s, _)| s == "Incomplete"), "{labels:?}");
    assert!(
        !labels.iter().any(|(s, _)| s == "Last scan partial"),
        "{labels:?}"
    );

    // A partial report shows Last scan partial until a later complete report arrives.
    let c = h.state.connections.iter_mut().find(|c| c.id == 6).unwrap();
    c.record_scans(
        vec![domain::Coverage {
            scope: "mine".into(),
            window: Some(crate::scans::Window {
                from: now - 302,
                to: now - 1,
            }),
            at: now,
            partial: true,
            error: Some("Rate limited".into()),
            ..Default::default()
        }],
        now,
    );
    let labels = h.frame(vec![]);
    assert!(
        labels.iter().any(|(s, _)| s == "Last scan partial"),
        "{labels:?}"
    );

    let c = h.state.connections.iter_mut().find(|c| c.id == 6).unwrap();
    c.record_scans(
        vec![domain::Coverage {
            scope: "mine".into(),
            window: Some(crate::scans::Window {
                from: now - 302,
                to: now - 1,
            }),
            at: now + 1,
            ..Default::default()
        }],
        now + 1,
    );
    let labels = h.frame(vec![]);
    assert!(
        labels.iter().any(|(s, _)| s == "Last scan complete"),
        "{labels:?}"
    );
    assert!(
        !labels.iter().any(|(s, _)| s == "Last scan partial"),
        "{labels:?}"
    );
    assert!(!labels.iter().any(|(s, _)| s == "Incomplete"), "{labels:?}");
}

#[test]
fn bridge_coverage_counts_down_to_the_next_scan() {
    let now = domain::now();
    let hello: armageddon_proto::Hello = serde_json::from_value(serde_json::json!({
        "protocol": "1.0",
        "bridge": {"name": "GitLab", "version": "1"},
        "base_url": "http://127.0.0.1:8888",
        "system": "gitlab",
        "state": "ok",
        "scopes": [{"id": "mine", "kind": "author", "label": "My merge requests", "interval_seconds": 300}],
        "event_kinds": [],
        "action_kinds": [],
        "request_kinds": [{"kind": "scan"}]
    }))
    .unwrap();
    let mut c = Connection {
        id: 6,
        name: "GitLab".into(),
        source: Source::Protocol,
        scopes: vec!["mine".into()],
        interval: 5,
        enabled: true,
        status: "Ready".into(),
        last_scan: now,
        wire: Some(Box::new(domain::Registration {
            mode: domain::BridgeMode::Builtin(Source::GitLab),
            hello: Some(hello),
            online: true,
            next: [("mine".into(), now + 200)].into(),
            ..Default::default()
        })),
        ..Default::default()
    };
    c.prepare_scans(now - 3, false);
    let mut s = state();
    s.connections.push(c);
    let mut h = Harness::new(s);
    h.label("Settings");
    h.frame(vec![]);
    h.label("GitLab");
    let mut line = |change: &dyn Fn(&mut Connection)| {
        change(h.state.connections.iter_mut().find(|c| c.id == 6).unwrap());
        let labels = h.frame(vec![]);
        let line = labels.iter().find(|(s, _)| s.starts_with("Every 5 min"));
        line.map(|(s, _)| s.clone())
    };
    let shown = line(&|_| {}).unwrap();
    assert!(shown.contains("  ·  Last scan "), "{shown}");
    assert!(shown.contains("  ·  Next in 3:"), "{shown}");
    let due = |c: &mut Connection| {
        c.wire.as_mut().unwrap().next.insert("mine".into(), now);
    };
    assert!(line(&due).unwrap().ends_with("  ·  Next scan due"));
    let away = |c: &mut Connection| c.wire.as_mut().unwrap().online = false;
    assert!(!line(&away).unwrap().contains("Next"));
    assert_eq!(line(&|c| c.enabled = false), None);
}

#[test]
fn bridge_coverage_recent_scans_is_capped_at_ten_compact_rows() {
    let now = domain::now();
    let scope = "errors=index=app";
    let mut c = Connection {
        id: 6,
        name: "Log feed".into(),
        source: Source::Splunk,
        scopes: vec![scope.into()],
        interval: 1,
        enabled: true,
        status: "Complete".into(),
        ..Default::default()
    };
    c.prepare_scans(now - 3600, false);
    for i in 1..=25 {
        let at = now - (25 - i as i64) * 60;
        c.record_scans(
            vec![domain::Coverage {
                scope: scope.into(),
                window: Some(crate::scans::Window {
                    from: at - 60,
                    to: at,
                }),
                at,
                count: i,
                ..Default::default()
            }],
            at,
        );
    }
    c.source = Source::Protocol;
    c.wire = Some(Box::new(domain::Registration {
        mode: domain::BridgeMode::Builtin(Source::Splunk),
        online: true,
        ..Default::default()
    }));
    let mut s = state();
    s.connections.push(c);
    let mut h = Harness::new(s);
    h.size.y = 2000.;
    h.label("Settings");
    h.frame(vec![]);
    h.label("Log feed");
    let labels = h.frame(vec![]);

    let rows: Vec<_> = labels
        .iter()
        .filter(|(text, _)| text.starts_with("Complete · "))
        .collect();
    assert_eq!(rows.len(), 10, "{rows:?}");
    assert!(rows.iter().any(|(text, _)| text == "Complete · 25 events"));
    assert!(rows.iter().any(|(text, _)| text == "Complete · 16 events"));
    assert!(!rows.iter().any(|(text, _)| text == "Complete · 15 events"));
    assert!(!labels.iter().any(|(text, _)| text == "Earlier scans"));

    let mut ys: Vec<f32> = rows.iter().map(|(_, pos)| pos.y).collect();
    ys.sort_by(f32::total_cmp);
    for pair in ys.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(
            (20. ..=32.).contains(&gap),
            "expected compact row height, got {gap}px between rows: {ys:?}"
        );
    }
}

#[test]
fn outdated_and_withdrawn_proposals_explain_the_change_without_approval_controls() {
    for (status, label) in [
        (Status::Superseded, "Outdated"),
        (Status::Withdrawn, "Withdrawn"),
    ] {
        let mut s = state();
        s.messages.push(Message {
            id: 7,
            proposal: Some(6),
            stream: 5,
            ..Default::default()
        });
        s.proposals.push(Proposal {
            id: 6,
            stream: 5,
            revision: 2,
            change: Change::Action("message.reply".into()),
            body: "Original".into(),
            note: "Already answered".into(),
            status,
            ..Default::default()
        });
        let mut h = Harness::new(s);
        let labels = h.frame(vec![]);
        assert!(labels.iter().any(|(s, _)| s == label));
        assert!(labels.iter().any(|(s, _)| s == "Already answered"));
        assert!(
            !labels
                .iter()
                .any(|(s, _)| matches!(s.as_str(), "Approve" | "Edit" | "Reject"))
        );
    }
}

#[test]
fn demo_uses_workspace_controls_and_round_trips_commands() {
    let mut demo = crate::backend::demo::Demo::new().unwrap();
    let mut h = Harness::new(demo.state().clone());
    let sync = |h: &mut Harness, demo: &mut crate::backend::demo::Demo| {
        for command in h.commands.drain(..) {
            demo.submit(command);
        }
        h.state = demo.state().clone();
        h.frame(vec![]);
    };
    assert_eq!(h.live.screen, Chat(h.state.streams[0].id));
    h.label("Edit");
    let id = h.state.proposals[0].id;
    h.live.edits.get_mut(&id).unwrap().body = "Demo reply".into();
    h.label("Save draft");
    sync(&mut h, &mut demo);
    h.label("Proposals");
    h.label("Reply in a thread");
    h.label("Approve");
    sync(&mut h, &mut demo);
    assert_eq!(h.state.proposal(id).unwrap().status, Status::Sent);
    assert_eq!(h.state.proposal(id).unwrap().body, "Demo reply");
    h.label("All proposals");
    h.label("Create workstream");
    h.label("Merge into…");
    let choices = h.frame(vec![]);
    let destination = choices
        .iter()
        .find(|(text, pos)| text == "Billing exports" && pos.x > 264.)
        .unwrap()
        .1;
    h.click(destination);
    sync(&mut h, &mut demo);
    let invoice = h
        .state
        .proposals
        .iter()
        .find(|q| q.change == Change::Create)
        .unwrap();
    assert_eq!(invoice.status, Status::Approved);
    assert_eq!(
        h.state.stream(invoice.stream).unwrap().name,
        "Billing exports"
    );
    h.label("The Sorting Hat");
    h.label("Sort now");
    sync(&mut h, &mut demo);
    assert!(!h.state.events.iter().any(|e| e.pending));
}

#[test]
fn demo_bridge_form_connects_without_collecting_a_token() {
    let mut demo = crate::backend::demo::Demo::new().unwrap();
    let gitlab = demo
        .state()
        .connections
        .iter()
        .find(|c| c.source == Source::GitLab)
        .unwrap()
        .id;
    demo.submit(Command::Disconnect(gitlab));
    let mut h = Harness::new(demo.state().clone());
    h.label("Settings");
    h.label("GitLab");
    assert_eq!(h.live.screen, Bridge(0));
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(text, _)| text == "No token needed"));
    h.label("Connect and scan");
    assert!(matches!(h.commands.last(),Some(Command::Connect{secret,..}) if secret.is_empty()));
    demo.submit(h.commands.pop().unwrap());
    h.state = demo.state().clone();
    h.frame(vec![]);
    let saved = h.state.connections.last().unwrap();
    assert_eq!(h.live.screen, Bridge(saved.id));
    assert!(saved.credential.is_empty());
    assert!(!saved.coverage.is_empty());
}

#[test]
fn slack_setup_offers_claude_code_without_a_token() {
    let mut h = Harness::new(State::default());
    h.label("Connect bridge");
    h.label("Slack");
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(s, _)| s.contains("Claude Code")));
    assert!(!labels.iter().any(|(s, _)| s.contains("token")));
    h.label("Connect and scan");
    assert!(
        matches!(h.commands.last(),Some(Command::ConnectBuiltin{source:Source::Slack,settings,..})
        if crate::providers::values(settings)["watch_mentions"]==true && settings.secrets.is_empty())
    );
}

#[test]
fn bridges_shows_only_the_five_builtin_providers_once() {
    let demo = crate::backend::demo::Demo::new().unwrap();
    for mut state in [State::default(), demo.state().clone()] {
        let connected = !state.connections.is_empty();
        if connected {
            state.connections.retain(|c| c.source != Source::Jira);
        }
        let mut h = Harness::new(state);
        h.size.y = 1800.;
        h.label(if connected {
            "Settings"
        } else {
            "Connect bridge"
        });
        let rows = h.frame(vec![]);
        let count = |name: &str| rows.iter().filter(|(text, _)| text == name).count();
        for name in ["GitLab", "Slack", "Jira", "Sentry", "Splunk"] {
            assert_eq!(count(name), 1, "{name}");
        }
        assert_eq!(count("Connect"), if connected { 1 } else { 5 });
        assert_eq!(count("Bridge Protocol v1"), 0);
        assert_eq!(count("Custom bridge"), usize::from(!connected));
        if !connected {
            let titles: Vec<_> = rows
                .iter()
                .map(|(text, _)| text.as_str())
                .filter(|s| {
                    matches!(
                        *s,
                        "GitLab" | "Slack" | "Jira" | "Sentry" | "Splunk" | "Custom bridge"
                    )
                })
                .collect();
            assert_eq!(
                titles,
                [
                    "GitLab",
                    "Slack",
                    "Jira",
                    "Sentry",
                    "Splunk",
                    "Custom bridge"
                ]
            );
        }
    }
}

#[test]
fn custom_bridge_only_offers_local_program_or_running_service() {
    for (mode, field) in [
        ("Start a program", "Program path and arguments"),
        ("Connect to a running bridge", "Local bridge address"),
    ] {
        let mut h = Harness::new(State::default());
        h.label("Connect bridge");
        h.label("Custom bridge");
        let labels = h.frame(vec![]);
        for source in Source::BUILT_INS {
            assert!(!labels.iter().any(|(text, _)| text == source.name()));
        }
        h.label(mode);
        let labels = h.frame(vec![]);
        assert!(labels.iter().any(|(text, _)| text == field));
        assert!(
            !labels
                .iter()
                .any(|(text, _)| text.contains("Loopback") || text.contains("v1"))
        );
    }
}

#[test]
fn all_builtin_forms_offer_a_single_connect_action_at_default_size() {
    for source in Source::BUILT_INS {
        let mut h = Harness::new(State::default());
        h.label("Connect bridge");
        h.label(source.name());
        let rows = h.frame(vec![]);
        assert!(
            rows.iter()
                .any(|(s, pos)| s == "Connect and scan" && pos.y + 19. <= h.size.y),
            "{source:?}"
        );
        assert!(
            !rows
                .iter()
                .any(|(s, _)| s.contains("Register") || s.contains("JSON"))
        );
        assert!(h.commands.is_empty());
    }
}

#[test]
fn existing_bundled_and_custom_registrations_open_in_their_own_rows() {
    let mut s = state();
    for (id, mode, name) in [
        (11, domain::BridgeMode::Builtin(Source::GitLab), "Reviews"),
        (12, domain::BridgeMode::Command, "My build system"),
    ] {
        s.connections.push(Connection {
            id,
            source: Source::Protocol,
            name: name.into(),
            wire: Some(Box::new(domain::Registration {
                mode,
                ..Default::default()
            })),
            ..Default::default()
        });
    }
    let mut h = Harness::new(s);
    h.label("Settings");
    let rows = h.frame(vec![]);
    assert_eq!(rows.iter().filter(|(s, _)| s == "Connect").count(), 4);
    assert!(!rows.iter().any(|(s, _)| s.contains("v1")));
    h.label("Reviews");
    assert_eq!(h.live.screen, Bridge(11));
    h.label("Bridges");
    h.label("My build system");
    assert_eq!(h.live.screen, Bridge(12));
}

#[test]
fn overlapping_old_and_managed_connections_share_a_single_provider_row() {
    let mut s = state();
    s.connections.push(Connection {
        id: 8,
        source: Source::GitLab,
        name: "Earlier account".into(),
        address: "https://gitlab.example.com".into(),
        interval: 5,
        ..Default::default()
    });
    s.connections.push(Connection {
        id: 9,
        source: Source::Protocol,
        name: "Work account".into(),
        wire: Some(Box::new(domain::Registration {
            mode: domain::BridgeMode::Builtin(Source::GitLab),
            ..Default::default()
        })),
        ..Default::default()
    });
    let mut h = Harness::new(s);
    h.label("Settings");
    let labels = h.frame(vec![]);
    assert_eq!(labels.iter().filter(|(s, _)| s == "GitLab").count(), 1);
    assert!(labels.iter().any(|(s, _)| s == "2 saved connections"));
    h.label("GitLab");
    assert!(h.frame(vec![]).iter().any(|(s, _)| s == "Work account"));
    h.label("Earlier account");
    assert_eq!(h.live.screen, Bridge(8));
    assert!(h.frame(vec![]).iter().any(|(s, _)| s == "Reconnect GitLab"));
    assert!(h.commands.is_empty());
}

#[test]
fn guideline_role_checkboxes_default_to_lead_and_subagents_and_require_one() {
    let mut h = Harness::new(state());
    h.live.go(Guidelines);
    h.label("New guideline");
    assert_eq!(h.live.screen, Guideline(0));
    assert_eq!(h.live.rule_scope, GuidelineScope::lead_and_subagents());
    assert!(h.live.rule_name.is_empty());
    h.live.rule.body = "Prefer concise replies.".into();

    // Saving requires a non-empty name as well as an instruction and scope.
    h.label("Save guideline");
    assert!(h.commands.is_empty());

    h.live.rule_name = "  Concise replies  ".into();

    // Unchecking both default roles disables saving and shows a hint.
    h.label("Lead");
    h.label("Subagents");
    assert!(h.live.rule_scope.is_empty());
    assert!(
        h.frame(vec![])
            .iter()
            .any(|(s, _)| s == "Select at least one role.")
    );
    h.label("Save guideline");
    assert!(h.commands.is_empty());

    // Selecting Lead only enables saving with that exact scope and trimmed name.
    h.label("Lead");
    assert_eq!(h.live.rule_scope, GuidelineScope::lead_only());
    h.label("Save guideline");
    assert_eq!(h.commands.len(), 1);
    assert!(matches!(
        &h.commands[0],
        Command::Guideline {
            scope,
            id: 0,
            revision: 0,
            name,
            text: Some(text),
        } if *scope == GuidelineScope::lead_only()
            && name == "Concise replies"
            && text == "Prefer concise replies."
    ));
}

#[test]
fn guidelines_list_shows_name_and_opens_editor_with_existing_name() {
    let mut s = state();
    s.guidelines.push(crate::domain::Guideline {
        scope: GuidelineScope::all(),
        id: 42,
        name: "Incident checklist".into(),
        text: "Include the last deploy and test results.".into(),
        revision: 2,
    });
    let mut h = Harness::new(s);
    h.live.go(Guidelines);
    let labels = h.frame(vec![]);
    assert!(labels.iter().any(|(text, _)| text == "Incident checklist"));
    h.label("Incident checklist");
    assert_eq!(h.live.screen, Guideline(42));
    assert_eq!(h.live.rule_name, "Incident checklist");
    assert_eq!(
        h.live.rule.body,
        "Include the last deploy and test results."
    );
}
