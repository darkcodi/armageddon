//! Asks for permission where the system wants it.
use super::*;
use std::sync::mpsc;

/// The system asks the person, who may be busy. Meanwhile nothing could be shown anyway.
const ANSWER: Duration = Duration::from_secs(300);

/// What the system says about notifications of this app.
pub enum Permission {
    Unasked,
    Denied,
    Granted { sound: bool },
}

#[derive(Debug, PartialEq, Eq)]
pub enum Allowed {
    Yes { sound: bool },
    JustNow,
    No,
}

impl Banner {
    pub fn allowed(
        &self,
        closed: &AtomicBool,
        permission: impl FnOnce(mpsc::SyncSender<Permission>),
        ask: impl FnOnce(mpsc::SyncSender<bool>),
    ) -> Allowed {
        let permission = completion(self.deadline, permission);
        if !self.current(closed) {
            return Allowed::No;
        }
        match permission {
            Some(Permission::Granted { sound }) => Allowed::Yes {
                sound: sound && self.sound,
            },
            Some(Permission::Unasked) => match completion(Instant::now() + ANSWER, ask) {
                Some(true) => Allowed::JustNow,
                _ => Allowed::No,
            },
            Some(Permission::Denied) | None => Allowed::No,
        }
    }
}

/// The callback owns only a sender. A late reply can't trigger another step.
pub fn completion<T>(deadline: Instant, start: impl FnOnce(mpsc::SyncSender<T>)) -> Option<T> {
    let (send, receive) = mpsc::sync_channel(1);
    start(send);
    receive
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
}
