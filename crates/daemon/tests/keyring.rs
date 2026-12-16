//! The OS keyring, for real. Never run in CI, and never against the person's own keyring: run it
//! on a private D-Bus with a throwaway gnome-keyring (spikes/s4-api/README.md has the recipe), as
//! `cargo test -p armageddond --test keyring -- --ignored --nocapture`.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::time::Instant;

use armageddon_core::secrets::Secrets;
use armageddon_core::token::Token;
use armageddond::keyring::KeyringSecrets;

#[test]
#[ignore = "touches a real keyring: run it by hand, on a private bus"]
fn the_real_keyring_round_trips_an_item_and_deletes_it() {
    // A service of its own, never `armageddon`.
    let token = Token::generate().unwrap();
    let suffix = token.expose().get(5..15).unwrap().to_lowercase();
    let service = format!("armageddon-test-{suffix}");
    let keyring = KeyringSecrets::new(&service);
    let user = "bridge/probe";
    let step = |what: &str, t: Instant| {
        println!("{what}: {:.1} ms", t.elapsed().as_secs_f64() * 1e3);
    };
    println!("service {service}");

    let t = Instant::now();
    let first = keyring.get(user);
    step("get, building the store", t);
    assert_eq!(first, Ok(None), "a new service has no item");

    let t = Instant::now();
    keyring.set(user, "first value").unwrap();
    step("set", t);
    let t = Instant::now();
    assert_eq!(keyring.get(user).unwrap().as_deref(), Some("first value"));
    step("get", t);
    keyring.set(user, "second value").unwrap();
    assert_eq!(keyring.get(user).unwrap().as_deref(), Some("second value"));

    let t = Instant::now();
    keyring.delete(user).unwrap();
    step("delete", t);
    assert_eq!(keyring.get(user), Ok(None));
    // Deleting what isn't there is fine.
    keyring.delete(user).unwrap();
    println!("the item is gone");
}
