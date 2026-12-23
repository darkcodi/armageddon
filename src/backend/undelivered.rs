//! What the person can do with a send that failed: approve the same text once more, change
//! it, or put it aside. Nothing here goes out by itself.
use super::*;
use workspace::current;

pub(super) const CHANGED: &str = "The approved destination or evidence changed";

/// The card is history, like a draft that was waiting when its bridge changed.
fn settle(p: &mut Proposal) {
    p.status = Status::Superseded;
    p.undelivered = false;
    p.revision += 1;
    p.note = "Connection changed".into();
}

impl State {
    /// The same text for the same place. Sending both would repeat it.
    fn same_send(&self, a: &Proposal, b: &Proposal) -> bool {
        a.id != b.id
            && a.change == b.change
            && match &a.change {
                Change::Action(_) => {
                    a.stream == b.stream && a.body == b.body && self.same_target(a, b)
                }
                Change::Push => a.stream == b.stream && code::branch(a) == code::branch(b),
                _ => false,
            }
    }

    /// A failure is settled once its text is on the way again.
    pub(super) fn replace_failed(&mut self, new: &Proposal) {
        if !new.waiting() && new.status != Status::Sending {
            return;
        }
        for i in 0..self.proposals.len() {
            let old = &self.proposals[i];
            if old.undelivered && self.same_send(old, new) {
                self.proposals[i].undelivered = false;
            }
        }
    }

    /// The bridges that have got another address since the text was bound to them.
    fn elsewhere(&self, p: &Proposal) -> Vec<Id> {
        if !matches!(p.change, Change::Action(_)) {
            return vec![];
        }
        let evidence = p.payload["binding"]["evidence"].as_array();
        let evidence = evidence.into_iter().flatten();
        self.carrier(p)
            .map(|id| (id, p.base))
            .into_iter()
            .chain(evidence.filter_map(|row| Some((row[2].as_u64()?, row[3].as_u64()?))))
            .filter(|(id, then)| self.connection(*id).is_some_and(|c| *then < c.moved))
            .map(|(id, _)| id)
            .collect()
    }

    /// This bridge has got another address. What failed was meant for the one before.
    pub(super) fn settle_failed(&mut self, id: Id) {
        for i in 0..self.proposals.len() {
            let p = &self.proposals[i];
            if p.failed_send() && self.elsewhere(p).contains(&id) {
                settle(&mut self.proposals[i]);
            }
        }
    }

    fn check_repeat(&self, p: &Proposal) -> Result<(), String> {
        current(self.can_send_again(p))?;
        if p.payload["wire"]["outcome"]["status"] == "succeeded" {
            return Err("The bridge confirmed that this was sent.".into());
        }
        let again = self.proposals.iter().any(|other| {
            // An earlier push to the branch is history. An earlier comment is a repeat, unless
            // it was already there when this one was proposed.
            let answered = other.payload["wire"]["answered"].as_u64();
            let answered = answered.unwrap_or(other.id);
            (p.change != Change::Push || other.id > p.id)
                && self.same_send(p, other)
                && !matches!(
                    other.status,
                    Status::Rejected | Status::Failed | Status::Superseded | Status::Withdrawn
                )
                && !(other.status == Status::Sent && answered < p.id)
        });
        (!again)
            .then_some(())
            .ok_or("This was proposed again. Open the newer proposal instead.".into())
    }

    /// Bind the text to the bridge as it is now. Its settings may have been the problem.
    fn rebind(&self, p: &mut Proposal) -> Result<(), String> {
        if !matches!(p.change, Change::Action(_)) {
            return Ok(());
        }
        let c = self
            .carrier(p)
            .and_then(|id| self.connection(id))
            .ok_or("This bridge was disconnected.")?;
        p.base = c.revision;
        if let Some(payload) = p.payload.as_object_mut() {
            payload.remove("wire");
        }
        if c.wire.is_some() {
            // An update of the bridge takes it away, and with it what the text was written for.
            if p.payload["binding"].is_null() {
                return Err(providers::outdated(CHANGED));
            }
            p.payload["binding"] = self.bridge_binding(p)?;
        }
        Ok(())
    }

    /// The card for the bridge as it is now, or nothing if what it was approved for has
    /// changed. Then it is history.
    fn renew(&mut self, i: usize) -> Result<Option<Proposal>, String> {
        let mut p = self.proposals[i].clone();
        self.check_repeat(&p)?;
        if !self.elsewhere(&p).is_empty() {
            settle(&mut self.proposals[i]);
            return Ok(None);
        }
        let checked = match self.outdated(&p, p.id) {
            Some(new) => Err(providers::outdated(&new.why)),
            None => self.rebind(&mut p),
        };
        match checked {
            Ok(()) => Ok(Some(p)),
            Err(e) => self.retire(i, e).map(|()| None),
        }
    }

    /// The text no longer fits what it answers. The Lead looks at it again.
    fn retire(&mut self, i: usize, why: String) -> Result<(), String> {
        if !why.starts_with(providers::OUTDATED) {
            return Err(why);
        }
        let p = &mut self.proposals[i];
        p.status = Status::Sending;
        p.undelivered = false;
        let id = p.id;
        self.dispatched(id, Err(why));
        Ok(())
    }

    /// Trying again is a new approval of what the card shows. Every check runs again, and
    /// only the text, destination and conditions approved before can go out.
    pub(super) fn send_again(&mut self, i: usize, by_user: bool) -> Result<(), String> {
        let approved = self.proposals[i].payload["binding"]["hash"].clone();
        let Some(mut p) = self.renew(i)? else {
            return Ok(());
        };
        let checked = if p.payload["binding"]["hash"] == approved {
            self.check_dispatch(&p)
        } else {
            Err(providers::outdated(CHANGED))
        };
        if let Err(e) = checked {
            return self.retire(i, e);
        }
        p.status = Status::Sending;
        p.undelivered = false;
        p.user_approved = by_user;
        p.note.clear();
        self.proposals[i] = p.clone();
        self.replace_failed(&p);
        Ok(())
    }

    /// A failed action that is reworded becomes a draft again and needs approval. Returns
    /// whether there is still something to reword.
    pub(super) fn reopen(&mut self, id: Id, revision: u64) -> Result<bool, String> {
        let Some(i) = self.proposals.iter().position(|p| {
            p.id == id
                && p.revision == revision
                && p.failed_send()
                && matches!(p.change, Change::Action(_))
        }) else {
            return Ok(true);
        };
        let Some(mut p) = self.renew(i)? else {
            return Ok(false);
        };
        p.status = Status::Pending;
        p.undelivered = false;
        p.note.clear();
        self.proposals[i] = p;
        Ok(true)
    }
}
