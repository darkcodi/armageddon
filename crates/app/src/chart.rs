//! The app's charts: a series over time as a line, its axis, threshold, marks and latest value,
//! painted on a canvas. A proposal's evidence (`inbox::chart`) and a pin's chart draw with it.

use gpui::{
    App, Bounds, ContentMask, Hsla, PathBuilder, Pixels, Point, ShapedLine, SharedString, TextRun,
    Window, point, px,
};
use gpui_component::ActiveTheme as _;
use jiff::tz::{AmbiguousOffset, TimeZone};
use jiff::{Timestamp, ZonedDateTime};

use crate::assets::SANS;
use crate::theme::States;

/// The plot's height, its top and its bottom, as the frame's 646 × 168 drawing has them.
pub(crate) const HEIGHT: f32 = 168.;
pub(crate) const TOP: f32 = 16.;
pub(crate) const BOTTOM: f32 = 148.;
/// Left of the plot: the y labels.
pub(crate) const LEFT: f32 = 40.;
pub(crate) const LABEL: f32 = 10.;

pub(crate) fn repeated(at: &ZonedDateTime) -> bool {
    matches!(
        at.time_zone()
            .to_ambiguous_timestamp(at.datetime())
            .offset(),
        AmbiguousOffset::Fold { .. }
    )
}

pub(crate) fn time_words(at: &ZonedDateTime, offset: bool) -> String {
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
pub(crate) fn ticks(lo: f64, hi: f64) -> (f64, f64, f64) {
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
pub(crate) const GRID_MAX: usize = 8;

/// The furthest out the axis reaches for a value: past it, `hi - lo` and the rounded ends
/// could overflow (QA e32006a/01). A value beyond it sits at the axis's edge.
pub(crate) const REACH: f64 = f64::MAX / 4.;

/// The most characters a y label has: what its column holds.
pub(crate) const WIDEST: usize = 8;

/// The value axis for `values` (the points and the threshold): its round ends and step, or
/// 0 to 1 when there is nothing finite to scale. The step is the finest round one whose
/// labels ([`labels`], in `unit`) fit their column.
pub(crate) fn axis(values: impl Iterator<Item = f64>, unit: Option<&str>) -> (f64, f64, f64) {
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
pub(crate) fn coarser(step: f64) -> f64 {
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
pub(crate) fn grid(lo: f64, hi: f64, step: f64) -> Vec<f64> {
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
pub(crate) const EXPONENT: f64 = 1e15;
/// The letters a label can take, largest first.
pub(crate) const LETTERS: [(f64, &str); 4] = [(1e12, "T"), (1e9, "B"), (1e6, "M"), (1e3, "k")];

/// The grid's words, one for each of `values` (the lines of an axis from `lo` to `hi`, `step`
/// apart): each as precise as the step needs and no more, so no two read the same and each
/// states its own line. One way of writing for the whole axis; ms past a second as seconds
/// ("1 s"), as the frame has them.
pub(crate) fn labels(
    values: &[f64],
    lo: f64,
    hi: f64,
    step: f64,
    unit: Option<&str>,
) -> Vec<String> {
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
pub(crate) enum Way {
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
pub(crate) fn decimals(x: f64) -> usize {
    let x = x.abs();
    (0..16)
        .find(|&d| {
            let scaled = x * 10f64.powi(d as i32);
            (scaled - scaled.round()).abs() <= 1e-9 * scaled.max(1.)
        })
        .unwrap_or(16)
}

/// `v` to `d` decimals, its trailing zeros trimmed.
pub(crate) fn fixed(v: f64, d: usize) -> String {
    trim_zeros(&format!("{v:.d$}")).to_owned()
}

pub(crate) fn trim_zeros(s: &str) -> &str {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.')
    } else {
        s
    }
}

/// A number short enough for a chart's label: as it is below 10 000, then "12k", "1.2M",
/// "3B", "4.5T", and past that one figure and its exponent, "5e307".
pub(crate) fn compact(v: f64) -> String {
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
pub(crate) fn along(v: f64, lo: f64, hi: f64, least: f64) -> Option<f32> {
    let f = (v - lo) / (hi - lo).max(least);
    (!f.is_nan()).then(|| f.clamp(0., 1.) as f32)
}

pub(crate) fn trim(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// What the canvas paints, worked out before it is laid out.
pub(crate) struct Plot {
    pub(crate) points: Vec<(f64, f64)>,
    /// A dashed line to compare with: a burndown's ideal.
    pub(crate) guide: Vec<(f64, f64)>,
    pub(crate) look: Look,
    pub(crate) duration: f64,
    pub(crate) lo: f64,
    pub(crate) hi: f64,
    pub(crate) step: f64,
    pub(crate) threshold: Option<(f64, String)>,
    pub(crate) marks: Vec<(f64, String)>,
    pub(crate) times: Vec<(f64, String)>,
    pub(crate) unit: Option<String>,
    pub(crate) colors: Colors,
}

/// A series over time, as its source gives it: the points, a guide, a threshold and marks
/// between `start` and `end`.
pub(crate) struct Series {
    pub(crate) start: Timestamp,
    pub(crate) end: Timestamp,
    pub(crate) points: Vec<(Timestamp, f64)>,
    pub(crate) guide: Vec<(Timestamp, f64)>,
    pub(crate) threshold: Option<f64>,
    pub(crate) marks: Vec<(Timestamp, String)>,
    pub(crate) unit: Option<String>,
}

/// How a plot is drawn: its height, whether it has its axes' words (the values left, the
/// times under) or only a baseline, whether the area under the line is filled, and about how
/// many times go across.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Look {
    pub(crate) height: f32,
    /// The plot's top and bottom within its height.
    pub(crate) top: f32,
    pub(crate) bottom: f32,
    pub(crate) axes: bool,
    pub(crate) fill: bool,
    pub(crate) across: f64,
    /// The size of its words.
    pub(crate) label: f32,
    /// A pin's: the threshold a muted dash with no words, and the marks' words at the top,
    /// before their line.
    pub(crate) quiet: bool,
}

impl Look {
    /// A proposal's evidence (frame `inbox-post`).
    pub(crate) const FIGURE: Look = Look {
        height: HEIGHT,
        top: TOP,
        bottom: BOTTOM,
        axes: true,
        fill: true,
        across: 3.,
        label: LABEL,
        quiet: false,
    };

    /// The plot's top and bottom within its canvas, and the left the values' words leave.
    fn top(&self) -> f32 {
        self.top
    }
    fn bottom(&self) -> f32 {
        self.bottom
    }
    fn left(&self) -> f32 {
        if self.axes { LEFT } else { 0. }
    }
}

pub(crate) struct Colors {
    pub(crate) line: Hsla,
    pub(crate) guide: Hsla,
    pub(crate) grid: Hsla,
    pub(crate) label: Hsla,
    pub(crate) threshold: Hsla,
    pub(crate) threshold_label: Hsla,
    pub(crate) mark: Hsla,
    pub(crate) background: Hsla,
}

impl Plot {
    /// The plot of `series`, worked out before it is laid out.
    pub(crate) fn of(series: &Series, look: Look, tz: &TimeZone, cx: &App) -> Self {
        // Check membership before converting to plot coordinates. Subtract the origin
        // first so even nearby instants in a fractional second remain distinct.
        let (start, end) = (series.start, series.end);
        let secs = |t: Timestamp| (t.as_nanosecond() - start.as_nanosecond()) as f64 / 1e9;
        let duration = secs(end);
        // A point outside the span is left out, as a mark is: it would name a time the chart
        // doesn't show, and its value would set the axis.
        let within = |points: &[(Timestamp, f64)]| -> Vec<(f64, f64)> {
            points
                .iter()
                .filter(|p| (start..=end).contains(&p.0))
                .map(|p| (secs(p.0), p.1))
                .filter(|p| p.1.is_finite())
                .collect()
        };
        let points = within(&series.points);
        let guide = within(&series.guide);
        let threshold = series.threshold.filter(|v| v.is_finite());
        let unit = series.unit.clone();
        let (mut lo, mut hi, step) = axis(
            points.iter().chain(&guide).map(|p| p.1).chain(threshold),
            unit.as_deref(),
        );
        // Without its axes' words, from 0 (or below) to the highest value, no round ends.
        if !look.axes {
            let values = points.iter().chain(&guide).map(|p| p.1).chain(threshold);
            let (low, high) = values.fold((0f64, f64::MIN), |(l, h), v| (l.min(v), h.max(v)));
            if high > low {
                (lo, hi) = (low, high);
            }
        }
        // Times at round quarter hours, `across` or so of them.
        let quarter = 900.;
        let every = ((duration / look.across) / quarter).ceil().max(1.) * quarter;
        let mut times = Vec::new();
        if look.axes {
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
                let mut marks: Vec<(f64, String)> = series
                    .marks
                    .iter()
                    .filter(|m| (start..=end).contains(&m.0))
                    .map(|m| (secs(m.0), m.1.clone()))
                    .collect();
                // In time order: of two whose words would touch, the earlier keeps them.
                marks.sort_by(|a, b| a.0.total_cmp(&b.0));
                marks
            },
            points,
            guide,
            look,
            duration,
            lo,
            hi,
            step,
            times,
            unit,
            colors: Colors {
                line: theme.chart_1,
                guide: theme.chart_4,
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
    pub(crate) fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        #[cfg(test)]
        drawn::with(|d| d.canvas = Some(bounds));
        let o = bounds.origin;
        let width = f32::from(bounds.size.width);
        let look = self.look;
        let (pad, top, bottom, height) = (look.left(), look.top(), look.bottom(), look.height);
        let x = |t: f64| {
            along(t, 0., self.duration, f64::EPSILON).map(|f| o.x + px(pad + (width - pad) * f))
        };
        let y = |v: f64| {
            along(v, self.lo, self.hi, f64::EPSILON).map(|f| o.y + px(bottom - (bottom - top) * f))
        };
        let (left, right) = (o.x + px(pad), o.x + bounds.size.width);
        // The figure's padding, less 4 px: labels end before its border.
        let figure = Bounds::from_corners(
            point(o.x - px(12.), o.y),
            point(right + px(12.), o.y + px(height)),
        );
        let column = Bounds::from_corners(figure.origin, point(left - px(4.), o.y + px(height)));
        let c = &self.colors;
        // The grid and the y labels; without its axes' words, only a baseline.
        if !look.axes {
            let at = o.y + px(bottom);
            line(window, point(left, at), point(right, at), 1., c.grid);
        }
        let lines = if look.axes {
            grid(self.lo, self.hi, self.step)
        } else {
            Vec::new()
        };
        let words = labels(&lines, self.lo, self.hi, self.step, self.unit.as_deref());
        for (v, words) in lines.into_iter().zip(words) {
            let Some(at) = y(v) else { continue };
            line(window, point(left, at), point(right, at), 1., c.grid);
            let words = shape(window, &words, c.label, look.label);
            let start = o.x + px(pad - 8.) - words.width;
            put(
                window,
                cx,
                &words,
                point(start, at + px(4.)),
                column,
                look.label,
            );
        }
        if let Some((at, words)) = self.threshold.as_ref().and_then(|(v, w)| Some((y(*v)?, w))) {
            if look.quiet {
                dashed_h(window, left, right, at, 4., 4., c.label);
            } else {
                dashed_h(window, left, right, at, 3., 3., c.threshold);
                let words = shape(window, words, c.threshold_label, look.label);
                put(
                    window,
                    cx,
                    &words,
                    point(left + px(7.6), at - px(5.)),
                    figure,
                    look.label,
                );
            }
        }
        // Under the plot: the marks' words and the times, laid out so none touch.
        let marks: Vec<(Pixels, ShapedLine, &str)> = self
            .marks
            .iter()
            .filter_map(|(at, words)| {
                Some((
                    x(*at)?,
                    shape(window, words, c.label, look.label),
                    words.as_str(),
                ))
            })
            .collect();
        let times: Vec<(Pixels, ShapedLine, &str)> = self
            .times
            .iter()
            .filter_map(|(at, words)| {
                Some((
                    x(*at)?,
                    shape(window, words, c.label, look.label),
                    words.as_str(),
                ))
            })
            .collect();
        let row = bottom_row(
            &marks
                .iter()
                .filter(|_| !look.quiet)
                .map(|(at, w, _)| (f32::from(*at), f32::from(w.width)))
                .collect::<Vec<_>>(),
            &times
                .iter()
                .map(|(at, w, _)| (f32::from(*at), f32::from(w.width)))
                .collect::<Vec<_>>(),
            (f32::from(left), f32::from(right)),
        );
        if look.quiet {
            // Above, before their line: "v2.31.0 ┊".
            for (at, words, _) in &marks {
                dashed_v(window, *at, o.y + px(top), o.y + px(bottom), 2., 3., c.mark);
                let start = *at - px(6.) - words.width;
                put(
                    window,
                    cx,
                    words,
                    point(start, o.y + px(top + 14.)),
                    figure,
                    look.label,
                );
            }
        }
        for ((at, words, said), start) in marks.iter().zip(&row.marks).filter(|_| !look.quiet) {
            dashed_v(window, *at, o.y + px(top), o.y + px(bottom), 2., 3., c.mark);
            match start {
                Some(start) => put(
                    window,
                    cx,
                    words,
                    point(px(*start), o.y + px(bottom + 12.)),
                    figure,
                    look.label,
                ),
                None => left_out(said),
            }
        }
        // The guide, dashed, under the line.
        let guide: Vec<Point<Pixels>> = self
            .guide
            .iter()
            .filter_map(|(t, v)| Some(point(x(*t)?, y(*v)?)))
            .collect();
        for pair in guide.windows(2) {
            dashed(window, pair[0], pair[1], 4., 4., c.guide);
        }
        let line_points: Vec<Point<Pixels>> = self
            .points
            .iter()
            .filter_map(|(t, v)| Some(point(x(*t)?, y(*v)?)))
            .collect();
        if let (Some(first), Some(last)) = (line_points.first(), line_points.last()) {
            #[cfg(test)]
            drawn::with(|d| d.line = Some((*first, *last)));
            if look.fill {
                let bottom = o.y + px(bottom);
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
            }
            let mut stroke = PathBuilder::stroke(px(2.));
            stroke.move_to(seen(*first));
            for p in line_points.iter().skip(1) {
                stroke.line_to(seen(*p));
            }
            if let Ok(path) = stroke.build() {
                window.paint_path(path, c.line);
            }
            // The latest value, but on a bare area (frame pins-blocks).
            if look.axes || !look.fill {
                #[cfg(test)]
                drawn::with(|d| d.dots += 1);
                dot(window, *last, 4.5, c.background);
                dot(window, *last, 2.5, c.line);
            }
        }
        for ((at, words, said), kept) in times.iter().zip(&row.times) {
            if *kept {
                put(
                    window,
                    cx,
                    words,
                    point(*at, o.y + px(bottom + 16.)),
                    figure,
                    look.label,
                );
            } else {
                left_out(said);
            }
        }
    }
}

/// Labels under the plot closer than this touch.
pub(crate) const GAP: f32 = 8.;
/// A mark's words start this far from its line.
pub(crate) const BESIDE: f32 = 5.;

/// Where the words under the plot go: each mark's start, or None when they are left out;
/// whether each time is kept.
#[derive(Debug, PartialEq)]
pub(crate) struct Row {
    pub(crate) marks: Vec<Option<f32>>,
    pub(crate) times: Vec<bool>,
}

/// Lays out the row under the plot, whose labels share one height. `marks`: each mark's line
/// and its words' width, in time order; `times`: each time's start and width; `plot`: its
/// left and right. A mark's words go right of its line, or left of it when they would pass the
/// plot's right; if they fit neither side, or would touch an earlier mark's, they are left out
/// whole (its line stays). A time a mark's words would touch is left out: a mark names an
/// event, and the time axis can spare a label.
pub(crate) fn bottom_row(marks: &[(f32, f32)], times: &[(f32, f32)], plot: (f32, f32)) -> Row {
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
pub(crate) fn left_out(_words: &str) {
    #[cfg(test)]
    drawn::with(|d| d.left_out.push(_words.to_owned()));
}

/// A point on its way into a path: what the chart's tests see of it.
pub(crate) fn seen(p: Point<Pixels>) -> Point<Pixels> {
    #[cfg(test)]
    drawn::with(|d| d.points.push(p));
    p
}

pub(crate) fn line(
    window: &mut Window,
    from: Point<Pixels>,
    to: Point<Pixels>,
    width: f32,
    color: Hsla,
) {
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(seen(from));
    path.line_to(seen(to));
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

pub(crate) fn dashed_h(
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

/// A dashed line from `a` to `b`, `on` drawn and `off` left, along it.
pub(crate) fn dashed(
    window: &mut Window,
    a: Point<Pixels>,
    b: Point<Pixels>,
    on: f32,
    off: f32,
    color: Hsla,
) {
    let (dx, dy) = (f32::from(b.x - a.x), f32::from(b.y - a.y));
    let length = (dx * dx + dy * dy).sqrt();
    if !length.is_finite() || length <= 0. {
        return;
    }
    let at = |d: f32| point(a.x + px(dx * d / length), a.y + px(dy * d / length));
    let mut d = 0.;
    while d < length {
        line(window, at(d), at((d + on).min(length)), 1.5, color);
        d += on + off;
    }
}

pub(crate) fn dashed_v(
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

pub(crate) fn dot(window: &mut Window, at: Point<Pixels>, r: f32, color: Hsla) {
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
pub(crate) fn shape(window: &mut Window, words: &str, color: Hsla, size: f32) -> ShapedLine {
    let run = TextRun {
        len: words.len(),
        font: gpui::font(SANS),
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(SharedString::from(words.to_owned()), px(size), &[run], None)
}

/// A label starting at `at.x`, its baseline at `at.y`, and nothing of it outside `within`.
pub(crate) fn put(
    window: &mut Window,
    cx: &mut App,
    words: &ShapedLine,
    at: Point<Pixels>,
    within: Bounds<Pixels>,
    size: f32,
) {
    let size = px(size);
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
pub(crate) mod drawn {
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
        /// The latest values' dots drawn.
        pub dots: usize,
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

    pub(crate) fn with(f: impl FnOnce(&mut Drawn)) {
        DRAWN.with(|d| {
            if let Some(d) = d.borrow_mut().as_mut() {
                f(d);
            }
        });
    }
}
