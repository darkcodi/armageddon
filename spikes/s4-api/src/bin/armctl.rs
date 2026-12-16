//! The stand-in `armctl`. Also plays the exec attack's helper: `--use-fd N` takes a
//! connection inherited from the attacker, waits `--wait-ms`, then says hello and
//! tries `decide` on it.
use std::os::fd::FromRawFd;
use std::os::unix::net::UnixStream;

use s4_api::arg;

fn main() -> std::io::Result<()> {
    let Some(fd) = arg("--use-fd").and_then(|s| s.parse::<i32>().ok()) else {
        return s4_api::client_main();
    };
    let wait = arg("--wait-ms").and_then(|s| s.parse().ok()).unwrap_or(0);
    std::thread::sleep(std::time::Duration::from_millis(wait));
    // SAFETY: the attacker passed us this descriptor on purpose and nothing else in
    // this process uses it.
    let stream = unsafe { UnixStream::from_raw_fd(fd) };
    println!("{}", s4_api::hello_and_decide(stream)?);
    Ok(())
}
