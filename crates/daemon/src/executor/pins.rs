//! The Pins page's writes. Each is one store job that writes and queues its changes for the
//! `pins` topic in that same job ([`Changes::pins`](crate::changes::Changes::pins)), so they
//! are pushed in the order they were committed, and a press's answer is the pin its push holds.
//! A pin's expiry at its `until` reaches the topic through the timer's [`Executed`], carried
//! like every other.
//!
//! [`Executed`]: armageddon_core::effects::Executed

use armageddon_core::store::{CallError, StoreError};
use armageddon_proto::local_api::pins::{Pin, PinsChange, PressPin, SetPin, UnpinPin};
use armageddon_proto::local_api::{PinId, SessionId};

use super::{Executor, ExecutorError};

impl Executor {
    /// `pins.press`: the pin as it is now, its press recorded and kept for its owner. Core's
    /// refusals as they are: `not_found`, `unavailable`, `conflict`, `invalid_params`.
    pub async fn press_pin(&self, press: PressPin) -> Result<Pin, ExecutorError> {
        let (changes, timer) = (self.changes.clone(), self.timer.clone());
        let pin = self
            .store
            .call(move |s| {
                Ok(s.press_pin(&press, timer.now()).map(|pressed| {
                    changes.pins([pressed.change.clone()]);
                    pressed.change
                }))
            })
            .await??;
        // Core answers a press with the pin as it is now; anything else is its record broken.
        match pin {
            PinsChange::Changed { pin } => Ok(*pin),
            PinsChange::Removed { id } => {
                Err(ExecutorError::Call(CallError::Store(StoreError::Decode {
                    what: "pins.press",
                    message: format!("{id} answered as removed"),
                })))
            }
        }
    }

    /// `pins.unpin`: the pin leaves the page, and its agent never sets it again. `not_found`
    /// for a pin that isn't there.
    pub async fn unpin_pin(&self, unpin: UnpinPin) -> Result<(), ExecutorError> {
        let (changes, timer) = (self.changes.clone(), self.timer.clone());
        self.store
            .call(move |s| {
                Ok(s.unpin_pin(&unpin, timer.now())
                    .map(|removed| changes.pins([removed])))
            })
            .await??;
        Ok(())
    }

    /// An agent session's `pin_set`: the pin of its key, new or its next version, after any
    /// pin evicted for room. The timer is armed again for its `until`.
    pub async fn set_pin(&self, session: SessionId, set: SetPin) -> Result<PinId, ExecutorError> {
        let (changes, timer) = (self.changes.clone(), self.timer.clone());
        let pin = self
            .store
            .call(move |s| {
                Ok(s.set_pin(&session, &set, timer.now()).map(|done| {
                    changes.pins(done.changes);
                    done.pin
                }))
            })
            .await??;
        self.rearm();
        Ok(pin)
    }
}
