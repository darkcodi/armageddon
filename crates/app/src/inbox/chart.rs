//! A proposal's chart: evidence (`context.charts`), drawn under the message, outside its bubble
//! (frame `inbox-post`): the values over time, the threshold, the marks, the latest value.

use armageddon_proto::local_api::proposals::Chart;
use gpui::{
    AnyElement, App, Bounds, ContentMask, Hsla, IntoElement, ParentElement as _, PathBuilder,
    Pixels, Point, ShapedLine, SharedString, Styled as _, TextRun, Window, canvas, div, point, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::tz::{AmbiguousOffset, TimeZone};
use jiff::{Timestamp, ZonedDateTime};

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
    let over = span_words(chart.from.as_jiff(), chart.to.as_jiff(), now, tz);
    // A threshold already names its unit. A bare series such as a checked
    // search needs it even after the user edits the accompanying message.
    let title = match (chart.unit.as_deref(), &chart.threshold) {
        (Some(unit @ ("ms" | "%")), None) => format!("{} ({unit})", chart.title),
        _ => chart.title.clone(),
    };
    #[cfg(test)]
    drawn::with(|d| {
        d.window = over.clone();
        d.title = title.clone();
    });
    let range = text(
        12.,
        400,
        states.foreground_subtle.0,
        format!("{source} · {over}"),
    )
    .max_w_full()
    .whitespace_normal();
    #[cfg(test)]
    let range = gpui::InteractiveElement::debug_selector(range, || "chart-window".into());
    let caption = h_flex()
        .w_full()
        .flex_wrap()
        .gap_x(px(8.))
        .gap_y(px(2.))
        .mb(px(8.))
        .child(text(12., 500, theme.foreground, title).max_w_full())
        .child(range);
    let plot = Plot::new(chart, tz, cx);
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

/// The supplied window, independent of how much of it has samples.
fn span_words(from: Timestamp, to: Timestamp, now: Timestamp, tz: &TimeZone) -> String {
    if from >= to {
        return "Invalid time range".into();
    }
    let duration = to.as_nanosecond() - from.as_nanosecond();
    const MINUTE: i128 = 60_000_000_000;
    if to == now && duration % MINUTE == 0 {
        let mins = duration / MINUTE;
        return if mins % 60 == 0 {
            format!("last {} h", mins / 60)
        } else {
            format!("last {mins} min")
        };
    }

    let start = from.to_zoned_datetime(tz.clone());
    let end = to.to_zoned_datetime(tz.clone());
    let offsets = start.offset() != end.offset() || repeated(&start) || repeated(&end);
    let date = |at: &ZonedDateTime| at.strftime("%-d %b %Y").to_string();
    let left = format!("{}, {}", date(&start), time_words(&start, offsets));
    let right = time_words(&end, offsets);
    if start.date() == end.date() {
        format!("{left} – {right}")
    } else {
        format!("{left} – {}, {right}", date(&end))
    }
}

fn repeated(at: &ZonedDateTime) -> bool {
    matches!(
        at.time_zone()
            .to_ambiguous_timestamp(at.datetime())
            .offset(),
        AmbiguousOffset::Fold { .. }
    )
}

fn time_words(at: &ZonedDateTime, offset: bool) -> String {
    let mut words = if at.second() == 0 && at.subsec_nanosecond() == 0 {
        at.strftime("%H:%M").to_string()
    } else {
        at.time().to_string()
    };
    if offset {
        words.push_str(&at.strftime(" UTC%:z").to_string());
    }
    words
}

/// Ticks for `lo..=hi`: a round step of 1, 2.5 or 5 a power of ten, three or four of them,
/// and never under a thousandth of the axis's largest value (a hundredth from 1e15), so each
/// label is short and distinct ([`labels`]).
pub fn ticks(lo: f64, hi: f64) -> (f64, f64, f64) {
    let span = (hi - lo).max(1.);
    let m = lo.abs().max(hi.abs());
    let floor = if m >= EXPONENT { m / 100. } else { m / 1000. };
    let raw = (span / 3.).max(floor);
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

/// The most characters a y label has: what its column holds.
const WIDEST: usize = 8;

/// The value axis for `values` (the points and the threshold): its round ends and step, or
/// 0 to 1 when there is nothing finite to scale. The step is the finest round one whose
/// labels ([`labels`], in `unit`) fit their column.
pub fn axis(values: impl Iterator<Item = f64>, unit: Option<&str>) -> (f64, f64, f64) {
    let (lo, hi) = values
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(-REACH, REACH))
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), v| {
            (lo.min(v), hi.max(v))
        });
    if !lo.is_finite() {
        return (0., 1., 1.);
    }
    let (mut a, mut b, mut step) = ticks(lo, hi);
    // Each coarser step shortens the labels; a dozen reach one line.
    for _ in 0..12 {
        let fit = labels(&grid(a, b, step), a, b, step, unit)
            .iter()
            .all(|w| w.chars().count() <= WIDEST);
        let next = coarser(step);
        if fit || !next.is_finite() {
            break;
        }
        step = next;
        (a, b) = ((lo / step).floor() * step, (hi / step).ceil() * step);
    }
    if a.is_finite() && b.is_finite() && step.is_finite() && step > 0. {
        (a, b, step)
    } else {
        (0., 1., 1.)
    }
}

/// The next round step up: 1 → 2.5 → 5 → 10, a power of ten.
fn coarser(step: f64) -> f64 {
    let power = 10f64.powf(step.log10().floor());
    let m = step / power;
    if m < 2. {
        2.5 * power
    } else if m < 4. {
        5. * power
    } else {
        10. * power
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

/// From here up, numbers are written with their exponent ("2.5e306").
const EXPONENT: f64 = 1e15;
/// The letters a label can take, largest first.
const LETTERS: [(f64, &str); 4] = [(1e12, "T"), (1e9, "B"), (1e6, "M"), (1e3, "k")];

/// The grid's words, one for each of `values` (the lines of an axis from `lo` to `hi`, `step`
/// apart): each as precise as the step needs and no more, so no two read the same and each
/// states its own line. One way of writing for the whole axis; ms past a second as seconds
/// ("1 s"), as the frame has them.
pub fn labels(values: &[f64], lo: f64, hi: f64, step: f64, unit: Option<&str>) -> Vec<String> {
    let m = lo.abs().max(hi.abs());
    let ms = unit == Some("ms");
    let numbers = Way::of(m, step);
    let seconds = Way::of(m / 1000., step / 1000.);
    values
        .iter()
        .map(|&v| {
            // A line at 0, or within its rounding, is "0" however the axis is written:
            // never "0k", "-0" or "0.00M".
            if v.abs() <= step * 1e-6 {
                "0".to_owned()
            } else if ms && v.abs() >= 1000. {
                format!("{} s", seconds.write(v / 1000.))
            } else if ms {
                Way::Plain(decimals(step)).write(v)
            } else {
                numbers.write(v)
            }
        })
        .collect()
}

/// How an axis's numbers are written.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Way {
    /// As they are, to so many decimals: "417.5".
    Plain(usize),
    /// In a letter's size, to so many decimals: "1.25M".
    Letter(f64, &'static str, usize),
    /// Whole, their thousands set apart: "10,025".
    Grouped,
    /// With an exponent, the figures the step needs: "2.5e306".
    Exponent(f64),
}

impl Way {
    /// For an axis reaching `m` either side of zero, its lines `step` apart: plain below
    /// 10 000; then the largest letter `m` reaches, or a smaller one when the step needs more
    /// than two decimals of it, or else grouped; past 1e15, the exponent.
    fn of(m: f64, step: f64) -> Way {
        if m < 10_000. {
            return Way::Plain(decimals(step));
        }
        if m >= EXPONENT {
            return Way::Exponent(step);
        }
        LETTERS
            .iter()
            .filter(|(size, _)| *size <= m)
            .map(|&(size, letter)| (size, letter, decimals(step / size)))
            .find(|(_, _, d)| *d <= 2)
            .map_or(Way::Grouped, |(size, letter, d)| {
                Way::Letter(size, letter, d)
            })
    }

    fn write(self, v: f64) -> String {
        let words = match self {
            Way::Plain(d) => fixed(v, d),
            Way::Letter(size, letter, d) => format!("{}{letter}", fixed(v / size, d)),
            Way::Grouped => {
                let whole = crate::bridges::words::count(v.abs().round() as u64);
                if v.round() < 0. {
                    format!("-{whole}")
                } else {
                    whole
                }
            }
            Way::Exponent(step) => {
                if v == 0. {
                    return "0".to_owned();
                }
                // The exponent the number is written with, then the step's decimals at it.
                let e: i32 = format!("{v:e}")
                    .rsplit('e')
                    .next()
                    .and_then(|e| e.parse().ok())
                    .unwrap_or(0);
                let d = decimals(step / 10f64.powi(e));
                let s = format!("{v:.d$e}");
                match s.split_once('e') {
                    Some((mantissa, e)) => format!("{}e{e}", trim_zeros(mantissa)),
                    None => s,
                }
            }
        };
        // Never "-0".
        if words
            .trim_start_matches('-')
            .chars()
            .all(|c| c == '0' || c == '.')
        {
            "0".to_owned()
        } else {
            words
        }
    }
}

/// The fewest decimals that write `x` whole (to a billionth), at most 16.
fn decimals(x: f64) -> usize {
    let x = x.abs();
    (0..16)
        .find(|&d| {
            let scaled = x * 10f64.powi(d as i32);
            (scaled - scaled.round()).abs() <= 1e-9 * scaled.max(1.)
        })
        .unwrap_or(16)
}

/// `v` to `d` decimals, its trailing zeros trimmed.
fn fixed(v: f64, d: usize) -> String {
    trim_zeros(&format!("{v:.d$}")).to_owned()
}

fn trim_zeros(s: &str) -> &str {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s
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
    duration: f64,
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
    fn new(chart: &Chart, tz: &TimeZone, cx: &App) -> Self {
        // Check membership before converting to plot coordinates. Subtract the origin
        // first so even nearby instants in a fractional second remain distinct.
        let start = chart.from.as_jiff();
        let end = chart.to.as_jiff();
        let secs = |t: Timestamp| (t.as_nanosecond() - start.as_nanosecond()) as f64 / 1e9;
        let duration = secs(end);
        // A point outside the span is left out, as a mark is: it would name a time the chart
        // doesn't show, and its value would set the axis.
        let points: Vec<(f64, f64)> = chart
            .points
            .iter()
            .filter(|p| (start..=end).contains(&p.at.as_jiff()))
            .filter_map(|p| Some((secs(p.at.as_jiff()), p.value.as_f64()?)))
            .filter(|p| p.1.is_finite())
            .collect();
        let threshold = chart
            .threshold
            .as_ref()
            .and_then(|t| t.as_f64())
            .filter(|v| v.is_finite());
        let unit = chart.unit.clone();
        let (lo, hi, step) = axis(points.iter().map(|p| p.1).chain(threshold), unit.as_deref());
        // Times at round quarter hours, three or so across.
        let quarter = 900.;
        let every = ((duration / 3.) / quarter).ceil().max(1.) * quarter;
        let mut times = Vec::new();
        let mut t = (start.as_second() as f64 / every).ceil() * every;
        while let Ok(at) = Timestamp::from_second(t as i64) {
            if at >= end {
                break;
            }
            if at >= start {
                let local = at.to_zoned_datetime(tz.clone());
                times.push((secs(at), time_words(&local, repeated(&local))));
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
            marks: {
                let mut marks: Vec<(f64, String)> = chart
                    .marks
                    .iter()
                    .filter(|m| (start..=end).contains(&m.at.as_jiff()))
                    .map(|m| (secs(m.at.as_jiff()), m.label.clone()))
                    .collect();
                // In time order: of two whose words would touch, the earlier keeps them.
                marks.sort_by(|a, b| a.0.total_cmp(&b.0));
                marks
            },
            points,
            duration,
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
    /// (QA e32006a/01): a value past the axis sits at its edge (a point or a mark past the
    /// span is left out before), and every label is clipped to the figure, the y labels to
    /// their column. No two labels under the plot touch ([`bottom_row`]).
    fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        #[cfg(test)]
        drawn::with(|d| d.canvas = Some(bounds));
        let o = bounds.origin;
        let width = f32::from(bounds.size.width);
        let x = |t: f64| {
            along(t, 0., self.duration, f64::EPSILON).map(|f| o.x + px(LEFT + (width - LEFT) * f))
        };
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
        let lines = grid(self.lo, self.hi, self.step);
        let words = labels(&lines, self.lo, self.hi, self.step, self.unit.as_deref());
        for (v, words) in lines.into_iter().zip(words) {
            let Some(at) = y(v) else { continue };
            line(window, point(left, at), point(right, at), 1., c.grid);
            let words = shape(window, &words, c.label);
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
        // Under the plot: the marks' words and the times, laid out so none touch.
        let marks: Vec<(Pixels, ShapedLine, &str)> = self
            .marks
            .iter()
            .filter_map(|(at, words)| {
                Some((x(*at)?, shape(window, words, c.label), words.as_str()))
            })
            .collect();
        let times: Vec<(Pixels, ShapedLine, &str)> = self
            .times
            .iter()
            .filter_map(|(at, words)| {
                Some((x(*at)?, shape(window, words, c.label), words.as_str()))
            })
            .collect();
        let row = bottom_row(
            &marks
                .iter()
                .map(|(at, w, _)| (f32::from(*at), f32::from(w.width)))
                .collect::<Vec<_>>(),
            &times
                .iter()
                .map(|(at, w, _)| (f32::from(*at), f32::from(w.width)))
                .collect::<Vec<_>>(),
            (f32::from(left), f32::from(right)),
        );
        for ((at, words, said), start) in marks.iter().zip(&row.marks) {
            dashed_v(window, *at, o.y + px(TOP), o.y + px(BOTTOM), 2., 3., c.mark);
            match start {
                Some(start) => put(window, cx, words, point(px(*start), o.y + px(160.)), figure),
                None => left_out(said),
            }
        }
        let line_points: Vec<Point<Pixels>> = self
            .points
            .iter()
            .filter_map(|(t, v)| Some(point(x(*t)?, y(*v)?)))
            .collect();
        if let (Some(first), Some(last)) = (line_points.first(), line_points.last()) {
            #[cfg(test)]
            drawn::with(|d| d.line = Some((*first, *last)));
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
        for ((at, words, said), kept) in times.iter().zip(&row.times) {
            if *kept {
                put(window, cx, words, point(*at, o.y + px(164.)), figure);
            } else {
                left_out(said);
            }
        }
    }
}

/// Labels under the plot closer than this touch.
const GAP: f32 = 8.;
/// A mark's words start this far from its line.
const BESIDE: f32 = 5.;

/// Where the words under the plot go: each mark's start, or None when they are left out;
/// whether each time is kept.
#[derive(Debug, PartialEq)]
struct Row {
    marks: Vec<Option<f32>>,
    times: Vec<bool>,
}

/// Lays out the row under the plot, whose labels share one height. `marks`: each mark's line
/// and its words' width, in time order; `times`: each time's start and width; `plot`: its
/// left and right. A mark's words go right of its line, or left of it when they would pass the
/// plot's right; if they fit neither side, or would touch an earlier mark's, they are left out
/// whole (its line stays). A time a mark's words would touch is left out: a mark names an
/// event, and the time axis can spare a label.
fn bottom_row(marks: &[(f32, f32)], times: &[(f32, f32)], plot: (f32, f32)) -> Row {
    let touch = |a: (f32, f32), b: (f32, f32)| a.0 < b.1 + GAP && b.0 < a.1 + GAP;
    let (left, right) = plot;
    let mut placed: Vec<(f32, f32)> = Vec::new();
    let marks = marks
        .iter()
        .map(|&(at, width)| {
            let start = if at + BESIDE + width <= right {
                at + BESIDE
            } else {
                at - BESIDE - width
            };
            let words = (start, start + width);
            let fits = start >= left && words.1 <= right;
            (fits && !placed.iter().any(|p| touch(*p, words))).then(|| {
                placed.push(words);
                start
            })
        })
        .collect();
    let times = times
        .iter()
        .map(|&(at, width)| !placed.iter().any(|p| touch(*p, (at, at + width))))
        .collect();
    Row { marks, times }
}

/// Words under the plot left out, so none touch: what the chart's tests see of them.
fn left_out(_words: &str) {
    #[cfg(test)]
    drawn::with(|d| d.left_out.push(_words.to_owned()));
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
        pub title: String,
        pub window: String,
        pub canvas: Option<Bounds<Pixels>>,
        pub points: Vec<Point<Pixels>>,
        pub labels: Vec<Label>,
        /// The words under the plot left out, so none touch.
        pub left_out: Vec<String>,
        /// The line's first and last point, when there is one.
        pub line: Option<(Point<Pixels>, Point<Pixels>)>,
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

    #[test]
    fn incident_charts_show_the_unit_without_a_threshold() {
        for (metric, unit, values) in [
            ("Checkout p95", "ms", [910., 905.25]),
            ("Errors", "%", [1.4, 1.25]),
        ] {
            let d = drawn_chart(&mut TestAppContext::single(), |c| {
                *c = json!({"bridge":"splunk","title":metric,"unit":unit,
                    "from":"2026-12-15T10:55:00Z","to":"2026-12-15T11:15:00Z",
                    "points":[{"at":"2026-12-15T11:02:00Z","value":values[0]},
                              {"at":"2026-12-15T11:03:00Z","value":values[1]}]});
            });
            inside(&d, true);
            assert_eq!(d.title, format!("{metric} ({unit})"));
            let ticks = if unit == "%" {
                vec!["1", "1.5"]
            } else {
                vec!["905", "907.5", "910"]
            };
            assert_eq!(y_words(&d), ticks);
            let (first, last) = d.line.unwrap();
            let c = the_canvas(&d);
            let left = c.left() + px(LEFT);
            let width = c.right() - left;
            assert!((first.x - (left + width * 0.35)).abs() < px(1.));
            assert!((last.x - (left + width * 0.4)).abs() < px(1.));
            assert!(first.y < last.y);
        }
        let original = drawn_chart(&mut TestAppContext::single(), |_| {});
        assert_eq!(original.title, "checkout p95");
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
            let (lo, hi, step) = axis(values.iter().copied(), None);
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
                    let (lo, hi, step) = axis(values.into_iter(), None);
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
        let (lo, hi, step) = axis([417., 912.].into_iter(), None);
        assert_eq!(grid(lo, hi, step), vec![250., 500., 750., 1000.]);
    }

    #[gpui::test]
    fn yesterday_is_not_the_last_two_hours(cx: &mut TestAppContext) {
        let d = drawn_chart(cx, |chart| {
            chart["from"] = json!("2026-12-14T09:24:00Z");
            chart["to"] = json!("2026-12-14T11:24:00Z");
        });
        assert!(!d.window.contains("last"), "{}", d.window);
        assert!(d.window.contains(&hm("2026-12-14T09:24:00Z")));
        assert!(d.window.contains(&hm("2026-12-14T11:24:00Z")));
        assert!(d.line.is_none());
    }

    #[gpui::test]
    fn even_a_fraction_before_the_window_is_not_a_sample(cx: &mut TestAppContext) {
        let d = drawn_chart(cx, |chart| {
            chart["from"] = json!("2026-12-15T09:24:00.001Z");
            chart["points"] = json!([{"at":"2026-12-15T09:24:00Z","value":12}]);
            chart["marks"] = json!([{"at":"2026-12-15T09:24:00Z","label":"outside"}]);
        });
        assert!(d.line.is_none());
        assert!(!d.labels.iter().any(|l| l.words == "outside"));
    }

    #[gpui::test]
    fn a_subsecond_window_places_both_endpoints(cx: &mut TestAppContext) {
        let d = drawn_chart(cx, |c| {
            c["from"] = json!("2026-12-15T09:24:00.001Z");
            c["to"] = json!("2026-12-15T09:24:00.002Z");
            c["points"] = json!([
                {"at":c["from"],"value":12}, {"at":c["to"],"value":13},
                {"at":"2026-12-15T09:24:00.003Z","value":11}
            ]);
        });
        let (first, last) = d.line.unwrap();
        assert_eq!(first.x, the_canvas(&d).left() + px(LEFT));
        assert_eq!(last.x, the_canvas(&d).right());
        assert!(last.y < first.y, "the later dip is outside the window");
    }

    #[test]
    fn ticks_are_round() {
        assert_eq!(ticks(417., 912.), (250., 1000., 250.));
        assert_eq!(ticks(0., 9.), (0., 10., 5.));
        assert_eq!(
            labels(&[750., 1000.], 0., 1000., 250., Some("ms")),
            ["750", "1 s"]
        );
    }

    fn instant(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    #[test]
    fn last_requires_the_exact_end_and_an_exact_duration() {
        let now = instant("2026-12-15T11:24:00Z");
        let span = |a: &str, b: &str| span_words(instant(a), instant(b), now, &TimeZone::UTC);
        let start = "2026-12-15T09:24:00Z";
        let end = "2026-12-15T11:24:00Z";
        assert_eq!(span(start, end), "last 2 h");
        assert_eq!(span("2026-12-15T10:39:00Z", end), "last 45 min");
        assert_eq!(
            span("2026-12-15T09:24:00.001Z", "2026-12-15T11:24:00.001Z"),
            "15 Dec 2026, 09:24:00.001 – 11:24:00.001"
        );
        assert_eq!(
            span("2026-12-15T11:23:59.123Z", end),
            "15 Dec 2026, 11:23:59.123 – 11:24"
        );
        assert_eq!(
            span(start, "2026-12-15T11:24:00.001Z"),
            "15 Dec 2026, 09:24 – 11:24:00.001"
        );
        assert_eq!(
            span(start, "2026-12-15T10:24:00Z"),
            "15 Dec 2026, 09:24 – 10:24"
        );
        assert_eq!(span(end, end), "Invalid time range");
        assert_eq!(span(end, start), "Invalid time range");
    }

    #[test]
    fn dates_and_repeated_hours_belong_to_the_viewers_zone() {
        let tz = TimeZone::get("America/Los_Angeles").unwrap();
        let span = |a: &str, b: &str| {
            span_words(instant(a), instant(b), instant("2026-12-15T11:24:00Z"), &tz)
        };
        assert_eq!(
            span("2026-01-01T07:24:00Z", "2026-01-01T09:24:00Z"),
            "31 Dec 2025, 23:24 – 1 Jan 2026, 01:24"
        );
        assert_eq!(
            span("2026-03-08T09:30:00Z", "2026-03-08T10:30:00Z"),
            "8 Mar 2026, 01:30 UTC-08:00 – 03:30 UTC-07:00"
        );
        assert_eq!(
            span("2026-11-01T08:30:00Z", "2026-11-01T09:30:00Z"),
            "1 Nov 2026, 01:30 UTC-07:00 – 01:30 UTC-08:00"
        );
        // Both endpoints in just the second occurrence of the same hour.
        assert_eq!(
            span("2026-11-01T09:10:00Z", "2026-11-01T09:40:00Z"),
            "1 Nov 2026, 01:10 UTC-08:00 – 01:40 UTC-08:00"
        );
    }

    #[gpui::test]
    fn the_post_window_ends_at_now_even_when_the_last_sample_does_not(cx: &mut TestAppContext) {
        let d = drawn_chart(cx, |_| {});
        assert_eq!(d.window, "last 2 h");
        let (_, last) = d.line.unwrap();
        assert!(last.x < the_canvas(&d).right());
    }

    #[gpui::test]
    fn repeated_ticks_show_which_hour_they_mean(cx: &mut TestAppContext) {
        let (card, cx) = crate::inbox::card::tests::opened_with(cx, 1, |p| {
            let c = &mut p["action"]["context"]["charts"][0];
            c["from"] = json!("2026-11-01T07:00:00Z");
            c["to"] = json!("2026-11-01T10:00:00Z");
        });
        let tz = TimeZone::get("America/Los_Angeles").unwrap();
        let plot = card.read_with(cx, |card, cx| {
            Plot::new(
                &card.proposal().action.as_ref().unwrap().context.charts[0],
                &tz,
                cx,
            )
        });
        let words: Vec<_> = plot.times.iter().map(|(_, w)| w.as_str()).collect();
        assert_eq!(words, ["00:00", "01:00 UTC-07:00", "01:00 UTC-08:00"]);
    }

    #[gpui::test]
    fn a_long_caption_fits_above_the_plot(cx: &mut TestAppContext) {
        let (_, cx) = crate::inbox::card::tests::opened_with(cx, 1, |p| {
            let c = &mut p["action"]["context"]["charts"][0];
            c["title"] = json!("checkout p95 across all upstream services, retries and releases");
            c["from"] = json!("2025-11-01T23:24:00.123Z");
            c["to"] = json!("2026-12-15T09:24:00.456Z");
        });
        drawn::start();
        cx.simulate_resize(gpui::size(px(420.), px(900.)));
        cx.run_until_parked();
        let d = drawn::take();
        let plot = the_canvas(&d);
        let caption = cx.debug_bounds("chart-window").unwrap();
        assert!(
            caption.left() >= plot.left() && caption.right() <= plot.right(),
            "{caption:?} {plot:?}"
        );
        assert!(caption.bottom() + px(8.) <= plot.top());
    }

    // ---- Part 1: the axis's words ------------------------------------------------------------

    /// The words of the axis `values` make, line by line.
    fn axis_words(values: &[f64], unit: Option<&str>) -> Vec<String> {
        let (lo, hi, step) = axis(values.iter().copied(), unit);
        labels(&grid(lo, hi, step), lo, hi, step, unit)
    }

    /// QA 27455bc/01: each line's words state its own value, however close the lines.
    #[test]
    fn each_label_states_its_own_line() {
        let cases: [(&[f64], Option<&str>, &[&str]); 11] = [
            (
                &[10_000., 10_060.],
                None,
                &["10,000", "10,025", "10,050", "10,075"],
            ),
            (&[1e6, 1.6e6], None, &["1M", "1.25M", "1.5M", "1.75M"]),
            (
                &[10_000., 10_600.],
                None,
                &["10k", "10.25k", "10.5k", "10.75k"],
            ),
            (
                &[10_000., 10_060.],
                Some("ms"),
                &["10 s", "10.025 s", "10.05 s", "10.075 s"],
            ),
            (&[0., 7.5e304], None, &["0", "2.5e304", "5e304", "7.5e304"]),
            (&[0., 4e307], None, &["0", "2.5e307", "5e307"]),
            (&[417., 912.], Some("ms"), &["250", "500", "750", "1 s"]),
            (&[-500., 1000.], None, &["-500", "0", "500", "1000"]),
            // From 0, in letters: 0 is "0".
            (&[0., 15_000.], None, &["0", "5k", "10k", "15k"]),
            (&[0., 1.6e6], None, &["0", "1M", "2M"]),
            // Under a thousandth of its level, the step is the next round one past it.
            (
                &[999_999.5, 1_000_000.5],
                None,
                &["997.5k", "1000k", "1002.5k"],
            ),
        ];
        for (values, unit, want) in cases {
            assert_eq!(axis_words(values, unit), want, "{values:?} {unit:?}");
        }
    }

    /// A label read back: its letter, exponent, thousands and seconds undone.
    fn read_back(words: &str) -> f64 {
        let (words, scale) = match words.strip_suffix(" s") {
            Some(w) => (w, 1000.),
            None => (words, 1.),
        };
        let (words, size) = LETTERS
            .iter()
            .find_map(|(size, letter)| words.strip_suffix(letter).map(|w| (w, *size)))
            .unwrap_or((words, 1.));
        words.replace(',', "").parse::<f64>().unwrap() * size * scale
    }

    /// A small generator, the same each run.
    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// Over ranges of every size, level and sign: an axis's labels are distinct, short, and
    /// each read back is its line's value.
    #[test]
    fn every_axis_reads_true() {
        let mut rng = Lcg(27455);
        for case in 0..20_000 {
            // A level from 1 to 1e307, a span a fraction of it, either side of zero.
            let level = 10f64.powf(rng.next() * 307.);
            let span = level * 10f64.powf(-rng.next() * 5.);
            let a = match case % 4 {
                0 => level,
                1 => -level - span,
                2 => -span * rng.next(),
                // From 0: a line at 0 in whatever way the axis is written.
                _ => 0.,
            };
            let values = [a, a + span];
            for unit in [None, Some("ms")] {
                let (lo, hi, step) = axis(values.iter().copied(), unit);
                let lines = grid(lo, hi, step);
                let words = labels(&lines, lo, hi, step, unit);
                let mut seen = words.clone();
                seen.sort();
                seen.dedup();
                assert_eq!(seen.len(), words.len(), "{values:?} {unit:?}: {words:?}");
                for (v, w) in lines.iter().zip(&words) {
                    if v.abs() <= step * 1e-6 {
                        assert_eq!(w, "0", "{values:?} {unit:?}: {words:?}");
                    }
                    let back = read_back(w);
                    assert!(
                        (back - v).abs() <= step / 1000. + v.abs() * 1e-12,
                        "{values:?} {unit:?}: {w} for {v} (step {step})"
                    );
                    assert!(w.chars().count() <= WIDEST, "{values:?}: {w}");
                }
            }
        }
    }

    // ---- Part 2: the row under the plot -------------------------------------------------------

    /// The labels under the plot: none closer than GAP to another.
    fn apart(d: &drawn::Drawn) {
        let c = the_canvas(d);
        let row: Vec<&drawn::Label> = d
            .labels
            .iter()
            .filter(|l| l.baseline >= c.origin.y + px(156.))
            .collect();
        for (i, a) in row.iter().enumerate() {
            for b in &row[i + 1..] {
                // The agreed gap, 8 px, not the constant: a smaller one must fail here.
                let touch = a.left < b.right + px(8.) && b.left < a.right + px(8.);
                assert!(!touch, "{a:?} touches {b:?}");
            }
        }
    }

    fn with_marks(cx: &mut TestAppContext, marks: Value) -> drawn::Drawn {
        drawn_chart(cx, |c| c["marks"] = marks)
    }

    /// A UTC time as the chart writes it, in the zone the card is drawn in.
    fn hm(utc: &str) -> String {
        utc.parse::<Timestamp>()
            .unwrap()
            .to_zoned_datetime(TimeZone::system())
            .strftime("%H:%M")
            .to_string()
    }

    /// QA 27455bc/02: a mark's words over a time, or over another mark's. Each case in an app
    /// of its own: a card left open from another would paint into the recorder.
    #[test]
    fn labels_under_the_plot_never_touch() {
        let cases = [
            (
                json!([{"at": "2026-12-15T10:30:00Z", "label": "v2.32.0"}]),
                vec![hm("2026-12-15T10:30:00Z")],
            ),
            // The test's font is 6 px a character: "rollback" doesn't fit right of 11:14, so
            // it goes left of its line, clear of 11:15. At 11:12 it fits right, over 11:15.
            (
                json!([{"at": "2026-12-15T11:14:00Z", "label": "rollback"}]),
                vec![],
            ),
            (
                json!([{"at": "2026-12-15T11:12:00Z", "label": "rollback"}]),
                vec![hm("2026-12-15T11:15:00Z")],
            ),
            (
                json!([{"at": "2026-12-15T10:01:00Z", "label": "v2.31.1"},
                    {"at": "2026-12-15T10:00:00Z", "label": "v2.31.0"}]),
                vec!["v2.31.1".to_owned()],
            ),
            (
                json!([{"at": "2026-12-15T11:24:00Z", "label": "at to"}]),
                vec![hm("2026-12-15T11:15:00Z")],
            ),
        ];
        for (marks, out) in cases {
            let d = with_marks(&mut TestAppContext::single(), marks.clone());
            apart(&d);
            inside(&d, true);
            assert_eq!(d.left_out, out, "{marks}");
            for m in marks.as_array().unwrap() {
                let words = m["label"].as_str().unwrap();
                assert!(
                    out.iter().any(|o| o == words) || d.labels.iter().any(|l| l.words == words),
                    "{words} drawn"
                );
            }
        }
    }

    /// Words wider than the plot either side of their line are left out whole.
    #[gpui::test]
    fn words_that_fit_nowhere_are_left_out(cx: &mut TestAppContext) {
        let long =
            "a deploy whose name runs on and on past the whole width of the chart ".repeat(2);
        let d = with_marks(cx, json!([{"at": "2026-12-15T10:20:00Z", "label": long}]));
        assert_eq!(d.left_out, [long.as_str()]);
        assert!(!d.labels.iter().any(|l| l.words == long));
    }

    /// Any marks, any widths: what is drawn under the plot never touches and stays on the
    /// plot; every mark's words are drawn or left out.
    #[test]
    fn the_row_never_touches() {
        let mut rng = Lcg(2);
        let plot = (40., 646.);
        for _ in 0..5_000 {
            let mut marks: Vec<(f32, f32)> = (0..(rng.next() * 7.) as usize)
                .map(|_| {
                    let at = plot.0 + (plot.1 - plot.0) * rng.next() as f32;
                    (at, 8. + 120. * rng.next() as f32)
                })
                .collect();
            marks.sort_by(|a, b| a.0.total_cmp(&b.0));
            let every = 60. + 200. * rng.next() as f32;
            let times: Vec<(f32, f32)> = (0..)
                .map(|i| plot.0 + every * i as f32)
                .take_while(|t| *t < plot.1)
                .map(|t| (t, 25.))
                .collect();
            let row = bottom_row(&marks, &times, plot);
            assert_eq!(row.marks.len(), marks.len());
            assert_eq!(row.times.len(), times.len());
            let mut drawn: Vec<(f32, f32)> = marks
                .iter()
                .zip(&row.marks)
                .filter_map(|((_, w), s)| s.map(|s| (s, s + w)))
                .collect();
            for (m, s) in drawn.iter().zip(row.marks.iter().flatten()) {
                assert!(m.0 >= plot.0 && m.1 <= plot.1, "{s} {m:?}");
            }
            drawn.extend(
                times
                    .iter()
                    .zip(&row.times)
                    .filter(|(_, kept)| **kept)
                    .map(|((t, w), _)| (*t, t + w)),
            );
            for (i, a) in drawn.iter().enumerate() {
                for b in &drawn[i + 1..] {
                    assert!(!(a.0 < b.1 + 8. && b.0 < a.1 + 8.), "{a:?} {b:?}");
                }
            }
        }
    }

    /// The same, as the chart paints it, over random marks and spans, each in an app of its
    /// own.
    #[test]
    fn random_marks_never_touch() {
        let mut rng = Lcg(39);
        for _ in 0..60 {
            let hours = 1 + (rng.next() * 23.) as i64;
            let to: Timestamp = "2026-12-15T11:24:00Z".parse().unwrap();
            let from = to - jiff::SignedDuration::from_hours(hours);
            let marks: Vec<Value> = (0..(rng.next() * 6.) as usize)
                .map(|i| {
                    let at = from.as_second()
                        + ((to.as_second() - from.as_second()) as f64 * rng.next()) as i64;
                    json!({"at": Timestamp::from_second(at).unwrap().to_string(),
                        "label": format!("m{i}{}", "x".repeat((rng.next() * 12.) as usize))})
                })
                .collect();
            let d = drawn_chart(&mut TestAppContext::single(), |c| {
                c["from"] = json!(from.to_string());
                c["marks"] = json!(marks);
            });
            apart(&d);
            inside(&d, true);
            for m in &marks {
                let words = m["label"].as_str().unwrap();
                assert!(
                    d.left_out.iter().any(|w| w == words)
                        || d.labels.iter().any(|l| l.words == words),
                    "{words}"
                );
            }
        }
    }

    // ---- Part 3: points outside the span ------------------------------------------------------

    fn y_words(d: &drawn::Drawn) -> Vec<String> {
        let c = the_canvas(d);
        d.labels
            .iter()
            .filter(|l| l.right <= c.origin.x + px(LEFT))
            .map(|l| l.words.clone())
            .collect()
    }

    /// QA 27455bc: a point an hour before `from`, a hundred times the rest, is left out: the
    /// axis is the span's, and nothing is pinned at the left edge.
    #[test]
    fn a_point_before_the_span_is_left_out() {
        let plain = drawn_chart(&mut TestAppContext::single(), |_| {});
        let d = drawn_chart(&mut TestAppContext::single(), |c| {
            c["points"][0]["at"] = json!("2026-12-15T08:24:00Z");
            c["points"][0]["value"] = json!(91_200);
        });
        assert_eq!(y_words(&d), y_words(&plain));
        let (first, _) = d.line.unwrap();
        let left = the_canvas(&d).origin.x + px(LEFT);
        assert!(first.x > left + px(1.), "{first:?}");
    }

    /// A point after `to`, the same.
    #[test]
    fn a_point_after_the_span_is_left_out() {
        let plain = drawn_chart(&mut TestAppContext::single(), |_| {});
        let d = drawn_chart(&mut TestAppContext::single(), |c| {
            let last = c["points"].as_array().unwrap().len() - 1;
            c["points"][last]["at"] = json!("2026-12-15T12:30:00Z");
            c["points"][last]["value"] = json!(91_200);
        });
        assert_eq!(y_words(&d), y_words(&plain));
        let (_, last) = d.line.unwrap();
        let c = the_canvas(&d);
        assert!(last.x < c.origin.x + c.size.width - px(1.), "{last:?}");
    }

    /// No point inside the span: the grid, the threshold and the marks, and no line.
    #[gpui::test]
    fn no_point_in_the_span_draws_no_line(cx: &mut TestAppContext) {
        let d = drawn_chart(cx, |c| {
            for p in c["points"].as_array_mut().unwrap() {
                p["at"] = json!("2026-12-15T08:00:00Z");
            }
        });
        assert!(d.line.is_none());
        let words: Vec<&str> = d.labels.iter().map(|l| l.words.as_str()).collect();
        assert!(
            words.contains(&"800 ms") && words.contains(&"v2.31.0"),
            "{words:?}"
        );
        assert!(!y_words(&d).is_empty());
    }
}
