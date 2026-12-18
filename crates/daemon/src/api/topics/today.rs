//! The built-in Today pin (M9-pins-today): the day's promises as a checklist, built inside the
//! briefings worker's refresh at the attention calendar's wakes and on workstream marks.

use armageddon_core::store::{BuiltinKind, BuiltinPin, CallError, Store, TodaysPromise};
use armageddon_proto::local_api::pins::{
    Block, BlockId, CheckItem, Checklist, MAX_LINE_CHARS, PinBy, PinKind,
};
use armageddon_proto::text::cleaned;
use jiff::civil::Date;
use jiff::tz::TimeZone;

use crate::changes::Changes;

/// The `pins` frame's Today pin draws five rows; the wire allows 30 (`MAX_ITEMS`).
const MAX_TODAY_ITEMS: usize = 5;

/// The checklist block's id, as the `pins` frame names it.
const CHECKLIST_ID: &str = "today";

/// The pin's title, as the `pins` frame names it.
const TITLE: &str = "Today";

/// What the worker remembers of Today across refreshes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct State {
    /// The local day of the last build. When the day changes, the old day's pin rests before
    /// the new day's is set.
    day: Option<Date>,
    /// The day on which `set_builtin_pin` returned `Ok(None)` (unpinned, or a full page with
    /// nothing resting): skipped for the rest of that day so we log once and don't retry.
    refused: Option<Date>,
}

/// What one refresh of Today produced.
pub(super) struct Outcome {
    pub(super) state: State,
    /// Whether any pin changes were queued into [`Changes`].
    pub(super) changed: bool,
}

/// Refreshes the Today pin for `now` in `zone`, queueing any pin changes into `changes` in the
/// same store job so they stay in commit order.
///
/// Errors are logged and leave `state` untouched so Today never takes down the briefings topic.
pub(super) fn refresh(
    store: &mut Store,
    changes: &Changes,
    now: jiff::Timestamp,
    zone: &TimeZone,
    state: State,
) -> Outcome {
    let mut changed = false;
    match try_refresh(store, changes, now, zone, state, &mut changed) {
        Ok(state) => Outcome { state, changed },
        Err(e) => {
            tracing::error!(error = %e, "couldn't refresh the Today pin");
            Outcome { state, changed }
        }
    }
}

fn try_refresh(
    store: &mut Store,
    changes: &Changes,
    now: jiff::Timestamp,
    zone: &TimeZone,
    mut state: State,
    changed: &mut bool,
) -> Result<State, CallError> {
    let local = now.to_zoned_datetime(zone.clone());
    let day = local.date();
    let since = local.start_of_day().map_or(now, |z| z.timestamp());
    let new_day = state.day.is_some_and(|prev| prev != day);

    if new_day {
        state.refused = None;
        if let Some(removed) = store.rest_builtin_pin(&BuiltinKind::Today, now)? {
            changes.pins([removed]);
            *changed = true;
        }
    } else if state.refused == Some(day) {
        state.day = Some(day);
        return Ok(state);
    }

    let promises = store.todays_promises(day, since)?;
    let Some(blocks) = build_blocks(&promises) else {
        state.day = Some(day);
        return Ok(state);
    };

    if !new_day {
        let shown = store
            .pins()?
            .pins
            .into_iter()
            .find(|p| p.kind == PinKind::Today && p.by == PinBy::You);
        if shown.is_some_and(|p| p.blocks == blocks) {
            state.day = Some(day);
            return Ok(state);
        }
    }

    let pin = BuiltinPin {
        kind: BuiltinKind::Today,
        title: TITLE.to_owned(),
        wide: false,
        blocks,
    };
    match store.set_builtin_pin(&pin, now)? {
        Some(pushed) => {
            if !pushed.is_empty() {
                changes.pins(pushed);
                *changed = true;
            }
            state.refused = None;
        }
        None => {
            tracing::warn!(
                %day,
                "Today pin wasn't set: unpinned or the Pins page is full with nothing resting"
            );
            state.refused = Some(day);
        }
    }
    state.day = Some(day);
    Ok(state)
}

fn build_blocks(promises: &[TodaysPromise]) -> Option<Vec<Block>> {
    let items: Vec<CheckItem> = promises
        .iter()
        .filter_map(|p| {
            let id = BlockId::try_from(p.commitment.id.as_str()).ok()?;
            let text = cleaned(&p.commitment.text, MAX_LINE_CHARS);
            if text.is_empty() {
                return None;
            }
            Some(CheckItem {
                id,
                text,
                done: p.kept,
                note: None,
            })
        })
        .take(MAX_TODAY_ITEMS)
        .collect();
    if items.is_empty() {
        return None;
    }
    let id = BlockId::try_from(CHECKLIST_ID).ok()?;
    Some(vec![Block::Checklist(Checklist { id, items })])
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use super::*;
    use armageddon_proto::Timestamp;
    use armageddon_proto::local_api::CommitmentId;
    use armageddon_proto::local_api::workstreams::Commitment;

    fn promise(n: u32, text: &str, kept: bool) -> TodaysPromise {
        TodaysPromise {
            commitment: Commitment {
                id: CommitmentId::try_from(format!("cmt_{n:026}").as_str()).unwrap(),
                to: None,
                text: text.to_owned(),
                due: Some("2026-12-15".parse().unwrap()),
                created_at: Timestamp::from(jiff::Timestamp::UNIX_EPOCH),
            },
            kept,
        }
    }

    #[test]
    fn long_or_multiline_promise_text_is_cleaned_to_the_checklist_bound() {
        let long = format!("Line one\nLine two {}", "a".repeat(250));
        let promises = vec![promise(1, "\u{200b}\n", false), promise(2, &long, true)];
        let blocks = build_blocks(&promises).unwrap();
        let [Block::Checklist(list)] = blocks.as_slice() else {
            panic!("expected one checklist block: {blocks:?}");
        };
        assert_eq!(list.items.len(), 1);
        assert_eq!(list.items[0].id.as_str(), format!("cmt_{:026}", 2));
        assert!(list.items[0].done);
        assert_eq!(list.items[0].text.chars().count(), MAX_LINE_CHARS);
        assert!(list.items[0].text.starts_with("Line one Line two "));
        assert!(list.items[0].text.ends_with('…'));
    }
}
