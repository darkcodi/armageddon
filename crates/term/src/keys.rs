//! The terminal's keys, and how the app's own give way to the program inside it.
//!
//! GPUI matches a keystroke against every binding along the focus path before any key
//! listener, so a binding the app has above the terminal would take the key from the program:
//! Tab (focus), Escape, a `g` held as the start of `g i`, Linux's Ctrl-W. [`init`] adds, in the
//! terminal's context, a `NoAction` binding with the same keystrokes for each binding the app
//! doesn't keep. A deeper context wins, and a later `NoAction` also drops the pending prefix of
//! a sequence, so the key goes to the terminal's listener and on to the program.

use std::collections::BTreeSet;
use std::rc::Rc;

use gpui::{Action as _, App, KeyBinding, KeyBindingContextPredicate, NoAction, actions};

actions!(
    terminal,
    [
        /// Copy the terminal's selection.
        Copy,
        /// Paste into the program (bracketed when it asks).
        Paste,
    ]
);

/// The key context of the terminal.
pub const KEY_CONTEXT: &str = "Terminal";

#[cfg(target_os = "macos")]
const COPY: &str = "cmd-c";
#[cfg(target_os = "macos")]
const PASTE: &str = "cmd-v";
/// Ctrl-C and Ctrl-V are the program's: copy and paste take Shift too, as in GNOME's
/// terminals.
#[cfg(not(target_os = "macos"))]
const COPY: &str = "ctrl-shift-c";
#[cfg(not(target_os = "macos"))]
const PASTE: &str = "ctrl-shift-v";

/// The `wins` that keeps every binding whose first keystroke holds ⌘ (Super on Linux), and gives
/// the program the rest: no modifier, Shift, Ctrl and Alt.
pub fn keeps_cmd(binding: &KeyBinding) -> bool {
    binding
        .keystrokes()
        .first()
        .is_some_and(|k| k.modifiers().platform)
}

/// Binds the terminal's own keys (copy and paste), and gives the program every key bound so far
/// that `wins` doesn't keep for the app ([`keeps_cmd`] keeps ⌘'s).
///
/// Only bindings already in the keymap are covered: one added after `init` takes its keys from
/// the program again. So the app calls it last, once its own bindings are in.
pub fn init(cx: &mut App, wins: impl Fn(&KeyBinding) -> bool) {
    let os = cx.platform_info().os;
    let given: BTreeSet<String> = cx
        .key_bindings()
        .borrow()
        .bindings()
        .filter(|b| !wins(b) && !ours(b))
        .map(|b| {
            b.keystrokes()
                .iter()
                .map(|k| k.unparse(os))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|keys| keys != COPY && keys != PASTE)
        .collect();
    let context = match KeyBindingContextPredicate::parse(KEY_CONTEXT) {
        Ok(p) => Rc::new(p),
        Err(e) => {
            tracing::error!(error = %e, "the terminal's key context doesn't parse");
            return;
        }
    };
    let mut bindings = Vec::with_capacity(given.len() + 2);
    for keys in given {
        match KeyBinding::load(
            &keys,
            NoAction.boxed_clone(),
            Some(context.clone()),
            false,
            None,
            cx,
        ) {
            Ok(b) => bindings.push(b),
            Err(e) => tracing::warn!(keys, error = %e, "a key stays the app's in the terminal"),
        }
    }
    // Last, so at the same depth they come before the `NoAction`s.
    bindings.push(KeyBinding::new(COPY, Copy, Some(KEY_CONTEXT)));
    bindings.push(KeyBinding::new(PASTE, Paste, Some(KEY_CONTEXT)));
    cx.bind_keys(bindings);
}

/// A binding `init` made: the terminal's own, or one that gives a key away.
fn ours(b: &KeyBinding) -> bool {
    let action = b.action().as_any();
    action.is::<NoAction>() || action.is::<Copy>() || action.is::<Paste>()
}

#[cfg(test)]
mod tests;
