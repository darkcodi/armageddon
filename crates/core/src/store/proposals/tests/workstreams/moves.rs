//! `workstreams.move`: only a card still as the person saw it moves.

use super::*;
use armageddon_proto::local_api::workstreams::{MoveWorkstream, WorkstreamHead};

/// 08:00 and a fraction no coarser clock would keep.
fn odd() -> jiff::Timestamp {
    t("08:00")
        .checked_add(jiff::SignedDuration::from_nanos(123_456_789))
        .unwrap()
}

fn head(store: &Store, id: &WorkstreamId) -> WorkstreamHead {
    page(store, id).head
}

/// The move the Board sends for `seen` dragged to `to`.
fn drag(seen: &WorkstreamHead, to: WorkstreamState) -> MoveWorkstream {
    MoveWorkstream {
        id: seen.id.clone(),
        from: seen.state,
        to,
        updated_at: seen.updated_at,
    }
}

/// A refusal with `code` that left the workstream as it was.
#[track_caller]
fn unmoved(store: &mut Store, mv: &MoveWorkstream, code: ApiErrorCode) {
    let before = head(store, &mv.id);
    assert_eq!(refused(store.move_workstream(mv, t("09:00"))).code, code);
    assert_eq!(head(store, &mv.id), before);
}

#[test]
fn a_card_as_read_over_the_wire_moves_and_keeps_its_newer_time() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &[], odd());
    let seen = head(&store, &ws);
    assert_eq!(seen.updated_at, Timestamp::from(odd()));
    // The app reads the head as JSON and sends its time back as it got it.
    let json = serde_json::to_value(&seen).unwrap();
    let read: WorkstreamHead = serde_json::from_value(json).unwrap();
    let wire = serde_json::to_value(drag(&read, WorkstreamState::Doing)).unwrap();
    let mv: MoveWorkstream = serde_json::from_value(wire).unwrap();
    let moved = store.move_workstream(&mv, t("09:00")).unwrap();
    assert_eq!(moved.state, WorkstreamState::Doing);
    assert_eq!(moved.updated_at, ts("09:00"));
    assert_eq!(head(&store, &ws), moved);
    // A clock behind the card's time never takes it back.
    let back = store
        .move_workstream(&drag(&moved, WorkstreamState::Waiting), t("07:00"))
        .unwrap();
    assert_eq!(back.state, WorkstreamState::Waiting);
    assert_eq!(back.updated_at, ts("09:00"));
}

#[test]
fn a_card_from_another_column_is_a_conflict() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &[], odd());
    let mut mv = drag(&head(&store, &ws), WorkstreamState::Waiting);
    mv.from = WorkstreamState::Doing;
    unmoved(&mut store, &mv, ApiErrorCode::Conflict);
}

#[test]
fn a_card_changed_since_it_was_read_is_a_conflict() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &[], odd());
    let seen = head(&store, &ws);
    // Moved back to where it was a nanosecond later: the same column, a newer time.
    let later = odd()
        .checked_add(jiff::SignedDuration::from_nanos(1))
        .unwrap();
    store
        .set_workstream_state(
            &SetWorkstreamState {
                id: ws.clone(),
                state: WorkstreamState::Next,
            },
            later,
        )
        .unwrap();
    assert_eq!(head(&store, &ws).state, seen.state);
    unmoved(
        &mut store,
        &drag(&seen, WorkstreamState::Doing),
        ApiErrorCode::Conflict,
    );
}

#[test]
fn a_card_with_a_proposal_waiting_on_you_is_a_conflict() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &[], odd());
    reply_in(&mut store, &ws, "waiting");
    let seen = head(&store, &ws);
    assert_eq!(seen.needs_you, 1);
    unmoved(
        &mut store,
        &drag(&seen, WorkstreamState::Doing),
        ApiErrorCode::Conflict,
    );
}

#[test]
fn an_unknown_card_or_a_closed_column_is_refused() {
    let mut store = world();
    let ws = new_ws(&mut store, "PAY-42", &[], odd());
    let seen = head(&store, &ws);
    let mut mv = drag(&seen, WorkstreamState::Doing);
    mv.id = WorkstreamId::try_from("ws_01JFW0000000000000000PAY99").unwrap();
    assert_eq!(
        refused(store.move_workstream(&mv, t("09:00"))).code,
        ApiErrorCode::NotFound
    );
    for to in [
        WorkstreamState::Next,
        WorkstreamState::Done,
        WorkstreamState::Archived,
    ] {
        unmoved(&mut store, &drag(&seen, to), ApiErrorCode::InvalidParams);
    }
}
