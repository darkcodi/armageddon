//! A port for a test's daemon or URL bridge, outside the host's ephemeral range: an outbound
//! connection takes its local port from that range, so a port from it may be taken in the
//! moment between one daemon's end and the next one's start on it. Outside it, a port is taken
//! only by a program that listens on it.
//!
//! Shared by the daemon's tests and armctl's e2e (`#[path]`).

use std::hash::{BuildHasher as _, Hasher as _};
use std::ops::RangeInclusive;

/// Where test ports are picked from: below Linux's default ephemeral range and macOS's.
pub const PICKED_FROM: RangeInclusive<u16> = 20000..=32767;

/// The host's ephemeral range: Linux's `ip_local_port_range` (its default if that can't be
/// read), and IANA's 49152–65535 on macOS.
pub fn ephemeral() -> RangeInclusive<u16> {
    if cfg!(target_os = "macos") {
        return 49152..=65535;
    }
    let read = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").ok();
    let mut bounds = read
        .iter()
        .flat_map(|text| text.split_whitespace())
        .filter_map(|word| word.parse::<u16>().ok());
    match (bounds.next(), bounds.next()) {
        (Some(low), Some(high)) if low <= high => low..=high,
        _ => 32768..=60999,
    }
}

/// A random number, from std's per-process random hasher keys.
fn random() -> u64 {
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(0);
    hasher.finish()
}

/// A port outside the host's ephemeral range that nothing listens on now, on 127.0.0.1.
pub fn free_port() -> u16 {
    let ephemeral = ephemeral();
    let span = u64::from(PICKED_FROM.end() - PICKED_FROM.start()) + 1;
    for _ in 0..1000 {
        let Ok(port) = u16::try_from(u64::from(*PICKED_FROM.start()) + random() % span) else {
            continue;
        };
        if ephemeral.contains(&port) {
            continue;
        }
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return port;
        }
    }
    panic!("no free port in {PICKED_FROM:?} outside the ephemeral range {ephemeral:?}");
}
