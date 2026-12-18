//! Presses on agents' pins, told to their sessions (M9-pins-tool). Core keeps each press for
//! its owner until it is told (`pin_presses`). A press wakes this one task
//! ([`Changes::presses`]), which reads what is kept after the last press it read; at start it
//! reads all that is kept. Each press goes to its own session alone, oldest first, and is
//! deleted only once the session took it. The session takes each once, by seq
//! ([`PinTold`]), so a press told again after a restart changes nothing but its deletion.
//!
//! A busy session, a full turn or a store error is tried again with back-off, and holds up
//! only that session's later presses. A session that has ended takes none: its presses stay
//! kept and untold until the next start (M9-pins-rest decides what becomes of them).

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
enum Told {
    /// The session took it, and it is deleted.
    Taken,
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
                Told::Taken => {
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

/// Tells `o` to its session, naming the pin as the page shows it now.
async fn tell(host: &Host, store: &StoreHandle, o: &OwedPress) -> Told {
    let id = o.press.pin.clone();
    let pin = match store
        .call(move |s| Ok(s.pins()?.pins.into_iter().find(|p| p.id == id)))
        .await
    {
        Ok(pin) => pin,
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
    match host.pin_pressed(&o.session, told).await {
        Ok(()) => {}
        Err(HostError::Busy | HostError::Full | HostError::Store(_) | HostError::Gone) => {
            return Told::Again;
        }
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
