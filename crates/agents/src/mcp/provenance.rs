//! Precondition value provenance tracker and verifier (Proposal §12).
//!
//! Proposal §12:
//! *"Values come from data, not from the model's text. Either the value appeared in a tool
//! result of the same run, which the daemon checks, or the daemon asks the bridge for the
//! current value when the proposal is made."*

use std::collections::BTreeSet;

use serde_json::Value;

/// Result of verifying whether a precondition's expected value is grounded in tool results
/// observed during the current run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProvenanceCheck {
    /// Every non-boolean scalar value appeared in a tool result returned during this run
    /// (or the value contains only booleans / nulls).
    Grounded,
    /// One or more scalar values were not observed in this run's tool results. The daemon
    /// must query the bridge live for the current value instead of trusting model text.
    NeedsLiveLookup { ungrounded: Vec<String> },
}

/// Indexes scalar values and tokens observed in tool results during a single agent run so
/// precondition values can be checked before attaching them to a proposal.
#[derive(Debug, Clone, Default)]
pub struct RunDataProvenance {
    /// Trimmed exact string representations of scalar values seen in tool results.
    exact_strings: BTreeSet<String>,
    /// Whitespace/punctuation-delimited tokens seen in tool results (commit SHAs, refs,
    /// statuses, RFC 3339 timestamps, IDs).
    tokens: BTreeSet<String>,
    /// Raw observed string fields for exact multi-word phrase verification.
    corpus: Vec<String>,
}

impl RunDataProvenance {
    pub fn new() -> Self {
        Self::default()
    }

    /// Indexes all scalar strings and numbers returned in a JSON tool result.
    /// Object keys (schema field names) are intentionally excluded; only data values are indexed.
    pub fn record_tool_result(&mut self, value: &Value) {
        match value {
            Value::Null | Value::Bool(_) => {}
            Value::Number(n) => {
                let s = n.to_string();
                self.exact_strings.insert(s.clone());
                self.tokens.insert(s);
            }
            Value::String(s) => self.record_text(s),
            Value::Array(items) => {
                for item in items {
                    self.record_tool_result(item);
                }
            }
            Value::Object(map) => {
                for v in map.values() {
                    self.record_tool_result(v);
                }
            }
        }
    }

    /// Indexes a raw text string returned by a tool (e.g. a snippet, status, SHA, or log line).
    pub fn record_text(&mut self, text: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        self.exact_strings.insert(trimmed.to_owned());
        self.corpus.push(trimmed.to_owned());
        for raw_token in trimmed.split(is_token_delimiter) {
            let token = raw_token.trim_matches(|c: char| matches!(c, '.' | ':' | '`' | '*'));
            if !token.is_empty() {
                self.tokens.insert(token.to_owned());
            }
        }
    }

    /// Checks whether every non-boolean scalar value inside `value` (at the root or nested
    /// inside objects/arrays) appeared in tool results recorded for this run.
    pub fn check_precondition_value(&self, value: &Value) -> ProvenanceCheck {
        let mut ungrounded = Vec::new();
        let mut seen = BTreeSet::new();
        self.collect_ungrounded(value, &mut seen, &mut ungrounded);
        if ungrounded.is_empty() {
            ProvenanceCheck::Grounded
        } else {
            ProvenanceCheck::NeedsLiveLookup { ungrounded }
        }
    }

    fn collect_ungrounded(
        &self,
        value: &Value,
        seen: &mut BTreeSet<String>,
        ungrounded: &mut Vec<String>,
    ) {
        match value {
            Value::Bool(_) | Value::Null => {}
            Value::String(s) => {
                if !self.is_grounded_scalar(s) && seen.insert(s.clone()) {
                    ungrounded.push(s.clone());
                }
            }
            Value::Number(n) => {
                let s = n.to_string();
                if !self.is_grounded_scalar(&s) && seen.insert(s.clone()) {
                    ungrounded.push(s);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.collect_ungrounded(item, seen, ungrounded);
                }
            }
            Value::Object(map) => {
                for v in map.values() {
                    self.collect_ungrounded(v, seen, ungrounded);
                }
            }
        }
    }

    fn is_grounded_scalar(&self, candidate: &str) -> bool {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            return false;
        }
        if self.exact_strings.contains(trimmed) || self.tokens.contains(trimmed) {
            return true;
        }
        if trimmed.contains(char::is_whitespace) && self.corpus.iter().any(|c| c.contains(trimmed))
        {
            return true;
        }
        false
    }
}

fn is_token_delimiter(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\'' | '(' | ')' | '[' | ']' | '{' | '}' | '<' | '>' | ',' | ';' | '='
        )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn booleans_and_nulls_are_always_grounded_even_without_tool_results() {
        let prov = RunDataProvenance::new();
        assert_eq!(
            prov.check_precondition_value(&json!(true)),
            ProvenanceCheck::Grounded
        );
        assert_eq!(
            prov.check_precondition_value(&json!(false)),
            ProvenanceCheck::Grounded
        );
        assert_eq!(
            prov.check_precondition_value(&json!({"exists": true, "draft": false})),
            ProvenanceCheck::Grounded
        );
    }

    #[test]
    fn grounded_sha_status_ref_and_timestamp_pass() {
        let mut prov = RunDataProvenance::new();
        prov.record_tool_result(&json!({
            "object": {
                "ref": "vcs:change:proj/api!118",
                "head_sha": "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678",
                "status": "open",
                "updated_at": "2026-12-15T10:21:00Z",
                "note": "Latest thread message at 2026-12-15T10:22:00Z on chat:thread:C1:99"
            }
        }));

        assert_eq!(
            prov.check_precondition_value(&json!("a1b2c3d4e5f60718293a4b5c6d7e8f9012345678")),
            ProvenanceCheck::Grounded
        );
        assert_eq!(
            prov.check_precondition_value(&json!("open")),
            ProvenanceCheck::Grounded
        );
        assert_eq!(
            prov.check_precondition_value(&json!("vcs:change:proj/api!118")),
            ProvenanceCheck::Grounded
        );
        assert_eq!(
            prov.check_precondition_value(&json!({
                "thread": "chat:thread:C1:99",
                "since": "2026-12-15T10:22:00Z"
            })),
            ProvenanceCheck::Grounded
        );
    }

    #[test]
    fn fabricated_sha_or_nested_ungrounded_field_needs_live_lookup() {
        let mut prov = RunDataProvenance::new();
        prov.record_tool_result(&json!({
            "head_sha": "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678",
            "thread": "chat:thread:C1:99"
        }));

        assert_eq!(
            prov.check_precondition_value(&json!("deadbeef00000000000000000000000000000000")),
            ProvenanceCheck::NeedsLiveLookup {
                ungrounded: vec!["deadbeef00000000000000000000000000000000".into()],
            }
        );

        // Nested object: one grounded field, one fabricated timestamp, one boolean.
        assert_eq!(
            prov.check_precondition_value(&json!({
                "thread": "chat:thread:C1:99",
                "since": "2026-12-15T11:59:59Z",
                "strict": true
            })),
            ProvenanceCheck::NeedsLiveLookup {
                ungrounded: vec!["2026-12-15T11:59:59Z".into()],
            }
        );

        // Schema key names (like "head_sha") are not treated as grounded data values.
        assert_eq!(
            prov.check_precondition_value(&json!("head_sha")),
            ProvenanceCheck::NeedsLiveLookup {
                ungrounded: vec!["head_sha".into()],
            }
        );
    }

    #[test]
    fn record_text_indexes_tokens_and_multiword_statuses() {
        let mut prov = RunDataProvenance::new();
        prov.record_text("Ticket status is \"In Progress\" (ref=tracker:issue:OPS-42).");
        assert_eq!(
            prov.check_precondition_value(&json!("In Progress")),
            ProvenanceCheck::Grounded
        );
        assert_eq!(
            prov.check_precondition_value(&json!("tracker:issue:OPS-42")),
            ProvenanceCheck::Grounded
        );
        assert_eq!(
            prov.check_precondition_value(&json!("Done")),
            ProvenanceCheck::NeedsLiveLookup {
                ungrounded: vec!["Done".into()],
            }
        );
    }
}
