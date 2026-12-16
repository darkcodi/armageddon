//! Spike S4, daemon half: the local API's framing, the peer check, and a keyring
//! probe for the service. See README.md and the plan's "S4 answer".

pub mod client;
pub mod peer;
pub mod server;
pub mod wire;

/// `--name value` from argv, the spike's whole argument parser.
pub fn arg(name: &str) -> Option<String> {
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        if a == name {
            return it.next();
        }
    }
    None
}

/// `--flag` present in argv.
pub fn flag(name: &str) -> bool {
    std::env::args().skip(1).any(|a| a == name)
}

/// Says hello on `stream`, tries `decide`, and returns both answers as one JSON
/// line: what the stand-in clients print for the tests to read.
pub fn hello_and_decide(stream: std::os::unix::net::UnixStream) -> std::io::Result<String> {
    use std::time::Duration;
    let (client, _incoming) = client::Client::from_stream(stream, 16)?;
    let wait = |rx: flume::Receiver<client::Reply>| match rx.recv_timeout(Duration::from_secs(5)) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => serde_json::json!({ "error": e.code }),
        Err(e) => serde_json::json!({ "error": e.to_string() }),
    };
    let hello = wait(client.request("hello", serde_json::Value::Null)?);
    let decide = wait(client.request("decide", serde_json::Value::Null)?);
    Ok(
        serde_json::json!({ "pid": std::process::id(), "hello": hello, "decide": decide })
            .to_string(),
    )
}

/// The stand-in clients' shared main: `--socket PATH`, then one of
/// `--stdin` (a `connect` line connects and prints, `quit` ends), `--idle SECS`,
/// or nothing (connect once and print). `--nodump` sets PR_SET_DUMPABLE 0 first.
pub fn client_main() -> std::io::Result<()> {
    use std::io::BufRead;
    use std::os::unix::net::UnixStream;
    #[cfg(target_os = "linux")]
    if flag("--nodump") {
        // SAFETY: prctl(PR_SET_DUMPABLE, 0) takes no pointers.
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) };
    }
    if let Some(secs) = arg("--idle").and_then(|s| s.parse().ok()) {
        std::thread::sleep(std::time::Duration::from_secs(secs));
        return Ok(());
    }
    let socket = arg("--socket").ok_or_else(|| std::io::Error::other("--socket PATH"))?;
    if flag("--stdin") {
        for line in std::io::stdin().lock().lines() {
            match line?.trim() {
                "connect" => println!("{}", hello_and_decide(UnixStream::connect(&socket)?)?),
                "quit" => break,
                _ => {}
            }
        }
        return Ok(());
    }
    println!("{}", hello_and_decide(UnixStream::connect(&socket)?)?);
    Ok(())
}

/// The keyring item the spike uses, and nothing else.
pub const KEYRING_SERVICE: &str = "armageddon-s4-test";
pub const KEYRING_USER: &str = "probe";

/// Runs `mode` (`set`, `get`, `delete` or `all`) on the spike's keyring item and
/// returns one line per step: the keyring's answer, verbatim, and how long it took.
/// Blocks the calling thread (the zbus store runs its own executor), so the daemon
/// calls it from a blocking thread.
pub fn keyring_probe(mode: &str) -> Vec<String> {
    use std::time::Instant;
    let ms = |t: Instant| t.elapsed().as_secs_f64() * 1e3;
    let t = Instant::now();
    let entry = match keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER) {
        Ok(e) => e,
        Err(e) => {
            return vec![format!(
                "store: {e:?} ({:?})",
                keyring::Entry::store_status()
            )];
        }
    };
    let mut out = vec![format!("store opened in {:.1} ms", ms(t))];
    if matches!(mode, "set" | "all") {
        let t = Instant::now();
        out.push(format!(
            "set: {:?} in {:.1} ms",
            entry.set_password("s4-secret-value"),
            ms(t)
        ));
    }
    if matches!(mode, "get" | "all") {
        let t = Instant::now();
        out.push(format!(
            "get: {:?} in {:.1} ms",
            entry.get_password(),
            ms(t)
        ));
    }
    if matches!(mode, "delete" | "all") {
        let t = Instant::now();
        out.push(format!(
            "delete: {:?} in {:.1} ms",
            entry.delete_credential(),
            ms(t)
        ));
    }
    out
}
