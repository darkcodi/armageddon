//! A proposal's chart: evidence (`context.charts`), drawn under the message, outside its bubble
//! (frame `inbox-post`): the values over time, the threshold, the marks, the latest value.

use armageddon_proto::local_api::proposals::Chart;
use gpui::{
    AnyElement, App, Bounds, ContentMask, Hsla, IntoElement, ParentElement as _, PathBuilder,
    Pixels, Point, ShapedLine, SharedString, Styled as _, TextRun, Window, canvas, div, point, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::assets::SANS;
use crate::identity;
use crate::theme::States;
use crate::ui::text;

/// The plot's height, its top and its bottom, as the frame's 646 × 168 drawing has them.
const HEIGHT: f32 = 168.;
const TOP: f32 = 16.;
const BOTTOM: f32 = 148.;
/// Left of the plot: the y labels.
const LEFT: f32 = 40.;
const LABEL: f32 = 10.;

/// The chart as a figure: its title, where it is from and over how long, then the plot.
pub fn figure(chart: &Chart, now: Timestamp, tz: &TimeZone, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let states = States::current(cx);
    let source = identity::source_display_name(chart.bridge.as_str());
    let over = span_words(chart.from.as_jiff(), chart.to.as_jiff());
    let caption = h_flex()
        .gap(px(8.))
        .mb(px(8.))
        .child(text(12., 500, theme.foreground, chart.title.clone()))
        .child(text(
            12.,
            400,
            states.foreground_subtle.0,
            format!("{source} · {over}"),
        ));
    let plot = Plot::new(chart, now, tz, cx);
    v_flex()
        .w_full()
        .mt(px(12.))
        .pt(px(12.))
        .px(px(16.))
        .pb(px(8.))
        .rounded(px(8.))
        .bg(theme.background)
        .border_1()
        .border_color(theme.border)
        .child(caption)
        .child(
            div().w_full().h(px(HEIGHT)).child(
                canvas(
                    |_, _, _| {},
                    move |bounds, _, window, cx| plot.paint(bounds, window, cx),
                )
                .size_full(),
            ),
        )
        .into_any_element()
}

/// "last 2 h", "last 45 min": the span the chart covers, ending now.
fn span_words(from: Timestamp, to: Timestamp) -> String {
    let mins = (to.as_second() - from.as_second()) / 60;
    if mins >= 60 && mins % 60 == 0 {
        format!("last {} h", mins / 60)
    } else {
        format!("last {mins} min")
    }
}

/// Ticks for `lo..=hi`: a round step of 1, 2.5 or 5 a power of ten, three or four of them.
pub fn ticks(lo: f64, hi: f64) -> (f64, f64, f64) {
    let span = (hi - lo).max(1.);
    let raw = span / 3.;
    let power = 10f64.powf(raw.log10().floor());
    let step = [1., 2.5, 5., 10.]
        .iter()
        .map(|m| m * power)
        .find(|s| *s >= raw)
        .unwrap_or(10. * power);
    ((lo / step).floor() * step, (hi / step).ceil() * step, step)
}

/// The most grid lines a chart draws past its first.
const GRID_MAX: usize = 8;

/// The furthest out the axis reaches for a value: past it, `hi - lo` and the rounded ends
/// could overflow (QA e32006a/01). A value beyond it sits at the axis's edge.
const REACH: f64 = f64::MAX / 4.;

/// The value axis for `values` (the points and the threshold): its round ends and step, or
/// 0 to 1 when there is nothing finite to scale.
pub fn axis(values: impl Iterator<Item = f64>) -> (f64, f64, f64) {
    let (lo, hi) = values
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(-REACH, REACH))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
            (lo.min(v), hi.max(v))
        });
    if !lo.is_finite() {
        return (0., 1., 1.);
    }
    let (lo, hi, step) = ticks(lo, hi);
    if lo.is_finite() && hi.is_finite() && step.is_finite() && step > 0. {
        (lo, hi, step)
    } else {
        (0., 1., 1.)
    }
}

/// The grid's values, `lo` up to `hi` a `step` apart: counted, never summed, so a step lost
/// in `lo`'s rounding (a flat series at 2^52 or more) can't keep the paint going, and at most
/// GRID_MAX + 1 of them.
pub fn grid(lo: f64, hi: f64, step: f64) -> Vec<f64> {
    if !(lo.is_finite() && hi.is_finite()) {
        return Vec::new();
    }
    let n = (hi - lo) / step;
    let n = if n.is_finite() && n > 0. {
        n.round().min(GRID_MAX as f64) as usize
    } else {
        0
    };
    (0..=n).map(|i| lo + i as f64 * step).collect()
}

/// A tick's words: ms past a second as seconds ("1 s"), else the number.
fn tick_words(value: f64, unit: Option<&str>) -> String {
    match unit {
        Some("ms") if value.abs() >= 1000. => format!("{} s", compact(value / 1000.)),
        _ => compact(value),
    }
}

/// A number short enough for a chart's label: as it is below 10 000, then "12k", "1.2M",
/// "3B", "4.5T", and past that one figure and its exponent, "5e307".
fn compact(v: f64) -> String {
    let a = v.abs();
    if a < 10_000. {
        return trim(v);
    }
    if a < 1e15 {
        for (size, letter) in [(1e12, "T"), (1e9, "B"), (1e6, "M"), (1e3, "k")] {
            let n = (v / size * 10.).round() / 10.;
            if n.abs() >= 1. {
                let n = format!("{n:.1}");
                return format!("{}{letter}", n.trim_end_matches(".0"));
            }
        }
    }
    format!("{v:.0e}")
}

/// Where `v` falls between `lo` and `hi`, as 0 to 1 (`span` at least `least`); past either
/// end, at that end. None for what has no place: a value or an axis that isn't a number.
fn along(v: f64, lo: f64, hi: f64, least: f64) -> Option<f32> {
    let f = (v - lo) / (hi - lo).max(least);
    (!f.is_nan()).then(|| f.clamp(0., 1.) as f32)
}

fn trim(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// What the canvas paints, worked out before it is laid out.
struct Plot {
    points: Vec<(f64, f64)>,
    from: f64,
    to: f64,
    lo: f64,
    hi: f64,
    step: f64,
    threshold: Option<(f64, String)>,
    marks: Vec<(f64, String)>,
    times: Vec<(f64, String)>,
    unit: Option<String>,
    colors: Colors,
}

struct Colors {
    line: Hsla,
    grid: Hsla,
    label: Hsla,
    threshold: Hsla,
    threshold_label: Hsla,
    mark: Hsla,
    background: Hsla,
}

impl Plot {
    fn new(chart: &Chart, _now: Timestamp, tz: &TimeZone, cx: &App) -> Self {
        let secs = |t: Timestamp| t.as_second() as f64;
        let points: Vec<(f64, f64)> = chart
            .points
            .iter()
            .filter_map(|p| Some((secs(p.at.as_jiff()), p.value.as_f64()?)))
            .filter(|p| p.1.is_finite())
            .collect();
        let threshold = chart
            .threshold
            .as_ref()
            .and_then(|t| t.as_f64())
            .filter(|v| v.is_finite());
        let (lo, hi, step) = axis(points.iter().map(|p| p.1).chain(threshold));
        let unit = chart.unit.clone();
        let (from, to) = (secs(chart.from.as_jiff()), secs(chart.to.as_jiff()));
        // Times at round quarter hours, three or so across.
        let quarter = 900.;
        let every = (((to - from) / 3.) / quarter).ceil().max(1.) * quarter;
        let mut times = Vec::new();
        let mut t = (from / every).ceil() * every;
        while t < to {
            if let Ok(at) = Timestamp::from_second(t as i64) {
                times.push((
                    t,
                    at.to_zoned_datetime(tz.clone())
                        .strftime("%H:%M")
                        .to_string(),
                ));
            }
            t += every;
        }
        let theme = cx.theme();
        let states = States::current(cx);
        Self {
            threshold: threshold.map(|v| {
                let words = match unit.as_deref() {
                    Some(u) => format!("{} {u}", compact(v)),
                    None => compact(v),
                };
                (v, words)
            }),
            marks: chart
                .marks
                .iter()
                .map(|m| (secs(m.at.as_jiff()), m.label.clone()))
                // A mark at its edge would name a time the chart doesn't show.
                .filter(|m| (from..=to).contains(&m.0))
                .collect(),
            points,
            from,
            to,
            lo,
            hi,
            step,
            times,
            unit,
            colors: Colors {
                line: theme.chart_1,
                grid: theme.chart_grid,
                label: states.foreground_subtle.0,
                threshold: states.failed.solid.0.opacity(0.7),
                threshold_label: states.failed.foreground.0,
                mark: theme.muted_foreground,
                background: theme.background,
            },
        }
    }

    /// Every coordinate it hands GPUI is a number inside the figure, whatever the bridge sent
    /// (QA e32006a/01): a value past the axis or a time past the span sits at its edge, and
    /// every label is clipped to the figure, the y labels to their column.
    fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        #[cfg(test)]
        drawn::with(|d| d.canvas = Some(bounds));
        let o = bounds.origin;
        let width = f32::from(bounds.size.width);
        let x =
            |t: f64| along(t, self.from, self.to, 1.).map(|f| o.x + px(LEFT + (width - LEFT) * f));
        let y = |v: f64| {
            along(v, self.lo, self.hi, f64::EPSILON).map(|f| o.y + px(BOTTOM - (BOTTOM - TOP) * f))
        };
        let (left, right) = (o.x + px(LEFT), o.x + bounds.size.width);
        // The figure's padding, less 4 px: labels end before its border.
        let figure = Bounds::from_corners(
            point(o.x - px(12.), o.y),
            point(right + px(12.), o.y + px(HEIGHT)),
        );
        let column = Bounds::from_corners(figure.origin, point(left - px(4.), o.y + px(HEIGHT)));
        let c = &self.colors;
        // The grid and the y labels.
        for v in grid(self.lo, self.hi, self.step) {
            let Some(at) = y(v) else { continue };
            line(window, point(left, at), point(right, at), 1., c.grid);
            let words = shape(window, &tick_words(v, self.unit.as_deref()), c.label);
            let start = o.x + px(LEFT - 8.) - words.width;
            put(window, cx, &words, point(start, at + px(4.)), column);
        }
        if let Some((at, words)) = self.threshold.as_ref().and_then(|(v, w)| Some((y(*v)?, w))) {
            dashed_h(window, left, right, at, 3., 3., c.threshold);
            let words = shape(window, words, c.threshold_label);
            put(
                window,
                cx,
                &words,
                point(left + px(7.6), at - px(5.)),
                figure,
            );
        }
        for (at, words) in &self.marks {
            let Some(at) = x(*at) else { continue };
            dashed_v(window, at, o.y + px(TOP), o.y + px(BOTTOM), 2., 3., c.mark);
            let words = shape(window, words, c.label);
            // Left of its line when it wouldn't fit right of it.
            let start = if at + px(5.) + words.width > right {
                at - px(5.) - words.width
            } else {
                at + px(5.)
            };
            put(window, cx, &words, point(start, o.y + px(160.)), figure);
        }
        let line_points: Vec<Point<Pixels>> = self
            .points
            .iter()
            .filter_map(|(t, v)| Some(point(x(*t)?, y(*v)?)))
            .collect();
        if let (Some(first), Some(last)) = (line_points.first(), line_points.last()) {
            let bottom = o.y + px(BOTTOM);
            let mut area = PathBuilder::fill();
            area.move_to(seen(point(first.x, bottom)));
            for p in &line_points {
                area.line_to(seen(*p));
            }
            area.line_to(seen(point(last.x, bottom)));
            area.close();
            if let Ok(path) = area.build() {
                window.paint_path(path, c.line.opacity(0.12));
            }
            let mut stroke = PathBuilder::stroke(px(2.));
            stroke.move_to(seen(*first));
            for p in line_points.iter().skip(1) {
                stroke.line_to(seen(*p));
            }
            if let Ok(path) = stroke.build() {
                window.paint_path(path, c.line);
            }
            dot(window, *last, 4.5, c.background);
            dot(window, *last, 2.5, c.line);
        }
        for (at, words) in &self.times {
            let Some(at) = x(*at) else { continue };
            let words = shape(window, words, c.label);
            put(window, cx, &words, point(at, o.y + px(164.)), figure);
        }
    }
}

/// A point on its way into a path: what the chart's tests see of it.
fn seen(p: Point<Pixels>) -> Point<Pixels> {
    #[cfg(test)]
    drawn::with(|d| d.points.push(p));
    p
}

fn line(window: &mut Window, from: Point<Pixels>, to: Point<Pixels>, width: f32, color: Hsla) {
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(seen(from));
    path.line_to(seen(to));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn dashed_h(
    window: &mut Window,
    from: Pixels,
    to: Pixels,
    y: Pixels,
    on: f32,
    off: f32,
    color: Hsla,
) {
    let mut x = from;
    while x < to {
        let end = (x + px(on)).min(to);
        line(window, point(x, y), point(end, y), 1., color);
        x += px(on + off);
    }
}

fn dashed_v(
    window: &mut Window,
    x: Pixels,
    from: Pixels,
    to: Pixels,
    on: f32,
    off: f32,
    color: Hsla,
) {
    let mut y = from;
    while y < to {
        let end = (y + px(on)).min(to);
        line(window, point(x, y), point(x, end), 1., color);
        y += px(on + off);
    }
}

fn dot(window: &mut Window, at: Point<Pixels>, r: f32, color: Hsla) {
    let mut path = PathBuilder::fill();
    let r = px(r);
    path.move_to(seen(point(at.x + r, at.y)));
    path.arc_to(
        point(r, r),
        px(0.),
        false,
        true,
        seen(point(at.x - r, at.y)),
    );
    path.arc_to(
        point(r, r),
        px(0.),
        false,
        true,
        seen(point(at.x + r, at.y)),
    );
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// `words` as a 10 px label.
fn shape(window: &mut Window, words: &str, color: Hsla) -> ShapedLine {
    let run = TextRun {
        len: words.len(),
        font: gpui::font(SANS),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(
        SharedString::from(words.to_owned()),
        px(LABEL),
        &[run],
        None,
    )
}

/// A label starting at `at.x`, its baseline at `at.y`, and nothing of it outside `within`.
fn put(
    window: &mut Window,
    cx: &mut App,
    words: &ShapedLine,
    at: Point<Pixels>,
    within: Bounds<Pixels>,
) {
    let size = px(LABEL);
    let ascent = size * 0.8;
    window.with_content_mask(Some(ContentMask { bounds: within }), |window| {
        #[cfg(test)]
        {
            let within = window.content_mask().bounds;
            drawn::with(|d| {
                d.labels.push(drawn::Label {
                    words: words.text.to_string(),
                    left: at.x,
                    right: at.x + words.width,
                    baseline: at.y,
                    within,
                })
            });
        }
        let _ = words.paint(
            point(at.x, at.y - ascent),
            size,
            gpui::TextAlign::Left,
            None,
            window,
            cx,
        );
    });
}

/// What a chart hands GPUI, kept while a test asks for it.
#[cfg(test)]
pub(super) mod drawn {
    use std::cell::RefCell;

    use gpui::{Bounds, Pixels, Point};

    #[derive(Debug, Clone)]
    pub struct Label {
        pub words: String,
        pub left: Pixels,
        pub right: Pixels,
        pub baseline: Pixels,
        /// The clip it is drawn under.
        pub within: Bounds<Pixels>,
    }

    #[derive(Debug, Default)]
    pub struct Drawn {
        pub canvas: Option<Bounds<Pixels>>,
        pub points: Vec<Point<Pixels>>,
        pub labels: Vec<Label>,
    }

    thread_local! {
        static DRAWN: RefCell<Option<Drawn>> = const { RefCell::new(None) };
    }

    /// Keeps what the next paints hand GPUI.
    pub fn start() {
        DRAWN.with(|d| *d.borrow_mut() = Some(Drawn::default()));
    }

    /// What they did, and stops keeping it.
    pub fn take() -> Drawn {
        DRAWN.with(|d| d.borrow_mut().take()).unwrap_or_default()
    }

    pub(super) fn with(f: impl FnOnce(&mut Drawn)) {
        DRAWN.with(|d| {
            if let Some(d) = d.borrow_mut().as_mut() {
                f(d);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use serde_json::{Value, json};

    use super::*;

    /// cards.json's Splunk chart, changed as JSON, drawn in its card: what it handed GPUI.
    fn drawn_chart(cx: &mut TestAppContext, change: impl FnOnce(&mut Value)) -> drawn::Drawn {
        drawn::start();
        let _ = crate::inbox::card::tests::opened_with(cx, 1, |p| {
            change(&mut p["action"]["context"]["charts"][0]);
        });
        let d = drawn::take();
        assert!(d.canvas.is_some(), "the chart is drawn");
        d
    }

    fn the_canvas(d: &drawn::Drawn) -> Bounds<Pixels> {
        d.canvas.unwrap()
    }

    /// The figure around the canvas: its 16 px padding either side.
    fn figure_of(d: &drawn::Drawn) -> (f32, f32) {
        let c = the_canvas(d);
        (
            f32::from(c.origin.x) - 16.,
            f32::from(c.origin.x + c.size.width) + 16.,
        )
    }

    /// Every point is a number inside the figure; so is every label's baseline, and every
    /// label as it is drawn (`whole`: all of it, before its clip).
    fn inside(d: &drawn::Drawn, whole: bool) {
        let c = the_canvas(d);
        let (left, right) = figure_of(d);
        let (top, bottom) = (f32::from(c.origin.y), f32::from(c.origin.y) + HEIGHT);
        assert!(!d.points.is_empty());
        for p in &d.points {
            let (x, y) = (f32::from(p.x), f32::from(p.y));
            assert!(x.is_finite() && y.is_finite(), "{p:?}");
            assert!((left..=right).contains(&x), "{x} in {left}..{right}");
            assert!((top..=bottom).contains(&y), "{y} in {top}..{bottom}");
        }
        for l in &d.labels {
            let (mut from, mut to) = (f32::from(l.left), f32::from(l.right));
            if !whole {
                from = from.max(f32::from(l.within.origin.x));
                to = to.min(f32::from(l.within.origin.x + l.within.size.width));
            }
            assert!(from.is_finite() && to.is_finite(), "{l:?}");
            assert!(from >= left && to <= right, "{l:?} in {left}..{right}");
            let b = f32::from(l.baseline);
            assert!((top..=bottom).contains(&b), "{l:?}");
        }
    }

    fn values(chart: &mut Value, f: impl Fn(usize) -> f64) {
        for (i, p) in chart["points"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            p["value"] = json!(f(i));
        }
    }

    /// QA e32006a/01: values a bridge sends at the limits of a number end nothing, and
    /// nothing of the chart leaves its figure.
    #[gpui::test]
    fn values_at_the_limits_stay_in_the_figure(cx: &mut TestAppContext) {
        let alternating = drawn_chart(cx, |c| {
            values(c, |i| if i % 2 == 0 { -1e308 } else { 1e308 })
        });
        inside(&alternating, true);
        let flat = drawn_chart(cx, |c| values(c, |_| 1e308));
        inside(&flat, true);
        let threshold = drawn_chart(cx, |c| c["threshold"] = json!(1e308));
        inside(&threshold, true);
        let early = drawn_chart(cx, |c| c["points"][0]["at"] = json!("2026-12-15T08:24:00Z"));
        inside(&early, true);
    }

    /// A mark at the chart's end has its label left of its line.
    #[gpui::test]
    fn a_mark_at_the_end_keeps_its_label_inside(cx: &mut TestAppContext) {
        let d = drawn_chart(cx, |c| c["marks"][0]["at"] = c["to"].clone());
        inside(&d, true);
        let mark = d.labels.iter().find(|l| l.words == "v2.31.0").unwrap();
        let c = the_canvas(&d);
        assert!(mark.right <= c.origin.x + c.size.width, "{mark:?}");
    }

    /// A mark outside the chart's span isn't drawn.
    #[gpui::test]
    fn a_mark_past_the_span_isnt_drawn(cx: &mut TestAppContext) {
        let d = drawn_chart(cx, |c| c["marks"][0]["at"] = json!("2026-12-15T12:00:00Z"));
        assert!(!d.labels.iter().any(|l| l.words == "v2.31.0"));
    }

    /// The y labels stay right of the figure's border, however large the numbers (QA's
    /// pictures: flat at 1e15 ms and at 1e308).
    #[gpui::test]
    fn y_labels_stay_inside_the_card(cx: &mut TestAppContext) {
        for v in [1e15, 1e308, -1e308] {
            let d = drawn_chart(cx, |c| values(c, |_| v));
            inside(&d, true);
            let words: Vec<&str> = d.labels.iter().map(|l| l.words.as_str()).collect();
            assert!(words.iter().all(|w| w.len() <= 8), "{words:?}");
        }
    }

    /// A label whose words are longer than the figure is cut at its edge: a bridge's unit can
    /// be any length.
    #[gpui::test]
    fn a_long_label_is_cut_at_the_figure(cx: &mut TestAppContext) {
        let unit =
            "requests per second across every checkout node in every region we run ".repeat(4);
        let d = drawn_chart(cx, |c| c["unit"] = json!(unit));
        let (_, right) = figure_of(&d);
        assert!(
            d.labels.iter().any(|l| f32::from(l.right) > right),
            "the threshold's words run past the figure"
        );
        inside(&d, false);
    }

    #[test]
    fn large_numbers_are_compact() {
        let cases = [
            (750., "750"),
            (9_999., "9999"),
            (0.25, "0.25"),
            (12_000., "12k"),
            (12_345., "12.3k"),
            (999_960., "1M"),
            (1.2e6, "1.2M"),
            (3e9, "3B"),
            (4.5e12, "4.5T"),
            (-1.25e7, "-12.5M"),
            (1.2e17, "1e17"),
            (-1e17, "-1e17"),
            (5e307, "5e307"),
        ];
        for (v, words) in cases {
            assert_eq!(compact(v), words, "{v}");
        }
        assert_eq!(tick_words(1.5e6, Some("ms")), "1500 s");
        assert_eq!(tick_words(1.5e7, Some("ms")), "15k s");
        assert_eq!(tick_words(-1500., Some("ms")), "-1.5 s");
        assert_eq!(tick_words(5e307, None), "5e307");
    }

    /// A position is a fraction of its axis, kept to 0..=1; what isn't a number has none.
    #[test]
    fn positions_stay_on_their_axis() {
        assert_eq!(along(5., 0., 10., 1.), Some(0.5));
        assert_eq!(along(1e308, -5e307, 5e307, 1.), Some(1.));
        assert_eq!(along(f64::MAX, -5e307, 5e307, 1.), Some(1.));
        assert_eq!(along(-f64::MAX, -5e307, 5e307, 1.), Some(0.));
        assert_eq!(along(f64::NAN, 0., 10., 1.), None);
        assert_eq!(along(f64::INFINITY, f64::INFINITY, f64::INFINITY, 1.), None);
    }

    /// The axis for values at the limits is a number at both ends.
    #[test]
    fn the_axis_never_overflows() {
        for values in [
            vec![-1e308, 1e308],
            vec![f64::MAX, -f64::MAX],
            vec![f64::MAX],
            vec![1.7e308, 0.],
        ] {
            let (lo, hi, step) = axis(values.iter().copied());
            assert!(
                lo.is_finite() && hi.is_finite() && step.is_finite(),
                "{values:?}"
            );
            assert!(hi >= lo && hi - lo < f64::MAX, "{values:?}: {lo} {hi}");
            // It reaches as far as it can towards them, not 0 to 1.
            for v in &values {
                let v = v.clamp(-REACH, REACH);
                assert!(lo <= v && v <= hi, "{values:?}: {lo} {hi}");
            }
        }
    }

    /// A flat series where `lo + step == lo` once looped forever (I4: a bridge's data never
    /// hangs the app). The grid is worked out on a thread with a deadline, so a grid that never
    /// ends fails here rather than hangs.
    #[test]
    fn the_grid_ends_whatever_the_values() {
        let next_up = |v: f64| f64::from_bits(v.to_bits() + 1);
        let ns = 1.7e18;
        let cases: Vec<Vec<f64>> = vec![
            vec![1e16, 1e16],
            vec![4_503_599_627_370_496.; 3],
            vec![ns],
            // A span below one ulp, and one ulp.
            vec![ns, ns + (next_up(ns) - ns) / 4.],
            vec![ns, next_up(ns)],
            // A threshold alone.
            vec![912.],
            vec![-1e308, 1e308],
            vec![],
        ];
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let grids: Vec<Vec<f64>> = cases
                .into_iter()
                .map(|values| {
                    let (lo, hi, step) = axis(values.into_iter());
                    grid(lo, hi, step)
                })
                .collect();
            tx.send(grids).ok();
        });
        let grids = rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the grid is worked out within 5 s");
        for g in grids {
            assert!((1..=GRID_MAX + 1).contains(&g.len()), "{g:?}");
            assert!(g.iter().all(|v| v.is_finite()), "{g:?}");
        }
        // A usual series keeps its round grid.
        let (lo, hi, step) = axis([417., 912.].into_iter());
        assert_eq!(grid(lo, hi, step), vec![250., 500., 750., 1000.]);
    }

    #[test]
    fn ticks_are_round() {
        assert_eq!(ticks(417., 912.), (250., 1000., 250.));
        assert_eq!(ticks(0., 9.), (0., 10., 5.));
        assert_eq!(tick_words(1000., Some("ms")), "1 s");
        assert_eq!(tick_words(750., Some("ms")), "750");
        assert_eq!(
            span_words(
                "2026-12-15T09:24:00Z".parse().unwrap(),
                "2026-12-15T11:24:00Z".parse().unwrap()
            ),
            "last 2 h"
        );
    }
}
