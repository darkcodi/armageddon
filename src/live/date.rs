//! A button that opens a few choices, and one for how far to look back, which also takes a date of
//! one's own. Both can be used without a pointer.
use super::*;
use crate::{domain::Time, history::Lookback};
use chrono::{DateTime, Datelike, Days, Local, Months, NaiveDate, TimeDelta, TimeZone};

const DAY: Vec2 = vec2(36., 32.);
const MONTH: f32 = 7. * DAY.x;
/// Around what a popup has in it, with its edge.
const MARGIN: f32 = 7.;
/// How wide the button of a `period` is, so that its calendar fits below it.
pub(super) const PERIOD: f32 = MONTH + 2. * MARGIN;
/// No service has anything older, so an earlier year is a slip of the finger.
const FIRST_YEAR: i32 = 2000;
const OWN: &str = "Custom date";

/// A button that shows how far to look back and opens the choices right below it, or above it where
/// there is no room. Returns the one that was picked, even if nothing changes. After `choices`
/// comes a date of one's own, which is typed or picked from a calendar in the same place. Without
/// choices, that is all there is. The date has to be in the past, and before `before` if that is
/// given.
///
/// `key` tells it from others on the page. Tab reaches the button, Enter opens it, the arrows and
/// Enter pick, and Escape closes it.
pub(super) fn period(
    ui: &Ui,
    t: &Theme,
    r: Rect,
    key: &str,
    current: Option<Lookback>,
    choices: &[Lookback],
    before: Option<Time>,
) -> Option<Lookback> {
    let now = domain::now();
    let since = |back: Lookback| back.from(now).map(short).unwrap_or_default();
    let own = match current {
        Some(Lookback::Since(at)) => day(at),
        _ => None,
    };
    let shown = current.map_or_else(|| "Choose a date".into(), name);
    let detail = current.filter(|_| own.is_none()).map(since);
    let response = button(ui, t, r, key, &shown, &detail.unwrap_or_default());

    let limit = Limit::new(before, now)?;
    let popup = Popup::from_toggle_button_response(&response);
    let (id, was_open) = (popup.get_id(), popup.is_open());
    let kept = ui.data(|d| d.get_temp::<Draft>(id));
    let mut draft = kept.filter(|_| was_open);
    if choices.is_empty() && draft.is_none() {
        draft = Some(Draft::new(own, &limit));
    }
    // The arrows walk through a list, but mean something else in a month.
    let popup = popup.kind(if draft.is_some() {
        PopupKind::Popup
    } else {
        PopupKind::Menu
    });
    let mut picked = None;
    open(popup, ui, t, r, |ui| {
        if let Some(draft) = &mut draft {
            let day = calendar(ui, t, draft, &limit);
            picked = day.and_then(start).map(Lookback::Since);
        } else {
            let names = choices.iter().map(|back| (name(*back), since(*back)));
            let names: Vec<_> = names.chain([(OWN.into(), String::new())]).collect();
            let rows = names.iter().map(|(name, since)| (&**name, &**since));
            let shown = own.map_or(&*shown, |_| OWN);
            if let Some(i) = list(ui, t, r, rows, shown, by_key(&response)) {
                picked = choices.get(i).copied();
                if picked.is_none() {
                    draft = Some(Draft::new(own, &limit));
                    ui.ctx().request_repaint();
                }
            }
        }
        if picked.is_some() {
            ui.close();
        }
    });
    let open = Popup::is_id_open(ui.ctx(), id);
    let left = was_open && !open && !ui.input(|i| i.key_pressed(Key::Escape));
    if left && picked.is_none() {
        // A date that was typed counts without Enter too.
        let typed = draft.as_ref().filter(|draft| draft.typed);
        let day = typed.and_then(|draft| limit.read(&draft.text).ok());
        picked = day.and_then(start).map(Lookback::Since);
    }
    ui.data_mut(|d| match draft.filter(|_| open) {
        Some(draft) => _ = d.insert_temp(id, draft),
        None => d.remove::<Draft>(id),
    });
    keep_focus(&response, was_open);
    picked
}

fn button(ui: &Ui, t: &Theme, r: Rect, key: &str, shown: &str, detail: &str) -> Response {
    let response = ui
        .interact(r, ui.scope_id().with(key), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let open = Popup::is_id_open(ui.ctx(), Popup::default_response_id(&response));
    let p = ui.painter();
    let over = response.hovered() || response.has_focus() || open;
    p.rect_filled(r, RADIUS_MD, if over { t.hover } else { t.pop });
    let edge = if response.has_focus() || open {
        (1.5, t.orange)
    } else {
        (1., t.line)
    };
    p.rect_stroke(r, RADIUS_MD, edge, StrokeKind::Inside);
    let (left, end, cy) = (r.left() + 14., r.right() - 34., r.center().y);
    icon(p, Icon::Down, pos2(r.right() - 18., cy), 14., t.subtle);
    right(p, end, cy, detail, 13., t.muted);
    let width = end - left - measure(p, detail, 13., "R") - 10.;
    fit(p, left, cy, shown, width, 15., "M", t.text);
    response
}

/// Whether the button was pressed without a pointer.
fn by_key(button: &Response) -> bool {
    button.clicked() && !button.clicked_by(PointerButton::Primary)
}

/// Whoever closes the choices with a key goes on from the button.
fn keep_focus(button: &Response, was_open: bool) {
    let ctx = &button.ctx;
    let closed = was_open && !Popup::is_id_open(ctx, Popup::default_response_id(button));
    let keys = [Key::Enter, Key::Space, Key::Escape];
    if closed && ctx.input(|i| keys.iter().any(|key| i.key_pressed(*key))) {
        button.request_focus();
    }
}

fn open<R>(
    popup: Popup,
    ui: &Ui,
    t: &Theme,
    r: Rect,
    content: impl FnOnce(&mut Ui) -> R,
) -> Option<R> {
    let frame = Frame::popup(ui.style())
        .inner_margin(MARGIN - 1.)
        .fill(t.pop)
        .stroke((1., t.line))
        .corner_radius(RADIUS_LG);
    let popup = popup
        .close_behavior(PopupCloseBehavior::CloseOnClickOutside)
        .gap(4.)
        .width(r.width())
        .frame(frame);
    let shown = popup.show(|ui| {
        ui.spacing_mut().item_spacing.y = 0.;
        content(ui)
    });
    shown.map(|shown| shown.inner)
}

fn list<'a>(
    ui: &mut Ui,
    t: &Theme,
    r: Rect,
    rows: impl Iterator<Item = (&'a str, &'a str)>,
    shown: &str,
    focus: bool,
) -> Option<usize> {
    let width = r.width() - 2. * MARGIN;
    ui.set_width(width);
    let (mut picked, mut first) = (None, None);
    for (i, (name, detail)) in rows.enumerate() {
        let (_, r) = ui.allocate_space(vec2(width, 34.));
        let key = format!("choice-{i}");
        if i == 0 || name == shown {
            first = Some(ui.scope_id().with(&*key));
        }
        if t.hit(ui, r, &key) {
            picked = Some(i);
        }
        let (p, cy) = (ui.painter(), r.center().y);
        let weight = if name == shown { "M" } else { "R" };
        fit(p, r.left() + 8., cy, name, width - 32., 14., weight, t.text);
        right(p, r.right() - 28., cy, detail, 13., t.subtle);
        if name == shown {
            icon(p, Icon::Check, pos2(r.right() - 13., cy), 14., t.orange);
        }
    }
    // Last, or else the Enter that opens the list would pick from it too.
    if let Some(first) = first.filter(|_| focus) {
        ui.memory_mut(|m| m.request_focus(first));
        ui.ctx().request_repaint();
    }
    picked
}

/// Which dates can be chosen.
struct Limit {
    last: NaiveDate,
    before: Option<Time>,
}

impl Limit {
    fn new(before: Option<Time>, now: Time) -> Option<Self> {
        let last = day(before.unwrap_or(now) - 1)?;
        Some(Self { last, before })
    }

    /// A date that can be chosen, to show how to write one.
    fn example(&self) -> String {
        let month = month(self.last);
        let day = month.checked_sub_months(Months::new(1)).unwrap_or(month);
        written(day)
    }

    /// The date that somebody has typed, or what is wrong with it.
    fn read(&self, text: &str) -> Result<NaiveDate, String> {
        let day = NaiveDate::parse_from_str(text.trim(), "%Y-%m-%d").ok();
        match day.filter(|day| day.year() >= FIRST_YEAR) {
            None => Err(format!("Write a date like {}.", self.example())),
            Some(day) if day <= self.last => Ok(day),
            Some(_) => Err(self.before.map_or_else(
                || "Choose a date in the past.".into(),
                |at| format!("Choose a date before {}.", short(at)),
            )),
        }
    }
}

/// A date that somebody is choosing, while the calendar is open.
#[derive(Clone)]
struct Draft {
    text: String,
    /// The first day of the month in view.
    month: NaiveDate,
    fresh: bool,
    typed: bool,
    /// Whether they have pressed Enter, and so should hear what is wrong.
    sent: bool,
}

impl Draft {
    fn new(day: Option<NaiveDate>, limit: &Limit) -> Self {
        Self {
            text: day.map(written).unwrap_or_default(),
            month: month(day.unwrap_or(limit.last)),
            fresh: true,
            typed: false,
            sent: false,
        }
    }
}

/// A field for a date with its month below. Returns the day that was picked there, or that was
/// typed and confirmed.
fn calendar(ui: &mut Ui, t: &Theme, draft: &mut Draft, limit: &Limit) -> Option<NaiveDate> {
    ui.set_width(MONTH);
    let days = ui.scope_id().with("days");
    let (_, r) = ui.allocate_space(vec2(MONTH, 44.));
    let field = t.input(ui, r, "date", &mut draft.text, &limit.example(), false);
    if std::mem::take(&mut draft.fresh) {
        field.request_focus();
    }
    let read = limit.read(&draft.text);
    if field.changed() {
        (draft.typed, draft.sent) = (true, false);
        if let Ok(day) = read {
            draft.month = month(day);
        }
    }
    if field.has_focus() && ui.input(|i| i.key_pressed(Key::ArrowDown)) {
        ui.memory_mut(|m| m.request_focus(days));
    }
    if field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
        if read.is_ok() {
            return read.ok();
        }
        draft.sent = true;
        field.request_focus();
    }
    // Not before the date can be complete.
    let whole = draft.typed && draft.text.trim().len() >= "2000-01-01".len();
    if let Err(why) = &read
        && (draft.sent || whole)
    {
        let text = paragraph(ui.painter(), why, MONTH - 16., 13., t.danger);
        let (_, r) = ui.allocate_space(vec2(MONTH, text.size().y + 8.));
        ui.painter().galley(r.min + vec2(10., 7.), text, t.danger);
    }
    turn(ui, t, draft, limit);

    let (_, r) = ui.allocate_space(vec2(MONTH, 24.));
    for (i, name) in ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"]
        .iter()
        .enumerate()
    {
        let at = pos2(r.left() + (i as f32 + 0.5) * DAY.x, r.center().y);
        let (center, font) = (Align2::CENTER_CENTER, font(12., "R"));
        ui.painter().text(at, center, name, font, t.subtle);
    }
    month_of(ui, t, draft, limit, days)
}

/// The name of the month, and the way to those before and after it.
fn turn(ui: &mut Ui, t: &Theme, draft: &mut Draft, limit: &Limit) {
    let (_, r) = ui.allocate_space(vec2(MONTH, 42.));
    let cy = r.center().y + 2.;
    let title = draft.month.format("%B %Y").to_string();
    label(ui.painter(), r.left() + 10., cy, &title, 14., "M", t.text);
    let one = Months::new(1);
    let earlier = draft.month.checked_sub_months(one);
    let earlier = earlier.filter(|month| month.year() >= FIRST_YEAR);
    let later = draft.month.checked_add_months(one);
    let later = later.filter(|month| *month <= limit.last);
    for (key, to, left) in [("earlier", earlier, 68.), ("later", later, 34.)] {
        let r = rect(r.right() - left, cy - 15., 30., 30.);
        let faint = t.subtle.gamma_multiply(0.5);
        let color = if to.is_some() { t.text } else { faint };
        if let Some(to) = to
            && t.hit(ui, r, key)
        {
            draft.month = to;
        }
        let side = if key == "earlier" { -1. } else { 1. };
        let points = [(-2.5, -5.), (2.5, 0.), (-2.5, 5.)];
        let points = points.map(|(x, y)| r.center() + vec2(x * side, y));
        stroke(ui.painter(), points.to_vec(), 1.4, color);
    }
}

/// The days of the month in view. They are one stop for the keyboard: the arrows go from day to
/// day, and Enter picks.
fn month_of(
    ui: &mut Ui,
    t: &Theme,
    draft: &mut Draft,
    limit: &Limit,
    id: eframe::egui::Id,
) -> Option<NaiveDate> {
    let blank = draft.month.weekday().num_days_from_monday();
    let count = u32::from(draft.month.num_days_in_month());
    let weeks = (blank + count).div_ceil(7);
    let (_, area) = ui.allocate_space(vec2(MONTH, weeks as f32 * DAY.y));
    let days = ui.interact(area, id, Sense::click());
    let first = draft.month;
    let day_at = |at: Pos2| {
        let at = (at - area.min) / DAY;
        let n = (at.y as u32 * 7 + (at.x as u32).min(6)).checked_sub(blank)?;
        let day = first.checked_add_days(Days::new(n.into()))?;
        (day.month() == first.month() && day <= limit.last).then_some(day)
    };
    let mut chosen = limit.read(&draft.text).ok();
    // Without a date in view, the arrows start at the end of the month.
    let end = first + Days::new(u64::from(count - 1));
    let seen = chosen.filter(|day| month(*day) == first);
    let mut near = seen.unwrap_or(end.min(limit.last));
    if days.gained_focus() {
        ui.ctx().request_repaint();
    } else if days.has_focus() {
        let steps = [
            (Key::ArrowLeft, -1),
            (Key::ArrowRight, 1),
            (Key::ArrowUp, -7),
            (Key::ArrowDown, 7),
        ];
        let pressed = |i: &InputState| {
            let steps = steps.iter();
            let steps = steps.map(|(key, days)| i.num_presses(*key) as i64 * days);
            steps.sum::<i64>()
        };
        let step = ui.input(pressed);
        if step != 0 {
            // Otherwise they would also go on to whatever is beside the month.
            ui.memory_mut(|m| m.move_focus(FocusDirection::None));
            let to = near.checked_add_signed(TimeDelta::days(step));
            let to = to.filter(|day| day.year() >= FIRST_YEAR);
            near = to.unwrap_or(near).min(limit.last);
            chosen = Some(near);
            (draft.text, draft.month) = (written(near), month(near));
            (draft.typed, draft.sent) = (true, false);
            ui.ctx().request_repaint();
        }
    }
    let over = days.hover_pos().and_then(day_at);
    if over.is_some() {
        ui.set_cursor_icon(CursorIcon::PointingHand);
    }
    let today = day(domain::now());
    let p = ui.painter();
    for (n, day) in first.iter_days().take(count as usize).enumerate() {
        let n = n as u32 + blank;
        let corner = area.min + vec2((n % 7) as f32, (n / 7) as f32) * DAY;
        let r = Rect::from_min_size(corner, DAY).shrink2(vec2(3., 1.));
        let color = if chosen == Some(day) {
            p.rect_filled(r, RADIUS_MD, rgb(0xd14111));
            Color32::WHITE
        } else if day > limit.last {
            t.subtle.gamma_multiply(0.5)
        } else {
            if over == Some(day) {
                p.rect_filled(r, RADIUS_MD, t.hover);
            }
            if today == Some(day) { t.orange } else { t.text }
        };
        if days.has_focus() && day == near {
            p.rect_stroke(
                r.expand(1.),
                RADIUS_MD,
                (1.5, t.orange),
                StrokeKind::Outside,
            );
        }
        let weight = if today == Some(day) { "M" } else { "R" };
        let (center, number) = (Align2::CENTER_CENTER, day.day());
        p.text(r.center(), center, number, font(14., weight), color);
    }
    if days.clicked_by(PointerButton::Primary) {
        days.interact_pointer_pos().and_then(day_at)
    } else {
        days.clicked().then_some(near)
    }
}

fn month(day: NaiveDate) -> NaiveDate {
    day.with_day(1).unwrap_or(day)
}

fn written(day: NaiveDate) -> String {
    day.format("%Y-%m-%d").to_string()
}

fn local(at: Time) -> Option<DateTime<Local>> {
    DateTime::from_timestamp(at, 0).map(|at| at.with_timezone(&Local))
}

fn day(at: Time) -> Option<NaiveDate> {
    local(at).map(|at| at.date_naive())
}

/// When a day begins here. That can be later than midnight where the clocks are changed then.
fn start(day: NaiveDate) -> Option<Time> {
    let hours = (0..4).filter_map(|hour| day.and_hms_opt(hour, 0, 0));
    let mut times = hours.filter_map(|at| Local.from_local_datetime(&at).earliest());
    times.next().map(|at| at.timestamp())
}

/// How a choice of `period` reads.
pub(super) fn name(back: Lookback) -> String {
    match back {
        Lookback::Now => "From now on".into(),
        Lookback::Days(1) => "Last 24 hours".into(),
        Lookback::Days(days) => format!("Last {days} days"),
        Lookback::Since(at) => format!("Since {}", short(at)),
    }
}

/// "November 1, 2026"
pub(super) fn long(at: Time) -> String {
    let at = local(at).map(|at| at.format("%B %-d, %Y").to_string());
    at.unwrap_or_default()
}

/// "Nov 1", and the year if it is another one.
pub(super) fn short(at: Time) -> String {
    let Some(at) = local(at) else {
        return String::new();
    };
    let format = if at.year() == Local::now().year() {
        "%b %-d"
    } else {
        "%b %-d, %Y"
    };
    at.format(format).to_string()
}

/// "14:05"
pub(super) fn clock(at: Time) -> String {
    let at = local(at).map(|at| at.format("%H:%M").to_string());
    at.unwrap_or_default()
}

/// "Nov 1, 14:05", and the year if it is another one.
pub(super) fn moment(at: Time) -> String {
    format!("{}, {}", short(at), clock(at))
}

/// "Nov 14 – Nov 16", both included, or "Nov 14, 09:00 – 12:00" for a part of one.
pub(super) fn range(window: crate::scans::Window) -> String {
    let (from, to) = (window.from, window.to);
    let last = to - 1;
    if day(from) != day(last) {
        format!("{} – {}", short(from), short(last))
    } else if day(from).and_then(start) == Some(from) && day(to) != day(last) {
        short(from)
    } else {
        format!("{} – {}", moment(from), clock(to))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scans::Window;

    /// A time of day this year, here.
    fn at(month: u32, day: u32, hour: u32) -> Time {
        let day = NaiveDate::from_ymd_opt(Local::now().year(), month, day).unwrap();
        let time = Local.from_local_datetime(&day.and_hms_opt(hour, 0, 0).unwrap());
        time.earliest().unwrap().timestamp()
    }

    #[test]
    fn dates_name_the_year_only_if_it_is_another_one() {
        let year = Local::now().year();
        assert_eq!(short(at(6, 1, 12)), "Jun 1");
        assert_eq!(long(at(6, 1, 12)), format!("June 1, {year}"));
        let before = at(6, 1, 12) - 366 * 86_400;
        assert_eq!(short(before), format!("May 31, {}", year - 1));
        assert_eq!(name(Lookback::Since(at(6, 1, 0))), "Since Jun 1");
        assert_eq!(name(Lookback::Days(1)), "Last 24 hours");
        assert_eq!(name(Lookback::Days(14)), "Last 14 days");
    }

    #[test]
    fn a_range_includes_both_of_its_days() {
        let text = |from, to| range(Window { from, to });
        assert_eq!(text(at(6, 14, 9), at(6, 16, 12)), "Jun 14 – Jun 16");
        assert_eq!(text(at(6, 14, 0), at(6, 16, 0)), "Jun 14 – Jun 15");
        assert_eq!(text(at(6, 14, 0), at(6, 15, 0)), "Jun 14");
        assert_eq!(text(at(6, 14, 9), at(6, 14, 12)), "Jun 14, 09:00 – 12:00");
    }

    #[test]
    fn typed_dates_have_to_be_whole_and_early_enough() {
        let now = at(6, 15, 12);
        let limit = Limit::new(None, now).unwrap();
        let today = day(now).unwrap();
        assert_eq!(limit.read(&format!(" {} ", written(today))), Ok(today));
        assert_eq!(start(today), Some(at(6, 15, 0)));
        let tomorrow = written(today + Days::new(1));
        assert_eq!(
            limit.read(&tomorrow).unwrap_err(),
            "Choose a date in the past."
        );
        let example = format!("Write a date like {}-05-01.", today.year());
        for text in [
            "",
            "yesterday",
            "26-01-02",
            "2026-02-30",
            "2026-01-02x",
            "1999-12-31",
        ] {
            assert_eq!(limit.read(text), Err(example.clone()), "{text}");
        }
        // What is here since midnight doesn't have to be imported again.
        let limit = Limit::new(Some(at(6, 10, 0)), now).unwrap();
        assert_eq!(limit.last, day(at(6, 9, 12)).unwrap());
        let refused = limit.read(&written(today)).unwrap_err();
        assert_eq!(refused, "Choose a date before Jun 10.");
    }
}
