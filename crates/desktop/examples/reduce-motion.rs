//! Prints whether the desktop asks to reduce motion, then each change, until stopped: a check by
//! hand of what the app follows. `cargo run -p armageddon-desktop --example reduce-motion`, then
//! turn the setting on and off (GNOME: Settings ▸ Accessibility ▸ Reduce Animation; macOS:
//! System Settings ▸ Accessibility ▸ Display ▸ Reduce motion).

fn say(reduce: bool) {
    println!("reduce motion: {reduce}");
}

#[cfg(target_os = "linux")]
fn main() {
    futures::executor::block_on(armageddon_desktop::reduce_motion::follow(say));
    println!("no settings portal, or it went: motion isn't reduced");
}

#[cfg(target_os = "macos")]
fn main() {
    let _observer = armageddon_desktop::reduce_motion::follow(say);
    objc2_foundation::NSRunLoop::mainRunLoop().run();
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn main() {}
