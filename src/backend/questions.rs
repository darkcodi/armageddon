//! What agents ask the person. Each question waits for its own answer. A message to the Lead
//! closes none: the Lead reads it next to the open questions and closes those that it answers.
use super::*;
use armageddon_agents::mcp::catalogue::Choice;
use serde_json::{Value, json};
use workspace::{clip_text, current};

/// The most questions that a turn of a Lead is given, the newest ones.
const LISTED: usize = 32;

impl State {
    /// Returns the number by which its Lead can close it.
    pub(super) fn ask(
        &mut self,
        t: &Task,
        question: String,
        choices: Vec<Choice>,
        replaces: Option<Id>,
    ) -> Result<Id, String> {
        let body = question + &choice_list(&choices);
        if t.role == "Subagent" {
            // It has one at a time, and those of others are not its own to close.
            if replaces.is_some_and(|id| id != t.id) {
                return Err("You can only replace a question of your own.".into());
            }
            let mut rows = self.tasks.iter_mut();
            let row = rows.find(|r| r.id == t.id).ok_or("Missing task")?;
            row.question = Some(body.clone());
            let said = subagent_question(&t.label, &body);
            self.message(t.stream, "Question", said, vec![], None);
            return Ok(t.id);
        }
        if let Some(id) = replaces {
            self.close_question(t.stream, id, Asked::Replaced)?;
        }
        if let Some(m) = self.questions(t.stream).iter().find(|m| m.text == body) {
            return Ok(m.id);
        }
        self.message(t.stream, "Question", body, vec![], None);
        let m = self.messages.last_mut().ok_or("Missing question")?;
        m.ask = Some(Ask {
            choices,
            state: Asked::Open,
        });
        Ok(m.id)
    }

    /// The choice reaches the Lead as a message.
    pub(super) fn answer(&mut self, stream: Id, id: Id, choice: usize) -> Result<(), String> {
        let open = self.questions(stream);
        let m = open.iter().find(|m| m.id == id);
        current(m.is_some())?;
        let choices = m.map_or(&[][..], |m| m.choices());
        let mut said = choices.get(choice).ok_or("Unknown choice")?.title.trim();
        let named;
        // With others open, the Lead has to know which one this is for.
        if let Some(m) = m.filter(|_| self.open_questions(stream).len() > 1) {
            let mut lines = m.question().lines().filter(|l| !l.trim().is_empty());
            let question = clip_text(lines.next().unwrap_or("Question"), 200);
            named = format!("{question}\n→ {said}");
            said = &named;
        }
        let said = said.to_owned();
        self.say(stream, said, vec![])?;
        self.close_question(stream, id, Asked::Answered)
    }

    /// The Lead isn't started for this. It learns of it in its next turn.
    pub(super) fn dismiss_question(&mut self, stream: Id, id: Id) -> Result<(), String> {
        let at = self.id();
        current(
            self.close_question(stream, id, Asked::Dismissed(at))
                .is_ok(),
        )
    }

    /// What the person has dismissed since the last turn of this Lead.
    pub(super) fn dismissed_questions(&self, stream: Id) -> Vec<Value> {
        let session = self.stream(stream).and_then(|w| w.lead_session.as_ref());
        let through = session.map_or(0, |s| s.through);
        let news = self.messages.iter().rev().filter(|m| {
            let state = m.ask.as_ref().map(|a| &a.state);
            m.stream == stream && matches!(state, Some(Asked::Dismissed(at)) if *at > through)
        });
        let mut all: Vec<_> = news
            .take(LISTED)
            .map(|m| json!(clip_text(&m.text, 2048)))
            .collect();
        all.reverse();
        all
    }

    /// A subagent's question counts from the start, before the person can follow up on it.
    fn asks(&self, t: &Task) -> bool {
        t.question.is_some() && (!terminal(&t.status) || self.can_follow_up(t))
    }

    /// What a Lead can close: its own questions and those of its subagents.
    pub(super) fn open_questions(&self, stream: Id) -> Vec<Value> {
        let own = self.questions(stream).into_iter();
        let own = own.map(|m| json!({"question_id":m.id,"text":clip_text(&m.text, 2048)}));
        let children = self.tasks.iter();
        let children = children.filter(|t| t.stream == stream && self.asks(t));
        let children = children.map(|t| {
            let text = clip_text(t.question.as_deref().unwrap_or_default(), 2048);
            json!({"question_id":t.id,"subagent":t.label,"text":text})
        });
        let mut all: Vec<_> = own.chain(children).collect();
        all.sort_by_key(|q| q["question_id"].as_u64());
        all.split_off(all.len().saturating_sub(LISTED))
    }

    pub(super) fn close_question(
        &mut self,
        stream: Id,
        id: Id,
        state: Asked,
    ) -> Result<(), String> {
        let open = self.questions(stream).iter().any(|m| m.id == id);
        let child = self.tasks.iter();
        let mut child = child.filter(|t| t.id == id && t.stream == stream && self.asks(t));
        let said = child.next().map(|t| {
            let question = t.question.as_deref().unwrap_or_default();
            subagent_question(&t.label, question)
        });
        if !open && said.is_none() {
            return Err(format!(
                "Question {id} doesn't wait any more. The person may have answered it by now."
            ));
        }
        if said.is_some()
            && let Some(t) = self.tasks.iter_mut().find(|t| t.id == id)
        {
            t.asked = t.question.take();
        }
        let mut rows = self.messages.iter_mut().rev();
        let row = rows.find(|m| match &said {
            Some(said) => m.stream == stream && m.author == "Question" && m.text == *said,
            None => m.id == id,
        });
        if let Some(m) = row {
            m.ask.get_or_insert_default().state = state;
        }
        Ok(())
    }
}
