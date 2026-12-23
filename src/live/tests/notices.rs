//! What the window shows while something needs you. The coordinator's tests use the
//! same eyes, so that they check what a person sees and not a field.
use super::*;

pub(crate) struct Look {
    texts: Vec<(String, Pos2)>,
    dots: Vec<Pos2>,
    side: f32,
    height: f32,
}

impl Look {
    fn row(&self, name: &str) -> Option<f32> {
        self.texts
            .iter()
            .find(|(s, p)| s == name && p.x < self.side)
            .map(|(_, p)| p.y)
    }
    /// Whether the row with this name in the sidebar has an orange dot.
    pub(crate) fn dot(&self, name: &str) -> bool {
        self.row(name)
            .is_some_and(|y| self.dots.iter().any(|p| (p.y - y).abs() < 2.))
    }
    /// The number beside Proposals.
    pub(crate) fn count(&self) -> usize {
        self.texts
            .iter()
            .find(|(_, p)| p.x > 200. && p.x < self.side && (p.y - 92.).abs() < 6.)
            .map_or(0, |(s, _)| s.parse().unwrap())
    }
    /// The lines above Settings, without the button beside it.
    pub(crate) fn lines(&self) -> Vec<&str> {
        self.texts
            .iter()
            .filter(|(_, p)| p.x < 200. && p.y > self.height - 150.)
            .map(|(s, _)| s.as_str())
            .filter(|s| !matches!(*s, "Settings" | "Back to workspace"))
            .collect()
    }
    /// Everything right of the sidebar and below the title, from top to bottom.
    pub(crate) fn page(&self) -> Vec<&str> {
        let mut rows: Vec<_> = self
            .texts
            .iter()
            .filter(|(_, p)| p.x > self.side && p.y > 69.)
            .collect();
        rows.sort_by(|a, b| a.1.y.total_cmp(&b.1.y).then(a.1.x.total_cmp(&b.1.x)));
        rows.into_iter().map(|(s, _)| s.as_str()).collect()
    }
    /// Whether a text is on the page without scrolling.
    pub(crate) fn visible(&self, text: &str) -> bool {
        self.texts
            .iter()
            .any(|(s, p)| s == text && p.x > self.side && p.y > 69. && p.y < self.height)
    }
    /// The rows of a group on the Proposals page.
    pub(crate) fn group(&self, name: &str) -> Vec<&str> {
        const GROUPS: [&str; 7] = [
            "Questions",
            "Check delivery",
            "Didn’t go through",
            "Workstreams",
            "Guidelines",
            "Actions",
            "Reviewed",
        ];
        self.page()
            .into_iter()
            .skip_while(|s| *s != name)
            .skip(1)
            .take_while(|s| !GROUPS.contains(s))
            .collect()
    }
}

impl Harness {
    fn look(&mut self) -> Look {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)),
            ..Default::default()
        };
        let mut output = self.ctx.run_ui(input, |ui| {
            self.live
                .show(ui, &self.state, &mut |command| self.commands.push(command))
        });
        output.textures_delta.clear();
        let side = self.live.side_width(self.size.x);
        let theme = Theme::new(self.state.settings.dark);
        let mut look = Look {
            texts: vec![],
            dots: vec![],
            side,
            height: self.size.y,
        };
        for s in output.shapes {
            match s.shape {
                Shape::Text(t) => look
                    .texts
                    .push((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.)),
                Shape::Circle(c)
                    if (c.fill == theme.orange || c.fill == theme.danger) && c.center.x < side =>
                {
                    look.dots.push(c.center)
                }
                _ => {}
            }
        }
        look
    }
}

/// The Proposals page of a window on this state, with the sidebar beside it.
pub(crate) fn proposals(s: &State) -> Look {
    let mut h = Harness::new(s.clone());
    h.live.go(Queue);
    h.look()
}

/// The buttons and texts of one card.
pub(crate) fn card(s: &State, id: Id) -> Look {
    let mut h = Harness::new(s.clone());
    h.live.go(Review(id));
    h.look()
}

/// Press a button of a card and return what the window asks the coordinator for.
pub(crate) fn press(s: &State, id: Id, button: &str) -> Command {
    let mut h = Harness::new(s.clone());
    h.live.go(Review(id));
    h.label(button);
    assert_eq!(h.commands.len(), 1, "one press, one command");
    h.commands.remove(0)
}

/// Enter a secret on the settings page of a custom bridge and save.
pub(crate) fn new_secret(s: &State, bridge: Id, field: &str, secret: &str) -> Command {
    let mut h = Harness::new(s.clone());
    h.size.y = 1400.;
    h.live.go(Bridge(bridge));
    h.live.bridge = BridgeEdit::from_connection(s.connection(bridge).unwrap());
    h.live.bridge.tab = bridge::Tab::Settings;
    let entered = secret.to_owned().into();
    h.live.bridge.secrets.insert(field.into(), entered);
    h.label("Save settings");
    assert_eq!(h.commands.len(), 1);
    h.commands.remove(0)
}

/// Change the text of a card and save it.
pub(crate) fn reword(s: &State, id: Id, text: &str) -> Command {
    let mut h = Harness::new(s.clone());
    h.live.go(Review(id));
    h.label("Edit");
    h.live.edits.get_mut(&id).unwrap().body = text.into();
    let page = h.look();
    let note = |s: &&str| s.starts_with("This proposal changed.");
    assert!(!page.page().iter().any(note), "{:?}", page.page());
    h.label("Save draft");
    assert_eq!(h.commands.len(), 1);
    h.commands.remove(0)
}

/// Click a text of the Proposals page or the sidebar and look at what opens.
pub(crate) fn open(s: &State, label: &str) -> Look {
    let mut h = Harness::new(s.clone());
    h.live.go(Queue);
    h.label(label);
    // One more frame, in which a page can scroll.
    h.look();
    h.look()
}

fn bridge(id: Id, name: &str) -> Connection {
    Connection {
        id,
        name: name.into(),
        source: Source::Protocol,
        enabled: true,
        status: "Bridge health check failed".into(),
        wire: Some(Box::new(domain::Registration {
            mode: domain::BridgeMode::Builtin(Source::GitLab),
            ..Default::default()
        })),
        ..Default::default()
    }
}

fn troubled(names: &[&str]) -> State {
    let mut s = state();
    for (id, name) in (20..).zip(names) {
        s.connections.push(bridge(id, name));
        s.troubled.insert(id);
    }
    s
}

#[test]
fn two_bridges_have_their_own_lines_and_more_share_one() {
    let mut h = Harness::new(troubled(&["GitLab", "Jira"]));
    assert_eq!(h.look().lines(), ["GitLab is offline", "Jira is offline"]);
    // They stay above Settings, however long the list of workstreams is.
    for id in 100..140 {
        h.state.streams.push(Workspace {
            id,
            name: format!("Stream {id}"),
            ..Default::default()
        });
    }
    h.label("Jira is offline");
    assert_eq!(h.live.screen, Bridge(21));
    // In the settings the list of bridges is one click away.
    let look = h.look();
    assert!(look.lines().is_empty());
    assert!(look.dot("Bridges") && !look.dot("Guidelines"));

    let mut h = Harness::new(troubled(&["GitLab", "Jira", "Splunk"]));
    assert_eq!(h.look().lines(), ["3 bridges need attention"]);
    h.label("3 bridges need attention");
    assert_eq!(h.live.screen, Bridges);

    // The coordinator only notices what lasts. What it is comes from the bridge itself.
    h.live.go(Home);
    h.state.connections[0].enabled = false;
    h.state.connections[1].status = "Starting bridge…".into();
    assert_eq!(h.look().lines(), ["Splunk is offline"]);
}

#[test]
fn a_long_name_never_hides_the_problem() {
    let long = "Production cluster of the payments team in Frankfurt".repeat(2);
    let mut s = troubled(&[&long, "Ops"]);
    s.connections[1].enabled = false;
    s.connections[1].wire = None;
    s.connections[1].name = long.clone();
    s.connections[1].status = "Reconnect to start this bridge".into();
    let mut h = Harness::new(s);
    let look = h.look();
    let lines = look.lines();
    assert!(lines[0].starts_with("Production") && lines[0].ends_with("… is offline"));
    assert!(lines[1].starts_with("Reconnect Production") && lines[1].ends_with('…'));
    for (text, at) in &look.texts {
        if lines.contains(&text.as_str()) {
            let end = 2. * at.x - 56.;
            assert!(end <= look.side - 15., "{text} ends at {end}");
            assert!(end > look.side - 45., "{text} is cut too early at {end}");
        }
    }
}

/// It can only be replaced, not resumed.
#[test]
fn a_failed_send_through_a_connection_that_the_update_paused_can_only_be_put_aside() {
    for (bridge, enabled) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut s = state();
        s.connections.push(Connection {
            id: 1,
            source: Source::GitLab,
            enabled,
            wire: bridge.then(Default::default),
            ..Default::default()
        });
        s.events.push(domain::Event {
            id: 2,
            connection: 1,
            links: vec![5],
            ..Default::default()
        });
        s.proposals.push(Proposal {
            id: 6,
            stream: 5,
            events: vec![2],
            change: Change::Action("change.comment".into()),
            status: Status::Failed,
            undelivered: true,
            note: "Refused".into(),
            body: "First".into(),
            ..Default::default()
        });
        let look = card(&s, 6);
        let page = look.page();
        for button in ["Try again", "Edit"] {
            let offered = page.contains(&button);
            assert_eq!(offered, bridge || enabled, "{button}: {page:?}");
        }
        assert!(page.contains(&"Put aside"), "{page:?}");
    }
}

#[test]
fn a_narrow_sidebar_marks_settings() {
    let mut h = Harness::new(troubled(&["GitLab"]));
    h.live.small = true;
    let look = h.look();
    assert!(look.lines().is_empty());
    let settings = pos2(34., look.height - 31.);
    assert_eq!(look.dots.len(), 1);
    assert!(look.dots[0].distance(settings) < 20.);
    h.state.troubled.clear();
    assert!(h.look().dots.is_empty());
}

/// Commands from opening a review and repainting it before any answer arrives.
pub(crate) fn review_commands(s: &State, id: Id) -> Vec<Command> {
    let mut h = Harness::new(s.clone());
    h.live.go(Review(id));
    h.commands.clear();
    h.look();
    h.look();
    h.commands
}
