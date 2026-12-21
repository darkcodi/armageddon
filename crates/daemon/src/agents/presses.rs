//! Presses on agents' pins, told to their sessions (M9-pins-tool). Core keeps each press for
//! its owner until it is told (`pin_presses`). A press wakes this one task
//! ([`Changes::presses`]), which reads what is kept after the last press it read; at start it
//! reads all that is kept. Each press goes to its own session alone, oldest first, and is
//! deleted only once the session took it. The session takes each once, by seq
//! ([`PinTold`]), so a press told again after a restart changes nothing but its deletion.
//!
//! A busy session, a full turn or a store error is tried again with back-off, and holds up
//! only that session's later presses. A session that has ended takes none: its untold presses are
//! deleted when the session ends (M9-pins-rest), and any press still in memory is dropped on the
//! next delivery attempt.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use armageddon_agents::host::{Host, HostError, PinTold};
use armageddon_core::store::OwedPress;
use armageddon_proto::local_api::SessionId;
use tokio::time::Instant;

use crate::changes::Changes;
use crate::store::{StoreCallError, StoreHandle};

/// Presses read and not yet told, at most: the rest wait in the store.
const MAX_OWED: usize = 256;
/// Read a page at a time.
const PAGE: usize = 64;
const FIRST_DELAY: Duration = Duration::from_millis(50);
const MOST_DELAY: Duration = Duration::from_secs(30);

/// What became of one press.
#[derive(Debug, PartialEq, Eq)]
enum Told {
    /// The session took it, and it is deleted.
    Taken,
    /// The press is no longer owed (for example, cleared when its session ended).
    Dropped,
    /// Not now: the session's later presses wait too.
    Again,
    /// Not until the next start: it stays kept.
    Kept,
    /// The store has closed.
    Closed,
}

pub(super) async fn deliver(host: Host, store: StoreHandle, changes: Arc<Changes>) {
    let mut after = 0;
    let mut owed: BTreeMap<i64, OwedPress> = BTreeMap::new();
    // A session waited on, and until when, with its next delay.
    let mut later: HashMap<SessionId, (Instant, Duration)> = HashMap::new();
    let mut retry_read = None;
    let mut more = false;
    loop {
        // A press kept while this pass runs leaves its permit, so the wait below returns.
        while owed.len() < MAX_OWED {
            let room = PAGE.min(MAX_OWED - owed.len());
            match store.call(move |s| s.pending_presses(after, room)).await {
                Ok(page) => {
                    let full = page.len() == room;
                    for o in page {
                        after = after.max(o.press.seq);
                        owed.insert(o.press.seq, o);
                    }
                    retry_read = None;
                    if !full {
                        more = false;
                        break;
                    }
                    more = true;
                }
                Err(StoreCallError::Closed) => return,
                Err(e) => {
                    tracing::error!(error = %e, "Could not read the presses kept. Retrying.");
                    retry_read = Some(Instant::now() + Duration::from_secs(1));
                    break;
                }
            }
        }
        let now = Instant::now();
        let mut waiting: HashSet<SessionId> = later
            .iter()
            .filter(|(_, (at, _))| *at > now)
            .map(|(s, _)| s.clone())
            .collect();
        let seqs: Vec<i64> = owed.keys().copied().collect();
        for seq in seqs {
            let Some(o) = owed.get(&seq) else { continue };
            if waiting.contains(&o.session) {
                continue;
            }
            match tell(&host, &store, o).await {
                Told::Taken | Told::Dropped => {
                    later.remove(&o.session);
                    owed.remove(&seq);
                }
                Told::Kept => {
                    owed.remove(&seq);
                }
                Told::Again => {
                    let session = o.session.clone();
                    let delay = later.get(&session).map_or(FIRST_DELAY, |(_, d)| *d);
                    later.insert(
                        session.clone(),
                        (Instant::now() + delay, (delay * 2).min(MOST_DELAY)),
                    );
                    waiting.insert(session);
                }
                Told::Closed => return,
            }
        }
        later.retain(|s, _| owed.values().any(|o| o.session == *s));
        if more && owed.len() < MAX_OWED && retry_read.is_none() {
            continue;
        }
        let next = later.values().map(|(at, _)| *at).chain(retry_read).min();
        tokio::select! {
            () = changes.presses.notified() => {
                more = true;
            }
            () = async {
                match next {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {}
        }
    }
}

/// Target that takes a pin press for a session (implemented by [`Host`]).
trait PinTarget {
    fn deliver_press(
        &self,
        session: &SessionId,
        told: PinTold,
    ) -> impl std::future::Future<Output = Result<(), HostError>> + Send;
}

impl PinTarget for Host {
    fn deliver_press(
        &self,
        session: &SessionId,
        told: PinTold,
    ) -> impl std::future::Future<Output = Result<(), HostError>> + Send {
        self.pin_pressed(session, told)
    }
}

/// Tells `o` to its session, naming the pin as the page shows it now.
async fn tell(host: &impl PinTarget, store: &StoreHandle, o: &OwedPress) -> Told {
    let seq = o.press.seq;
    let id = o.press.pin.clone();
    let pin = match store
        .call(move |s| {
            if !s.press_still_owed(seq)? {
                return Ok(None);
            }
            Ok(Some(s.pins()?.pins.into_iter().find(|p| p.id == id)))
        })
        .await
    {
        Ok(Some(pin)) => pin,
        Ok(None) => return Told::Dropped,
        Err(StoreCallError::Closed) => return Told::Closed,
        Err(e) => {
            tracing::error!(error = %e, "Could not read a pressed pin. Retrying.");
            return Told::Again;
        }
    };
    let told = PinTold {
        seq: o.press.seq,
        pin,
        pressed: o.press.pressed.clone(),
    };
    match host.deliver_press(&o.session, told).await {
        Ok(()) => {}
        Err(HostError::Busy | HostError::Full | HostError::Store(_) | HostError::Gone) => {
            return Told::Again;
        }
        Err(HostError::Ended) => return Told::Dropped,
        Err(e) => {
            tracing::info!(error = %e, seq = o.press.seq, "A press is kept untold.");
            return Told::Kept;
        }
    }
    let seq = o.press.seq;
    match store.call(move |s| s.press_delivered(seq)).await {
        Ok(_) => Told::Taken,
        Err(StoreCallError::Closed) => Told::Closed,
        // Told again later, the session takes nothing twice and it is deleted then.
        Err(_) => Told::Again,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use armageddon_core::store::{SessionRecord, Store};
    use armageddon_proto::Timestamp;
    use armageddon_proto::local_api::ModelName;
    use armageddon_proto::local_api::agents::{Held, SessionState};
    use armageddon_proto::local_api::pins::{Block, BlockId, Press, PressPin, SetPin};
    use armageddon_proto::local_api::proposals::{AgentKind, SubagentCapability};

    use super::*;
    use crate::store::StoreThread;

    struct Stub {
        calls: AtomicUsize,
        result: fn() -> Result<(), HostError>,
    }

    impl PinTarget for Stub {
        async fn deliver_press(&self, _: &SessionId, _: PinTold) -> Result<(), HostError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            (self.result)()
        }
    }

    fn t(hm: &str) -> jiff::Timestamp {
        format!("2026-12-18T{hm}:00Z").parse().unwrap()
    }

    fn rec(id: &SessionId, state: SessionState, ended_at: Option<Timestamp>) -> SessionRecord {
        SessionRecord {
            id: id.clone(),
            kind: AgentKind::Lead,
            capability: SubagentCapability::ReadOnly,
            workstream: None,
            parent_session: None,
            playbook: None,
            label: None,
            cwd: "/runs/1".into(),
            claude_session_id: "0193f000-0000-7000-8000-000000000001".into(),
            model: ModelName::try_from("sonnet").unwrap(),
            state,
            started_at: Timestamp::from(t("09:00")),
            ended_at,
            ran_ms: 0,
            running_since: None,
            cost_micros: None,
            queued_turn: None,
            given_through: 0,
            pressed_through: 0,
            host: "{}".into(),
        }
    }

    /// A press already cleared when its session ended is dropped cleanly before calling the host,
    /// even if the session has since resumed.
    #[tokio::test]
    async fn tell_drops_a_press_cleared_on_session_end_even_after_resume() {
        let (store_thread, store) =
            StoreThread::spawn(Store::open_in_memory().unwrap(), 16).unwrap();
        let sid: SessionId = "ses_00000000000000000000000001".parse().unwrap();

        let owed = {
            let sid = sid.clone();
            store
                .call(move |s| {
                    s.save_session(
                        &rec(
                            &sid,
                            SessionState::Queued {
                                why: Held::AtOnce,
                                since: Timestamp::from(t("09:00")),
                            },
                            None,
                        ),
                        Timestamp::from(t("09:00")),
                    )
                    .unwrap();
                    let set = SetPin {
                        key: BlockId::try_from("p").unwrap(),
                        title: "Check".into(),
                        workstream: None,
                        wide: false,
                        until: None,
                        blocks: vec![Block::Input {
                            id: BlockId::try_from("note").unwrap(),
                            placeholder: "Note".into(),
                            button: "Send".into(),
                        }],
                    };
                    let out = s.set_pin(&sid, &set, t("09:01")).unwrap();
                    s.press_pin(
                        &PressPin {
                            pin: out.pin,
                            version: 1,
                            block: BlockId::try_from("note").unwrap(),
                            press: Press::Input {
                                text: "check pool".into(),
                            },
                        },
                        t("09:02"),
                    )
                    .unwrap();
                    let mut list = s.pending_presses(0, 10).unwrap();
                    assert_eq!(list.len(), 1);
                    let owed = list.remove(0);

                    // End the session (deletes `pin_presses`), then resume it before `tell` runs.
                    s.save_session(
                        &rec(
                            &sid,
                            SessionState::Stopped,
                            Some(Timestamp::from(t("09:03"))),
                        ),
                        Timestamp::from(t("09:03")),
                    )
                    .unwrap();
                    s.save_session(
                        &rec(
                            &sid,
                            SessionState::Queued {
                                why: Held::AtOnce,
                                since: Timestamp::from(t("09:04")),
                            },
                            None,
                        ),
                        Timestamp::from(t("09:04")),
                    )
                    .unwrap();
                    Ok(owed)
                })
                .await
                .unwrap()
        };

        let target = Stub {
            calls: AtomicUsize::new(0),
            result: || Ok(()),
        };
        assert_eq!(tell(&target, &store, &owed).await, Told::Dropped);
        assert_eq!(
            target.calls.load(Ordering::SeqCst),
            0,
            "cleared press must not reach the host"
        );
        drop(store);
        store_thread.join();
    }

    /// If the session ends in the narrow race after the store read, `HostError::Ended` also
    /// drops the press cleanly.
    #[tokio::test]
    async fn tell_drops_on_host_ended_race() {
        let (store_thread, store) =
            StoreThread::spawn(Store::open_in_memory().unwrap(), 16).unwrap();
        let sid: SessionId = "ses_00000000000000000000000002".parse().unwrap();

        let owed = {
            let sid = sid.clone();
            store
                .call(move |s| {
                    s.save_session(
                        &rec(
                            &sid,
                            SessionState::Queued {
                                why: Held::AtOnce,
                                since: Timestamp::from(t("09:00")),
                            },
                            None,
                        ),
                        Timestamp::from(t("09:00")),
                    )
                    .unwrap();
                    let set = SetPin {
                        key: BlockId::try_from("p").unwrap(),
                        title: "Check".into(),
                        workstream: None,
                        wide: false,
                        until: None,
                        blocks: vec![Block::Input {
                            id: BlockId::try_from("note").unwrap(),
                            placeholder: "Note".into(),
                            button: "Send".into(),
                        }],
                    };
                    let out = s.set_pin(&sid, &set, t("09:01")).unwrap();
                    s.press_pin(
                        &PressPin {
                            pin: out.pin,
                            version: 1,
                            block: BlockId::try_from("note").unwrap(),
                            press: Press::Input {
                                text: "check pool".into(),
                            },
                        },
                        t("09:02"),
                    )
                    .unwrap();
                    Ok(s.pending_presses(0, 10).unwrap().remove(0))
                })
                .await
                .unwrap()
        };

        let target = Stub {
            calls: AtomicUsize::new(0),
            result: || Err(HostError::Ended),
        };
        assert_eq!(tell(&target, &store, &owed).await, Told::Dropped);
        assert_eq!(target.calls.load(Ordering::SeqCst), 1);
        drop(store);
        store_thread.join();
    }
}
