//! The stand-in daemon: serves the API socket and nothing else.
//!
//! armageddond --socket PATH [--lag N] [--check-at accept|hello] [--check-delay-ms N]
//!             [--keyring-probe set|get|delete|all]

use std::path::PathBuf;
use std::time::Duration;

use s4_api::arg;
use s4_api::server::{self, CheckAt, Config};

#[tokio::main(flavor = "current_thread")]
async fn main() -> std::io::Result<()> {
    let socket = arg("--socket")
        .map(PathBuf::from)
        .ok_or_else(|| std::io::Error::other("--socket PATH"))?;
    let cfg = Config {
        socket: socket.clone(),
        lag_capacity: arg("--lag").and_then(|v| v.parse().ok()).unwrap_or(1024),
        check_at: if arg("--check-at").as_deref() == Some("hello") {
            CheckAt::Hello
        } else {
            CheckAt::Accept
        },
        check_delay: Duration::from_millis(
            arg("--check-delay-ms")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0),
        ),
    };
    let listener = server::bind(&socket).await?;
    println!("listening {}", socket.display());
    if let Some(mode) = arg("--keyring-probe") {
        // As the service will: touch the keyring off the async threads, then serve.
        let lines = tokio::task::spawn_blocking(move || s4_api::keyring_probe(&mode))
            .await
            .unwrap_or_default();
        for l in lines {
            println!("keyring {l}");
        }
    }
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let result = tokio::select! {
        r = server::serve(listener, cfg) => r,
        _ = term.recv() => Ok(()),
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    let _ = std::fs::remove_file(&socket);
    result
}
