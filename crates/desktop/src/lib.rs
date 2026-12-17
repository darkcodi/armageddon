//! Desktop integration beside GPUI. See [`reduce_motion`], [`notifications`] and [`about`].
//!
//! No GPUI here, so CI's macOS clippy step, which can't build the app off a Mac, checks the
//! macOS half too.

pub mod notifications;
pub mod reduce_motion;

/// macOS: the standard About panel, with the bundle's icon, name and version. Does nothing off
/// the main thread, or elsewhere.
pub fn about() {
    #[cfg(target_os = "macos")]
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        objc2_app_kit::NSApplication::sharedApplication(mtm).orderFrontStandardAboutPanel(None);
    }
}
