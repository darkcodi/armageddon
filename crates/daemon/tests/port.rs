//! The test ports' helper, alone in its own binary: a sibling test's daemon could take a picked
//! port between the pick and this test's own bind.

#![allow(clippy::panic)]

#[path = "common/port.rs"]
mod port;

#[test]
fn a_thousand_picked_ports_are_outside_the_ephemeral_range_and_free() {
    let ephemeral = port::ephemeral();
    for _ in 0..1000 {
        let port = port::free_port();
        assert!(!ephemeral.contains(&port), "{port} in {ephemeral:?}");
        assert!(port::PICKED_FROM.contains(&port), "{port}");
        if let Err(e) = std::net::TcpListener::bind(("127.0.0.1", port)) {
            panic!("{port}: {e}");
        }
    }
}
