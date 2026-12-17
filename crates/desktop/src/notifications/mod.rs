//! Best-effort OS banners without actions. The app decides what to show and when.
//! Dropping the queue abandons pending work. An OS request already sent may still appear.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(test)]
mod tests;

const CAPACITY: usize = 8;
const LIFETIME: Duration = Duration::from_secs(2);
const APP_ID: &str = include_str!("../../../app/assets/app-id").trim_ascii();

/// Errors opening or enqueueing, never containing the notification text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Full,
    Unavailable,
}

struct Banner {
    title: String,
    body: String,
    sound: Sound,
    deadline: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sound {
    Silent,
    Default,
}

#[cfg(any(target_os = "macos", test))]
struct Settings {
    authorized: bool,
    sound_enabled: bool,
}

impl Banner {
    fn current(&self, closed: &AtomicBool) -> bool {
        !closed.load(Ordering::Acquire) && Instant::now() < self.deadline
    }

    // The queue can be dropped while the system looks up existing permission.
    #[cfg(any(target_os = "macos", test))]
    fn authorized(
        &self,
        closed: &AtomicBool,
        settings: impl FnOnce(mpsc::SyncSender<Settings>),
    ) -> Option<Sound> {
        let settings = completion(self.deadline, settings)?;
        if !settings.authorized || !self.current(closed) {
            return None;
        }
        Some(if settings.sound_enabled {
            self.sound
        } else {
            Sound::Silent
        })
    }
}

/// One bounded worker, independent of the UI and any async runtime.
pub struct Banners {
    send: mpsc::SyncSender<Banner>,
    closed: Arc<AtomicBool>,
}

impl Banners {
    /// Opens the queue without contacting the desktop or requesting permission.
    pub fn new() -> Result<Self, Error> {
        #[cfg(target_os = "linux")]
        use linux::show;
        #[cfg(target_os = "macos")]
        use macos::show;
        Self::with_sink(show)
    }

    fn with_sink(show: impl Fn(&Banner, &AtomicBool) + Send + 'static) -> Result<Self, Error> {
        let (send, receive) = mpsc::sync_channel::<Banner>(CAPACITY);
        let closed = Arc::new(AtomicBool::new(false));
        let stop = closed.clone();
        std::thread::Builder::new()
            .name("banners".into())
            .spawn(move || {
                for banner in receive {
                    if banner.current(&stop) {
                        show(&banner, &stop);
                    }
                }
            })
            .map_err(|_| Error::Unavailable)?;
        Ok(Self { send, closed })
    }

    /// Request a silent banner. Enqueue at most 256 title and 1024 body characters, without control or
    /// formatting characters. A title must have visible text. Success means
    /// queued. There is no retry or delivery guarantee.
    pub fn try_show(&self, title: &str, body: &str) -> Result<(), Error> {
        self.enqueue(title, body, Sound::Silent)
    }

    /// Like [`Self::try_show`], requesting the system's notification sound where allowed.
    pub fn try_show_with_sound(&self, title: &str, body: &str) -> Result<(), Error> {
        self.enqueue(title, body, Sound::Default)
    }

    fn enqueue(&self, title: &str, body: &str, sound: Sound) -> Result<(), Error> {
        fn valid(text: &str, limit: usize) -> bool {
            text.chars().nth(limit).is_none()
                && !text.chars().any(armageddon_proto::text::is_escaped)
        }
        if !valid(title, 256) || title.trim().is_empty() || !valid(body, 1024) {
            return Err(Error::Invalid);
        }
        self.send
            .try_send(Banner {
                title: title.to_owned(),
                body: body.to_owned(),
                sound,
                deadline: Instant::now() + LIFETIME,
            })
            .map_err(|e| match e {
                mpsc::TrySendError::Full(_) => Error::Full,
                mpsc::TrySendError::Disconnected(_) => Error::Unavailable,
            })
    }
}

impl Drop for Banners {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Release);
    }
}

/// The callback owns only a sender. A late reply cannot trigger another step.
#[cfg(any(target_os = "macos", test))]
fn completion<T>(deadline: Instant, start: impl FnOnce(mpsc::SyncSender<T>)) -> Option<T> {
    let (send, receive) = mpsc::sync_channel(1);
    start(send);
    receive
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
}
