//! Before every Post: the deadline, the window, and what the store already knows. Then the Post,
//! recorded before it goes.

use armageddon_proto::Timestamp;
use rusqlite::Connection;

use super::{
    Action, ActionState, Calling, MAX_CALLS, WakeFor, Why, check, log_call, logged_calls,
    never_began, posts, unknown_daemon, wait_deadline,
};
use crate::effects::{Effect, Executed};
use crate::store::StoreError;

/// Posts `a` again, or says why not:
/// - once the bridge has acknowledged the key, never: the Get after the deadline settles it;
/// - at or after the deadline, nothing begins: it never did (`expired`), or a Post that may have
///   reached the bridge is settled by the Get 15 minutes after the deadline;
/// - with the window spent (five Posts that may have reached the bridge, 10 minutes since the
///   first, or [`MAX_CALLS`]), `unknown` if the bridge never answered at all, else the Get after
///   the deadline; with no Post that connected, it waits for its deadline and expires;
/// - with a precondition broken by what the store knows, `not_sent` if no Post may have
///   reached the bridge; otherwise a Post may still arrive, so the Get after the deadline
///   settles it, with the finding kept.
pub(super) fn send(
    conn: &Connection,
    a: &mut Action,
    why: Why,
    now: Timestamp,
    out: &mut Executed,
) -> Result<(), StoreError> {
    if !a.state.open() || a.calling.is_some() {
        return Ok(());
    }
    if a.acked_at.is_some() {
        // The bridge holds it: never sent again; the Get after the deadline settles it.
        wait_deadline(a);
        return Ok(());
    }
    let sent = posts(conn, &a.key)?;
    if now >= a.approval.deadline {
        if sent.reached == 0 {
            never_began(a, now);
        } else {
            wait_deadline(a);
        }
        return Ok(());
    }
    if !sent.window_open(now) || logged_calls(conn, &a.key)? >= MAX_CALLS {
        if sent.reached == 0 {
            // Never connected, and no more tries: it expires at its deadline.
            a.wake = Some((a.approval.deadline, WakeFor::Send));
        } else if a.heard_at.is_some() {
            wait_deadline(a);
        } else {
            unknown_daemon(a, now);
        }
        return Ok(());
    }
    if !super::callable(conn, a)? {
        // The call in flight at removal may only now have reported it never connected.
        super::answers::not_delivered(a, now);
        return Ok(());
    }
    if let Some(finding) = check::before_sending(conn, a, now)? {
        a.finding = Some(finding);
        if sent.reached == 0 {
            never_began(a, now);
        } else {
            wait_deadline(a);
        }
        return Ok(());
    }
    a.call += 1;
    a.calling = Some(Calling::Post);
    a.wake = None;
    a.state = ActionState::Sent;
    log_call(conn, a, "post", why, now)?;
    super::super::workstreams::review::posting(conn, &a.key, a.call, now)?;
    let body: Vec<u8> = conn
        .prepare_cached("SELECT body FROM actions WHERE idempotency_key = ?1")?
        .query_row([a.key.as_str()], |row| row.get(0))?;
    out.effects.push(Effect::Post {
        bridge: a.bridge.clone(),
        key: a.key.clone(),
        body,
        call: a.call,
    });
    Ok(())
}
