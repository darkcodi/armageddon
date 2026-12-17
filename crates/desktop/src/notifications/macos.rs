use std::ptr::NonNull;
use std::sync::atomic::AtomicBool;

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSBundle, NSError, NSString, NSUUID};
use objc2_user_notifications::{
    UNAuthorizationStatus, UNMutableNotificationContent, UNNotificationRequest,
    UNNotificationSettings, UNUserNotificationCenter,
};

use super::{APP_ID, Banner, completion};

pub(super) fn show(banner: &Banner, closed: &AtomicBool) {
    autoreleasepool(|_| {
        // Only the installed app can have permission. In particular, don't ask
        // for a notification center from an unbundled binary.
        let bundle = NSBundle::mainBundle();
        if bundle.bundleIdentifier().as_deref() != Some(&NSString::from_str(APP_ID))
            || !bundle.bundlePath().to_string().ends_with(".app")
        {
            return;
        }
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let authorized = banner.authorized(closed, |send| {
            let block = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
                #[allow(unsafe_code)]
                // SAFETY: the center supplies non-null settings valid throughout this callback.
                let status = unsafe { settings.as_ref() }.authorizationStatus();
                let _ = send.try_send(status == UNAuthorizationStatus::Authorized);
            });
            center.getNotificationSettingsWithCompletionHandler(&block);
        });
        if !authorized {
            return;
        }

        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&banner.title));
        content.setBody(&NSString::from_str(&banner.body));
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSUUID::UUID().UUIDString(),
            &content,
            None,
        );
        completion(banner.deadline, |send| {
            let block = RcBlock::new(move |error: *mut NSError| {
                let _ = send.try_send(error.is_null());
            });
            center.addNotificationRequest_withCompletionHandler(&request, Some(&block));
        });
    });
}
