use super::*;

struct Demo {
    ctx: Context,
    app: Concept,
}
impl Demo {
    fn new() -> Self {
        let ctx = Context::default();
        let app = Concept::new(&ctx);
        let mut s = Self { ctx, app };
        s.frame(vec![]);
        s.frame(vec![]);
        s
    }
    fn frame(&mut self, events: Vec<Event>) -> FullOutput {
        let mut out = self.ctx.run_ui(
            RawInput {
                events,
                screen_rect: Some(rect(0., 0., 1220., 850.)),
                ..Default::default()
            },
            |ui| self.app.show(ui),
        );
        out.textures_delta.clear();
        out
    }
    fn page_labels(&mut self) -> Vec<(String, Pos2)> {
        self.frame(vec![])
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                Shape::Text(t) if t.pos.x > 264. => {
                    Some((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.))
                }
                _ => None,
            })
            .collect()
    }
    fn click_label(&mut self, label: &str) {
        let (_, pos) = self
            .page_labels()
            .into_iter()
            .find(|(s, _)| s == label)
            .unwrap_or_else(|| panic!("Missing label {label}"));
        self.click(pos.x, pos.y);
    }
    fn click(&mut self, x: f32, y: f32) {
        let pos = pos2(x, y);
        for pressed in [true, false] {
            self.frame(vec![
                Event::PointerMoved(pos),
                Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                },
            ]);
        }
        self.frame(vec![]);
        self.frame(vec![]);
    }
}
#[test]
fn approve_reply_followed_by_queue() {
    let mut d = Demo::new();
    d.click(1040., 580.);
    assert_eq!(d.app.m.proposals[0].decision, Decision::Approved);
    assert!(!d.app.m.pending(0));
    d.click(94., 92.);
    assert_eq!(d.app.m.screen, Screen::Queue);
    d.click_label("Push to origin");
    assert_eq!(d.app.m.screen, Screen::Review(1));
}
#[test]
fn proposals_group_pending_rows_and_hide_empty_sections() {
    let mut d = Demo::new();
    d.click(94., 92.);
    let headings = [
        "Workstreams",
        "Guidelines",
        "Actions",
        "Reviewed",
        "All caught up",
    ];
    let sections = |d: &mut Demo| {
        d.page_labels()
            .into_iter()
            .map(|(s, _)| s)
            .filter(|s| headings.contains(&s.as_str()))
            .collect::<Vec<_>>()
    };
    let rows = d
        .page_labels()
        .into_iter()
        .map(|(s, _)| s)
        .filter(|s| {
            headings.contains(&s.as_str()) || d.app.m.proposals.iter().any(|q| q.kind.label() == s)
        })
        .collect::<Vec<_>>();
    assert_eq!(
        rows,
        [
            "Workstreams",
            "Create workstream",
            "Archive workstream",
            "Guidelines",
            "Add guideline",
            "Update guideline",
            "Actions",
            "Reply in #payments",
            "Push to origin",
        ]
    );
    d.app.m.decide(2, Decision::Rejected);
    d.app.m.change_rule(2, None);
    assert_eq!(sections(&mut d), ["Workstreams", "Actions", "Reviewed"]);
    d.app.m.decide(3, Decision::Rejected);
    assert_eq!(sections(&mut d), ["Workstreams", "Actions", "Reviewed"]);
    d.app.m.decide(5, Decision::Rejected);
    assert!(!d.app.m.streams[4].archived);
    assert_eq!(sections(&mut d), ["Actions", "Reviewed"]);
    d.app.m.decide(0, Decision::Approved);
    d.app.m.decide(1, Decision::Rejected);
    assert_eq!(sections(&mut d), ["All caught up", "Reviewed"]);
    d.app.m.proposals.clear();
    assert_eq!(sections(&mut d), ["All caught up"]);
}

#[test]
fn archive_keeps_the_conversation_and_existing_links() {
    let mut d = Demo::new();
    d.click(94., 92.);
    d.click_label("Archive workstream");
    assert_eq!(d.app.m.screen, Screen::Review(5));
    d.click_label("Approve");
    assert!(d.app.m.streams[4].archived);
    assert_eq!(d.app.m.linked_events(4).len(), 1);
    d.app.m.relink(2, None, Some(4));
    assert!(d.app.m.events[2].links.is_empty());
    d.click_label("Open workstream");
    assert_eq!(d.app.m.active, 4);
    assert!(
        d.page_labels()
            .iter()
            .any(|(s, _)| s == "Workstream archived")
    );
    d.click(105., 441.);
    assert_eq!(d.app.m.active, 5);
}

#[test]
fn independent_composer_and_sidebar_actions() {
    let mut d = Demo::new();
    d.click(390., 790.);
    assert_eq!(d.app.m.screen, Screen::Attach);
    d.click(1067., 314.);
    assert_eq!(d.app.m.screen, Screen::Thread);
    assert!(d.app.m.streams[0].draft.contains("Sentry"));
    d.click(1087., 789.);
    assert_eq!(d.app.m.streams[0].messages.len(), 1);
    d.click(230., 230.);
    assert_eq!(d.app.m.screen, Screen::New);
    d.click(480., 303.);
    d.frame(vec![Event::Text("Docs rollout".into())]);
    d.click(1017., 555.);
    assert_eq!(d.app.m.streams[d.app.m.active].name, "Docs rollout");
}
#[test]
fn edit_does_not_send() {
    let mut d = Demo::new();
    d.click(939., 580.);
    assert!(d.app.m.editing);
    d.app.m.value = "Review this first".into();
    d.frame(vec![]);
    d.click(1042., 626.);
    assert_eq!(d.app.m.proposals[0].draft, "Review this first");
    assert!(d.app.m.pending(0));
    d.click(455., 532.);
    assert_eq!(d.app.m.proposals[0].decision, Decision::Rejected);
}
#[test]
fn internal_decisions_apply_once() {
    let mut m = Model::default();
    m.decide(2, Decision::Approved);
    m.decide(2, Decision::Approved);
    assert_eq!(m.rules.len(), 4);
    m.create("Additional workstream".into());
    assert!(!m.pending(m.active));
    m.decide(3, Decision::Approved);
    assert_eq!(m.streams.len(), 9);
    assert_eq!(m.streams[m.active].name, "Invoice PDF failures");
    assert_eq!(m.linked_events(m.active).len(), 1);
}
#[test]
fn can_open_all_the_drilldowns() {
    let mut d = Demo::new();
    d.click(492., 110.);
    assert_eq!(d.app.m.screen, Screen::Events);
    d.click(1131., 35.);
    assert_eq!(d.app.m.screen, Screen::Agents);
    d.click(63., 820.);
    assert_eq!(d.app.m.screen, Screen::Bridges);
    d.click(575., 229.);
    assert_eq!(d.app.m.screen, Screen::Bridge(0));
    d.click(92., 357.);
    assert_eq!(d.app.m.screen, Screen::Rules);
    d.click(476., 242.);
    assert_eq!(d.app.m.screen, Screen::Rule(0));
    d.click(102., 130.);
    assert_eq!(d.app.m.screen, Screen::AllEvents);
}

#[test]
fn settings_sidebar_preserves_workspace_and_works_collapsed() {
    let mut d = Demo::new();
    d.click(230., 230.);
    d.app.m.field = "Billing".into();
    d.app.m.value = "Check the exports".into();
    d.click(65., 820.);
    d.click(230., 34.);
    assert!(d.app.small);
    d.click(34., 315.);
    assert_eq!(d.app.m.screen, Screen::Tools);
    d.click(34., 357.);
    d.click_label("New guideline");
    assert_eq!(d.app.m.screen.settings_section(), Some(Screen::Rules));
    d.click(34., 273.);
    d.click_label("Custom bridge");
    assert_eq!(d.app.m.screen.settings_section(), Some(Screen::Bridges));
    d.click(34., 820.);
    assert_eq!(d.app.m.screen, Screen::New);
    assert_eq!(d.app.m.field, "Billing");
    assert_eq!(d.app.m.value, "Check the exports");
}

#[test]
fn tool_permissions_are_staged_and_refresh_keeps_edits() {
    let mut d = Demo::new();
    d.click(65., 820.);
    d.click(92., 315.);
    assert_eq!(d.app.m.screen, Screen::Tools);
    assert_eq!(d.count_label("Off"), 7);
    d.click_label("Allow"); // Bash
    d.click_last_label("Off"); // linear
    d.click_label("Refresh");
    d.click_label("Refresh");
    assert_eq!(d.count_label("notion"), 1);
    d.click(92., 357.);
    d.click(92., 315.);
    assert!(d.app.m.tools.dirty());
    d.click_label("Save changes");
    assert!(!d.app.m.tools.dirty());
    d.click_label("Ask");
    assert!(d.app.m.tools.dirty());
    d.click_label("Discard");
    d.click_label("Allow");
    assert!(!d.app.m.tools.dirty());
    let linear = d
        .page_labels()
        .into_iter()
        .find(|(s, _)| s == "linear")
        .unwrap()
        .1;
    d.click(963., linear.y + 10.);
    assert!(!d.app.m.tools.dirty());
    d.click_label("Ask");
    d.frame(vec![Event::Key {
        key: Key::S,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::COMMAND,
    }]);
    assert!(!d.app.m.tools.dirty());
}

#[test]
fn proposed_edits_track_the_original() {
    let mut m = Model::default();
    m.change_rule(0, None);
    m.decide(4, Decision::Approved);
    assert_eq!(m.rules[1], m.proposals[4].draft);
    let mut m = Model::default();
    m.change_rule(2, Some("Local edit".into()));
    m.decide(4, Decision::Approved);
    assert_eq!(m.proposals[4].decision, Decision::Superseded);
    assert_eq!(m.rules[2], "Local edit");
}
#[test]
fn queue_rejection_reaches_thread() {
    let mut d = Demo::new();
    d.click(87., 93.);
    d.click_label("Reply in #payments");
    assert_eq!(d.app.m.screen, Screen::Review(0));
    d.click(404., 472.);
    assert_eq!(d.app.m.proposals[0].decision, Decision::Rejected);
    d.click(112., 273.);
    assert_eq!(d.app.m.screen, Screen::Thread);
    assert!(!d.app.m.pending(0));
}

#[test]
fn events_picker_moves_a_delivery_and_can_unlink_it() {
    let mut d = Demo::new();
    d.click(90., 133.);
    let payload = d.app.m.events[5].raw.3;
    assert_eq!(d.app.m.events[5].links, [1]);
    d.click(1040., 434.);
    d.click(1040., 475.);
    assert_eq!(d.app.m.events[5].links, [0]);
    assert!(d.app.m.linked_events(1).is_empty());
    assert_eq!(d.app.m.linked_events(0).last().unwrap().3, payload);
    d.click(1040., 434.);
    d.click(1040., 713.);
    assert!(d.app.m.events[5].links.is_empty());
    assert_eq!(d.app.m.events[5].raw.3, payload);
    assert_eq!(d.app.m.linked_events(0).len(), 3);
    d.click(1040., 434.);
    d.click(1040., 543.);
    assert_eq!(d.app.m.events[5].links, [2]);
}

#[test]
fn expanded_row_can_add_a_second_link() {
    let mut d = Demo::new();
    d.click(90., 133.);
    d.click(510., 434.);
    assert_eq!(d.app.m.expanded, Some(5));
    d.click(1040., 463.);
    d.click(1040., 504.);
    assert_eq!(d.app.m.events[5].links, [1, 0]);
    d.app.m.relink(5, Some(1), Some(0));
    assert_eq!(d.app.m.events[5].links, [1, 0]);
    d.app.m.relink(5, Some(1), Some(2));
    assert_eq!(d.app.m.events[5].links, [2, 0]);
}

#[test]
fn raw_events_keep_every_delivery_and_supersede_stale_suggestions() {
    let mut m = Model::default();
    assert_eq!(m.events.len(), 40);
    assert!(
        m.events
            .windows(2)
            .all(|rows| rows[0].raw.1 >= rows[1].raw.1)
    );
    assert_eq!(
        m.events
            .iter()
            .filter(|e| e.raw.2.starts_with("PAY-421"))
            .count(),
        9
    );
    m.create("New inbox".into());
    m.relink(2, None, Some(m.active));
    assert_eq!(m.proposals[3].decision, Decision::Superseded);
    m.decide(3, Decision::Approved);
    assert_eq!(m.streams.len(), 8);
    assert_eq!(m.linked_events(7).len(), 1);
    assert_eq!(m.events.len(), 40);
    let mut approved = Model::default();
    approved.decide(3, Decision::Approved);
    assert_eq!(approved.events.len(), 40);
    assert_eq!(approved.events[2].links, [7]);
}

#[test]
fn push_shows_destination_without_inline_code() {
    let mut d = Demo::new();
    for screen in [Screen::Review(1), Screen::Thread] {
        d.app.m.active = 1;
        d.app.m.go(screen);
        d.frame(vec![]);
        let mut out = d.ctx.run_ui(
            RawInput {
                screen_rect: Some(rect(0., 0., 1220., 850.)),
                ..Default::default()
            },
            |ui| d.app.show(ui),
        );
        out.textures_delta.clear();
        let text = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Text(t) => Some(t.galley.text()),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert!(text.contains(&"fix/webhook-retries"));
        assert!(text.contains(&"acme/hooks  ·  !284"));
        assert!(!text.iter().any(|line| line.contains("deliveries.contains")
            || line.contains("worker.rs")
            || line.contains("restart.rs")));
    }
}

#[test]
fn gitlab_mark_has_separate_ears_and_a_gold_chin() {
    let ctx = Context::default();
    for size in [16., 20., 23., 24., 26.] {
        let center = pos2(50., 50.);
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            icon(ui.painter(), "GitLab", center, size, Color32::WHITE);
        });
        out.textures_delta.clear();
        let mut paths = vec![];
        for shape in &out.shapes {
            if let Shape::Path(path) = &shape.shape {
                // Every filled polygon sent to egui must be convex.
                let mut points = path.points.iter().cycle().take(path.points.len() + 2);
                let mut a = *points.next().unwrap();
                let mut b = *points.next().unwrap();
                let mut turns = vec![];
                for &c in points {
                    turns.push((b - a).rot90().dot(c - b));
                    a = b;
                    b = c;
                }
                assert!(turns.iter().all(|&v| v >= -0.001) || turns.iter().all(|&v| v <= 0.001));
                paths.push(path);
            }
        }
        let color_at = |x: f32, y: f32| {
            let point = center + vec2(x, y) * size;
            paths
                .iter()
                .rev()
                .find(|path| {
                    let edges = path.points.iter().zip(path.points.iter().cycle().skip(1));
                    let mut sides = edges.map(|(&a, &b)| (b - a).rot90().dot(point - a));
                    sides.clone().all(|v| v >= 0.) || sides.all(|v| v <= 0.)
                })
                .map(|path| path.fill)
        };
        assert_eq!(color_at(0., -0.35), None);
        for sign in [-1., 1.] {
            assert_eq!(color_at(0.31 * sign, -0.35), Some(rgb(0xe24329)));
            assert_eq!(color_at(0.36 * sign, 0.04), Some(rgb(0xfc6d26)));
        }
        assert_eq!(color_at(0., 0.), Some(rgb(0xe24329)));
        assert_eq!(color_at(0., 0.39), Some(rgb(0xfca326)));
    }
}

#[test]
fn compact_workstream_events_expand_and_unlink_only_the_current_stream() {
    let mut d = Demo::new();
    let id = d
        .app
        .m
        .events
        .iter()
        .position(|e| e.raw.2 == "Maya Chen in #payments" && e.raw.1 == "09:37")
        .unwrap();
    d.app.m.relink(id, None, Some(1));
    d.click(1030., 34.);
    assert_eq!(d.app.m.screen, Screen::Events);
    d.click(535., 202.);
    assert_eq!(d.app.m.expanded, Some(id));
    assert_eq!(d.app.m.events[id].links, [0, 1]);
    d.click(1171., 202.);
    assert_eq!(d.app.m.expanded, None);
    assert_eq!(d.app.m.screen, Screen::Events);
    assert_eq!(d.app.m.events[id].links, [1]);
    assert_eq!(d.app.m.linked_events(0).len(), 2);
    assert!(
        d.app
            .m
            .linked_events(1)
            .iter()
            .any(|e| e.2 == "Maya Chen in #payments")
    );
    d.click(295., 34.);
    assert_eq!(d.app.m.screen, Screen::Thread);
}

#[test]
fn last_unlink_preserves_the_global_event_for_reassignment() {
    let mut d = Demo::new();
    d.click(100., 315.);
    d.click(1030., 34.);
    let n = d.app.m.events.len();
    let id = d
        .app
        .m
        .events
        .iter()
        .position(|e| e.links.contains(&1))
        .unwrap();
    d.click(1171., 144.);
    assert_eq!(d.app.m.screen, Screen::Events);
    assert!(d.app.m.linked_events(1).is_empty());
    assert_eq!(d.app.m.events.len(), n);
    assert!(d.app.m.events[id].links.is_empty());
    d.click(95., 133.);
    d.click(1040., 434.);
    d.click(1040., 509.);
    assert_eq!(d.app.m.events[id].links, [1]);
}

#[test]
fn wake_counts_each_source_and_wraps_as_one_link() {
    let mut d = Demo::new();
    let initial = "1 event from Sentry, 1 event from Slack, 1 event from Splunk woke Lead";
    assert!(d.page_labels().iter().any(|(s, _)| s == initial));
    let extra = d
        .app
        .m
        .events
        .iter()
        .position(|e| e.raw.0 == "Sentry" && e.raw.1 == "09:43")
        .unwrap();
    d.app.m.relink(extra, None, Some(0));
    let grouped = "2 events from Sentry, 1 event from Slack, 1 event from Splunk woke Lead";
    assert!(d.page_labels().iter().any(|(s, _)| s == grouped));
    d.app.m.relink(extra, Some(0), None);
    assert!(d.page_labels().iter().any(|(s, _)| s == initial));

    for source in ["Jira", "GitLab"] {
        let id = d
            .app
            .m
            .events
            .iter()
            .position(|e| e.raw.0 == source)
            .unwrap();
        d.app.m.relink(id, None, Some(0));
    }
    let wake = d
        .frame(vec![])
        .shapes
        .into_iter()
        .find_map(|s| match s.shape {
            Shape::Text(t) if t.galley.text().ends_with("woke Lead") => Some(t),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        wake.galley.text(),
        "1 event from Sentry, 1 event from Slack, 1 event from Splunk, 1 event from Jira, 1 event from GitLab woke Lead"
    );
    assert!(wake.galley.rows.len() > 1);
    let last = wake.galley.rows.last().unwrap().rect();
    d.click(wake.pos.x + last.right(), wake.pos.y + last.center().y);
    assert_eq!(d.app.m.screen, Screen::Events);
}

#[test]
fn long_thread_opens_at_latest_and_returns_to_a_specific_wake() {
    let mut d = Demo::new();
    d.click(100., 357.);
    assert_eq!(d.app.m.active, 2);
    assert_eq!(d.app.m.linked_events(2).len(), 16);
    let visible = |d: &mut Demo, label: &str| {
        d.page_labels()
            .iter()
            .any(|(s, p)| s == label && (69.0..710.0).contains(&p.y))
    };
    assert!(visible(&mut d, "09:44"));
    assert!(!visible(&mut d, "07:51"));
    d.frame(vec![Event::PointerMoved(pos2(680., 360.))]);
    d.frame(vec![
        Event::PointerMoved(pos2(680., 360.)),
        Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            phase: TouchPhase::Move,
            source: MouseWheelSource::Wheel,
            delta: vec2(0., 5400.),
            modifiers: Modifiers::NONE,
        },
    ]);
    for _ in 0..40 {
        d.frame(vec![]);
    }
    assert!(visible(&mut d, "07:51"));
    d.click_label("1 event from Jira, 1 event from GitLab woke Lead");
    assert_eq!(d.app.m.screen, Screen::Wake(0));
    assert!(visible(&mut d, "07:48"));
    assert!(visible(&mut d, "07:50"));
    assert!(!visible(&mut d, "09:40"));
    d.click(1171., 198.);
    assert_eq!(d.app.m.linked_events(2).len(), 15);
    d.click(295., 34.);
    assert_eq!(d.app.m.screen, Screen::Thread);
    assert!(visible(&mut d, "07:51"));
    assert!(visible(&mut d, "07:48"));
    assert!(!visible(&mut d, "07:50"));
    assert!(visible(&mut d, "1 event from Jira woke Lead"));
    d.app.m.streams[2].draft = "Any news from the reviewer?".into();
    d.click(1087., 789.);
    assert!(visible(&mut d, "Any news from the reviewer?"));
    assert!(visible(&mut d, "09:44"));
}

impl Demo {
    fn count_label(&mut self, label: &str) -> usize {
        self.page_labels()
            .iter()
            .filter(|(text, _)| text == label)
            .count()
    }

    // Bridge tabs and form fields can repeat a heading above them.
    fn click_last_label(&mut self, label: &str) {
        let (_, pos) = self
            .page_labels()
            .into_iter()
            .rfind(|(s, _)| s == label)
            .unwrap_or_else(|| panic!("Missing label {label}"));
        self.click(pos.x, pos.y);
    }

    fn replace_text(&mut self, text: &str) {
        self.frame(vec![
            Event::Key {
                key: Key::A,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::COMMAND,
            },
            Event::Text(text.into()),
        ]);
    }
}

#[test]
fn manual_scan_only_updates_enabled_scopes_and_respects_pause() {
    let mut d = Demo::new();
    d.app.m.go(Screen::Bridge(3));
    assert_eq!(d.count_label("Last scan failed"), 1);
    d.click_label("Pause bridge");
    d.click_label("Scan now");
    assert_eq!(d.count_label("Last scan failed"), 1);
    d.click_label("Resume bridge");
    d.click_last_label("Settings");
    d.click_label("payments-5xx");
    d.replace_text("api-errors");
    d.click_label("Save changes");
    assert_eq!(d.count_label("payments-5xx"), 0);
    assert_eq!(d.count_label("Awaiting first scan"), 1);
    d.click_label("Scan now");
    assert_eq!(d.count_label("Last scan complete"), 2);
    d.click_last_label("Settings");
    d.click_label("api-errors");
    d.replace_text("payments-5xx");
    d.click_label("Save changes");
    assert_eq!(d.count_label("Last scan failed"), 1);
    assert_eq!(d.count_label("Last scan complete"), 1);
}

#[test]
fn action_grants_require_confirmation_and_stay_with_their_bridge() {
    use bridges::Level;
    let mut d = Demo::new();
    d.app.m.go(Screen::Bridge(0));
    d.click_label("Actions");
    assert_eq!(d.count_label("Ask"), 3);
    assert_eq!(d.count_label("change.comment"), 0);
    // Local git.push only offers Ask or Never.
    assert_eq!(d.count_label("Countdown"), 2);
    assert_eq!(d.count_label("Always allow"), 2);
    d.click_label("Always allow");
    assert_eq!(d.app.m.bridges[0].actions[0].level, Level::Ask);
    d.click_label("Cancel");
    assert_eq!(d.app.m.bridges[0].actions[0].level, Level::Ask);
    d.click_label("Always allow");
    d.click_label("Set to Always allow");
    d.click_label("Requests");
    assert_eq!(d.count_label("Countdown"), 0);
    assert_eq!(d.count_label("Always allow"), 4);
    assert_eq!(d.count_label("change.diff"), 0);
    d.click_label("Never");
    d.app.m.go(Screen::Bridge(1));
    d.click_label("Actions");
    assert_eq!(d.app.m.bridges[1].actions[0].level, Level::Ask);
    assert_eq!(d.app.m.bridges[1].requests[0].level, Level::Always);
    d.app.m.go(Screen::Bridge(0));
    assert_eq!(d.app.m.bridges[0].actions[0].level, Level::Always);
    assert_eq!(d.app.m.bridges[0].actions[1].level, Level::Ask);
    assert_eq!(d.app.m.bridges[0].requests[0].level, Level::Never);
    assert_eq!(d.app.m.proposals[1].decision, Decision::Pending);
}

#[test]
fn countdown_validates_seconds_before_applying() {
    use bridges::Level;
    let mut d = Demo::new();
    d.app.m.go(Screen::Bridge(1));
    d.click_label("Actions");
    d.click_label("Countdown");
    for (old, invalid) in [("30", "0"), ("0", "3601"), ("3601", "3.5")] {
        d.click_label(old);
        d.replace_text(invalid);
        d.click_label("Set countdown");
        assert_eq!(d.app.m.bridges[1].actions[0].level, Level::Ask);
    }
    d.click_label("3.5");
    d.replace_text("3600");
    d.click_label("Set countdown");
    assert_eq!(d.app.m.bridges[1].actions[0].level, Level::Countdown(3600));
    d.click_label("3600 s");
    d.click_label("3600");
    d.replace_text("1");
    d.click_label("Set countdown");
    assert_eq!(d.app.m.bridges[1].actions[0].level, Level::Countdown(1));
}

#[test]
fn custom_bridge_has_no_invented_capabilities() {
    let mut d = Demo::new();
    d.app.m.go(Screen::Bridges);
    d.click_label("Custom bridge");
    d.app.m.field = "Example".into();
    d.app.m.value = "/example".into();
    d.click_label("Add bridge");
    assert_eq!(d.app.m.screen, Screen::Bridge(5));
    d.click_label("Scan now");
    assert_eq!(d.count_label("Scanned"), 0);
    for tab in ["Actions", "Requests"] {
        d.click_label(tab);
        assert_eq!(d.count_label("Always allow"), 0);
    }
    d.click_last_label("Settings");
    d.click_last_label("Example");
    d.replace_text("Custom");
    d.click_label("Save changes");
    assert_eq!(d.app.m.bridges[5].settings.name, "Custom");
}

#[test]
fn bridge_settings_validate_and_keep_permissions() {
    let mut d = Demo::new();
    d.app.m.go(Screen::Bridge(2));
    d.click_label("Actions");
    d.click_label("Never");
    d.click_last_label("Settings");
    d.click_label("5");
    d.replace_text("61");
    d.click_label("Save changes");
    assert_eq!(d.app.m.bridge_page.tab, bridges::Tab::Settings);
    d.click_label("61");
    d.replace_text("10");
    d.click_label("Save changes");
    assert_eq!(d.count_label("Scanning every 10 minutes"), 1);
    assert_eq!(d.app.m.bridges[2].actions[0].level, bridges::Level::Never);
    assert_eq!(d.app.m.bridges[4].actions[0].level, bridges::Level::Ask);
}

#[test]
fn bridge_tabs_fit_the_minimum_window_width() {
    let mut d = Demo::new();
    for i in 0..d.app.m.bridges.len() {
        d.app.m.go(Screen::Bridge(i));
        for tab in [
            bridges::Tab::Coverage,
            bridges::Tab::Settings,
            bridges::Tab::Actions,
            bridges::Tab::Requests,
        ] {
            d.app.m.bridge_page.tab = tab;
            let mut out = d.ctx.run_ui(
                RawInput {
                    screen_rect: Some(rect(0., 0., 960., 650.)),
                    ..Default::default()
                },
                |ui| d.app.show(ui),
            );
            out.textures_delta.clear();
            let mut labels = Vec::new();
            for shape in out.shapes {
                if let Shape::Text(text) = shape.shape
                    && text.pos.x > 264.
                {
                    let bounds = Rect::from_min_size(text.pos, text.galley.size());
                    assert!(
                        bounds.right() <= 960.,
                        "{tab:?} overflow at {}",
                        text.galley.text()
                    );
                    for (previous, other) in &labels {
                        assert!(
                            !bounds.shrink(1.).intersects(*previous),
                            "{tab:?} overlap between {other} and {}",
                            text.galley.text()
                        );
                    }
                    labels.push((bounds, text.galley.text().to_owned()));
                }
            }
        }
    }
}

impl Demo {
    fn remove_watch(&mut self, value: &str) {
        let (_, pos) = self
            .page_labels()
            .into_iter()
            .find(|(s, _)| s == value)
            .unwrap();
        self.click(1102., pos.y);
    }
}

#[test]
fn gitlab_projects_are_editable_and_account_scopes_are_automatic() {
    let mut d = Demo::new();
    d.app.m.go(Screen::Bridge(0));
    d.click_last_label("Settings");
    d.click_label("Add project");
    d.frame(vec![Event::Text("acme/platform/api".into())]);
    d.click_label("Save changes");
    assert_eq!(d.count_label("acme/platform/api"), 1);
    assert_eq!(d.count_label("Awaiting first scan"), 1);
    assert_eq!(d.count_label("Last scan complete"), 4);
    d.click_last_label("Settings");
    d.click_label("acme/hooks");
    d.replace_text("acme/../bad");
    d.click_label("Save changes");
    assert_eq!(d.app.m.bridge_page.tab, bridges::Tab::Settings);
    d.click_label("Discard");
    for project in ["acme/platform/api", "acme/hooks", "acme/sdk"] {
        d.remove_watch(project);
    }
    d.click_label("Save changes");
    assert_eq!(d.count_label("My merge requests"), 1);
    assert_eq!(d.count_label("Reviews for @alex"), 1);
    assert_eq!(d.count_label("Last scan complete"), 2);
    assert_eq!(d.count_label("Awaiting first scan"), 0);
}

#[test]
fn slack_channels_accept_ids_and_validate_before_saving() {
    let mut d = Demo::new();
    d.app.m.go(Screen::Bridge(1));
    d.click_last_label("Settings");
    d.click_label("Add channel");
    d.frame(vec![Event::Text("#support".into())]);
    d.click_label("Save changes");
    assert_eq!(d.app.m.bridge_page.tab, bridges::Tab::Settings);
    d.click_label("#support");
    d.replace_text("C06PAYM3NTS");
    assert_eq!(d.count_label("Already in the list."), 1);
    d.click_last_label("C06PAYM3NTS");
    d.replace_text("G0123456789");
    d.click_label("Watch my direct messages");
    d.click_label("Save changes");
    assert_eq!(d.count_label("Direct messages"), 0);
    assert_eq!(d.count_label("Mentions of @alex"), 1);
    assert_eq!(d.count_label("G0123456789"), 1);
    assert_eq!(d.count_label("Awaiting first scan"), 1);
    d.click_label("Scan now");
    assert_eq!(d.count_label("Last scan complete"), 4);
    d.app.m.go(Screen::Bridge(1));
    d.click_last_label("Settings");
    for channel in ["C06PAYM3NTS", "C06SDK24DEV", "G0123456789"] {
        d.remove_watch(channel);
    }
    d.click_label("Watch my mentions");
    d.click_label("Save changes");
    d.click_label("Scan now");
    assert_eq!(d.count_label("Scanned"), 0);
    assert_eq!(d.count_label("Last scan complete"), 0);
}

#[test]
fn jira_normalizes_project_keys_and_detects_duplicate_entries() {
    let mut d = Demo::new();
    d.app.m.go(Screen::Bridge(2));
    d.click_last_label("Settings");
    d.click_label("Add project");
    d.frame(vec![Event::Text("sdk".into())]);
    assert_eq!(d.count_label("Already in the list."), 1);
    d.click_label("sdk");
    d.replace_text(" pay ");
    d.click_label("Save changes");
    assert_eq!(d.count_label("PAY"), 1);
    assert_eq!(d.count_label("Awaiting first scan"), 1);
}

#[test]
fn pinned_hat_keeps_its_own_draft_messages_and_event_references() {
    let mut d = Demo::new();
    d.app.m.streams[0].draft = "Lead draft".into();
    d.click(110., 174.);
    assert_eq!(d.app.m.screen, Screen::SortingHat);
    d.click(390., 790.);
    assert_eq!(d.app.m.screen, Screen::HatAttach);
    d.click_label("Reference");
    assert_eq!(d.app.m.screen, Screen::SortingHat);
    assert!(d.app.m.hat.draft.contains("09:46"));
    d.click(100., 273.);
    assert_eq!(d.app.m.streams[0].draft, "Lead draft");
    d.click(230., 34.);
    assert!(d.app.small);
    d.click(34., 174.);
    assert_eq!(d.app.m.screen, Screen::SortingHat);
    d.click(480., 746.);
    d.replace_text("Where should this go?");
    d.frame(vec![Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    }]);
    assert!(d.app.m.hat.draft.is_empty());
    assert!(d.app.m.streams[0].messages.is_empty());
    assert_eq!(d.count_label("Where should this go?"), 1);
}

#[test]
fn sorting_batches_show_current_links_and_original_decisions() {
    let mut d = Demo::new();
    d.click(100., 174.);
    assert_eq!(d.count_label("38 processed"), 1);
    assert_eq!(d.count_label("2 waiting"), 1);
    assert_eq!(d.count_label("Waiting to sort"), 2);
    d.click_label("Batch 13");
    assert_eq!(d.count_label("Billing exports"), 1);
    d.click_label("Batch 13");
    d.app.m.relink(5, Some(1), Some(0));
    d.app.m.relink(5, None, Some(2));
    d.click_label("Jon Lee on !284");
    assert_eq!(d.count_label("I linked this to Webhook retries."), 1);
    assert_eq!(d.count_label("Checkout timeouts"), 1);
    d.click_label("SDK release 2.4");
    assert_eq!(d.app.m.screen, Screen::Thread);
    assert_eq!(d.app.m.active, 2);
    d.click(100., 174.);
    d.click_label("Invoice PDF failures");
    assert_eq!(d.app.m.screen, Screen::Review(3));
    d.click_label("Reject");
    d.click(100., 174.);
    assert_eq!(d.count_label("Proposal rejected"), 1);
}

#[test]
fn sorting_the_queue_updates_workstreams_once_and_preserves_manual_choices() {
    let mut d = Demo::new();
    d.click(100., 174.);
    d.click_label("Sort now");
    assert_eq!(d.count_label("40 processed"), 1);
    assert_eq!(d.count_label("0 waiting"), 1);
    assert_eq!(d.count_label("Sort now"), 0);
    assert_eq!(d.app.m.linked_events(0).len(), 4);
    assert_eq!(d.app.m.linked_events(1).len(), 2);
    d.app.m.sort_next(9. * 3600. + 47. * 60.);
    assert_eq!(d.app.m.events[0].links, [0]);
    assert_eq!(d.app.m.events[1].links, [1]);
    let mut d = Demo::new();
    d.app.m.relink(0, None, Some(2));
    d.click(100., 174.);
    assert_eq!(d.count_label("1 waiting"), 1);
    assert_eq!(d.count_label("Sorted manually"), 1);
    d.app.m.relink(1, None, Some(3));
    assert_eq!(d.count_label("Next batch"), 0);
    let m = &mut d.app.m;
    m.relink(1, Some(3), None);
    m.sort_next(9. * 3600. + 47. * 60.);
    assert_eq!(m.events[0].links, [2]);
    assert!(m.events[1].links.is_empty());
}

#[test]
fn countdown_runs_while_away_and_sorts_without_changing_the_open_page() {
    let mut d = Demo::new();
    let at = |d: &mut Demo, time| {
        let mut out = d.ctx.run_ui(
            RawInput {
                time: Some(time),
                screen_rect: Some(rect(0., 0., 960., 650.)),
                ..Default::default()
            },
            |ui| d.app.show(ui),
        );
        out.textures_delta.clear();
        out
    };
    d.app.m.go(Screen::SortingHat);
    at(&mut d, 1.);
    let out = at(&mut d, 1.5);
    assert!(
        out.viewport_output[&ViewportId::ROOT].repaint_delay
            <= std::time::Duration::from_millis(500)
    );
    let labels = out
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            Shape::Text(t) if t.pos.x > 264. => Some((t.galley.text(), t.pos)),
            _ => None,
        })
        .collect::<Vec<_>>();
    for text in ["Batch 14", "Sorting in 2:59", "Sort now"] {
        assert!(
            labels
                .iter()
                .any(|(s, p)| *s == text && (69.0..510.).contains(&p.y)),
            "{text} must be visible"
        );
    }
    d.app.m.go(Screen::AllEvents);
    d.app.m.expanded = Some(3);
    at(&mut d, 179.99);
    assert!(d.app.m.events[0].links.is_empty());
    at(&mut d, 180.);
    assert_eq!(d.app.m.screen, Screen::AllEvents);
    assert_eq!(d.app.m.expanded, Some(3));
    assert_eq!(d.app.m.events[0].links, [0]);
    assert_eq!(d.app.m.events[1].links, [1]);
    d.app.m.go(Screen::SortingHat);
    assert_eq!(d.count_label("09:49"), 1);
    assert_eq!(d.count_label("Next batch"), 0);
    assert_eq!(d.count_label("0 waiting"), 1);
}
