//! What a person remembers of some work, taken apart: words, people, links and dates.
use super::refs;
use crate::domain::{Id, Time};
use chrono::{DateTime, Datelike, Days, Local, Months, NaiveDate, NaiveTime};

/// More words than these say nothing more.
const WORDS: usize = 12;

/// What to look for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clue {
    /// When it was asked. Times like "last week" are from here.
    pub at: Time,
    /// What it is about, without the words that every request has.
    pub words: Vec<Word>,
    /// Names that stand where a person would, as in "with Alex", in small letters. They are in
    /// `words` too: a word that is the name of somebody in the events counts as a person anyway.
    pub people: Vec<String>,
    /// Items that it names, in the bridges' own form (SPEC §6.1).
    pub refs: Vec<String>,
    /// What only may be the name of an item: `pay-421`, a Sentry id, any other link. It counts
    /// when there is such an item.
    pub maybe: Vec<String>,
    /// Merge requests like `!118`. One counts together with its project, such as
    /// "payments-service", in `words`.
    pub numbers: Vec<u64>,
    /// Stored events, as `#12` or added by the caller.
    pub events: Vec<Id>,
    /// About when it was. Events from then rank a little higher, and no others are left out.
    pub when: Option<Span>,
}

/// A word of a clue. One like "payments-service" has more parts, and an event must have them all.
#[derive(Clone, Debug, PartialEq)]
pub struct Word {
    /// As it was written.
    pub text: String,
    pub(super) parts: Vec<String>,
}

/// A time, from its first second to before its last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub from: Time,
    pub to: Time,
}
impl Span {
    pub(super) fn has(self, at: Time) -> bool {
        self.from <= at && at < self.to
    }
}

/// Words that a request is made of, in small letters. They don't say what it is about.
#[rustfmt::skip]
pub(super) const COMMON: &[&str] = &[
    "about", "add", "after", "again", "ago", "all", "also", "am", "an", "and", "another", "any",
    "anything", "approve", "approved", "are", "around", "as", "asked", "assigned", "at", "be",
    "because", "been", "before", "believe", "belongs", "between", "bit", "both", "bridge", "bug",
    "bugs", "build", "but", "by", "can", "changes", "channel", "chat", "chats", "check", "code",
    "comment", "comments", "conversation", "conversations", "could", "couple", "create", "did",
    "didn", "different", "discuss", "discussed", "discussion", "discussions", "do", "does",
    "doing", "don", "done", "during", "each", "earlier", "etc", "event", "events", "every",
    "everything", "few", "find", "fix", "fixed", "fixes", "for", "from", "get", "github",
    "gitlab", "give", "going", "gone", "got", "had", "happened", "has", "have", "he", "help",
    "her", "him", "his", "history", "how", "idea", "if", "in", "including", "into", "is", "issue",
    "issues", "it", "its", "jira", "just", "keep", "know", "last", "lately", "later", "let",
    "like", "link", "linked", "links", "ll", "look", "looking", "lot", "made", "make", "many",
    "may", "maybe", "me", "mentioned", "merge", "merged", "message", "messages", "might", "mine",
    "month", "months", "more", "mr", "mrs", "much", "my", "need", "new", "no", "not", "now", "of",
    "off", "old", "older", "on", "one", "only", "open", "opened", "or", "other", "our", "out",
    "over", "part", "people", "please", "pr", "previous", "probably", "problem", "project",
    "projects", "prs", "re", "recall", "recent", "recently", "recover", "related", "remember",
    "request", "requests", "review", "reviewed", "reviews", "said", "same", "saw", "say", "search",
    "see", "sentry", "several", "share", "shared", "she", "should", "show", "since", "slack", "so",
    "some", "something", "spent", "splunk", "start", "started", "still", "stuff", "talk",
    "talked", "team", "than", "that", "the", "their", "them", "then", "there", "these", "they",
    "thing", "things", "think", "this", "those", "thread", "threads", "ticket", "tickets", "time",
    "times", "to", "together", "told", "too", "tried", "try", "trying", "two", "up", "us", "use",
    "used", "ve", "very", "want", "was", "way", "we", "week", "weeks", "well", "went", "were",
    "what", "when", "where", "whether", "which", "while", "who", "whole", "why", "will", "with",
    "wondering", "work", "worked", "working", "workstream", "workstreams", "would", "wrote",
    "year", "years", "yes", "yet", "you", "your",
];
pub(super) fn is_common(word: &str) -> bool {
    COMMON.binary_search(&word).is_ok()
}

/// A word without its ending, so that "retries" finds "retry" and "retried". Only for comparing.
pub(super) fn stem(word: &str) -> String {
    let mut word = word.to_lowercase();
    if !word.is_ascii() {
        return word;
    }
    // The first ending that leaves enough of the word.
    let mut cut = |ending: &str, least: usize, new: &str| {
        let fits = word.len() >= least + ending.len() && word.ends_with(ending);
        if fits {
            word.truncate(word.len() - ending.len());
            word.push_str(new);
        }
        fits
    };
    let keep = ["ss", "us", "is"].iter().any(|end| cut(end, 1, end));
    let _ = keep || cut("ies", 2, "y") || cut("sses", 1, "ss") || cut("s", 3, "");
    if cut("ied", 2, "y") || cut("ying", 2, "y") {
        return word;
    }
    if cut("ing", 4, "") || cut("ed", 4, "") {
        // "running" and "run".
        let mut end = word.bytes().rev();
        let last = end.next();
        if last == end.next() && !matches!(last, Some(b's' | b'l' | b'e')) {
            word.pop();
        }
    } else if !cut("ion", 4, "") {
        cut("e", 3, "");
    }
    word
}

/// Each word of a text, and the parts of one like `RetryBudget`.
pub(super) fn each_word<'t>(text: &'t str, f: &mut impl FnMut(&'t str)) {
    for run in text.split(|c: char| !c.is_alphanumeric()) {
        if !(2..=64).contains(&run.len()) {
            continue;
        }
        f(run);
        let mut from = 0;
        let mut small = false;
        for (at, c) in run.char_indices() {
            let capital = c.is_uppercase();
            if small && capital {
                run.get(from..at).into_iter().for_each(&mut *f);
                from = at;
            }
            small = !capital;
        }
        if from > 0 {
            run.get(from..).into_iter().for_each(&mut *f);
        }
    }
}

impl Clue {
    /// Reads a request in a person's words, with links and keys in it. What names nothing that a
    /// bridge could have is only a word, and words that every request has are left out.
    pub fn read(text: &str, now: Time) -> Self {
        let mut clue = Self {
            at: now,
            ..Default::default()
        };
        let text = text.split_at(text.floor_char_boundary(16 * 1024)).0;
        let bare = |token: &&str| {
            let word = token.trim_matches(|c: char| !c.is_alphanumeric());
            word.to_lowercase()
        };
        let mut rest: Vec<&str> = vec![];
        let mut before = String::new();
        for token in refs::tokens(text) {
            if clue.name(token, &before) {
                // A gap, so that the words around it don't read as one phrase.
                rest.push("");
            } else {
                rest.push(token);
            }
            // "issues #13 and #14" are two of them.
            if hash(token).is_none() && !matches!(token, "and" | "or") {
                before = bare(&token);
            }
        }
        let small: Vec<String> = rest.iter().map(bare).collect();
        let used = clue.dates(&small);
        for (i, token) in rest.iter().enumerate() {
            let before = i.checked_sub(1).and_then(|i| small.get(i));
            let before = before.map_or("", String::as_str);
            let is_number = matches!(before, "mr" | "mrs" | "pr" | "request");
            if let (true, Ok(number)) = (is_number, small[i].parse()) {
                clue.numbers.push(number);
            } else if !used[i] {
                let next = |n: usize| small.get(i + n).map_or("", String::as_str);
                let and_me = next(1) == "and" && matches!(next(2), "i" | "me");
                clue.word(token, before, and_me);
            }
        }
        clue.numbers.sort_unstable();
        clue
    }

    /// Takes a token as the name of an item, after this word. Tells whether it can't also be a
    /// word.
    fn name(&mut self, token: &str, before: &str) -> bool {
        let bare = token.trim_matches(|c: char| !c.is_alphanumeric());
        if let Some(number) = hash(token) {
            // GitLab and GitHub write their own numbers like this too.
            match before {
                "mr" | "mrs" | "pr" | "prs" | "request" | "requests" => {
                    push(&mut self.numbers, number);
                }
                "issue" | "issues" | "ticket" | "tickets" => return false,
                _ => push(&mut self.events, number),
            }
            return true;
        }
        if token.trim_start_matches(['*', '_']).starts_with('!')
            && let Ok(number) = bare.parse()
            && (1..1_000_000_000).contains(&number)
        {
            push(&mut self.numbers, number);
            return true;
        }
        if refs::is_ref(token.trim_end_matches(['.', ':', '!', '?'])) {
            let name = token.trim_end_matches(['.', ':', '!', '?']);
            push(&mut self.refs, refs::item(name).into_owned());
            return true;
        }
        let mut found = false;
        refs::read(token, None, &mut |named| {
            let sure = !named.name.starts_with("url:") && !named.name.starts_with("short:");
            let list = if sure {
                &mut self.refs
            } else {
                &mut self.maybe
            };
            push(list, named.name);
            // The reply itself, in case only that is known.
            named.also.into_iter().for_each(|also| {
                push(&mut self.maybe, also);
            });
            found |= sure;
        });
        if let Some(key) = refs::small_key(bare).filter(|_| !found) {
            push(&mut self.maybe, key);
        }
        found || token.contains("://")
    }

    fn word(&mut self, token: &str, before: &str, and_me: bool) {
        let text = token.trim_matches(|c: char| !c.is_alphanumeric());
        // An address would only add noise.
        if text.is_empty() || token.contains('@') && !token.starts_with('@') {
            return;
        }
        let small = text.to_lowercase();
        let mut parts: Vec<String> = vec![];
        for part in small.split(|c: char| !c.is_alphanumeric()) {
            let digits = part.bytes().all(|b| b.is_ascii_digit());
            let good = part.len() <= 64 && part.chars().count() >= if digits { 3 } else { 2 };
            if good && !is_common(part) {
                push(&mut parts, stem(part));
            }
        }
        let after = and_me
            || matches!(
                before,
                "with" | "from" | "by" | "and" | "asked" | "told" | "ask" | "tell" | "cc" | "for"
            );
        let capital = text.starts_with(char::is_uppercase);
        let one = !small.contains(|c: char| !c.is_alphanumeric());
        // "with Dana Kim" is one person.
        let after = after || self.people.last().is_some_and(|name| name == before);
        if token.starts_with('@') || one && after && capital && !parts.is_empty() {
            push(&mut self.people, small);
        }
        parts.truncate(4);
        let new = self.words.iter().all(|word| word.parts != parts);
        if !parts.is_empty() && new && self.words.len() < WORDS {
            self.words.push(Word {
                text: text.chars().take(40).collect(),
                parts,
            });
        }
    }

    /// Finds when it was. Tells which of the words only say that.
    fn dates(&mut self, words: &[String]) -> Vec<bool> {
        let mut used = vec![false; words.len()];
        let Some(today) = day(self.at) else {
            return used;
        };
        let mut i = 0;
        while i < words.len() {
            let rest: Vec<&str> = words[i..].iter().take(6).map(String::as_str).collect();
            let Some((span, len)) = span(&rest, today, self.at) else {
                i += 1;
                continue;
            };
            self.when = self.when.or(Some(span));
            used[i..].iter_mut().take(len).for_each(|used| *used = true);
            i += len;
        }
        used
    }
}

/// The number in `#12`.
fn hash(token: &str) -> Option<u64> {
    let number = token.strip_prefix('#')?;
    let number = number.trim_end_matches(|c: char| !c.is_ascii_digit());
    number.parse().ok()
}

fn push<T: PartialEq>(list: &mut Vec<T>, new: T) {
    if !list.contains(&new) {
        list.push(new);
    }
}

pub(super) fn day(at: Time) -> Option<NaiveDate> {
    DateTime::from_timestamp(at, 0).map(|t| t.with_timezone(&Local).date_naive())
}
/// When a day begins, where the person is.
fn start(day: NaiveDate) -> Option<Time> {
    let begins = day.and_time(NaiveTime::MIN).and_local_timezone(Local);
    begins.earliest().map(|t| t.timestamp())
}
fn days(from: NaiveDate, to: NaiveDate) -> Option<Span> {
    Some(Span {
        from: start(from)?,
        to: start(to)?,
    })
}

fn count(word: &str) -> Option<u32> {
    const SMALL: [&str; 13] = [
        "a", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten",
        "eleven", "twelve",
    ];
    let at = SMALL.iter().position(|small| *small == word);
    match word {
        "an" => Some(1),
        "couple" => Some(2),
        "few" => Some(3),
        "several" => Some(4),
        _ => at
            .map(|at| at.max(1) as u32)
            .or_else(|| word.parse().ok().filter(|n| (1..=1000).contains(n))),
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Unit {
    Day,
    Week,
    Month,
    Year,
}
fn unit(word: &str) -> Option<Unit> {
    match word {
        "day" | "days" => Some(Unit::Day),
        "week" | "weeks" => Some(Unit::Week),
        "month" | "months" => Some(Unit::Month),
        "year" | "years" => Some(Unit::Year),
        _ => None,
    }
}
fn back(day: NaiveDate, n: u32, unit: Unit) -> Option<NaiveDate> {
    match unit {
        Unit::Day => day.checked_sub_days(Days::new(n.into())),
        Unit::Week => day.checked_sub_days(Days::new(u64::from(n) * 7)),
        Unit::Month => day.checked_sub_months(Months::new(n)),
        Unit::Year => day.checked_sub_months(Months::new(n * 12)),
    }
}
fn first_day(day: NaiveDate, unit: Unit) -> Option<NaiveDate> {
    match unit {
        Unit::Day => Some(day),
        Unit::Week => back(day, day.weekday().num_days_from_monday(), Unit::Day),
        Unit::Month => day.with_day(1),
        Unit::Year => day.with_day(1)?.with_month(1),
    }
}
/// "two", "a couple of", "the last few": a number and how many words it takes.
fn number(words: &[&str]) -> Option<(u32, usize)> {
    let word = |i: usize| words.get(i).copied().unwrap_or_default();
    match (word(0), word(1), word(2)) {
        ("a", "couple" | "few", "of") => Some((count(word(1))?, 3)),
        ("a", "couple" | "few", _) | ("couple", "of", _) => {
            Some((if word(1) == "few" { 3 } else { 2 }, 2))
        }
        _ => count(word(0)).map(|n| (n, 1)),
    }
}
fn month(word: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let at = MONTHS.iter().position(|month| {
        *month == word
            || word.len() == 3 && month.starts_with(word)
            || word == "sept" && { month.starts_with(word) }
    });
    at.map(|at| at as u32 + 1)
}

/// A month, a day of one, a weekday or a date: the last one that has begun.
fn named(words: &[&str], today: NaiveDate) -> Option<(NaiveDate, NaiveDate, usize)> {
    let word = |i: usize| words.get(i).copied().unwrap_or_default();
    let one = |day: NaiveDate, len: usize| Some((day, day.succ_opt()?, len));
    if let Ok(date) = NaiveDate::parse_from_str(word(0), "%Y-%m-%d") {
        return one(date, 1);
    }
    if word(0) == "yesterday" {
        return one(today.pred_opt()?, 1);
    }
    if let Ok(weekday) = word(0).parse::<chrono::Weekday>()
        && word(0).len() > 3
    {
        let since = (today.weekday().days_since(weekday) + 6) % 7 + 1;
        return one(back(today, since, Unit::Day)?, 1);
    }
    let of_month = |word: &str| {
        let digits = word.trim_end_matches(|c: char| c.is_ascii_alphabetic());
        digits.parse::<u32>().ok().filter(|n| (1..=31).contains(n))
    };
    let year = |word: &str| {
        let year = word.parse::<i32>().ok();
        year.filter(|year| (2000..=2100).contains(year))
    };
    let (this, on, mut len) = match (month(word(0)), of_month(word(0)), month(word(1))) {
        (Some(this), _, _) => {
            let on = of_month(word(1));
            (this, on, 1 + usize::from(on.is_some()))
        }
        (None, Some(on), Some(this)) => (this, Some(on), 2),
        _ => return None,
    };
    let given = year(word(len));
    len += usize::from(given.is_some());
    let of = |year: i32| NaiveDate::from_ymd_opt(year, this, on.unwrap_or(1));
    let mut from = of(given.unwrap_or(today.year()))?;
    if from > today && given.is_none() {
        from = of(today.year() - 1)?;
    }
    if on.is_some() {
        return one(from, len);
    }
    Some((from, from.checked_add_months(Months::new(1))?, len))
}

/// A time at the beginning of these words, and how many of them say it.
fn span(words: &[&str], today: NaiveDate, now: Time) -> Option<(Span, usize)> {
    let word = |i: usize| words.get(i).copied().unwrap_or_default();
    let after = |n: usize| words.get(n..).unwrap_or_default();
    let until_now = |from: NaiveDate| {
        Some(Span {
            from: start(from)?,
            to: now + 1,
        })
    };
    // Two months ago, give or take.
    if let Some((n, len)) = number(words)
        && let Some(unit) = unit(word(len))
        && word(len + 1) == "ago"
    {
        let about = back(today, n, unit)?;
        let slack = Days::new(match unit {
            Unit::Day => 1 + u64::from(n) / 5,
            Unit::Week => 3 + u64::from(n),
            Unit::Month => 12 + 3 * u64::from(n),
            Unit::Year => 90,
        });
        let last = about.checked_add_days(slack)?;
        let span = days(about.checked_sub_days(slack)?, last.succ_opt()?)?;
        return Some((span, len + 2));
    }
    match word(0) {
        "today" => return Some((until_now(today)?, 1)),
        "recently" | "lately" => return Some((until_now(back(today, 14, Unit::Day)?)?, 1)),
        "this" => {
            let from = first_day(today, unit(word(1))?)?;
            return Some((until_now(from)?, 2));
        }
        "last" | "past" | "previous" => {
            if let Some((n, len)) = number(after(1))
                && let Some(unit) = unit(word(1 + len))
            {
                return Some((until_now(back(today, n, unit)?)?, len + 2));
            }
            if let Some(unit) = unit(word(1)) {
                if word(0) == "past" {
                    return Some((until_now(back(today, 1, unit)?)?, 2));
                }
                let to = first_day(today, unit)?;
                return Some((days(back(to, 1, unit)?, to)?, 2));
            }
        }
        "since" => {
            if let Some((from, _, len)) = named(after(1), today) {
                return Some((until_now(from)?, len + 1));
            }
            let (span, len) = self::span(after(1), today, now)?;
            let to = now + 1;
            return Some((Span { to, ..span }, len + 1));
        }
        "in" if (2000..=2100).contains(&word(1).parse().unwrap_or(0)) => {
            let from = NaiveDate::from_ymd_opt(word(1).parse().ok()?, 1, 1)?;
            return Some((days(from, from.checked_add_months(Months::new(12))?)?, 2));
        }
        _ => {}
    }
    let led = matches!(
        word(0),
        "in" | "on" | "during" | "from" | "last" | "early" | "late" | "around" | "until" | "of"
    );
    if led {
        let (from, to, len) = named(after(1), today)?;
        return Some((days(from, to)?, len + 1));
    }
    let (from, to, len) = named(words, today)?;
    // Alone, some months mean something else, or somebody.
    let other = matches!(word(0), "march" | "april" | "may" | "june" | "august") || {
        month(word(0)).is_some() && word(0).len() <= 4
    };
    if other && len == 1 {
        return None;
    }
    Some((days(from, to)?, len))
}
