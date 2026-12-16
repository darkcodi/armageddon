//! Reduced motion, as the desktop says it (armageddon_desktop::reduce_motion: the settings
//! portal on Linux, NSWorkspace on macOS), followed while the app runs. GPUI's animations, and
//! ours, look at `cx.reduce_motion()`.

use gpui::App;

/// Follows the desktop's setting: now, and each change, which every window draws at once. In a
/// debug build `ARMAGEDDON_DEV_REDUCE_MOTION=1` holds motion still instead, for pictures that
/// match the frames.
pub fn follow(cx: &mut App) {
    if pinned() {
        cx.set_reduce_motion(true);
        return;
    }
    let (tx, rx) = flume::unbounded::<bool>();
    let send = move |reduce| {
        let _ = tx.send(reduce);
    };
    #[cfg(target_os = "linux")]
    cx.background_executor()
        .spawn(armageddon_desktop::reduce_motion::follow(send))
        .detach();
    #[cfg(target_os = "macos")]
    cx.set_global(Following(armageddon_desktop::reduce_motion::follow(send)));
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    drop(send);
    apply_from(rx, cx);
}

/// macOS: the observer that follows the setting, for the app's life.
#[cfg(target_os = "macos")]
struct Following(#[allow(dead_code)] armageddon_desktop::reduce_motion::Observer);

#[cfg(target_os = "macos")]
impl gpui::Global for Following {}

/// Each value `values` gives reaches the app, until it closes.
fn apply_from(values: flume::Receiver<bool>, cx: &mut App) {
    cx.spawn(async move |cx| {
        while let Ok(reduce) = values.recv_async().await {
            cx.update(|cx| apply(reduce, cx));
        }
    })
    .detach();
}

/// The app reduces motion or doesn't, and its windows draw again if that changed.
fn apply(reduce: bool, cx: &mut App) {
    if cx.reduce_motion() != reduce {
        cx.set_reduce_motion(reduce);
        cx.refresh_windows();
    }
}

/// Debug builds only: `ARMAGEDDON_DEV_REDUCE_MOTION=1`.
fn pinned() -> bool {
    cfg!(debug_assertions) && std::env::var("ARMAGEDDON_DEV_REDUCE_MOTION").as_deref() == Ok("1")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the desktop says reaches the app, a change as well as the first value.
    #[gpui::test]
    fn the_desktops_setting_reaches_the_app_as_it_changes(cx: &mut gpui::TestAppContext) {
        let (tx, rx) = flume::unbounded();
        cx.update(|cx| apply_from(rx, cx));
        assert!(!cx.update(|cx| cx.reduce_motion()));
        for reduce in [true, true, false, true] {
            tx.send(reduce).unwrap();
            cx.run_until_parked();
            assert_eq!(cx.update(|cx| cx.reduce_motion()), reduce);
        }
    }
}
