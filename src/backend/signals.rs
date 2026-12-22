//! Ctrl+C, a closed terminal, `kill` and logging out end the app like closing its window does.
//! That can't wait for a frame, because a hidden window may not get any on Wayland.
use super::*;
use std::{future::poll_fn, task::Poll};
use tokio::{
    signal::unix::{Signal, SignalKind, signal},
    sync::oneshot::Receiver,
};

/// `ended` closes when the coordinator is done. If that takes longer than `limit`, the app ends
/// anyway: agents stop within seconds, but a credential store can wait for a password forever.
pub(super) fn watch(closing: Arc<AtomicBool>, ended: Receiver<()>, limit: Duration) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    let context = rt.enter();
    let mut signals: Vec<_> = [libc::SIGHUP, libc::SIGINT, libc::SIGTERM]
        .into_iter()
        .filter(|n| !ignored(*n))
        .filter_map(|n| Some((n, signal(SignalKind::from_raw(n)).ok()?)))
        .collect();
    drop(context);
    thread::spawn(move || {
        let number = rt.block_on(async {
            let number = next(&mut signals).await;
            closing.store(true, Ordering::Release);
            // A closing terminal sends several, and so can logging out. Only Ctrl+C is a person
            // who doesn't want to wait.
            let again = async { while next(&mut signals).await != libc::SIGINT {} };
            tokio::select! {
                _ = ended => {}
                () = again => {}
                () = tokio::time::sleep(limit) => {}
            }
            number
        });
        #[expect(clippy::exit, reason = "The window can't be relied on to end the app")]
        std::process::exit(128 + number);
    });
}

async fn next(signals: &mut [(i32, Signal)]) -> i32 {
    poll_fn(|cx| {
        signals
            .iter_mut()
            .find_map(|(n, s)| s.poll_recv(cx).is_ready().then_some(*n))
            .map_or(Poll::Pending, Poll::Ready)
    })
    .await
}

/// Whether the app was started to go on after this signal, as `nohup` does it.
#[cfg(target_os = "linux")]
fn ignored(number: i32) -> bool {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find_map(|l| l.strip_prefix("SigIgn:"))
        .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok())
        .is_some_and(|mask| mask >> (number - 1) & 1 == 1)
}
/// macOS doesn't tell. But `nohup` takes the output away from the terminal.
#[cfg(target_os = "macos")]
fn ignored(number: i32) -> bool {
    use std::io::{IsTerminal, stderr, stdout};
    number == libc::SIGHUP && !stdout().is_terminal() && !stderr().is_terminal()
}
