//! A card in each state, drawn by the app's own code from `fixtures/app/card-states.json` at the
//! places frame `sheet-card-states` has them, so the two can be laid over each other:
//! `cargo run -p armageddon --example card-states` (with `TZ=UTC`, as the frame's times are).
//! Rejected and dismissed, which the frame hasn't, are in a row under its height.
//! Pass `--bridge-changes` to compare withdrawal and refusal copy for the same action.

use std::path::Path;

use armageddon::inbox::card::{Card, Size};
use armageddon::theme::States;
use armageddon::ui::{StyledExt as _, text};
use armageddon::{app, chrome, clock::Clock, fixture};
use armageddon_proto::local_api::{ApiError, ApiErrorCode, ProposalState, wire::BridgeChange};
use gpui::{
    App, AppContext as _, Context, Entity, IntoElement, ParentElement as _, Render, Styled as _,
    Window, div, px,
};
use gpui_component::{ActiveTheme as _, Root, h_flex, v_flex};

const WIDTH: f32 = 1440.;
/// The frame's 1720, and the row under it.
const HEIGHT: f32 = 2040.;
const FRAME_HEIGHT: f32 = 1720.;
const PADDING_X: f32 = 56.;
/// `.specs`: two equal columns, 48 apart, rows 40 apart.
const HALF: f32 = (WIDTH - 2. * PADDING_X - 48.) / 2.;

/// Each place on the sheet: its label, and the fixture's proposal it draws (the pending one
/// twice: the second being edited).
const SPECS: [(&str, usize); 12] = [
    ("Pending", 0),
    ("Editing", 0),
    ("Countdown", 1),
    ("Sending", 2),
    ("Sent", 3),
    ("Failed", 4),
    ("Not sent: conditions changed", 5),
    ("Unknown outcome", 6),
    ("Stale", 11),
    ("Expired", 7),
    ("Deferred", 8),
    ("Hidden by a rule", 12),
];
const BELOW: [(&str, usize); 2] = [("Rejected", 9), ("Dismissed", 10)];

struct Sheet {
    cards: Vec<(&'static str, Entity<Card>)>,
    below: Vec<(&'static str, Entity<Card>)>,
}

impl Render for Sheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let spec = |(label, card): &(&'static str, Entity<Card>)| {
            v_flex()
                .w(px(HALF))
                .flex_none()
                .child(text(12., 500, muted, *label).mb(px(8.)))
                .child(card.clone())
        };
        let rows = |cards: &[(&'static str, Entity<Card>)]| {
            cards
                .chunks(2)
                .map(|pair| {
                    h_flex()
                        .items_start()
                        .gap(px(48.))
                        .children(pair.iter().map(spec))
                })
                .collect::<Vec<_>>()
        };
        let line = States::current(cx).border_strong.0;
        v_flex()
            .size_full()
            .window_text(cx)
            .bg(theme.background)
            .child(
                v_flex()
                    .h(px(FRAME_HEIGHT))
                    .flex_none()
                    .px(px(PADDING_X))
                    .py(px(48.))
                    .child(text(22., 600, fg, "Card states"))
                    .child(
                        text(
                            13.,
                            400,
                            muted,
                            "The state takes the place of the buttons. One line says what \
                             happened; one button does the next thing.",
                        )
                        .mt(px(4.))
                        .max_w(px(720.)),
                    )
                    .child(
                        v_flex()
                            .mt(px(40.))
                            .gap(px(40.))
                            .children(rows(&self.cards)),
                    ),
            )
            .child(div().h(px(1.)).bg(line))
            .child(
                v_flex()
                    .px(px(PADDING_X))
                    .py(px(40.))
                    .gap(px(40.))
                    .children(rows(&self.below)),
            )
    }
}

fn main() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app/card-states.json");
    let fixture = match fixture::load(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("card-states: {e}");
            return;
        }
    };
    gpui_platform::application()
        .with_assets(armageddon::assets::Assets)
        .run(move |cx: &mut App| {
            if let Err(e) = app::init(Clock::Fixed(fixture.now), cx) {
                eprintln!("card-states: {e:#}");
                cx.quit();
                return;
            }
            let options = chrome::options("Card states", WIDTH, HEIGHT, (WIDTH, 800.), cx);
            let api = fixture.api.clone();
            cx.open_window(options, move |window, cx| {
                armageddon::theme::follow_system(window, cx);
                let mut make = |specs: &[(&'static str, usize)]| {
                    specs
                        .iter()
                        .filter_map(|(label, n)| {
                            let proposal = api.proposals.get(*n)?.clone();
                            let card =
                                cx.new(|cx| Card::new(proposal, &api.bridges, Size::Compact, cx));
                            Some((*label, card))
                        })
                        .collect::<Vec<_>>()
                };
                let (cards, below) = if std::env::args().any(|a| a == "--bridge-changes") {
                    let mut cards = Vec::new();
                    for (label, reason) in [
                        ("Removed", BridgeChange::Removed),
                        ("Account changed", BridgeChange::SenderChanged),
                        ("After upgrade", BridgeChange::UpgradeReview),
                    ] {
                        let Some(mut p) = api.proposals.first().cloned() else {
                            break;
                        };
                        p.brief.state = ProposalState::Withdrawn {
                            at: fixture.now.into(),
                            bridge_change: Some(reason.clone()),
                        };
                        p.brief.needs_you = false;
                        let card = cx.new(|cx| Card::new(p, &api.bridges, Size::Compact, cx));
                        cards.push((label, card));
                        let Some(p) = api.proposals.get(10).cloned() else {
                            break;
                        };
                        let mut error = ApiError::new(ApiErrorCode::Conflict, "diagnostic-canary");
                        error.details.bridge_change = Some(reason);
                        let message = armageddon::inbox::words::refused(
                            &armageddon::api::client::CallError::Api(error),
                        );
                        let card = cx.new(|cx| Card::new(p, &api.bridges, Size::Compact, cx));
                        card.update(cx, |card, cx| card.set_refusal(Some(message), cx));
                        cards.push(("Restore refused", card));
                    }
                    (cards, Vec::new())
                } else {
                    let cards = make(&SPECS);
                    let below = make(&BELOW);
                    if let Some((_, editing)) = cards.get(1) {
                        editing.update(cx, |card, cx| card.edit(window, cx));
                    }
                    (cards, below)
                };
                let sheet = cx.new(|_| Sheet { cards, below });
                cx.new(|cx| Root::new(sheet, window, cx))
            })
            .detach();
        });
}
