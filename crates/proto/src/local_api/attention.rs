//! Settings → Attention and Focus (plan §4 M5): working hours, Focus's length and its
//! break-through rules, how each kind of notice is shown, and the briefings' times.
//!
//! **The clock.** Every time here is a wall time on the machine's clock, as the person reads
//! it: the daemon and the app share the machine's calendar, as [`Commitment::due`] does. The
//! settings carry no zone: each use reads the machine's zone as it is then, so 08:45 moves with
//! you when you travel. A time a DST change skips (02:30 on the night clocks go forward) comes
//! at the first minute after it; a time a change repeats comes once, at the first.
//!
//! **Focus decides nothing.** It only holds what is shown: a held row still needs you, is still
//! counted in the needs-you count (I6), and is never deferred, dismissed or sent by it.
//!
//! [`Commitment::due`]: super::workstreams::Commitment::due

use std::fmt;

use jiff::civil::Date;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::error::Problem;
use crate::events::{Actor, Severity};
use crate::ids::BridgeId;
use crate::serde_util::is_default;
use crate::time::Timestamp;

use super::proposals::{check_actor, done, too_many};

/// Focus's length, in minutes, unless the person sets another: 2 h.
pub const DEFAULT_FOCUS_MINUTES: u32 = 120;
/// The longest focus: 12 h.
pub const MAX_FOCUS_MINUTES: u32 = 720;
/// The most people whose direct messages break through.
pub const MAX_PEOPLE: usize = 50;
// SPEC §15.1 defines five severity levels.
const MAX_SEVERITIES: usize = 5;

// ---------------------------------------------------------------------------------------------
// The clock.

/// A wall time, "HH:MM" from "00:00" to "23:59", on the machine's clock (see the module's doc).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClockTime {
    hour: u8,
    minute: u8,
}

impl ClockTime {
    /// `hour:minute`, if it is a time of day.
    pub const fn new(hour: u8, minute: u8) -> Option<Self> {
        if hour < 24 && minute < 60 {
            Some(Self { hour, minute })
        } else {
            None
        }
    }

    pub const fn hour(self) -> u8 {
        self.hour
    }

    pub const fn minute(self) -> u8 {
        self.minute
    }

    /// The same time as `jiff`'s.
    pub fn civil(self) -> jiff::civil::Time {
        jiff::civil::Time::constant(self.hour as i8, self.minute as i8, 0, 0)
    }

    /// Reads exactly "HH:MM": two digits each, nothing around them.
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let [h1, h2, b':', m1, m2] = bytes else {
            return None;
        };
        let digit = |b: &u8| b.is_ascii_digit().then(|| b - b'0');
        let hour = digit(h1)? * 10 + digit(h2)?;
        let minute = digit(m1)? * 10 + digit(m2)?;
        Self::new(hour, minute)
    }
}

impl fmt::Display for ClockTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:02}:{:02}", self.hour, self.minute)
    }
}

impl fmt::Debug for ClockTime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ClockTime({self})")
    }
}

impl Serialize for ClockTime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for ClockTime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| {
            serde::de::Error::custom(format!("{text:?} isn't a time of day as HH:MM"))
        })
    }
}

/// A day of the week.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    pub const ALL: [Weekday; 7] = [
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
        Self::Saturday,
        Self::Sunday,
    ];

    /// The same day as `jiff`'s.
    pub fn of(day: jiff::civil::Weekday) -> Self {
        use jiff::civil::Weekday as J;
        match day {
            J::Monday => Self::Monday,
            J::Tuesday => Self::Tuesday,
            J::Wednesday => Self::Wednesday,
            J::Thursday => Self::Thursday,
            J::Friday => Self::Friday,
            J::Saturday => Self::Saturday,
            J::Sunday => Self::Sunday,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The settings.

/// Settings → Attention: `attention.get`'s answer, and what `attention.set` takes back.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attention {
    /// One more with each change.
    pub revision: u32,
    pub working_hours: WorkingHours,
    pub outside_hours: OutsideHours,
    pub focus: FocusSettings,
    pub notifications: NotificationSettings,
    pub briefings: BriefingSettings,
}

impl Default for Attention {
    /// The settings before the person changes any: the `settings-attention` frame's, but for
    /// whose direct messages break through, which starts empty with its switch on.
    fn default() -> Self {
        Self {
            revision: 0,
            working_hours: WorkingHours {
                days: Weekday::ALL[..5].to_vec(),
                from: ClockTime { hour: 9, minute: 0 },
                to: ClockTime {
                    hour: 18,
                    minute: 0,
                },
            },
            outside_hours: OutsideHours::CollectQuietly,
            focus: FocusSettings {
                minutes: DEFAULT_FOCUS_MINUTES,
                alerts: AlertRule {
                    on: true,
                    severities: vec![Severity::Critical, Severity::High],
                },
                people: PeopleRule {
                    on: true,
                    people: Vec::new(),
                },
                promises_due: false,
            },
            notifications: NotificationSettings {
                decisions: Show::Banner,
                asks: Show::BannerAndSound,
                actions: Show::InApp,
                bridge_health: Show::InApp,
            },
            briefings: BriefingSettings {
                morning: BriefingTime {
                    on: true,
                    at: ClockTime {
                        hour: 8,
                        minute: 45,
                    },
                },
                end_of_day: BriefingTime {
                    on: true,
                    at: ClockTime {
                        hour: 17,
                        minute: 30,
                    },
                },
            },
        }
    }
}

/// "Mon–Fri, 09:00–18:00": the same hours on each of `days`. Briefings come on these days
/// alone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkingHours {
    /// Each once, at least one.
    pub days: Vec<Weekday>,
    pub from: ClockTime,
    /// After `from`: hours never span midnight.
    pub to: ClockTime,
}

/// What happens outside working hours.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutsideHours {
    /// Everything still comes to the Inbox, but notices go only for what breaks through.
    CollectQuietly,
    /// Notices as in working hours.
    AsUsual,
}

/// Focus's length and its break-through rules.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusSettings {
    /// 1 to [`MAX_FOCUS_MINUTES`].
    pub minutes: u32,
    pub alerts: AlertRule,
    pub people: PeopleRule,
    /// Rows in a workstream with a promise due today.
    pub promises_due: bool,
}

/// "Let high-severity alerts through": alerts of these severities. The app words them in SPEC
/// §15.1's words ("Critical and high").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlertRule {
    pub on: bool,
    /// Each once.
    pub severities: Vec<Severity>,
}

/// "Let direct messages through": DMs from these people.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeopleRule {
    pub on: bool,
    /// Each once, at most [`MAX_PEOPLE`].
    pub people: Vec<Person>,
}

/// Someone as one bridge knows them: "From Dana and Priya" is the app joining their names. The
/// same person on Slack and on Jira is two entries, since a DM comes from where it was sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Person {
    pub bridge: BridgeId,
    /// Its names within [`MAX_LABEL_CHARS`](super::bounds::MAX_LABEL_CHARS).
    pub actor: Actor,
}

/// How a kind of notice is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Show {
    /// A toast while the app is in front, a system banner otherwise.
    #[default]
    Banner,
    /// The same, with the system's sound.
    BannerAndSound,
    /// A toast while the app is in front; nothing otherwise.
    InApp,
}

/// Notifications per kind.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NotificationSettings {
    /// A new proposal needs you.
    pub decisions: Show,
    /// Agent questions and permissions.
    pub asks: Show,
    /// Sent and failed actions: sent, failed, *Did it post?*, a countdown begun.
    pub actions: Show,
    /// A bridge fell behind or recovered.
    pub bridge_health: Show,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefingSettings {
    pub morning: BriefingTime,
    /// The end of day must follow the morning briefing, or the start of working hours
    /// when the morning briefing is off. A disabled briefing's time imposes no constraint.
    pub end_of_day: BriefingTime,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BriefingTime {
    pub on: bool,
    pub at: ClockTime,
}

// ---------------------------------------------------------------------------------------------
// Focus.

/// Focus, while it is on: `focus.start`'s answer, and the Inbox's [`Summary::focus`].
///
/// While it is on, the app shows only rows with [`ProposalBrief::breaks_through`], and holds
/// the rest behind one line: "6 held until 15:56". Held rows stay in the snapshot and in the
/// needs-you count. Never held: a row counting down or sending, whose *Cancel* must stay in
/// reach.
///
/// An agent's permission request or question isn't among the break-through rules, so it is
/// held too, and counted in `held`. Focus never answers one: one held past its bound ends as
/// expired, and its agent is told so, as it would be with the app closed. The person can show
/// the held rows at any time.
///
/// While it is on, the daemon pushes no notice for what it holds.
///
/// [`Summary::focus`]: super::inbox::Summary::focus
/// [`ProposalBrief::breaks_through`]: super::proposals::ProposalBrief::breaks_through
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusOn {
    pub started_at: Timestamp,
    /// When it ends by itself.
    pub until: Timestamp,
    /// The rows and asks it holds, those left out of the snapshot included.
    #[serde(default, skip_serializing_if = "is_default")]
    pub held: u32,
}

/// Why a row is shown during focus: the break-through rule it matches. Set on every row that
/// matches an enabled rule, whether focus is on or not, so starting or ending focus changes
/// only the Inbox's summary. `{"rule": "alert", "severity": "high"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "rule", rename_all = "snake_case")]
pub enum BreakThrough {
    /// Caused by an `alert.fired` or `query.threshold_breached` of a chosen severity.
    Alert { severity: Severity },
    /// Caused by a `message.dm` from a chosen person.
    DirectMessage { from: Actor },
    /// In a workstream with a promise due today.
    PromiseDue { due: Date },
}

// ---------------------------------------------------------------------------------------------
// The calls.

/// `attention.get`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GetAttention {}

/// `attention.set`: the settings whole, at the revision they were read at. `conflict` when the
/// revision moved on; answers the settings at their new revision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetAttention {
    pub attention: Attention,
}

impl SetAttention {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        let a = &self.attention;
        let hours = &a.working_hours;
        if hours.days.is_empty() {
            problems.push(Problem::new(
                "attention.working_hours.days",
                "at least one day",
            ));
        }
        check_unique(
            &mut problems,
            "attention.working_hours.days",
            &hours.days,
            Weekday::ALL.len(),
            "each day once",
        );
        if hours.to <= hours.from {
            problems.push(Problem::new(
                "attention.working_hours.to",
                "after from: hours don't span midnight",
            ));
        }
        let BriefingSettings {
            morning,
            end_of_day,
        } = &a.briefings;
        let (since, requirement) = if morning.on {
            (morning.at, "after the morning briefing")
        } else {
            (hours.from, "after the start of working hours")
        };
        if end_of_day.on && end_of_day.at <= since {
            problems.push(Problem::new(
                "attention.briefings.end_of_day.at",
                requirement,
            ));
        }
        focus_minutes(&mut problems, "attention.focus.minutes", a.focus.minutes);
        check_unique(
            &mut problems,
            "attention.focus.alerts.severities",
            &a.focus.alerts.severities,
            MAX_SEVERITIES,
            "each severity once",
        );
        let people = &a.focus.people.people;
        if people.len() > MAX_PEOPLE {
            too_many(
                &mut problems,
                "attention.focus.people.people",
                people.len(),
                MAX_PEOPLE,
            );
            return done(problems);
        }
        for (i, person) in people.iter().enumerate() {
            let at = format!("attention.focus.people.people.{i}");
            if people[..i]
                .iter()
                .any(|p| p.bridge == person.bridge && p.actor.id == person.actor.id)
            {
                problems.push(Problem::new(at.clone(), "each person once"));
            }
            check_actor(&mut problems, &format!("{at}.actor"), &person.actor);
        }
        done(problems)
    }
}

fn check_unique<T: Eq>(
    problems: &mut Vec<Problem>,
    path: &str,
    items: &[T],
    most: usize,
    message: &str,
) {
    if items.len() > most {
        too_many(problems, path, items.len(), most);
        return;
    }
    for (i, item) in items.iter().enumerate() {
        if items[..i].contains(item) {
            problems.push(Problem::new(format!("{path}.{i}"), message));
        }
    }
}

/// `focus.start`: focus on now, for `minutes` (Attention's length when `None`). Starting while
/// it is on sets a new end.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartFocus {
    /// 1 to [`MAX_FOCUS_MINUTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minutes: Option<u32>,
}

impl StartFocus {
    pub fn check(&self) -> Result<(), Vec<Problem>> {
        let mut problems = Vec::new();
        if let Some(minutes) = self.minutes {
            focus_minutes(&mut problems, "minutes", minutes);
        }
        done(problems)
    }
}

/// `focus.stop`: focus off now. Nothing it held is changed: it is all shown again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopFocus {}

fn focus_minutes(problems: &mut Vec<Problem>, path: &str, minutes: u32) {
    if !(1..=MAX_FOCUS_MINUTES).contains(&minutes) {
        problems.push(Problem::new(path, format!("1 to {MAX_FOCUS_MINUTES}")));
    }
}

/// `first_run.done`: first run is over. Before the service is installed there is no daemon,
/// so the app decides alone; after it, the app shows first run while
/// [`Status::first_run_done_at`](super::status::Status::first_run_done_at) is absent. Doing it
/// again changes nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FinishFirstRun {}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::local_api::bounds::MAX_LABEL_CHARS;

    fn paths(result: Result<(), Vec<Problem>>) -> Vec<String> {
        result
            .err()
            .unwrap_or_default()
            .into_iter()
            .map(|p| p.path)
            .collect()
    }

    fn set(change: impl FnOnce(&mut Attention)) -> Vec<String> {
        let mut attention = Attention::default();
        change(&mut attention);
        paths(SetAttention { attention }.check())
    }

    fn person(bridge: &str, id: &str, name: String) -> Person {
        Person {
            bridge: bridge.parse().unwrap(),
            actor: serde_json::from_value(json!({"id": id, "name": name})).unwrap(),
        }
    }

    #[test]
    fn a_clock_time_is_hh_mm_of_a_day_and_nothing_else() {
        for (text, hour, minute) in [("00:00", 0, 0), ("08:45", 8, 45), ("23:59", 23, 59)] {
            let time: ClockTime = serde_json::from_value(json!(text)).unwrap();
            assert_eq!((time.hour(), time.minute()), (hour, minute));
            assert_eq!(serde_json::to_value(time).unwrap(), json!(text));
        }
        for text in [
            "24:00",
            "08:60",
            "8:45",
            "08:5",
            "0845",
            "08-45",
            " 08:45",
            "08:45 ",
            "08:45:00",
            "٠٨:٤٥",
            "+8:45",
            "",
        ] {
            assert!(
                serde_json::from_value::<ClockTime>(json!(text)).is_err(),
                "{text:?}"
            );
        }
        assert_eq!(
            ClockTime::new(23, 59).map(|t| t.to_string()),
            Some("23:59".into())
        );
        assert_eq!(ClockTime::new(24, 0), None);
        assert_eq!(ClockTime::new(0, 60), None);
        assert!(ClockTime::new(8, 45) < ClockTime::new(9, 0));
        assert_eq!(
            ClockTime::new(17, 30).map(ClockTime::civil),
            Some(jiff::civil::time(17, 30, 0, 0))
        );
    }

    #[test]
    fn the_defaults_are_the_frames_and_pass_their_check() {
        let attention = Attention::default();
        assert_eq!(
            SetAttention {
                attention: attention.clone()
            }
            .check(),
            Ok(())
        );
        assert_eq!(
            serde_json::to_value(&attention.working_hours).unwrap(),
            json!({"days": ["monday", "tuesday", "wednesday", "thursday", "friday"],
                "from": "09:00", "to": "18:00"})
        );
        assert_eq!(attention.focus.minutes, 120);
        assert_eq!(
            attention.focus.alerts.severities,
            [Severity::Critical, Severity::High]
        );
        assert_eq!(attention.briefings.morning.at.to_string(), "08:45");
        assert_eq!(attention.briefings.end_of_day.at.to_string(), "17:30");
    }

    #[test]
    fn working_hours_take_each_day_once_and_end_after_they_start() {
        assert_eq!(
            set(|a| a.working_hours.days.clear()),
            ["attention.working_hours.days"]
        );
        assert_eq!(
            set(|a| a.working_hours.days.push(Weekday::Monday)),
            ["attention.working_hours.days.5"]
        );
        assert_eq!(
            set(|a| a.working_hours.days = Weekday::ALL.to_vec()),
            [] as [&str; 0]
        );
        let at = |h, m| ClockTime::new(h, m).unwrap();
        assert_eq!(
            set(|a| a.working_hours.to = a.working_hours.from),
            ["attention.working_hours.to"]
        );
        assert_eq!(
            set(|a| a.working_hours.to = at(8, 59)),
            ["attention.working_hours.to"]
        );
        assert_eq!(set(|a| a.working_hours.to = at(9, 1)), [] as [&str; 0]);
        assert_eq!(
            set(|a| {
                a.working_hours.from = at(0, 0);
                a.working_hours.to = at(23, 59);
            }),
            [] as [&str; 0]
        );
    }

    #[test]
    fn the_end_of_day_briefing_follows_the_start_of_its_period() {
        let check = |morning, end_of_day, hour, minute| {
            set(|a| {
                a.briefings.morning.on = morning;
                a.briefings.end_of_day.on = end_of_day;
                a.briefings.end_of_day.at = ClockTime::new(hour, minute).unwrap();
            })
        };
        let path = ["attention.briefings.end_of_day.at"];
        // Morning at 08:45, working hours from 09:00.
        assert_eq!(check(true, true, 8, 44), path);
        assert_eq!(check(true, true, 8, 45), path);
        assert!(check(true, true, 8, 46).is_empty());
        assert_eq!(check(false, true, 8, 59), path);
        assert_eq!(check(false, true, 9, 0), path);
        assert!(check(false, true, 9, 1).is_empty());
        assert!(check(true, false, 0, 0).is_empty());
        assert!(check(false, false, 0, 0).is_empty());
        assert!(
            set(|a| {
                a.briefings.morning.on = false;
                a.briefings.morning.at = ClockTime::new(23, 59).unwrap();
            })
            .is_empty()
        );
    }

    #[test]
    fn oversized_attention_lists_report_only_the_list_paths() {
        assert_eq!(
            set(|a| {
                a.working_hours.days = vec![Weekday::Tuesday; 8];
                a.focus.alerts.severities = vec![Severity::High; 6];
                a.focus.people.people =
                    vec![person("slack", "U1", "n".repeat(MAX_LABEL_CHARS + 1)); MAX_PEOPLE + 1];
            }),
            [
                "attention.working_hours.days",
                "attention.focus.alerts.severities",
                "attention.focus.people.people",
            ]
        );
        assert!(
            set(|a| {
                a.focus.alerts.severities = vec![
                    Severity::Critical,
                    Severity::High,
                    Severity::Medium,
                    Severity::Low,
                    Severity::Info,
                ];
            })
            .is_empty()
        );
    }

    #[test]
    fn focus_lasts_a_minute_to_twelve_hours() {
        assert_eq!(set(|a| a.focus.minutes = 1), [] as [&str; 0]);
        assert_eq!(
            set(|a| a.focus.minutes = MAX_FOCUS_MINUTES),
            [] as [&str; 0]
        );
        assert_eq!(set(|a| a.focus.minutes = 0), ["attention.focus.minutes"]);
        assert_eq!(
            set(|a| a.focus.minutes = MAX_FOCUS_MINUTES + 1),
            ["attention.focus.minutes"]
        );
        let start = |minutes| paths(StartFocus { minutes }.check());
        assert_eq!(start(None), [] as [&str; 0]);
        assert_eq!(start(Some(1)), [] as [&str; 0]);
        assert_eq!(start(Some(MAX_FOCUS_MINUTES)), [] as [&str; 0]);
        assert_eq!(start(Some(0)), ["minutes"]);
        assert_eq!(start(Some(MAX_FOCUS_MINUTES + 1)), ["minutes"]);
    }

    #[test]
    fn the_break_through_rules_name_each_once_within_their_bounds() {
        assert_eq!(
            set(|a| a.focus.alerts.severities.push(Severity::High)),
            ["attention.focus.alerts.severities.2"]
        );
        let many = |n: usize| -> Vec<Person> {
            (0..n)
                .map(|i| person("slack", &format!("U{i}"), format!("p{i}")))
                .collect()
        };
        assert_eq!(
            set(|a| a.focus.people.people = many(MAX_PEOPLE)),
            [] as [&str; 0]
        );
        assert_eq!(
            set(|a| a.focus.people.people = many(MAX_PEOPLE + 1)),
            ["attention.focus.people.people"]
        );
        // The same id on another bridge is another person.
        assert_eq!(
            set(|a| {
                a.focus.people.people = vec![
                    person("slack", "U1", "dana".into()),
                    person("jira", "U1", "dana".into()),
                    person("slack", "U1", "dana k".into()),
                ];
            }),
            ["attention.focus.people.people.2"]
        );
        assert_eq!(
            set(|a| {
                a.focus.people.people = vec![person("slack", "U1", "n".repeat(MAX_LABEL_CHARS))];
            }),
            [] as [&str; 0]
        );
        assert_eq!(
            set(|a| {
                a.focus.people.people =
                    vec![person("slack", "U1", "n".repeat(MAX_LABEL_CHARS + 1))];
            }),
            ["attention.focus.people.people.0.actor.name"]
        );
    }

    #[test]
    fn a_break_through_reads_by_its_rule() {
        let cases = [
            json!({"rule": "alert", "severity": "high"}),
            json!({"rule": "direct_message", "from": {"id": "U0DANA", "name": "dana"}}),
            json!({"rule": "promise_due", "due": "2026-12-16"}),
        ];
        for case in cases {
            let rule: BreakThrough = serde_json::from_value(case.clone()).unwrap();
            assert_eq!(serde_json::to_value(rule).unwrap(), case);
        }
        assert!(
            serde_json::from_value::<BreakThrough>(json!({"rule": "alert",
            "severity": "severe"}))
            .is_err()
        );
    }
}
