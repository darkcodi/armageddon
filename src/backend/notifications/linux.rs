use super::*;
use zbus::{Connection, zvariant::Value};

const SERVICE: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

pub fn desktop() -> Show {
    // GNOME takes a notification away as soon as its sender leaves the bus.
    let mut bus = None;
    Box::new(move |banner, closed| {
        let open = bus.take();
        let connect = async {
            match open {
                Some(bus) => Ok(bus),
                None => Connection::session().await,
            }
        };
        bus = deliver(connect, banner, closed).map(|(bus, _)| bus);
        false
    })
}

/// One deadline covers both the connection and the reply. A connection that failed isn't used
/// again and nothing is sent twice.
fn deliver(
    connect: impl Future<Output = zbus::Result<Connection>>,
    banner: &Banner,
    closed: &AtomicBool,
) -> Option<(Connection, u32)> {
    let send = async {
        let bus = connect.await.ok()?;
        if !banner.current(closed) {
            return None;
        }
        // The title is plain text. The body may be read as markup.
        let body = banner
            .body
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        let hints = HashMap::from([
            ("transient", Value::from(true)),
            ("desktop-entry", Value::from(crate::APP_ID)),
            if banner.sound {
                ("sound-name", Value::from("message-new-instant"))
            } else {
                ("suppress-sound", Value::from(true))
            },
        ]);
        let actions: &[&str] = &[];
        let call = (
            "Armageddon",
            0u32,
            "",
            &banner.title,
            body,
            actions,
            hints,
            -1i32,
        );
        let reply = bus
            .call_method(Some(SERVICE), PATH, Some(SERVICE), "Notify", &call)
            .await
            .ok()?;
        let id = reply.body().deserialize::<u32>().ok()?;
        (id != 0).then_some((bus, id))
    };
    until(banner.deadline, send)?
}

fn until<T>(deadline: Instant, work: impl Future<Output = T>) -> Option<T> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .ok()?;
    let limited = async { tokio::time::timeout_at(deadline.into(), work).await };
    runtime.block_on(limited).ok()
}

#[cfg(test)]
mod tests;
