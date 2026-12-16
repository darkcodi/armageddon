//! The keyboard (DESIGN §Keyboard). ⌘ is Ctrl and ⌥ is Alt outside macOS, so `⌘⌥S` is
//! Ctrl+Alt+S on Linux.

use gpui::{App, KeyBinding, actions};

actions!(
    armageddon,
    [
        /// Show or hide the sidebar.
        ToggleSidebar,
        /// Open the Settings window.
        OpenSettings,
        /// Open the Settings window at Bridges.
        OpenBridges,
        GoInbox,
        GoAgents,
        GoPins,
        GoActivity,
        GoWorkstreams,
        /// The next row of a list of rows: the sidebar's, the Settings nav's.
        NextRow,
        PreviousRow,
        /// Choose the focused row.
        Choose,
        /// The Inbox's next and previous card (J and K, Down and Up), and the card itself
        /// (Enter).
        NextCard,
        PreviousCard,
        OpenCard,
        /// Close what is over the window: the narrow layout's sidebar.
        Dismiss,
        /// The next and previous control in the window's tab order.
        FocusNext,
        FocusPrevious,
        /// Save what is edited: a bridge's Settings.
        Save,
        /// Copy all a view shows: a bridge's log.
        CopyAll,
        /// A command bridge's log, from its page.
        ShowLog,
        /// Close the focused window. The main one, closed, quits on Linux when it's the last.
        CloseWindow,
        /// Quit the app.
        Quit,
        /// Minimise the focused window.
        Minimize,
        /// macOS: hide the app, hide the others, show them all again.
        Hide,
        HideOthers,
        ShowAll,
        /// macOS: the standard About panel.
        About,
    ]
);

/// The key context of the main window.
pub const SHELL: &str = "Shell";
/// The key context of a list of rows that Up and Down move through.
pub const ROWS: &str = "Rows";
/// The key context of the Inbox's list.
pub const INBOX_LIST: &str = "InboxList";
/// The key context of a bridge's log, whose lines ⌘⇧C copies.
pub const LOG: &str = "BridgeLog";

/// `⌘` on macOS and Ctrl elsewhere. (`KeyBinding::new` reads `secondary-` as a key, not this.)
#[cfg(target_os = "macos")]
macro_rules! secondary {
    ($keys:literal) => {
        concat!("cmd-", $keys)
    };
}
#[cfg(not(target_os = "macos"))]
macro_rules! secondary {
    ($keys:literal) => {
        concat!("ctrl-", $keys)
    };
}

pub fn bind(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new(secondary!("alt-s"), ToggleSidebar, Some(SHELL)),
        KeyBinding::new(secondary!(","), OpenSettings, None),
        KeyBinding::new("g i", GoInbox, Some(SHELL)),
        KeyBinding::new("g a", GoAgents, Some(SHELL)),
        KeyBinding::new("g p", GoPins, Some(SHELL)),
        KeyBinding::new("g v", GoActivity, Some(SHELL)),
        KeyBinding::new("g w", GoWorkstreams, Some(SHELL)),
        KeyBinding::new("down", NextRow, Some(ROWS)),
        KeyBinding::new("up", PreviousRow, Some(ROWS)),
        KeyBinding::new("enter", Choose, Some(ROWS)),
        KeyBinding::new("space", Choose, Some(ROWS)),
        KeyBinding::new("escape", Dismiss, Some(SHELL)),
        KeyBinding::new("j", NextCard, Some(INBOX_LIST)),
        KeyBinding::new("down", NextCard, Some(INBOX_LIST)),
        KeyBinding::new("k", PreviousCard, Some(INBOX_LIST)),
        KeyBinding::new("up", PreviousCard, Some(INBOX_LIST)),
        KeyBinding::new("enter", OpenCard, Some(INBOX_LIST)),
        // The Settings window's, wherever its focus is (settings_window::actions).
        KeyBinding::new(secondary!("s"), Save, None),
        KeyBinding::new(secondary!("shift-c"), CopyAll, Some(LOG)),
        KeyBinding::new(secondary!("l"), ShowLog, None),
        KeyBinding::new("tab", FocusNext, None),
        KeyBinding::new("shift-tab", FocusPrevious, None),
        // Global: neither GPUI's components nor its text fields bind these.
        KeyBinding::new(secondary!("w"), CloseWindow, None),
        KeyBinding::new(secondary!("q"), Quit, None),
    ]);
    // macOS's own, from its menus; the window manager has its own keys on Linux.
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
    ]);
}

/// Tab and Shift-Tab through `element`'s window, in its tab order. Each window's root takes
/// this: nothing else binds Tab.
pub fn tab_order<E: gpui::InteractiveElement>(element: E) -> E {
    element
        .on_action(|_: &FocusNext, window, cx| window.focus_next(cx))
        .on_action(|_: &FocusPrevious, window, cx| window.focus_prev(cx))
}
