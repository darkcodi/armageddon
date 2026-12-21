//! Settings → General (frame `settings-general`): the app's version, and the data folder with
//! Show in Files (Show in Finder on macOS). The folder is the daemon's `status.data_dir`, so its
//! row is left out until status has been read.

use std::path::{Path, PathBuf};

use armageddon_proto::local_api::{Capability, status::GetStatus};
use gpui::{App, Context, FocusHandle, IntoElement, Render, Task, Window, prelude::*, px};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use super::bridge_pages::{group, group_row};
use crate::agents::words::visible;
use crate::api::store::Store;
use crate::ui::{self, ButtonHeight, ButtonKind, ButtonState, StyledExt as _, text};

/// This app's version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Show's words on this system.
pub const SHOW: &str = if cfg!(target_os = "macos") {
    "Show in Finder"
} else {
    "Show in Files"
};

pub(super) struct Page {
    /// The data folder, once status has been read.
    data: Option<PathBuf>,
    reading: bool,
    online: bool,
    show: FocusHandle,
    _read: Option<Task<()>>,
    /// What Show revealed, in place of the system's file manager.
    #[cfg(test)]
    pub(super) revealed: Vec<PathBuf>,
}

impl Page {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            data: None,
            reading: false,
            online: false,
            show: cx.focus_handle().tab_stop(true),
            _read: None,
            #[cfg(test)]
            revealed: Vec::new(),
        };
        if let Some(store) = Store::global(cx) {
            cx.observe_in(&store, window, |this, store, _, cx| {
                let online = store.read(cx).can(Capability::Read);
                if online && !this.online {
                    this.load(cx);
                }
                this.online = online;
            })
            .detach();
            this.online = store.read(cx).can(Capability::Read);
            this.load(cx);
        }
        this
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Store::global(cx) else {
            return;
        };
        if self.reading || self.data.is_some() || !store.read(cx).can(Capability::Read) {
            return;
        }
        self.reading = true;
        let answer = store.update(cx, |s, _| s.call(&GetStatus::default()));
        self._read = Some(cx.spawn(async move |this, cx| {
            let answer = answer.await;
            this.update(cx, |this, cx| {
                this.reading = false;
                if let Ok(status) = answer {
                    this.data = Some(PathBuf::from(status.data_dir));
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn reveal(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.data.clone() else {
            return;
        };
        #[cfg(test)]
        {
            let _ = &cx;
            self.revealed.push(path);
        }
        #[cfg(not(test))]
        cx.reveal_path(&path);
    }
}

/// `path` as shown: the home folder as `~`, and anything unprintable escaped.
pub fn shown(path: &Path, home: Option<&Path>) -> String {
    let path = match home.and_then(|home| path.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => PathBuf::from("~"),
        Some(rest) => Path::new("~").join(rest),
        None => path.to_owned(),
    };
    visible(&path.to_string_lossy())
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute() && h.parent().is_some())
}

fn label(words: &'static str, cx: &App) -> gpui::Div {
    text(13., 400, cx.theme().muted_foreground, words)
        .w(px(140.))
        .flex_none()
        .min_w_0()
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let fg = cx.theme().foreground;
        let version = group_row(true, cx)
            .debug_selector(|| "general-version".into())
            .child(label("Version", cx))
            .child(
                h_flex()
                    .gap(px(8.))
                    .items_center()
                    .child(
                        gpui::div()
                            .debug_selector(|| "general-app-mark".into())
                            .child(ui::app_mark(20., cx)),
                    )
                    .child(text(13., 400, fg, format!("Armageddon {VERSION}"))),
            );
        let data = self.data.as_deref().map(|path| {
            let show = ui::button(
                "general-show",
                SHOW,
                ButtonKind::Secondary,
                ButtonHeight::Regular,
                ButtonState::Ready,
                cx,
            )
            .track_focus(&self.show)
            .on_click(cx.listener(|this, _, _, cx| this.reveal(cx)));
            group_row(false, cx)
                .debug_selector(|| "general-data".into())
                .child(label("Data folder", cx).flex_none())
                .child(
                    text(13., 400, fg, shown(path, home().as_deref()))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .mono(),
                )
                .child(
                    gpui::div()
                        .debug_selector(|| "general-show".into())
                        .child(show),
                )
        });
        v_flex()
            .w_full()
            .max_w(px(760.))
            .mx_auto()
            .px(px(32.))
            .pt(px(12.))
            .pb(px(56.))
            .debug_selector(|| "general-page".into())
            .child(group(cx).child(version).children(data))
    }
}

#[cfg(test)]
mod tests;
