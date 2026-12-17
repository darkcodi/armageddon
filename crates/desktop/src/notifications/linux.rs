use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

use futures::future::{Either, select};
use zbus::{Connection, zvariant::Value};

use super::{APP_ID, Banner, Sound};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

pub(super) fn show(banner: &Banner, closed: &AtomicBool) {
    // One deadline covers both the bus handshake and the service reply.
    // A broken connection is never reused to replay a notification.
    let _ = deliver(Connection::session(), banner, closed);
}

fn deliver(
    connect: impl Future<Output = zbus::Result<Connection>>,
    banner: &Banner,
    closed: &AtomicBool,
) -> Option<u32> {
    let send = async {
        let connection = connect.await.ok()?;
        if !banner.current(closed) {
            return None;
        }
        // The summary is plain text. The body may be parsed as markup.
        let body = banner
            .body
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let hints = HashMap::from([
            ("transient", Value::from(true)),
            ("desktop-entry", Value::from(APP_ID)),
            match banner.sound {
                Sound::Silent => ("suppress-sound", Value::from(true)),
                Sound::Default => ("sound-name", Value::from("message-new-instant")),
            },
        ]);
        let actions: &[&str] = &[];
        let reply = connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(SERVICE),
                "Notify",
                &(
                    "Armageddon",
                    0u32,
                    "",
                    &banner.title,
                    body,
                    actions,
                    hints,
                    -1i32,
                ),
            )
            .await
            .ok()?;
        reply.body().deserialize::<u32>().ok().filter(|id| *id != 0)
    };
    until(banner.deadline, send)?
}

fn until<T>(deadline: Instant, work: impl Future<Output = T>) -> Option<T> {
    match async_io::block_on(select(std::pin::pin!(work), async_io::Timer::at(deadline))) {
        Either::Left((value, _)) => Some(value),
        Either::Right(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notifications::LIFETIME;
    use std::os::unix::net::UnixStream;
    use std::sync::mpsc;
    use zbus::connection::Builder;
    use zbus::zvariant::OwnedValue;

    struct Call {
        app: String,
        replaces: u32,
        icon: String,
        title: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        timeout: i32,
    }

    struct Peer(mpsc::Sender<Call>);

    #[zbus::interface(name = "org.freedesktop.Notifications")]
    impl Peer {
        #[allow(clippy::too_many_arguments)]
        fn notify(
            &self,
            app: String,
            replaces: u32,
            icon: String,
            title: String,
            body: String,
            actions: Vec<String>,
            hints: HashMap<String, OwnedValue>,
            timeout: i32,
        ) -> zbus::fdo::Result<u32> {
            let deny = title == "refuse";
            self.0
                .send(Call {
                    app,
                    replaces,
                    icon,
                    title,
                    body,
                    actions,
                    hints,
                    timeout,
                })
                .unwrap();
            if deny {
                Err(zbus::fdo::Error::AccessDenied(String::new()))
            } else {
                Ok(12)
            }
        }
    }

    #[test]
    fn a_private_peer_receives_the_requested_sound_hints_without_actions_or_retries() {
        let (send, calls) = mpsc::channel();
        let (a, b) = UnixStream::pair().unwrap();
        let server = Builder::async_io_unix_stream(a)
            .server(zbus::Guid::generate())
            .unwrap()
            .p2p()
            .serve_at("/org/freedesktop/Notifications", Peer(send))
            .unwrap()
            .build();
        let client = Builder::async_io_unix_stream(b).p2p().build();
        let (server, client) = until(
            Instant::now() + LIFETIME,
            futures::future::join(server, client),
        )
        .unwrap();
        let _server = server.unwrap();
        let client = client.unwrap();
        let send = |title: &str, sound| {
            let banner = Banner {
                title: title.into(),
                sound,
                body: "<b>&amp; \"$(cmd)\"</b>".into(),
                deadline: Instant::now() + LIFETIME,
            };
            deliver(
                std::future::ready(Ok(client.clone())),
                &banner,
                &AtomicBool::new(false),
            )
        };
        assert_eq!(send("refuse", Sound::Default), None);
        assert_eq!(calls.try_recv().unwrap().title, "refuse");
        for sound in [Sound::Silent, Sound::Default] {
            assert_eq!(send("A & B", sound), Some(12));
            let mut call = calls.try_recv().unwrap();
            assert_eq!(call.app, "Armageddon");
            assert_eq!(call.replaces, 0);
            assert!(call.icon.is_empty());
            assert_eq!(call.title, "A & B");
            assert_eq!(call.body, "&lt;b&gt;&amp;amp; \"$(cmd)\"&lt;/b&gt;");
            assert!(call.actions.is_empty());
            assert_eq!(call.hints.len(), 3);
            match sound {
                Sound::Silent => {
                    assert!(bool::try_from(call.hints.remove("suppress-sound").unwrap()).unwrap())
                }
                Sound::Default => assert_eq!(
                    String::try_from(call.hints.remove("sound-name").unwrap()).unwrap(),
                    "message-new-instant"
                ),
            }
            assert!(bool::try_from(call.hints.remove("transient").unwrap()).unwrap());
            assert_eq!(
                String::try_from(call.hints.remove("desktop-entry").unwrap()).unwrap(),
                "dev.armageddon.Armageddon"
            );
            assert_eq!(call.timeout, -1);
        }
        assert!(calls.try_recv().is_err());
    }

    #[test]
    fn unavailable_or_stalled_bus_is_abandoned() {
        let mut banner = Banner {
            title: "test".into(),
            body: String::new(),
            sound: Sound::Silent,
            deadline: Instant::now() + LIFETIME,
        };
        let closed = AtomicBool::new(false);
        let failed = std::future::ready(Err(zbus::Error::Failure(String::new())));
        assert_eq!(deliver(failed, &banner, &closed), None);
        banner.deadline = Instant::now();
        let stalled = async {
            async_io::Timer::after(LIFETIME).await;
            panic!("waited past the banner deadline");
        };
        assert_eq!(deliver(stalled, &banner, &closed), None);
    }
}
