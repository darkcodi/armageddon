//! Every kind's preview, drawn by the app's own code from `fixtures/app/cards.json` at the
//! places frame `sheet-previews` has them, so the two can be laid over each other:
//! `cargo run -p armageddon --example previews` (with `TZ=UTC`, as the frame's times are).

use std::path::Path;

use armageddon::inbox::preview::{self, Facts, Hooks, View};
use armageddon::theme::States;
use armageddon::ui::{StyledExt as _, text};
use armageddon::{app, chrome, clock::Clock, fixture};
use armageddon_proto::local_api::Bridge;
use armageddon_proto::local_api::proposals::{Proposal, What};
use gpui::{
    AnyElement, App, AppContext as _, Context, IntoElement, ParentElement as _, Render,
    Styled as _, Window, div, px,
};
use gpui_component::{ActiveTheme as _, Root, h_flex, v_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;

const WIDTH: f32 = 1440.;
const HEIGHT: f32 = 1720.;
const PADDING_X: f32 = 56.;
/// `.specs`: two equal columns, 48 apart, rows 40 apart.
const HALF: f32 = (WIDTH - 2. * PADDING_X - 48.) / 2.;

/// Each place on the sheet: its label's two parts, the card it draws and how.
const SPECS: [(&str, &str, usize, Shown); 12] = [
    (
        "Slack reply in thread",
        "#team-payments as @zzz",
        0,
        Shown::Plain,
    ),
    ("Slack message", "#checkout-oncall as @zzz", 1, Shown::Head),
    ("Slack reaction", "#infra-deploys as @zzz", 2, Shown::Plain),
    ("Jira comment", "PAY-42 as @zzz", 3, Shown::Plain),
    ("Jira move", "PAY-42 as @zzz", 4, Shown::Plain),
    ("Jira assign", "PAY-57 as @zzz", 5, Shown::Plain),
    ("MR line comment", "pay/api!118 as @zzz", 14, Shown::Excerpt),
    ("MR reply", "pay/api!118 as @zzz", 7, Shown::Plain),
    ("MR approve", "pay/api!123 as @zzz", 8, Shown::Plain),
    (
        "Unknown kind, from a new bridge",
        "pagerduty · acknowledge_incident",
        9,
        Shown::Plain,
    ),
    (
        "Long message",
        "it folds; the full text is one click away",
        10,
        Shown::Plain,
    ),
    ("Markdown, raw", "⋯ › Show raw", 3, Shown::Raw),
];

#[derive(Clone, Copy)]
enum Shown {
    Plain,
    /// The channel a message goes to, as its head: the sheet has no card's meta line.
    Head,
    /// Two lines before the commented one, one after.
    Excerpt,
    /// ⋯ › Show raw.
    Raw,
}

struct Sheet {
    proposals: Vec<Proposal>,
    bridges: Vec<Bridge>,
    now: Timestamp,
}

impl Sheet {
    fn spec(&self, (label, rest, n, shown): (&str, &str, usize, Shown), cx: &App) -> AnyElement {
        let theme = cx.theme();
        let subtle = States::current(cx).foreground_subtle.0;
        let tz = TimeZone::system();
        let body = match self.proposals.get(n) {
            Some(proposal) => {
                let hello = match &proposal.brief.what {
                    What::Action(a) => self
                        .bridges
                        .iter()
                        .find(|b| b.id == a.bridge)
                        .and_then(|b| b.hello.as_ref()),
                    What::Suggestion(_) => None,
                };
                let f = Facts {
                    proposal,
                    hello,
                    now: self.now,
                    tz: &tz,
                };
                let view = View {
                    raw: matches!(shown, Shown::Raw),
                    excerpt: matches!(shown, Shown::Excerpt),
                    place_head: matches!(shown, Shown::Head),
                    ..View::default()
                };
                preview::preview(&f, view, Hooks::default(), cx)
            }
            None => div().into_any_element(),
        };
        v_flex()
            .w(px(HALF))
            .flex_none()
            .child(
                h_flex()
                    .gap(px(8.))
                    .mb(px(8.))
                    .child(text(12., 500, theme.muted_foreground, label.to_owned()))
                    .child(text(12., 400, subtle, rest.to_owned())),
            )
            .child(body)
            .into_any_element()
    }
}

impl Render for Sheet {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let (fg, muted) = (theme.foreground, theme.muted_foreground);
        let rows = SPECS.chunks(2).map(|pair| {
            h_flex()
                .items_start()
                .gap(px(48.))
                .children(pair.iter().map(|spec| self.spec(*spec, cx)))
        });
        v_flex()
            .size_full()
            .window_text(cx)
            .bg(theme.background)
            .px(px(PADDING_X))
            .py(px(48.))
            .child(text(22., 600, fg, "Action previews"))
            .child(
                text(
                    13.,
                    400,
                    muted,
                    "Each preview shows the action as it will look where it lands. Your part is at \
                     full contrast; context is quieter. A body written as Markdown is drawn as its \
                     target draws it; ⋯ › Show raw shows the source.",
                )
                .mt(px(4.))
                .max_w(px(720.)),
            )
            .child(v_flex().mt(px(40.)).gap(px(40.)).children(rows))
    }
}

fn main() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app/cards.json");
    let fixture = match fixture::load(&path) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("previews: {e}");
            return;
        }
    };
    gpui_platform::application()
        .with_assets(armageddon::assets::Assets)
        .run(move |cx: &mut App| {
            if let Err(e) = app::init(Clock::Fixed(fixture.now), cx) {
                eprintln!("previews: {e:#}");
                cx.quit();
                return;
            }
            let options = chrome::options("Action previews", WIDTH, HEIGHT, (WIDTH, 800.), cx);
            let sheet = Sheet {
                proposals: fixture.api.proposals.clone(),
                bridges: fixture.api.bridges.clone(),
                now: fixture.now,
            };
            cx.open_window(options, |window, cx| {
                armageddon::theme::follow_system(window, cx);
                let sheet = cx.new(|_| sheet);
                cx.new(|cx| Root::new(sheet, window, cx))
            })
            .detach();
        });
}
