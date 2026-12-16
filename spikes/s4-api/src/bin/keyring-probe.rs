//! keyring-probe [set|get|delete|all]: runs one step on the spike's keyring item
//! (service `armageddon-s4-test`, user `probe`), printing the keyring's answers
//! verbatim with timings. Exits 1 if any step failed.
fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "all".into());
    println!(
        "DBUS_SESSION_BUS_ADDRESS={:?} XDG_RUNTIME_DIR={:?}",
        std::env::var("DBUS_SESSION_BUS_ADDRESS").ok(),
        std::env::var("XDG_RUNTIME_DIR").ok()
    );
    let lines = s4_api::keyring_probe(&mode);
    let failed = lines.iter().any(|l| l.contains("Err("));
    for l in lines {
        println!("{l}");
    }
    std::process::exit(i32::from(failed));
}
