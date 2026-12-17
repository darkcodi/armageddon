//! Plain-text previews and independently verified final answers.

use std::sync::Arc;

use armageddon_proto::local_api::agents::{
    assistant::{AskCitation, AskDetail, MAX_CITATIONS, MAX_STEP_CHARS, StepKind, WalkthroughStep},
    transcript::{Entry, EntryWhat, MAX_WORDS_CHARS},
};
use serde::Deserialize;

use super::{
    AskError::{self, InvalidAnswer},
    Mask, Prepared, Turn, Walkthrough,
};
use crate::{RunResult, prompt::is_escaped};

const MAX_BYTES: usize = 128 * 1024;
const MAX_PARAGRAPHS: usize = 128;

#[derive(Default)]
pub struct Answer {
    pub text: String,
    pub citations: Vec<AskCitation>,
    pub steps: Vec<WalkthroughStep>,
}

impl Answer {
    /// Check the metadata against the final words before attaching it.
    pub fn detail(&self, n: u64, question_n: u64) -> Result<AskDetail, AskError> {
        let detail = AskDetail::Answer {
            n,
            question_n,
            citations: self.citations.clone(),
            steps: self.steps.clone(),
        };
        let entry = Entry {
            n,
            at: jiff::Timestamp::UNIX_EPOCH.into(),
            what: EntryWhat::Words {
                text: self.text.clone(),
            },
        };
        if self.text.trim().is_empty()
            || self.text.chars().count() > MAX_WORDS_CHARS
            || !detail.matches_entry(&entry)
        {
            return Err(InvalidAnswer);
        }
        Ok(detail)
    }
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Record {
    Paragraph {
        text: String,
    },
    Step {
        step: StepKind,
        text: String,
    },
    End {
        turn: String,
        citations: Vec<String>,
    },
}

pub struct Preview {
    turn: Arc<Turn>,
    partial: String,
    bytes: usize,
    paragraphs: usize,
    chars: usize,
    answer: Answer,
    ended: bool,
    failed: bool,
}

impl Prepared {
    pub fn stream(&self) -> Preview {
        Preview {
            turn: self.turn.clone(),
            partial: String::new(),
            bytes: 0,
            paragraphs: 0,
            chars: 0,
            answer: Answer::default(),
            ended: false,
            failed: false,
        }
    }

    /// A preview can be absent, incomplete, or superseded. Only the ordinary
    /// successful session result can supply final words and navigation.
    pub fn finish(&self, result: &RunResult, mask: Mask) -> Result<Answer, AskError> {
        if result.subtype != "success"
            || result.is_error
            || !result.errors.is_empty()
            || result.startup_failure_reason.is_some()
            || !result.permission_denials.is_empty()
            || result.structured_output.is_some()
        {
            return Err(AskError::Failed);
        }
        let mut parser = self.stream();
        parser.push(result.result.as_deref().ok_or(InvalidAnswer)?, mask)?;
        if !parser.partial.is_empty() {
            parser.record(mask)?;
        }
        if !parser.ended {
            return Err(InvalidAnswer);
        }
        Ok(parser.answer)
    }
}

impl Preview {
    /// Feed TextDelta only. The driver assembles complete UTF-8 wire lines.
    /// Text repeats the whole block. Return a full replacement for the
    /// provisional Words entry only after decoding complete inner lines.
    pub fn push(&mut self, delta: &str, mask: Mask) -> Result<Option<&str>, AskError> {
        if self.failed {
            return Err(InvalidAnswer);
        }
        self.failed = true;
        if delta.len() > MAX_BYTES - self.bytes {
            return Err(InvalidAnswer);
        }
        self.bytes += delta.len();
        let old = self.chars;
        for chunk in delta.split_inclusive('\n') {
            if self.ended {
                return Err(InvalidAnswer);
            }
            if let Some(line) = chunk.strip_suffix('\n') {
                self.partial.push_str(line);
                if self.partial.ends_with('\r') {
                    self.partial.pop();
                }
                self.record(mask)?;
                self.partial.clear();
            } else {
                self.partial.push_str(chunk);
            }
        }
        self.failed = false;
        Ok((self.chars != old).then_some(&self.answer.text))
    }

    fn record(&mut self, mask: Mask) -> Result<(), AskError> {
        if self.ended || !self.partial.starts_with('{') || self.partial.chars().any(is_escaped) {
            return Err(InvalidAnswer);
        }
        match serde_json::from_str(&self.partial).map_err(|_| InvalidAnswer)? {
            Record::Paragraph { text } if self.turn.walkthrough.is_none() => {
                self.append(text, None, mask)
            }
            Record::Step { step, text } if self.next_step(step) => {
                self.append(text, Some(step), mask)
            }
            Record::End { turn, citations } => {
                if turn != self.turn.tag
                    || self.paragraphs == 0
                    || citations.len() > MAX_CITATIONS
                    || (self.turn.walkthrough == Some(Walkthrough::Review)
                        && self.answer.steps.len() != StepKind::REVIEW.len())
                {
                    return Err(InvalidAnswer);
                }
                for name in citations {
                    let target = self.turn.sources.get(&name).ok_or(InvalidAnswer)?;
                    if self.answer.citations.contains(target) {
                        return Err(InvalidAnswer);
                    }
                    self.answer.citations.push(target.clone());
                }
                self.ended = true;
                Ok(())
            }
            _ => Err(InvalidAnswer),
        }
    }

    fn next_step(&self, step: StepKind) -> bool {
        match self.turn.walkthrough {
            None => false,
            Some(Walkthrough::Review) => StepKind::REVIEW.get(self.paragraphs) == Some(&step),
            Some(Walkthrough::Simple) => {
                let mut remaining = StepKind::SIMPLE.into_iter();
                self.answer
                    .steps
                    .iter()
                    .all(|s| remaining.any(|k| k == s.kind))
                    && remaining.any(|k| k == step)
            }
        }
    }

    fn append(&mut self, text: String, kind: Option<StepKind>, mask: Mask) -> Result<(), AskError> {
        let len = text.chars().count();
        let separator = if self.paragraphs == 0 { "" } else { "\n\n" };
        let start = self.chars + separator.len();
        let end = start + len;
        if self.paragraphs >= MAX_PARAGRAPHS
            || end > MAX_WORDS_CHARS
            || (kind.is_some() && len > MAX_STEP_CHARS)
            || text.trim().is_empty()
            || text.chars().any(is_escaped)
            || text.contains('\u{fffd}')
            || text.trim_start().starts_with('{')
            || text.trim_start().starts_with("[{")
            || text.contains("://")
            || text.contains("](")
            || text.contains(&self.turn.nonce)
            || text.contains(&self.turn.tag)
            || self.turn.sources.keys().any(|s| text.contains(s))
        {
            return Err(InvalidAnswer);
        }
        self.answer.text.push_str(separator);
        self.answer.text.push_str(&text);
        // A token may span two individually harmless paragraphs.
        if mask(&self.answer.text) != self.answer.text {
            return Err(InvalidAnswer);
        }
        if let Some(kind) = kind {
            self.answer.steps.push(WalkthroughStep { kind, start, end });
        }
        self.chars = end;
        self.paragraphs += 1;
        Ok(())
    }
}
