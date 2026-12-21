//! First run belongs to the main window. A closed window leaves no listener
//! that can complete setup, and neither fixtures nor Settings create one.
#[cfg(test)]
mod tests;
mod view;

use std::time::Duration;

use armageddon_proto::local_api::{
    Bridge, Capability,
    attention::FinishFirstRun,
    autonomy::{Autonomy, GetAutonomy},
    bridges::ListBridges,
    status::{GetStatus, Status},
};
use gpui::{App, AppContext as _, Context, Entity, FocusHandle, Global, Task, WeakEntity};

use crate::api::store::{Pill, Store};
use crate::settings_window::autonomy::{same_setup_bridges, setup_rows};

#[derive(Default)]
struct Gate {
    released: bool,
    current: Option<WeakEntity<Setup>>,
}

impl Global for Gate {}

/// Opt in on a normal launch. A Settings-only launch waits for a main window.
pub(crate) fn install(cx: &mut App) {
    cx.set_global(Gate::default());
}

/// Main-window routes (including the palette and pending briefings) must
/// wait until this becomes false. Never consume their state on deferral.
pub(crate) fn active(cx: &App) -> bool {
    cx.try_global::<Gate>()
        .is_some_and(|g| !g.released && g.current.as_ref().and_then(WeakEntity::upgrade).is_some())
}

pub(crate) fn open(cx: &mut App) -> Option<Entity<Setup>> {
    let gate = cx.try_global::<Gate>()?;
    if gate.released {
        return None;
    }
    if let Some(view) = gate.current.as_ref().and_then(WeakEntity::upgrade) {
        return Some(view);
    }
    let store = Store::global(cx)?;
    let setup = cx.new(|cx| Setup::new(store, cx));
    cx.global_mut::<Gate>().current = Some(setup.downgrade());
    (!setup.read(cx).done()).then_some(setup)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Checking,
    Offline,
    Welcome,
    Bridges,
    Review,
    Ready,
    Problem,
    Done,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Read {
    Status,
    Rules,
    Check,
    Finish,
}

struct Review {
    rules: Autonomy,
    bridges: Vec<Bridge>,
    rows: Vec<(String, String, String)>,
}

pub(crate) struct Setup {
    store: Entity<Store>,
    step: Step,
    returning: bool,
    connection: Option<u64>,
    epoch: u64,
    task: Option<Task<()>>,
    timer: Option<Task<()>>,
    review: Option<Review>,
    message: Option<&'static str>,
    pub(crate) primary: FocusHandle,
    secondary: FocusHandle,
    scroll: gpui::ScrollHandle,
}

const CHANGED: &str = "Your bridges or rules changed. Review the current settings.";
const FAILED: &str = "Couldn’t check setup. Try again or open Armageddon without finishing.";
const UNCERTAIN: &str = "Couldn’t confirm setup. Check again before finishing.";

impl Setup {
    fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |s, _, cx| s.sync(cx)).detach();
        let mut setup = Self {
            store,
            step: Step::Checking,
            returning: false,
            connection: None,
            epoch: 0,
            task: None,
            timer: None,
            review: None,
            message: None,
            primary: cx.focus_handle().tab_stop(true),
            scroll: gpui::ScrollHandle::new(),
            secondary: cx.focus_handle().tab_stop(true),
        };
        setup.sync(cx);
        if setup.step == Step::Checking && setup.timer.is_none() {
            setup.deadline(FAILED, cx);
        }
        setup
    }

    pub(crate) fn done(&self) -> bool {
        self.step == Step::Done
    }

    fn show(&mut self, step: Step, cx: &mut Context<Self>) {
        self.scroll = gpui::ScrollHandle::new();
        self.step = step;
        self.epoch += 1;
        self.task = None;
        self.timer = None;
        self.message = None;
        if !matches!(step, Step::Review | Step::Ready) {
            self.review = None;
        }
        if step == Step::Done {
            cx.global_mut::<Gate>().released = true;
        }
        cx.notify();
    }

    fn problem(&mut self, message: &'static str, cx: &mut Context<Self>) {
        self.show(Step::Problem, cx);
        self.message = Some(message);
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        if self.done() {
            return;
        }
        let store = self.store.read(cx);
        let live = store.client().connection();
        if store.client().updated().is_some() {
            // The shell already offers Restart for incompatible versions.
            self.show(Step::Done, cx);
        } else if live != self.connection {
            self.connection = live;
            self.returning = false;
            self.show(Step::Checking, cx);
            if live.is_some() {
                self.read(Read::Status, cx);
            } else {
                self.show(Step::Offline, cx);
            }
        } else if live.is_none()
            && matches!(store.pill(), Some(Pill::Offline { .. }))
            && self.step != Step::Offline
        {
            self.show(Step::Offline, cx);
        } else if let Some(review) = &self.review
            && (!store.has_bridges_snapshot()
                || !same_setup_bridges(&review.bridges, store.bridges()))
        {
            self.problem(CHANGED, cx);
        } else {
            cx.notify();
        }
    }

    fn current(&self, epoch: u64, cx: &App) -> bool {
        self.epoch == epoch
            && !self.done()
            && self.connection.is_some()
            && self.store.read(cx).client().connection() == self.connection
    }

    fn deadline(&mut self, message: &'static str, cx: &mut Context<Self>) {
        let epoch = self.epoch;
        // Bound the entire sequence, before an individual RPC can time out.
        let timeout = cx.background_executor().timer(Duration::from_secs(8));
        self.timer = Some(cx.spawn(async move |this, cx| {
            timeout.await;
            let _ = this.update(cx, |s, cx| {
                if s.epoch == epoch {
                    s.problem(message, cx);
                }
            });
        }));
    }

    fn status(&mut self, status: Status, cx: &mut Context<Self>) {
        if status.first_run_done_at.is_some() {
            self.show(Step::Done, cx);
        } else if !self.store.read(cx).can(Capability::Decide) {
            self.problem(
                "This connection can’t finish setup. You can still open Armageddon.",
                cx,
            );
        } else {
            self.returning = status.events != 0
                || status.bridges.total != 0
                || status.scopes.archived != 0
                || !self.store.read(cx).bridges().is_empty()
                    && self.store.read(cx).has_bridges_snapshot();
            self.show(
                if self.returning {
                    Step::Bridges
                } else {
                    Step::Welcome
                },
                cx,
            );
        }
    }

    /// Review is a bracketed read, like Settings. A click authorizes only a
    /// completion marker, never a policy change. Re-read before sending it.
    fn read(&mut self, op: Read, cx: &mut Context<Self>) {
        if self.task.is_some() || !self.current(self.epoch, cx) {
            return;
        }
        self.epoch += 1;
        let epoch = self.epoch;
        let error = if op == Read::Finish {
            UNCERTAIN
        } else {
            FAILED
        };
        self.deadline(error, cx);
        let store = self.store.clone();
        self.task = Some(cx.spawn(async move |this, cx| {
            // Check the window, generation and connection before *every* request,
            // including a read started by an earlier reply.
            macro_rules! request {
                ($call:expr) => {{
                    let future = this
                        .update(cx, |s, cx| {
                            s.current(epoch, cx)
                                .then(|| store.update(cx, |store, _| store.call(&$call)))
                        })
                        .ok()
                        .flatten()
                        .ok_or(error)?;
                    future.await.map_err(|_| error)?
                }};
            }
            let result = async {
                let status = request!(GetStatus {});
                if status.first_run_done_at.is_some() || op == Read::Status {
                    return Ok(Reply::Status(status));
                }
                let rules = request!(GetAutonomy {});
                if rules.revision.is_none() {
                    return Err("Update Armageddon to check the current automation settings.");
                }
                let bridges = request!(ListBridges {}).bridges;
                if rules != request!(GetAutonomy {}) {
                    return Err(CHANGED);
                }
                if op == Read::Rules {
                    let rows = setup_rows(&rules, &bridges);
                    return Ok(Reply::Review(Review {
                        rules,
                        bridges,
                        rows,
                    }));
                }
                let request = this
                    .update(cx, |s, cx| {
                        let live = store.read(cx);
                        (s.current(epoch, cx)
                            && live.can(Capability::Decide)
                            && live.has_bridges_snapshot()
                            && same_setup_bridges(&bridges, live.bridges())
                            && s.review.as_ref().is_some_and(|old| {
                                old.rules == rules && same_setup_bridges(&old.bridges, &bridges)
                            }))
                        .then(|| {
                            (op == Read::Finish).then(|| {
                                store.update(cx, |store, _| store.call(&FinishFirstRun {}))
                            })
                        })
                    })
                    .ok()
                    .flatten()
                    .ok_or(CHANGED)?;
                let Some(write) = request else {
                    return Ok(Reply::Ready);
                };
                // A lost acknowledgement cannot justify another write.
                // On disconnect the next hello starts with status too.
                let _ = write.await;
                let after = request!(GetStatus {});
                if after.first_run_done_at.is_none() {
                    return Err(UNCERTAIN);
                }
                Ok(Reply::Status(after))
            }
            .await;
            let _ = this.update(cx, |s, cx| {
                if !s.current(epoch, cx) {
                    return;
                }
                match result {
                    Ok(Reply::Status(status)) => s.status(status, cx),
                    Ok(Reply::Ready) => s.show(Step::Ready, cx),
                    Ok(Reply::Review(review)) => {
                        let store = store.read(cx);
                        if !store.has_bridges_snapshot()
                            || !same_setup_bridges(&review.bridges, store.bridges())
                        {
                            s.problem(CHANGED, cx);
                        } else {
                            s.show(Step::Review, cx);
                            s.review = Some(review);
                        }
                    }
                    Err(message) => s.problem(message, cx),
                }
            });
        }));
        cx.notify();
    }
}

enum Reply {
    Status(Status),
    Review(Review),
    Ready,
}

pub(crate) fn can_add(connection: u64, cx: &App) -> bool {
    let Some(view) = cx
        .try_global::<Gate>()
        .and_then(|g| g.current.as_ref()?.upgrade())
    else {
        return false;
    };
    let setup = view.read(cx);
    setup.step == Step::Bridges
        && setup.task.is_none()
        && setup.connection == Some(connection)
        && setup.current(setup.epoch, cx)
        && setup.store.read(cx).has_bridges_snapshot()
        && setup.store.read(cx).can(Capability::Decide)
}
