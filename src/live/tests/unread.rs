//! The app, started by a program or from a terminal that is gone by now.
use super::start::Window;
use std::{fs::File, io, process::Command};

#[test]
fn a_start_error_is_shown_when_nobody_reads_stderr() {
    const CHILD: &str = "ARMAGEDDON_TEST_UNREAD";
    if std::env::var_os(CHILD).is_some() {
        let dir = tempfile::tempdir().unwrap();
        let lock = File::create(dir.path().join("workspace.lock")).unwrap();
        lock.try_lock().unwrap();
        Window::open(dir.path()).wait("This workspace is already open.");
        println!("The window shows it");
        return;
    }
    let (reader, stderr) = io::pipe().unwrap();
    drop(reader);
    let test = "live::tests::unread::a_start_error_is_shown_when_nobody_reads_stderr";
    let child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CHILD, "1")
        .stderr(stderr)
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&child.stdout);
    assert!(child.status.success(), "{said}");
    assert!(said.contains("The window shows it"), "{said}");
}

#[test]
fn collapsed_sidebar_workstream_waiting_dot_avoids_sprite() {
    use super::*;
    use domain::{Proposal, Workspace};

    let mut s = State {
        next: 10,
        streams: vec![Workspace {
            id: 5,
            name: "Investigate".into(),
            ..Default::default()
        }]
        .into(),
        proposals: vec![Proposal {
            id: 9,
            stream: 5,
            ..Default::default()
        }]
        .into(),
        ..Default::default()
    };
    let mut h = Harness::new(std::mem::take(&mut s));
    h.live.small = true;

    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..Default::default()
    };
    let mut output = h.ctx.run_ui(input, |ui| {
        h.live
            .show(ui, &h.state, &mut |command| h.commands.push(command))
    });
    output.textures_delta.clear();

    let t = Theme::new(false);
    let orange_dots: Vec<_> = output
        .shapes
        .iter()
        .filter_map(|s| match s.shape {
            Shape::Circle(c) if c.fill == t.orange => Some((c.center, c.radius)),
            _ => None,
        })
        .collect();

    // Workstream row starts at y = 252., cy = 273., dot at (47., cy - 9.) = (47., 264.) with r = 3.
    let expected_center = pos2(47., 264.);
    let dot = orange_dots
        .iter()
        .find(|(center, _)| center.y > 200.)
        .copied()
        .unwrap_or_else(|| panic!("missing workstream waiting dot in {orange_dots:?}"));
    assert_eq!(dot.0, expected_center);
    assert_eq!(dot.1, 3.);
    // Sprite is centered at x = 34. (width ~14px, right edge ~41.); dot left edge is 44.
    assert!(dot.0.x - dot.1 > 41.);
}

#[test]
fn workstream_settings_gear_toggles_back_without_wiping_folder() {
    use super::*;
    use domain::Workspace;

    let mut h = Harness::new(State {
        next: 7,
        streams: vec![Workspace {
            id: 5,
            name: "Investigate".into(),
            folder: "/original".into(),
            ..Default::default()
        }]
        .into(),
        ..Default::default()
    });
    assert_eq!(h.live.screen, Chat(5));

    // Gear button rect: rect(w - 25. - 34., 17., 34., 34.) -> center (w - 42., 34.)
    let gear = pos2(h.size.x - 42., 34.);
    h.click(gear);
    assert_eq!(h.live.screen, Workspace(5));
    assert_eq!(h.live.folder, "/original");

    h.live.folder = "/unsaved/edit".into();
    h.click(gear);
    assert_eq!(h.live.screen, Chat(5));
    assert_eq!(h.live.folder, "/unsaved/edit");
}

#[test]
fn sorting_hat_shows_waiting_dot_in_expanded_and_collapsed_sidebar() {
    use super::*;
    use domain::Proposal;

    let mut h = Harness::new(State {
        next: 10,
        proposals: vec![Proposal {
            id: 9,
            stream: 0,
            ..Default::default()
        }]
        .into(),
        ..Default::default()
    });
    let t = Theme::new(false);
    let dots = |h: &mut Harness| {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
            ..Default::default()
        };
        let mut output = h.ctx.run_ui(input, |ui| {
            h.live
                .show(ui, &h.state, &mut |command| h.commands.push(command))
        });
        output.textures_delta.clear();
        output
            .shapes
            .into_iter()
            .filter_map(|s| match s.shape {
                Shape::Circle(c) if c.fill == t.orange => Some((c.center, c.radius)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };

    // Expanded sidebar (w = 264., The Sorting Hat cy = 174.)
    let expanded = dots(&mut h);
    assert!(
        expanded.contains(&(pos2(239., 174.), 3.5)),
        "missing expanded Sorting Hat dot in {expanded:?}"
    );

    // Collapsed sidebar (w = 68., The Sorting Hat cy = 174.)
    h.live.small = true;
    let collapsed = dots(&mut h);
    assert!(
        collapsed.contains(&(pos2(47., 165.), 3.)),
        "missing collapsed Sorting Hat dot in {collapsed:?}"
    );
}

#[test]
fn task_row_places_status_tightly_after_role_label() {
    use super::*;
    use domain::{Task, Workspace};

    let mut h = Harness::new(State {
        next: 10,
        streams: vec![Workspace {
            id: 5,
            name: "Checkout".into(),
            ..Default::default()
        }]
        .into(),
        tasks: vec![Task {
            id: 8,
            stream: 5,
            role: "Lead".into(),
            status: "Failed".into(),
            ..Default::default()
        }]
        .into(),
        ..Default::default()
    });
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..Default::default()
    };
    let mut output = h.ctx.run_ui(input, |ui| {
        h.live
            .show(ui, &h.state, &mut |command| h.commands.push(command))
    });
    output.textures_delta.clear();

    let mut role_right = None;
    let mut status_left = None;
    for shape in &output.shapes {
        if let Shape::Text(t) = &shape.shape {
            match t.galley.text() {
                "Lead" => role_right = Some(t.pos.x + t.galley.size().x),
                "Failed" => status_left = Some(t.pos.x),
                _ => {}
            }
        }
    }
    let gap = status_left.expect("missing Failed") - role_right.expect("missing Lead");
    assert!(
        (10.0..=16.0).contains(&gap),
        "expected tight ~12px gap between role and status, got {gap}"
    );
}

#[test]
fn header_count_badges_have_breathing_room_after_labels() {
    use super::*;
    use domain::Workspace;

    let mut h = Harness::new(State {
        next: 10,
        streams: vec![Workspace {
            id: 5,
            name: "Checkout".into(),
            ..Default::default()
        }]
        .into(),
        ..Default::default()
    });
    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..Default::default()
    };
    let mut output = h.ctx.run_ui(input, |ui| {
        h.live
            .show(ui, &h.state, &mut |command| h.commands.push(command))
    });
    output.textures_delta.clear();

    let t = Theme::new(false);
    let badge_rects: Vec<Rect> = output
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            Shape::Rect(r) if r.fill == t.hover && (r.rect.height() - 20.).abs() < 0.5 => {
                Some(r.rect)
            }
            _ => None,
        })
        .collect();
    assert_eq!(badge_rects.len(), 3, "expected a badge for each page");

    for label_text in ["Events", "Agents", "Notes"] {
        let label_right = output
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Text(text) if text.galley.text() == label_text && text.pos.y < 60. => {
                    Some(text.pos.x + text.galley.size().x)
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing header label {label_text}"));
        let badge = badge_rects
            .iter()
            .filter(|r| r.left() > label_right)
            .min_by(|a, b| a.left().total_cmp(&b.left()))
            .unwrap_or_else(|| panic!("missing badge after {label_text}"));
        let gap = badge.left() - label_right;
        assert!(
            (7.0..=10.0).contains(&gap),
            "expected ~8px gap between {label_text} and its badge, got {gap}"
        );
    }
}

#[test]
fn expanded_sidebar_marks_running_lead_and_shifts_left_of_waiting_dot() {
    use super::*;
    use domain::{Proposal, Task, Workspace};

    let mut h = Harness::new(State {
        next: 20,
        streams: vec![
            Workspace {
                id: 5,
                name: "Running only".into(),
                ..Default::default()
            },
            Workspace {
                id: 6,
                name: "Running and waiting".into(),
                ..Default::default()
            },
            Workspace {
                id: 7,
                name: "Not running lead".into(),
                ..Default::default()
            },
        ]
        .into(),
        proposals: vec![Proposal {
            id: 9,
            stream: 6,
            ..Default::default()
        }]
        .into(),
        tasks: vec![
            Task {
                id: 10,
                stream: 0,
                role: "Sort".into(),
                status: "Running".into(),
                ..Default::default()
            },
            Task {
                id: 11,
                stream: 5,
                role: "Lead".into(),
                status: "Using Read".into(),
                ..Default::default()
            },
            Task {
                id: 12,
                stream: 6,
                role: "Lead".into(),
                status: "Waiting for permission".into(),
                ..Default::default()
            },
            Task {
                id: 13,
                stream: 7,
                role: "Subagent".into(),
                status: "Running".into(),
                ..Default::default()
            },
            Task {
                id: 14,
                stream: 7,
                role: "Lead".into(),
                status: "Queued".into(),
                ..Default::default()
            },
        ]
        .into(),
        ..Default::default()
    });

    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..Default::default()
    };
    let mut output = h.ctx.run_ui(input, |ui| {
        h.live
            .show(ui, &h.state, &mut |command| h.commands.push(command))
    });
    output.textures_delta.clear();

    let dots_near = |cy: f32| -> Vec<Pos2> {
        output
            .shapes
            .iter()
            .filter_map(|s| match s.shape {
                Shape::Circle(c)
                    if (c.radius - 1.6).abs() < 0.05 && (c.center.y - cy).abs() < 5. =>
                {
                    Some(c.center)
                }
                _ => None,
            })
            .collect()
    };

    // Sorting Hat (cy = 174.) running without waiting dot -> centered at x = 236.
    let hat_dots = dots_near(174.);
    assert_eq!(
        hat_dots.len(),
        3,
        "expected 3 Sorting Hat dots: {hat_dots:?}"
    );
    assert_eq!(
        hat_dots.iter().map(|p| p.x).collect::<Vec<_>>(),
        vec![231., 236., 241.]
    );

    // Stream 5 (cy = 273.) running only -> centered at x = 236.
    let running_only = dots_near(273.);
    assert_eq!(
        running_only.len(),
        3,
        "expected 3 dots for stream 5: {running_only:?}"
    );
    assert_eq!(
        running_only.iter().map(|p| p.x).collect::<Vec<_>>(),
        vec![231., 236., 241.]
    );

    // Stream 6 (cy = 315.) running + waiting -> shifted left to x = 221., clear of orange dot at 239.
    let both = dots_near(315.);
    assert_eq!(both.len(), 3, "expected 3 dots for stream 6: {both:?}");
    assert_eq!(
        both.iter().map(|p| p.x).collect::<Vec<_>>(),
        vec![216., 221., 226.]
    );
    let t = Theme::new(false);
    assert!(output.shapes.iter().any(|s| matches!(
        s.shape,
        Shape::Circle(c) if c.fill == t.orange && c.center == pos2(239., 315.)
    )));

    // Stream 7 (cy = 357.) has only a running Subagent and a Queued Lead -> no thinking dots.
    assert!(dots_near(357.).is_empty());

    // Running indicator schedules a repaint for the wave animation.
    let delay = output
        .viewport_output
        .get(&ViewportId::ROOT)
        .map(|v| v.repaint_delay)
        .unwrap_or(Duration::MAX);
    assert!(
        delay <= Duration::from_millis(50),
        "expected <= 50ms repaint, got {delay:?}"
    );
}

#[test]
fn collapsed_sidebar_places_running_dots_below_sprite_away_from_waiting_dot() {
    use super::*;
    use domain::{Proposal, Task, Workspace};

    let mut h = Harness::new(State {
        next: 15,
        streams: vec![Workspace {
            id: 5,
            name: "Investigate".into(),
            ..Default::default()
        }]
        .into(),
        proposals: vec![Proposal {
            id: 9,
            stream: 5,
            ..Default::default()
        }]
        .into(),
        tasks: vec![Task {
            id: 10,
            stream: 5,
            role: "Lead".into(),
            status: "Running".into(),
            ..Default::default()
        }]
        .into(),
        ..Default::default()
    });
    h.live.small = true;

    let input = RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, h.size)),
        ..Default::default()
    };
    let mut output = h.ctx.run_ui(input, |ui| {
        h.live
            .show(ui, &h.state, &mut |command| h.commands.push(command))
    });
    output.textures_delta.clear();

    let t = Theme::new(false);
    // Orange waiting dot stays in the top-right corner at (47., 264.).
    assert!(output.shapes.iter().any(|s| matches!(
        s.shape,
        Shape::Circle(c) if c.fill == t.orange && c.center == pos2(47., 264.) && c.radius == 3.
    )));

    // Mini 3-dot wave sits centered below the sprite around (34., 284.), well below the orange dot.
    let mini_dots: Vec<Pos2> = output
        .shapes
        .iter()
        .filter_map(|s| match s.shape {
            Shape::Circle(c) if (c.radius - 1.25).abs() < 0.05 && c.center.y > 270. => {
                Some(c.center)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        mini_dots.len(),
        3,
        "expected 3 mini dots below sprite: {mini_dots:?}"
    );
    assert_eq!(
        mini_dots.iter().map(|p| p.x).collect::<Vec<_>>(),
        vec![29.5, 34., 38.5]
    );
    assert!(
        mini_dots.iter().all(|p| (281.0..=285.0).contains(&p.y)),
        "expected mini dots below sprite (y ~282..284), got {mini_dots:?}"
    );
}
