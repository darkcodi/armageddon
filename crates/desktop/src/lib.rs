//! What the app reads from the desktop beside GPUI, which doesn't: whether to reduce motion
//! ([`reduce_motion`]), and on macOS the standard About panel ([`about`]).
//!
//! No GPUI here, so CI's macOS clippy step, which can't build the app off a Mac, checks the
//! macOS half too.

pub mod reduce_motion;

/// macOS: the standard About panel, with the bundle's icon, name and version. Does nothing off
/// the main thread, or elsewhere.
pub fn about() {
    #[cfg(target_os = "macos")]
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        objc2_app_kit::NSApplication::sharedApplication(mtm).orderFrontStandardAboutPanel(None);
    }
}
