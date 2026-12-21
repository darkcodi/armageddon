//! One subscriber across both windows. The foreground choice is made once,
//! at receipt. There is no backlog to drain on focus or reconnect.
mod route;
#[cfg(test)]
mod tests;
mod toast;
mod words;

use armageddon_desktop::notifications::Banners;
use armageddon_proto::local_api::{
    Show,
    proposals::{ListProposals, ProposalFilter, ProposalPage},
};
use gpui::{App, AppContext as _, Context, Entity, FocusHandle, Global, Task, Window, WindowId};
use gpui_component::WindowExt as _;
use std::time::Duration;

use crate::api::{
    dev,
    store::{Notification, Store},
};
pub(crate) use route::Destination;
use route::Target;
pub(crate) use toast::overlay;

const LIFETIME: Duration = Duration::from_secs(6);

trait Output {
    fn foreground(&self, w: &Window) -> bool {
        w.is_window_active()
    }
    fn bell(&self, _: &mut Window) {}
    fn banner(&self, _: &str, _: &str, _: bool) {}
}

struct System(Option<Banners>);
impl Output for System {
    fn bell(&self, w: &mut Window) {
        w.play_system_bell();
    }
    fn banner(&self, title: &str, body: &str, sound: bool) {
        if let Some(banners) = &self.0 {
            let _ = if sound {
                banners.try_show_with_sound(title, body)
            } else {
                banners.try_show(title, body)
            };
        }
    }
}

struct Silent;
impl Output for Silent {}

pub(crate) fn install(cx: &mut App) {
    if cfg!(test)
        || [dev::SOCKET, dev::CACHE, dev::DAEMON]
            .iter()
            .any(|k| dev::var(k).is_some())
    {
        install_preview(cx);
    } else {
        attach(Box::new(System(Banners::new().ok())), cx);
    }
}

/// For private fixture windows. No native notifications or sounds.
pub fn install_preview(cx: &mut App) {
    attach(Box::new(Silent), cx);
}

struct Owner(Entity<Center>);
impl Global for Owner {}

fn attach(output: Box<dyn Output>, cx: &mut App) {
    let Some(store) = Store::global(cx) else {
        return;
    };
    if cx.has_global::<Owner>() {
        return;
    }
    let center = cx.new(|cx| {
        cx.subscribe(&store, Center::receive).detach();
        cx.observe(&store, |this: &mut Center, s, cx| {
            if this
                .current
                .as_ref()
                .is_some_and(|t| Some(t.key.connection) != s.read(cx).client().connection())
            {
                this.clear(cx);
            }
        })
        .detach();
        Center {
            output,
            current: None,
            #[cfg(test)]
            views: 0,
        }
    });
    let weak = center.downgrade();
    cx.on_window_closed(move |cx, id| {
        let _ = weak.update(cx, |this, cx| {
            if this.current.as_ref().is_some_and(|t| t.key.window == id) {
                this.clear(cx)
            }
        });
    })
    .detach();
    cx.set_global(Owner(center));
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    connection: u64,
    seq: u64,
    window: WindowId,
}

struct Toast {
    key: Key,
    line: String,
    success: bool,
    focus: FocusHandle,
    target: Option<Target>,
    unavailable: bool,
    page: Option<Task<()>>,
    _blur: Entity<gpui::Subscription>,
    _expiry: Task<()>,
}

struct Center {
    output: Box<dyn Output>,
    current: Option<Toast>,
    /// Each time View asked to view, so a test can see one press view once.
    #[cfg(test)]
    views: usize,
}

impl Center {
    fn clear(&mut self, cx: &mut App) {
        if self.current.take().is_some() {
            cx.refresh_windows()
        }
    }

    fn dismiss(&mut self, key: Key, cx: &mut App) {
        if self.current.as_ref().is_some_and(|t| t.key == key) {
            self.clear(cx)
        }
    }

    fn receive(&mut self, store: Entity<Store>, event: &Notification, cx: &mut Context<Self>) {
        if store.read(cx).client().connection() != Some(event.connection) {
            return;
        }
        let words = words::words(&event.notice, store.read(cx).bridges());
        let sound = event.notice.show() == Show::BannerAndSound;
        self.clear(cx);
        let center = cx.entity();
        let front = crate::app::notice_window(cx).and_then(|active| {
            active
                .update(cx, |_, w, cx| {
                    if !self.output.foreground(w) {
                        return None;
                    }
                    if sound {
                        self.output.bell(w)
                    }
                    let key = Key {
                        connection: event.connection,
                        seq: event.seq,
                        window: active.window_id(),
                    };
                    let owner = center.downgrade();
                    let blur = cx.new(|cx| {
                        cx.observe_window_activation(w, move |_, w, cx| {
                            let _ = owner.update(cx, |this, cx| {
                                if !this.output.foreground(w) {
                                    this.dismiss(key, cx)
                                }
                            });
                        })
                    });
                    let this = center.downgrade();
                    let expiry = cx.spawn(async move |cx| {
                        cx.background_executor().timer(LIFETIME).await;
                        let _ = this.update(cx, |this, cx| this.dismiss(key, cx));
                    });
                    w.refresh();
                    Some(Toast {
                        key,
                        line: words.line,
                        success: words.success,
                        focus: cx.focus_handle().tab_stop(true),
                        target: Target::capture(&event.notice, store.read(cx)),
                        unavailable: false,
                        page: None,
                        _blur: blur,
                        _expiry: expiry,
                    })
                })
                .ok()
                .flatten()
        });
        if front.is_none() && event.notice.show() != Show::InApp {
            self.output.banner(&words.title, &words.body, sound);
        }
        self.current = front;
    }

    fn can_view(&self, key: Key, cx: &mut App) -> bool {
        let Some(t) = self
            .current
            .as_ref()
            .filter(|t| t.key == key && !t.unavailable)
        else {
            return false;
        };
        crate::app::notice_window(cx)
            .filter(|h| h.window_id() == key.window)
            .and_then(|h| {
                h.update(cx, |_, w, cx| {
                    self.output.foreground(w) && !w.has_active_dialog(cx) && t.focus.is_focused(w)
                })
                .ok()
            })
            == Some(true)
    }

    fn view(&mut self, key: Key, cx: &mut Context<Self>) {
        #[cfg(test)]
        {
            self.views += 1;
        }
        if !self.can_view(key, cx) {
            return;
        }
        let Some(store) = Store::global(cx) else {
            return;
        };
        let Some(t) = &mut self.current else { return };
        if t.page.is_some() || store.read(cx).client().connection() != Some(key.connection) {
            return;
        }
        if t.target.as_ref().is_some_and(Target::decided) {
            let mark = store.read(cx).inbox().map(|i| i.mark());
            let request = ListProposals {
                filter: ProposalFilter::Decided,
                workstream_id: None,
                before: None,
                limit: None,
            };
            let answer = store.update(cx, |s, _| s.call(&request));
            t.page = Some(cx.spawn(async move |this, cx| {
                let page = answer.await.ok();
                let _ = this.update(cx, |this, cx| {
                    let same = mark.is_some() && store.read(cx).inbox().map(|i| i.mark()) == mark;
                    this.finish(key, &store, page.filter(|_| same), cx);
                    cx.notify();
                });
            }));
        } else {
            self.finish(key, &store, None, cx);
        }
    }

    fn finish(
        &mut self,
        key: Key,
        store: &Entity<Store>,
        page: Option<ProposalPage>,
        cx: &mut App,
    ) {
        if !self.can_view(key, cx) || store.read(cx).client().connection() != Some(key.connection) {
            self.dismiss(key, cx);
            return;
        }
        let Some(t) = &mut self.current else { return };
        if let Some(target) = t.target.take()
            && let Some(dest) = target.resolve(store.read(cx), page)
            && {
                let check_inbox = !matches!(dest, Destination::Bridge(_));
                let mark = store.read(cx).inbox().map(|i| i.mark());
                let store = store.clone();
                crate::app::notice_open(
                    dest,
                    move |cx| {
                        let s = store.read(cx);
                        s.client().connection() == Some(key.connection)
                            && target.current(s)
                            && (!check_inbox || s.inbox().map(|i| i.mark()) == mark)
                    },
                    cx,
                )
            }
        {
            self.clear(cx);
        } else {
            t.line = "No longer available".into();
            t.success = false;
            t.unavailable = true;
            cx.refresh_windows();
        }
    }
}
