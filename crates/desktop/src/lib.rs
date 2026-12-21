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

/// macOS: sets the application's Dock and About panel icon from PNG bytes so unbundled runs show
/// the app icon too. Does nothing off the main thread, or on other platforms.
pub fn set_app_icon(png: &[u8]) {
    #[cfg(target_os = "macos")]
    if let Some(mtm) = objc2::MainThreadMarker::new() {
        use objc2::AnyThread as _;
        let data = objc2_foundation::NSData::with_bytes(png);
        if let Some(image) =
            objc2_app_kit::NSImage::initWithData(objc2_app_kit::NSImage::alloc(), &data)
        {
            #[allow(unsafe_code)]
            // SAFETY: `image` is a valid retained `NSImage` and `mtm` proves we are on AppKit's
            // main thread.
            unsafe {
                objc2_app_kit::NSApplication::sharedApplication(mtm)
                    .setApplicationIconImage(Some(&image));
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = png;
}
