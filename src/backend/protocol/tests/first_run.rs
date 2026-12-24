//! The setup of a new profile with real bridge servers, and events that arrive at its very end.
use super::{lab::*, *};
use crate::{
    history::Lookback,
    setup::{Move, Setup, Step},
};
use eframe::egui;
use std::collections::BTreeSet;

/// A Sorting Hat that finds no place for anything, and notes what it was asked about.
const SORTER: &str = r##"#!/usr/bin/env python3
import json, pathlib, sys
if "--version" in sys.argv:
    print("2.1.354 (Claude Code)")
    sys.exit()
data = json.loads(sys.stdin.read())
assert data["role"] == "Sort"
ids = [e["id"] for e in data["events"]]
rows = [dict(event=i, links=[], reason="No match", proposal_key="", propose="", group="") for i in ids]
with open(pathlib.Path.home() / "sorted", "a") as f:
    f.write(json.dumps(dict(ids=ids, rules=[g["text"] for g in data["guidelines"]])) + "\n")
print(json.dumps(dict(type="result", subtype="success", is_error=False, structured_output=dict(text="", routing=rows))))
"##;

fn in_setup(lab: &mut Lab, step: Step, tools: Vec<Source>) {
    assert!(lab.app.change(|s| {
        s.setup = Setup {
            step,
            tools,
            ..Setup::first()
        };
        s.follow_setup();
        s.refresh_deadline();
        Ok(())
    }));
}

#[test]
fn deliveries_that_race_with_the_end_of_the_setup_are_sorted_once() {
    if !crate::backend::tests::isolated_cli(
        "backend::protocol::tests::first_run::deliveries_that_race_with_the_end_of_the_setup_are_sorted_once",
        SORTER,
        "",
    ) {
        return;
    }
    let mut lab = Lab::new(World::default());
    let real = slack_bridge::SlackBridge::new();
    let (slack, _) = lab.join(Source::Slack, real, |_| Answered::events(vec![]));
    let mut rules = 0;
    // The end comes before the first of them, among them, and after the last.
    for (round, end) in [0, 1, 7, 12].into_iter().enumerate() {
        in_setup(&mut lab, Step::Discover, vec![]);
        // A later round isn't slowed down by the batch of the one before.
        assert!(lab.app.change(|s| {
            s.batches = Default::default();
            Ok(())
        }));
        let old: BTreeSet<_> = lab.app.state.events.iter().map(|e| e.id).collect();
        let fresh = |s: &State| {
            let new = s.events.iter().filter(|e| !old.contains(&e.id));
            new.cloned().collect::<Vec<_>>()
        };
        let mut found: Vec<_> = (0..12)
            .map(|n| {
                let mut e = message(round as u32 * 12 + n, "Any news?");
                e["mentions_me"] = json!(n % 5 == 0);
                e
            })
            .collect();
        // The bridge delivers one of them twice.
        found.push(found[3].clone());
        lab.flood(slack, found);
        lab.until("the first deliveries", |s| fresh(s).len() >= end);
        assert!(lab.app.state.tasks.iter().all(|t| terminal(&t.status)));
        assert_eq!(lab.app.state.sort_at, None);
        // What a confirmation does: the guideline and the end in one transaction.
        rules += 1;
        assert!(lab.app.change(|s| {
            s.command(Command::Guideline {
                scope: GuidelineScope::sorting_hat(),
                id: 0,
                revision: 0,
                name: String::new(),
                text: Some(format!("Rule {rules}")),
            })?;
            s.end_setup(Some(Default::default()));
            Ok(())
        }));
        lab.until("the other deliveries", |s| fresh(s).len() == 12);
        assert!(lab.app.state.sort_at.is_some());
        // The usual twenty seconds later.
        assert!(lab.app.change(|s| {
            for e in &mut s.events {
                e.received -= 60;
            }
            Ok(())
        }));
        let before = std::fs::read_to_string(home().join("sorted")).unwrap_or_default();
        lab.run_until("the first batch", |lab| {
            fresh(&lab.app.state).iter().all(|e| !e.pending)
        });
        let said = std::fs::read_to_string(home().join("sorted")).unwrap();
        let batches: Vec<Value> = said
            .lines()
            .skip(before.lines().count())
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let ids = batches.iter().flat_map(|b| b["ids"].as_array().unwrap());
        let ids: Vec<_> = ids.map(|id| id.as_u64().unwrap()).collect();
        let all: Vec<_> = fresh(&lab.app.state).iter().map(|e| e.id).collect();
        assert_eq!(ids, all, "after {end}");
        assert_eq!(batches[0]["rules"].as_array().unwrap().len(), rules);
        let decided = lab.app.state.batches.iter().flat_map(|b| &b.decisions);
        assert_eq!(decided.count(), 12);
    }
}

#[test]
fn a_service_that_connects_again_in_the_setup_keeps_its_connection() {
    if !child("first_run::a_service_that_connects_again_in_the_setup_keeps_its_connection") {
        return;
    }
    let mut lab = Lab::new(World::default());
    in_setup(&mut lab, Step::Connect, vec![Source::GitLab, Source::Slack]);
    let id = lab.gitlab;
    assert_eq!(lab.app.state.setup.connected, [(Source::GitLab, id)]);
    let saved = |lab: &Lab| {
        let c = lab.app.state.connection(id).unwrap();
        c.wire.as_ref().unwrap().settings.clone()
    };
    let url = json!(saved(&lab).unwrap().values)["base_url"].clone();
    let put = |project: &str| {
        let put = json!({"base_revision":"r0","values":{
            "base_url":url,"projects":[project],"request_budget_per_min":1200,"interval_minutes":60}});
        serde_json::from_value(put).unwrap()
    };
    // The form is the one for a new connection, with the token as it is.
    let (name, days) = ("GitLab".to_owned(), Lookback::Days(30));
    lab.app
        .connect(Source::GitLab, name.clone(), None, put("pay/web"), days);
    assert_eq!(lab.app.state.notice, "");
    // A second click while that is on its way.
    lab.app
        .connect(Source::GitLab, name.clone(), None, put("pay/api"), days);
    assert!(lab.app.state.notice.contains("still starting"));
    lab.until("the new settings", |s| {
        let c = s.connection(id).unwrap();
        let w = c.wire.as_ref().unwrap();
        w.settings.is_some() && c.scopes.iter().any(|s| s.contains("pay/web"))
    });
    let s = &lab.app.state;
    assert_eq!(s.connections.len(), 1);
    assert_eq!(s.setup.connected, [(Source::GitLab, id)]);
    // It had signed in with nothing from before. The new choice reaches further back.
    let h = &s.connections[0].history;
    let back = h.sort_from.unwrap() - h.from.unwrap();
    assert!((29 * 86_400..=30 * 86_400).contains(&back), "{back}");
    assert!(h.running);
    assert!(lab.app.change(|s| s.command(Command::Setup(Move::Next))));
    assert_eq!(lab.app.state.setup.tool(), Some(Source::Slack));

    // Outside a setup it is refused as before.
    assert!(lab.app.change(|s| s.command(Command::Setup(Move::Skip))));
    lab.app
        .connect(Source::GitLab, name, None, put("pay/api"), days);
    let notice = &lab.app.state.notice;
    assert!(notice.contains("already exists"), "{notice}");
    assert_eq!(lab.app.state.connections.len(), 1);
}

/// The window over a real coordinator that runs real bridges.
struct Window {
    lab: Lab,
    ctx: Context,
    live: crate::live::Live,
}
impl Window {
    fn frame(&mut self, events: Vec<egui::Event>) -> Vec<(String, egui::Pos2)> {
        let size = egui::vec2(1220., 850.);
        let input = egui::RawInput {
            events,
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)),
            ..Default::default()
        };
        let state = self.lab.app.state.clone();
        let mut asked = vec![];
        let mut out = self.ctx.run_ui(input, |ui| {
            self.live.show(ui, &state, &mut |c| asked.push(c));
        });
        out.textures_delta.clear();
        for c in asked {
            match c {
                Command::ConnectBuiltin {
                    source,
                    name,
                    previous,
                    settings,
                    history,
                } => self
                    .lab
                    .app
                    .connect(source, name, previous, *settings, history),
                c => _ = self.lab.app.change(|s| s.command(c)),
            }
        }
        let texts = out.shapes.into_iter().filter_map(|s| match s.shape {
            egui::Shape::Text(t) => {
                Some((t.galley.text().to_owned(), t.pos + t.galley.size() / 2.))
            }
            _ => None,
        });
        texts.collect()
    }
    fn wait(&mut self, text: &str) -> egui::Pos2 {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let texts = self.frame(vec![]);
            if let Some((_, at)) = texts.iter().find(|(t, _)| t.contains(text)) {
                return *at;
            }
            assert!(Instant::now() < end, "no {text:?} in {texts:?}");
            self.lab.turn();
        }
    }
    fn press(&mut self, name: &str) {
        let pos = self.wait(name);
        for pressed in [true, false] {
            let button = egui::PointerButton::Primary;
            let modifiers = Default::default();
            self.frame(vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton {
                    pos,
                    button,
                    pressed,
                    modifiers,
                },
            ]);
        }
    }
}

#[test]
fn the_window_follows_a_bridge_until_it_has_signed_in() {
    if !child("first_run::the_window_follows_a_bridge_until_it_has_signed_in") {
        return;
    }
    let mut lab = Lab::new(World::default());
    in_setup(&mut lab, Step::Connect, vec![Source::GitLab, Source::Slack]);
    let id = lab.gitlab;
    let ctx = Context::default();
    crate::ui::setup(&ctx);
    let live = crate::live::Live::new(&ctx);
    let mut w = Window { lab, ctx, live };
    w.wait("GitLab is connected");
    w.lab.world.lock().unwrap().refuses = Some((String::new(), 401));
    for name in ["Change settings", "Save and continue"] {
        w.press(name);
    }
    w.wait("Connecting to GitLab");
    // It was signed in before, and that isn't what counts.
    w.wait("GitLab refused the token: set a new one");
    let tool = |w: &Window| w.lab.app.state.setup.tool();
    assert_eq!(tool(&w), Some(Source::GitLab));
    w.lab.world.lock().unwrap().refuses = None;
    w.press("Save and continue");
    w.wait("Connect Slack");
    assert_eq!(tool(&w), Some(Source::Slack));
    let connections = &w.lab.app.state.connections;
    assert_eq!((connections.len(), connections[0].id), (1, id));
}
