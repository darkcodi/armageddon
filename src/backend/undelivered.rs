//! What the person can do with a send that failed: approve the same text once more, change
//! it, or put it aside. Nothing here goes out by itself.
use super::*;
use workspace::current;

impl State {
    /// The same text for the same place. Sending both would repeat it.
    fn same_send(&self, a: &Proposal, b: &Proposal) -> bool {
        let branch = |p: &Proposal| {
            let push = p.payload.get("commit_request").unwrap_or(&p.payload);
            let remote = push.get("remote").or_else(|| push.get("origin"));
            (remote.cloned(), push["branch"].clone())
        };
        a.id != b.id
            && a.change == b.change
            && match &a.change {
                Change::Action(_) => {
                    a.stream == b.stream && a.body == b.body && self.same_target(a, b)
                }
                Change::Push => branch(a) == branch(b),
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

    fn check_repeat(&self, p: &Proposal) -> Result<(), String> {
        current(self.can_send_again(p))?;
        if p.payload["wire"]["outcome"]["status"] == "succeeded" {
            return Err("The bridge confirmed that this was sent.".into());
        }
        let again = self.proposals.iter().any(|other| {
            // An earlier push to the branch is history. An earlier comment is a repeat, unless
            // it was already there when this one was proposed.
            let answered = other.payload["wire"]["answered"].as_u64();
            (p.change != Change::Push || other.id > p.id)
                && self.same_send(p, other)
                && !matches!(
                    other.status,
                    Status::Rejected | Status::Failed | Status::Superseded | Status::Withdrawn
                )
                && !(other.status == Status::Sent
                    && (other.imported() || answered.is_some_and(|at| at < p.id)))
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
            p.payload["binding"] = self.bridge_binding(p)?;
        }
        Ok(())
    }

    /// Trying again is a new approval of what the card shows. Every check runs again, and
    /// only the text, destination and conditions approved before can go out.
    pub(super) fn send_again(&mut self, i: usize) -> Result<(), String> {
        let mut p = self.proposals[i].clone();
        self.check_repeat(&p)?;
        let approved = p.payload["binding"]["hash"].clone();
        let checked = match self.outdated(&p, p.id, None) {
            Some((_, why)) => Err(providers::outdated(&why)),
            None => self.rebind(&mut p).and_then(|()| {
                if p.payload["binding"]["hash"] != approved {
                    return Err(providers::outdated(
                        "The approved destination or evidence changed",
                    ));
                }
                self.check_dispatch(&p)
            }),
        };
        if let Err(e) = &checked
            && !e.starts_with(providers::OUTDATED)
        {
            return Err(e.clone());
        }
        let id = p.id;
        p.status = Status::Sending;
        p.undelivered = false;
        p.note.clear();
        self.proposals[i] = p.clone();
        match checked {
            Ok(()) => self.replace_failed(&p),
            Err(e) => self.dispatched(id, Err(e)),
        }
        Ok(())
    }

    /// A failed action that is reworded becomes a draft again and needs approval.
    pub(super) fn reopen(&mut self, id: Id, revision: u64) -> Result<(), String> {
        let Some(i) = self.proposals.iter().position(|p| {
            p.id == id
                && p.revision == revision
                && p.failed_send()
                && matches!(p.change, Change::Action(_))
        }) else {
            return Ok(());
        };
        let mut p = self.proposals[i].clone();
        self.check_repeat(&p)?;
        self.rebind(&mut p)?;
        p.status = Status::Pending;
        p.undelivered = false;
        p.note.clear();
        self.proposals[i] = p;
        Ok(())
    }
}
