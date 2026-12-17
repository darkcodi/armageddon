//! The five editable numbers stay as typed until the whole draft passes validation.
use super::*;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) enum Field {
    From,
    To,
    Length,
    Morning,
    Evening,
    Query,
}

use Field::*;

impl Field {
    pub(super) fn initial(self, a: &Attention) -> String {
        match self {
            From => a.working_hours.from.to_string(),
            To => a.working_hours.to.to_string(),
            Length => a.focus.minutes.to_string(),
            Morning => a.briefings.morning.at.to_string(),
            Evening => a.briefings.end_of_day.at.to_string(),
            Query => String::new(),
        }
    }
}

pub(super) fn checked(
    mut a: Attention,
    value: impl Fn(Field) -> String,
) -> Result<Attention, &'static str> {
    let clock = |key| ClockTime::parse(&value(key));
    a.working_hours.from = clock(From).ok_or("Enter the start of work as HH:MM.")?;
    a.working_hours.to = clock(To).ok_or("Enter the end of work as HH:MM.")?;
    a.briefings.morning.at = clock(Morning).ok_or("Enter the morning time as HH:MM.")?;
    a.briefings.end_of_day.at = clock(Evening).ok_or("Enter the end-of-day time as HH:MM.")?;
    let length = value(Length);
    a.focus.minutes = length
        .parse()
        .ok()
        .filter(|_| length.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or(0);
    let set = SetAttention { attention: a };
    if let Err(problems) = set.check() {
        return Err(match problems.first().map(|p| p.path.as_str()) {
            Some("attention.working_hours.days") => "Choose at least one working day.",
            Some("attention.working_hours.to") => "Work must end after it starts on the same day.",
            Some("attention.focus.minutes") => "Enter a Focus length of 1 to 720 minutes.",
            Some("attention.briefings.end_of_day.at") if set.attention.briefings.morning.on => {
                "End of day must follow the morning briefing."
            }
            Some("attention.briefings.end_of_day.at") => {
                "End of day must follow the start of work."
            }
            _ => "Check the people and alert severities selected.",
        });
    }
    Ok(set.attention)
}

pub(super) const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
pub(super) fn days(days: &[Weekday]) -> String {
    let selected = Weekday::ALL
        .iter()
        .zip(DAYS)
        .filter_map(|(d, s)| days.contains(d).then_some(s))
        .collect::<Vec<_>>();
    match selected.as_slice() {
        [] => "Choose days".into(),
        [first, .., last]
            if selected.len() >= 3 && DAYS.windows(selected.len()).any(|w| w == selected) =>
        {
            format!("{first}–{last}")
        }
        _ => selected.join(", "),
    }
}

pub(super) const LEVELS: [(Severity, &str); 5] = [
    (Severity::Critical, "Critical"),
    (Severity::High, "High"),
    (Severity::Medium, "Medium"),
    (Severity::Low, "Low"),
    (Severity::Info, "Info"),
];

pub(super) fn alerts(values: &[Severity]) -> String {
    let mut names = LEVELS
        .iter()
        .filter_map(|(s, name)| values.contains(s).then_some(*name));
    let Some(first) = names.next() else {
        return "Choose severities".into();
    };
    let mut out = first.to_string();
    let mut rest = names.peekable();
    while let Some(next) = rest.next() {
        out.push_str(if rest.peek().is_some() { ", " } else { " and " });
        out.push_str(&next.to_lowercase());
    }
    out
}

pub(super) fn toggle<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if let Some(i) = list.iter().position(|t| *t == item) {
        list.remove(i);
    } else {
        list.push(item);
    }
}

pub(super) fn duration(minutes: &str) -> String {
    match minutes.parse::<u32>() {
        Ok(m) if (1..=MAX_FOCUS_MINUTES).contains(&m) => match (m / 60, m % 60) {
            (0, m) => format!("{m} min"),
            (h, 0) => format!("{h} h"),
            (h, m) => format!("{h} h {m} min"),
        },
        _ => "Check length".into(),
    }
}
