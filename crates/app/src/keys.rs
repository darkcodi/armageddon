//! The keyboard (DESIGN §Keyboard). ⌘ is Ctrl and ⌥ is Alt outside macOS, so `⌘⌥S` is
//! Ctrl+Alt+S on Linux.

use gpui::{App, KeyBinding, actions};

actions!(
    armageddon,
    [
        /// Show or hide the sidebar.
        ToggleSidebar,
        ShowFocus,
        ShowPalette,
        /// Show the Inbox card on its own.
        ToggleTriage,
        /// Move focus between the terminal and its controls without activating either.
        FocusLiveControls,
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
        /// The card's bindings (DESIGN §Keyboard): E, D, ⇧D, R, X, Space and C.
        EditCard,
        DeferTomorrow,
        DeferMenu,
        RejectCard,
        DismissCard,
        ToggleDetails,
        CancelCountdown,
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

/// N uses the raw key event so holding it can never reopen the dialog.
/// Use the same exclusions as a letter binding on the Shell.
pub(crate) fn new_workstream_allowed(w: &gpui::Window) -> bool {
    !w.context_stack().iter().any(|c| {
        c.contains("Input")
            || c.contains("LivePanel")
            || c.contains("Palette")
            || c.contains("FocusMenu")
    })
}
/// GPUI checks !Input along the whole focus path. Even the first g must go straight
/// to a focused field, without waiting for a possible second key.
const GO_KEYS: &str = "Shell && !Input && !FocusMenu";
/// The key context of a list of rows that Up and Down move through.
pub const ROWS: &str = "Rows";
/// The history list has navigation keys and no proposal actions.
pub const ACTIVITY: &str = "ActivityList";
/// The key context of the Inbox's list.
pub const INBOX_LIST: &str = "InboxList";
pub const INBOX_ASK: &str = "InboxAsk";
/// The key context of the Inbox's card; `editing` while its text is a field.
pub const INBOX_CARD: &str = "InboxCard";
/// Where a card's letter keys act: on the list, and on the card unless you are typing in it.
const CARD_KEYS: [&str; 2] = ["InboxList && !GroupHeading", "InboxCard && !editing"];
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
        KeyBinding::new(
            secondary!("k"),
            ShowPalette,
            Some("Shell && !Input && !LivePanel && !FocusMenu"),
        ),
        KeyBinding::new("up", PreviousRow, Some("Palette")),
        KeyBinding::new("down", NextRow, Some("Palette")),
        KeyBinding::new(
            secondary!("\\"),
            ToggleTriage,
            Some("Shell && !FocusMenu && !Palette"),
        ),
        KeyBinding::new(
            secondary!("shift-f"),
            ShowFocus,
            Some("Shell && !Input && !LivePanel"),
        ),
        KeyBinding::new(
            secondary!("alt-s"),
            ToggleSidebar,
            Some("Shell && !FocusMenu && !Palette"),
        ),
        KeyBinding::new(secondary!(","), OpenSettings, None),
        KeyBinding::new("g i", GoInbox, Some(GO_KEYS)),
        KeyBinding::new("g a", GoAgents, Some(GO_KEYS)),
        KeyBinding::new("g p", GoPins, Some(GO_KEYS)),
        KeyBinding::new("g v", GoActivity, Some(GO_KEYS)),
        KeyBinding::new("g w", GoWorkstreams, Some(GO_KEYS)),
        KeyBinding::new("down", NextRow, Some(ROWS)),
        KeyBinding::new("up", PreviousRow, Some(ROWS)),
        KeyBinding::new("enter", Choose, Some(ROWS)),
        KeyBinding::new("space", Choose, Some(ROWS)),
        KeyBinding::new("escape", Dismiss, Some(SHELL)),
        KeyBinding::new("j", NextCard, Some(ACTIVITY)),
        KeyBinding::new("down", NextCard, Some(ACTIVITY)),
        KeyBinding::new("k", PreviousCard, Some(ACTIVITY)),
        KeyBinding::new("up", PreviousCard, Some(ACTIVITY)),
        KeyBinding::new("enter", OpenCard, Some(ACTIVITY)),
        KeyBinding::new("enter", OpenCard, Some("InboxList && !GroupHeading")),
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
    for context in [
        INBOX_LIST,
        "GroupReview",
        "InboxCard && triage && !editing",
        "InboxAsk && !Input",
    ] {
        cx.bind_keys([
            KeyBinding::new("j", NextCard, Some(context)),
            KeyBinding::new("down", NextCard, Some(context)),
            KeyBinding::new("k", PreviousCard, Some(context)),
            KeyBinding::new("up", PreviousCard, Some(context)),
        ]);
    }
    for context in CARD_KEYS {
        cx.bind_keys([
            KeyBinding::new("e", EditCard, Some(context)),
            KeyBinding::new("d", DeferTomorrow, Some(context)),
            KeyBinding::new("shift-d", DeferMenu, Some(context)),
            KeyBinding::new("r", RejectCard, Some(context)),
            KeyBinding::new("x", DismissCard, Some(context)),
            KeyBinding::new("space", ToggleDetails, Some(context)),
            KeyBinding::new("c", CancelCountdown, Some(context)),
        ]);
    }
    // macOS's own, from its menus; the window manager has its own keys on Linux.
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        KeyBinding::new("cmd-m", Minimize, None),
        KeyBinding::new("cmd-h", Hide, None),
        KeyBinding::new("alt-cmd-h", HideOthers, None),
    ]);
    // The terminal owns Tab, Escape, Control and unmodified sequences. The
    // platform modifier (Super on Linux) stays with the app.
    cx.bind_keys([KeyBinding::new(
        "cmd-f6",
        FocusLiveControls,
        Some("LivePanel"),
    )]);
    armageddon_term::init(cx, armageddon_term::keeps_cmd);
}

/// Tab and Shift-Tab through `element`'s window, in its tab order. Each window's root takes
/// this: nothing else binds Tab.
pub fn tab_order<E: gpui::InteractiveElement>(element: E) -> E {
    element
        .on_action(|_: &FocusNext, window, cx| window.focus_next(cx))
        .on_action(|_: &FocusPrevious, window, cx| window.focus_prev(cx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        AppContext, Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement,
        Render, TestAppContext, Window, div,
    };
    use gpui_component::command::{Command, CommandState};

    #[gpui::test]
    fn n_is_text_in_the_palette_and_terminal(cx: &mut TestAppContext) {
        struct Fields(Vec<(&'static str, FocusHandle)>);
        impl Render for Fields {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div().key_context(SHELL).children(
                    self.0
                        .iter()
                        .map(|(name, f)| div().key_context(*name).track_focus(f)),
                )
            }
        }
        let (fields, cx) = cx.add_window_view(|_, cx| {
            Fields(
                ["Palette", "LivePanel", "Input", "FocusMenu", "InboxList"]
                    .into_iter()
                    .map(|name| (name, cx.focus_handle()))
                    .collect(),
            )
        });
        for (name, f) in fields.read_with(cx, |v, _| v.0.clone()) {
            cx.update(|w, cx| f.focus(w, cx));
            cx.run_until_parked();
            assert_eq!(
                cx.update(|w, _| new_workstream_allowed(w)),
                name == "InboxList",
                "{name}"
            );
        }
    }

    struct Search {
        focus: FocusHandle,
        query: Entity<CommandState>,
    }

    impl Render for Search {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .key_context(SHELL)
                .track_focus(&self.focus)
                .child(Command::new(&self.query))
        }
    }

    #[gpui::test]
    fn go_keys_type_in_the_command_field_even_after_a_pending_prefix(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::init(cx).unwrap();
            bind(cx);
        });
        let (search, cx) = cx.add_window_view(|window, cx| Search {
            focus: cx.focus_handle(),
            query: cx.new(|cx| CommandState::new(window, cx)),
        });
        cx.update(|w, cx| search.read(cx).focus.clone().focus(w, cx));
        cx.simulate_keystrokes("g");
        assert!(cx.update(|w, _| w.has_pending_keystrokes()));
        let query = search.read_with(cx, |s, _| s.query.clone());
        cx.update(|w, cx| query.update(cx, |q, cx| q.focus(w, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("a");
        assert_eq!(query.read_with(cx, |q, cx| q.query(cx)), "a");
        cx.simulate_keystrokes("g a g i g p g v g w g");
        assert_eq!(query.read_with(cx, |q, cx| q.query(cx)), "agagigpgvgwg");
        assert!(!cx.update(|w, _| w.has_pending_keystrokes()));
    }
}
