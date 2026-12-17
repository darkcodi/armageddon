//! Closed display text for an Investigator post and its two citations.
//! Only checked observations and scan coverage enter the formatter. It has
//! no access to a search expression, raw events, or an outgoing destination.

use crate::{
    ScanStatus, Timestamp,
    local_api::{
        coverage::{ScopeHealth, Segment},
        proposals::Chart,
    },
};
use serde_json::Number;

pub struct Observation<'a> {
    pub at: Timestamp,
    pub value: &'a Number,
    pub threshold: Option<&'a Number>,
    pub chart: &'a Chart,
    pub health: ScopeHealth,
    pub as_of: Timestamp,
    /// The result limit, only when reached.
    pub reached: Option<u32>,
}

pub struct Words {
    pub why_now: String,
    pub facts: String,
    pub range: String,
    pub risk: String,
    pub text: String,
}

fn when(at: Timestamp) -> String {
    let utc = at.to_string().replace('T', " ");
    let utc = utc.trim_end_matches('Z');
    format!("{} UTC", utc.strip_suffix(":00").unwrap_or(utc))
}

fn decimal(n: &Number) -> String {
    let s = n.to_string();
    s.strip_suffix(".0").unwrap_or(&s).to_owned()
}

impl Observation<'_> {
    /// Use the complete ordered timeline through the writer's snapshot,
    /// including unreported time after the search window. A fresh scope
    /// can have an empty gaps list even where nothing has been reported.
    fn qualifications(&self, scans: impl IntoIterator<Item = Segment>) -> Option<String> {
        let mut next = self.chart.from;
        let mut observed = false;
        let mut pieces = Vec::new();
        let mut add = |status: &str, from, to| {
            if pieces.len() == 3 {
                return None;
            }
            pieces.push(format!("{status} from {} to {}.", when(from), when(to)));
            Some(())
        };
        for scan in scans {
            if scan.from >= scan.to || scan.to > self.as_of {
                return None;
            }
            if scan.to <= self.chart.from {
                continue;
            }
            let from = scan.from.max(self.chart.from);
            if from < next {
                return None;
            }
            if next < from {
                add("No scan data", next, from)?;
            }
            if from <= self.at && self.at < scan.to {
                observed = scan.status != ScanStatus::Failed;
            }
            match scan.status {
                ScanStatus::Complete => {}
                ScanStatus::Partial => add("Partial scan coverage", from, scan.to)?,
                ScanStatus::Failed => add("Scans failed", from, scan.to)?,
            }
            next = scan.to;
        }
        if !observed {
            return None;
        }
        if next < self.as_of {
            add("No scan data", next, self.as_of)?;
        }
        match self.health {
            ScopeHealth::Archived | ScopeHealth::Broken => return None,
            ScopeHealth::Fresh => {}
            ScopeHealth::Stale { since } => pieces.push(format!(
                "Scan coverage has been stale since {}.",
                when(since)
            )),
        }
        if let Some(limit) = self.reached {
            pieces.push(format!(
                "The search reached its limit of {limit} results. Other results may be missing."
            ));
        }
        Some(pieces.join(" "))
    }

    /// Dates may be shortened in the body only. Each stand-alone packet
    /// note keeps complete UTC dates, including across midnight.
    pub fn render(&self, scans: impl IntoIterator<Item = Segment>) -> Option<Words> {
        let coverage = self.qualifications(scans)?;
        let chart = self.chart;
        let first = chart.points.first()?;
        let last = chart.points.last()?;
        let suffix = match chart.unit.as_deref()? {
            "ms" => " ms",
            "%" => "%",
            _ => return None,
        };
        let mut facts = format!("value {}", decimal(self.value));
        if let Some(threshold) = self.threshold {
            facts.push_str(&format!(", threshold {}", decimal(threshold)));
        }
        let why_now = format!("Splunk reported an alert at {}", when(self.at));
        let unknown = "Current status is unknown.";
        let risk = format!("{unknown} {coverage}").trim_end().to_owned();
        let range = format!(
            "{} samples from {} to {}",
            chart.points.len(),
            when(first.at),
            when(last.at)
        );
        let mut details = format!(
            "measured {}{suffix} at {} and {}{suffix} at {}. {coverage}",
            decimal(&first.value),
            when(first.at),
            decimal(&last.value),
            when(last.at)
        );
        let day = |at: Timestamp| at.as_jiff().as_second().div_euclid(86_400);
        if day(chart.from) == day(self.as_of) {
            let date = self.at.as_jiff().strftime("%Y-%m-%d ").to_string();
            details = details.replace(&date, "");
        }
        let text = format!(
            "{why_now} ({facts}). {unknown} Samples for {} {}",
            chart.title,
            details.trim_end()
        );
        (text.len() <= 800).then_some(Words {
            why_now,
            facts,
            range,
            risk,
            text,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_api::proposals::Point;

    #[test]
    fn midnight_keeps_both_dates_and_each_qualification() {
        let at = |s| Timestamp::parse(s).unwrap();
        let start = at("2026-12-15T23:59:00Z");
        let midnight = at("2026-12-16T00:00:00Z");
        let end = at("2026-12-16T00:01:00Z");
        let lost = at("2026-12-16T00:02:19.25Z");
        let now = at("2026-12-16T00:03:00Z");
        let chart = Chart {
            bridge: "splunk".try_into().unwrap(),
            title: "Errors".into(),
            unit: Some("%".into()),
            from: start,
            to: end,
            points: vec![
                Point {
                    at: start,
                    value: 7.into(),
                },
                Point {
                    at: midnight,
                    value: 8.into(),
                },
            ],
            threshold: None,
            marks: vec![],
        };
        let post = Observation {
            at: midnight,
            value: &8.into(),
            threshold: None,
            chart: &chart,
            as_of: now,
            health: ScopeHealth::Stale { since: lost },
            reached: Some(50),
        };
        let partial = Segment {
            from: at("2026-12-15T23:58:00Z"),
            to: end,
            status: ScanStatus::Partial,
        };
        let failed = Segment {
            from: end,
            to: lost,
            status: ScanStatus::Failed,
        };
        let words = post.render([partial, failed]).unwrap();
        assert_eq!(
            words.range,
            "2 samples from 2026-12-15 23:59 UTC to 2026-12-16 00:00 UTC"
        );
        assert_eq!(
            words.risk,
            concat!(
                "Current status is unknown. Partial scan coverage from 2026-12-15 23:59 UTC to 2026-12-16 00:01 UTC. ",
                "Scans failed from 2026-12-16 00:01 UTC to 2026-12-16 00:02:19.25 UTC. ",
                "No scan data from 2026-12-16 00:02:19.25 UTC to 2026-12-16 00:03 UTC. ",
                "Scan coverage has been stale since 2026-12-16 00:02:19.25 UTC. ",
                "The search reached its limit of 50 results. Other results may be missing."
            )
        );
        assert!(
            words
                .text
                .contains("measured 7% at 2026-12-15 23:59 UTC and 8% at 2026-12-16 00:00 UTC.")
        );
        assert!(post.render([failed]).is_none());
        assert!(
            post.render([
                partial,
                Segment {
                    from: at("2026-12-16T00:01:01Z"),
                    ..failed
                }
            ])
            .is_none()
        );
        assert!(
            Observation {
                health: ScopeHealth::Broken,
                ..post
            }
            .render([partial])
            .is_none()
        );
    }
}
