//! A proposal's chart: evidence (`context.charts`), drawn under the message, outside its bubble
//! (frame `inbox-post`): the values over time, the threshold, the marks, the latest value.

use armageddon_proto::local_api::proposals::Chart;
use gpui::{
    AnyElement, App, Bounds, Hsla, IntoElement, ParentElement as _, PathBuilder, Pixels, Point,
    SharedString, Styled as _, TextRun, Window, canvas, div, point, px,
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

/// The value axis for `values` (the points and the threshold): its round ends and step, or
/// 0 to 1 when there is nothing finite to scale.
pub fn axis(values: impl Iterator<Item = f64>) -> (f64, f64, f64) {
    let (lo, hi) = values
        .filter(|v| v.is_finite())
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
        Some("ms") if value >= 1000. => format!("{} s", trim(value / 1000.)),
        _ => trim(value),
    }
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
            .collect();
        let threshold = chart.threshold.as_ref().and_then(|t| t.as_f64());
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
                    Some(u) => format!("{} {u}", trim(v)),
                    None => trim(v),
                };
                (v, words)
            }),
            marks: chart
                .marks
                .iter()
                .map(|m| (secs(m.at.as_jiff()), m.label.clone()))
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

    fn paint(&self, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let o = bounds.origin;
        let width = f32::from(bounds.size.width);
        let x = |t: f64| {
            let span = (self.to - self.from).max(1.);
            o.x + px(LEFT + (width - LEFT) * ((t - self.from) / span) as f32)
        };
        let y = |v: f64| {
            let span = (self.hi - self.lo).max(f64::EPSILON);
            o.y + px(BOTTOM - (BOTTOM - TOP) * ((v - self.lo) / span) as f32)
        };
        let (left, right) = (o.x + px(LEFT), o.x + bounds.size.width);
        let c = &self.colors;
        // The grid and the y labels.
        for v in grid(self.lo, self.hi, self.step) {
            line(window, point(left, y(v)), point(right, y(v)), 1., c.grid);
            let words = tick_words(v, self.unit.as_deref());
            label(
                window,
                cx,
                &words,
                point(o.x + px(LEFT - 8.), y(v) + px(4.)),
                c.label,
                true,
            );
        }
        if let Some((value, words)) = &self.threshold {
            dashed_h(window, left, right, y(*value), 3., 3., c.threshold);
            label(
                window,
                cx,
                words,
                point(left + px(7.6), y(*value) - px(5.)),
                c.threshold_label,
                false,
            );
        }
        for (at, words) in &self.marks {
            dashed_v(
                window,
                x(*at),
                o.y + px(TOP),
                o.y + px(BOTTOM),
                2.,
                3.,
                c.mark,
            );
            label(
                window,
                cx,
                words,
                point(x(*at) + px(5.), o.y + px(160.)),
                c.label,
                false,
            );
        }
        if let (Some(first), Some(last)) = (self.points.first(), self.points.last()) {
            let mut area = PathBuilder::fill();
            area.move_to(point(x(first.0), o.y + px(BOTTOM)));
            for p in &self.points {
                area.line_to(point(x(p.0), y(p.1)));
            }
            area.line_to(point(x(last.0), o.y + px(BOTTOM)));
            area.close();
            if let Ok(path) = area.build() {
                window.paint_path(path, c.line.opacity(0.12));
            }
            let mut stroke = PathBuilder::stroke(px(2.));
            stroke.move_to(point(x(first.0), y(first.1)));
            for p in self.points.iter().skip(1) {
                stroke.line_to(point(x(p.0), y(p.1)));
            }
            if let Ok(path) = stroke.build() {
                window.paint_path(path, c.line);
            }
            let end = point(x(last.0), y(last.1));
            dot(window, end, 4.5, c.background);
            dot(window, end, 2.5, c.line);
        }
        for (at, words) in &self.times {
            label(
                window,
                cx,
                words,
                point(x(*at), o.y + px(164.)),
                c.label,
                false,
            );
        }
    }
}

fn line(window: &mut Window, from: Point<Pixels>, to: Point<Pixels>, width: f32, color: Hsla) {
    let mut path = PathBuilder::stroke(px(width));
    path.move_to(from);
    path.line_to(to);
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
    path.move_to(point(at.x + r, at.y));
    path.arc_to(point(r, r), px(0.), false, true, point(at.x - r, at.y));
    path.arc_to(point(r, r), px(0.), false, true, point(at.x + r, at.y));
    path.close();
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

/// A 10 px label with its baseline at `at`; `end` right-aligns it there, as `text-anchor: end`.
fn label(
    window: &mut Window,
    cx: &mut App,
    words: &str,
    at: Point<Pixels>,
    color: Hsla,
    end: bool,
) {
    let font = gpui::font(SANS);
    let size = px(LABEL);
    let run = TextRun {
        len: words.len(),
        font,
        color,
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped =
        window
            .text_system()
            .shape_line(SharedString::from(words.to_owned()), size, &[run], None);
    let ascent = size * 0.8;
    let x = if end { at.x - shaped.width } else { at.x };
    let _ = shaped.paint(
        point(x, at.y - ascent),
        size,
        gpui::TextAlign::Left,
        None,
        window,
        cx,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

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
