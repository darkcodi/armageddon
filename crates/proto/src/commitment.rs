//! Calendar evidence shared by a promise's proposer and the writer.
//! A date alone cannot establish that the writer made a commitment.

use jiff::civil::Date;

const WEEK: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

// Refuse familiar signs of conditions, reported speech and multiple deadlines
// even if the model would accept them. This is intentionally conservative.
// The classifier still has to assess the meaning of the whole message.
const AMBIGUOUS: &[&str] = &[
    "by",
    "today",
    "tomorrow",
    "if",
    "unless",
    "when",
    "once",
    "after",
    "until",
    "assuming",
    "provided",
    "providing",
    "pending",
    "subject",
    "depends",
    "depending",
    "only",
    "without",
    "except",
    "maybe",
    "might",
    "could",
    "would",
    "probably",
    "possibly",
    "perhaps",
    "try",
    "hope",
    "not",
    "never",
    "no",
    "or",
    "but",
    "said",
    "wrote",
    "example",
    "quote",
    "whether",
];

/// A narrow English form. Keep the entire message, including any context before
/// the promise. Do not search arbitrary substrings for a more convenient quote.
pub fn promise(text: &str, day: Date) -> Option<(&str, Date)> {
    // ASCII case folding preserves byte positions in the original.
    let text = text.strip_suffix(['.', '!']).unwrap_or(text);
    let lower = text.to_ascii_lowercase();
    let mut starts = ["i'll ", "i’ll ", "i will "]
        .into_iter()
        .flat_map(|s| lower.match_indices(s));
    let (at, marker) = starts.next()?;
    let before = lower.get(..at)?;
    if starts.next().is_some()
        || !(before.is_empty() || before.ends_with(" and ") || before.ends_with(". "))
        || text.contains([
            '"', '“', '”', '«', '»', '‘', '`', '>', '<', '?', ':', ';', '|',
        ])
        || before
            .replace("i'm ", "")
            .replace("i’m ", "")
            .contains(['\'', '’'])
    {
        return None;
    }
    let date_start = if let Some((prefix, _)) = lower.rsplit_once(" by ") {
        prefix.len() + 1
    } else {
        let (prefix, last) = lower.rsplit_once(' ')?;
        if !matches!(last, "today" | "tomorrow") {
            return None;
        }
        prefix.len() + 1
    };
    let body = lower.get(at + marker.len()..date_start)?.trim();
    if body.is_empty() || body.contains(['.', '!', ',', '\'', '’']) {
        return None;
    }
    let context = lower.get(..date_start)?;
    if context
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| WEEK.contains(&word) || AMBIGUOUS.contains(&word))
        || context
            .split(|c: char| !c.is_ascii_digit() && c != '-')
            .any(|word| word.len() == 10 && word.parse::<Date>().is_ok())
    {
        return None;
    }
    let phrase = lower.get(date_start..)?;
    let token = phrase.strip_prefix("by ").unwrap_or(phrase);
    let due = resolve(token.strip_suffix(" end of day").unwrap_or(token), day)?;
    Some((text.get(date_start..)?, due))
}

fn resolve(token: &str, day: Date) -> Option<Date> {
    match token {
        "today" => Some(day),
        "tomorrow" => day.tomorrow().ok(),
        _ if token.len() == 10 => {
            let date = token.parse::<Date>().ok()?;
            (date >= day && date.to_string() == token).then_some(date)
        }
        _ => {
            let index = WEEK.iter().position(|&d| d == token)?;
            // A weekday matching today might mean either today or next week.
            std::iter::successors(day.tomorrow().ok(), |d| d.tomorrow().ok())
                .take(6)
                .find(|d| d.weekday().to_monday_zero_offset() as usize == index)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_the_original_date_phrase_from_the_day_sent() {
        let sent = Date::constant(2026, 12, 15);
        let due = Date::constant(2026, 12, 16);
        for phrase in [
            "tomorrow",
            "by Wednesday",
            "by WEDNESDAY end of day",
            "by 2026-12-16",
        ] {
            let message = format!("I’ll review PAY-42 {phrase}.");
            assert_eq!(promise(&message, sent), Some((phrase, due)));
        }
        for message in [
            "I'll review PAY-42 by Tuesday.",
            "I’ll review PAY-42 by Wednesday if there’s time.",
            "I'll review PAY-42 tomorrow and I'll push by Thursday.",
            "I'll review PAY-42 by 2026-12-14.",
        ] {
            assert_eq!(promise(message, sent), None);
        }
    }
}
