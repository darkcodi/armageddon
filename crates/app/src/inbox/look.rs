//! The pieces a card is drawn from, as the mock draws them (`.msg`, `.pv`, `.lozenge`, `.code`,
//! `.ticket`): the same sizes, colours and gaps wherever a card shows them.

use gpui::{
    AnyElement, App, FontStyle, FontWeight, Hsla, IntoElement, ParentElement as _, SharedString,
    Styled as _, TextRun, div, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::assets::SANS;
use crate::inbox::flow::{Colors, Flow, Unfold};
use crate::inbox::markdown::{Block, Look, Piece};
use crate::theme::States;
use crate::ui::{self, StyledExt as _, text};

/// A preview's box: the surface, 12 round, 20 in (16 on the states sheet).
pub fn preview_box(compact: bool, cx: &App) -> gpui::Div {
    let b = v_flex()
        .w_full()
        .bg(States::current(cx).surface.0)
        .rounded(px(12.))
        .p(px(if compact { 16. } else { 20. }));
    #[cfg(test)]
    let b = gpui::InteractiveElement::debug_selector(b, || "preview".to_owned());
    b
}

/// Text in its blocks, each piece in its look: bold, italic, code, your own @handle; laid out
/// at its width, a word wider than the line broken inside (`flow`).
pub fn rich(blocks: &[Block], size: f32, color: Hsla, cx: &App) -> AnyElement {
    Flow::new(blocks.to_vec(), size, colors(color, cx)).into_any_element()
}

pub(super) fn verbatim(s: &str, color: Hsla, cx: &App) -> AnyElement {
    Flow::verbatim(crate::agents::words::visible(s), colors(color, cx)).into_any_element()
}

/// Your text: folded at FOLD_LINES drawn lines, with "Show all N lines" under it, unless
/// `whole`.
pub fn folding(
    blocks: &[Block],
    size: f32,
    color: Hsla,
    whole: bool,
    unfold: Option<Unfold>,
    cx: &App,
) -> AnyElement {
    if whole {
        rich(blocks, size, color, cx)
    } else {
        Flow::folding(blocks.to_vec(), size, colors(color, cx), unfold).into_any_element()
    }
}

fn colors(text: Hsla, cx: &App) -> Colors {
    let states = States::current(cx);
    let theme = cx.theme();
    Colors {
        text,
        you: theme.link,
        you_background: states.working.background.0,
        code_background: states.code_background.0,
        surface: states.surface.0,
        link: theme.link,
    }
}

/// The pieces as lines of words, each word its pieces: a line ends at `\n`, a word at a space.
/// Two spaces make an empty word between them, so they stay two.
pub fn lines(pieces: &[Piece]) -> Vec<Vec<Vec<Piece>>> {
    let mut lines = vec![vec![Vec::new()]];
    for piece in pieces {
        let mut rest = piece.text.as_str();
        loop {
            let cut = rest.find([' ', '\n']);
            let (head, sep) = match cut {
                Some(at) => (rest.get(..at).unwrap_or_default(), rest.get(at..at + 1)),
                None => (rest, None),
            };
            if !head.is_empty() {
                let line = lines.last_mut();
                if let Some(word) = line.and_then(|l| l.last_mut()) {
                    word.push(Piece {
                        text: head.to_owned(),
                        look: piece.look,
                    });
                }
            }
            match sep {
                Some(" ") => {
                    if let Some(line) = lines.last_mut() {
                        line.push(Vec::new());
                    }
                }
                Some(_) => lines.push(vec![Vec::new()]),
                None => break,
            }
            rest = cut.and_then(|at| rest.get(at + 1..)).unwrap_or_default();
        }
    }
    lines
}

/// A piece's font and colour: mono for code, bold and italic as marked.
pub(crate) fn run(len: usize, look: Look, color: Hsla) -> TextRun {
    let mut font = if look.code {
        ui::mono_font()
    } else {
        gpui::font(SANS)
    };
    font.fallbacks = Some(crate::assets::fallbacks());
    font.weight = if look.bold {
        FontWeight::BOLD
    } else {
        FontWeight::NORMAL
    };
    font.style = if look.italic {
        FontStyle::Italic
    } else {
        FontStyle::Normal
    };
    TextRun {
        len,
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

/// A message as its source shows it (`.msg`): the avatar, the name and time, the text under.
pub fn message(
    avatar: AnyElement,
    name: impl Into<SharedString>,
    time: Option<String>,
    body: AnyElement,
    cx: &App,
) -> gpui::Div {
    let theme = cx.theme();
    let subtle = States::current(cx).foreground_subtle.0;
    h_flex()
        .w_full()
        .items_start()
        .gap(px(12.))
        .child(avatar)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(text(13., 600, theme.foreground, name))
                        .children(time.map(|t| {
                            div()
                                .text_size(px(12.))
                                .line_height(px(20.))
                                .text_color(subtle)
                                .tabular()
                                .child(t)
                        })),
                )
                .child(div().mt(px(2.)).w_full().child(body)),
        )
}

/// The line between the context and your part (`.msg-sep`).
pub fn separator(cx: &App) -> gpui::Div {
    div().w_full().h(px(1.)).my(px(20.)).bg(cx.theme().border)
}

/// A ticket's status as Jira draws it: blue while in progress, green in review or done, grey
/// before.
pub fn lozenge(status: &str, cx: &App) -> gpui::Div {
    let states = States::current(cx);
    let lower = status.to_lowercase();
    let (bg, fg) = if lower.contains("progress") {
        (states.working.background.0, states.working.foreground.0)
    } else if ["review", "done", "closed", "resolved"]
        .iter()
        .any(|w| lower.contains(w))
    {
        (states.good.background.0, states.good.foreground.0)
    } else {
        (cx.theme().secondary, cx.theme().muted_foreground)
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .h(px(20.))
        .px(px(6.))
        .rounded(px(4.))
        .bg(bg)
        .text_color(fg)
        .text_size(px(11.))
        .line_height(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(status.to_uppercase())
}

/// A time as a message shows it: "09:21" today, "yesterday", else the day and time.
pub fn message_time(at: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let day = |t: Timestamp| t.to_zoned_datetime(tz.clone()).date();
    let yesterday = day(now).yesterday().ok();
    if day(at) == day(now) {
        at.to_zoned_datetime(tz.clone())
            .strftime("%H:%M")
            .to_string()
    } else if Some(day(at)) == yesterday {
        "yesterday".to_owned()
    } else {
        crate::clock::when(at, now, tz)
    }
}

/// "6 min ago", "2 h ago", "just now"; past a day, the day and time.
pub fn ago(at: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    let secs = now.as_second() - at.as_second();
    match secs {
        ..60 => "just now".to_owned(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86_400 => format!("{} h ago", secs / 3600),
        _ => crate::clock::when(at, now, tz),
    }
}

/// Text that ends in an ellipsis when it doesn't fit.
pub fn cut(size: f32, weight: u16, color: Hsla, s: impl Into<SharedString>) -> gpui::Div {
    text(size, weight, color, s)
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
}

/// `s`'s width in Inter at `size`: its characters' advances.
pub fn width_of(s: &str, size: f32, cx: &App) -> f32 {
    let system = cx.text_system();
    let font = system.resolve_font(&gpui::font(SANS));
    s.chars()
        .filter_map(|c| system.advance(font, px(size), c).ok())
        .map(|a| f32::from(a.width))
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inbox::markdown::markdown;

    fn words(src: &str) -> Vec<Vec<String>> {
        lines(
            &markdown(src)
                .into_iter()
                .flat_map(|b| match b {
                    Block::Text(p) => p,
                    Block::Code(_) => Vec::new(),
                })
                .collect::<Vec<_>>(),
        )
        .into_iter()
        .map(|l| {
            l.into_iter()
                .map(|w| w.into_iter().map(|p| p.text).collect())
                .collect()
        })
        .collect()
    }

    #[test]
    fn a_line_wraps_only_at_its_spaces() {
        // Code and the full stop after it are one word; two spaces stay two.
        assert_eq!(
            words("cap at `max_retries`.  Thanks"),
            [["cap", "at", "max_retries.", "", "Thanks"]]
        );
        let plain = vec![Piece {
            text: "one\ntwo three".into(),
            look: Look::default(),
        }];
        let lines: Vec<Vec<String>> = lines(&plain)
            .into_iter()
            .map(|l| {
                l.into_iter()
                    .map(|w| w.into_iter().map(|p| p.text).collect())
                    .collect()
            })
            .collect();
        assert_eq!(lines, [vec!["one"], vec!["two", "three"]]);
    }
}
