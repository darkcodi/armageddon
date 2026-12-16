//! macOS's menu bar: the app menu, Edit and Window. Linux has no menu bar; the same actions are
//! on their keys there (keys.rs).

use gpui::{Menu, MenuItem, OsAction};
use gpui_component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};

use crate::keys::{About, CloseWindow, Hide, HideOthers, Minimize, OpenSettings, Quit, ShowAll};

/// The menus, each item's keys taken from the keymap.
pub fn menus() -> Vec<Menu> {
    vec![
        Menu::new("Armageddon").items([
            MenuItem::action("About Armageddon", About),
            MenuItem::separator(),
            MenuItem::action("Settings…", OpenSettings),
            MenuItem::separator(),
            MenuItem::action("Hide Armageddon", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Armageddon", Quit),
        ]),
        // The text fields' own actions, under the system's: AppKit's panels take them too.
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", Undo, OsAction::Undo),
            MenuItem::os_action("Redo", Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", Cut, OsAction::Cut),
            MenuItem::os_action("Copy", Copy, OsAction::Copy),
            MenuItem::os_action("Paste", Paste, OsAction::Paste),
            MenuItem::os_action("Select All", SelectAll, OsAction::SelectAll),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Close Window", CloseWindow),
        ]),
    ]
}
