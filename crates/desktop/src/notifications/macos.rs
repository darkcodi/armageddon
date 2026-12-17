use std::ptr::NonNull;
use std::sync::atomic::AtomicBool;

use block2::RcBlock;
use objc2::rc::autoreleasepool;
use objc2_foundation::{NSBundle, NSError, NSString, NSUUID};
use objc2_user_notifications::{
    UNAuthorizationStatus, UNMutableNotificationContent, UNNotificationRequest,
    UNNotificationSetting, UNNotificationSettings, UNNotificationSound, UNUserNotificationCenter,
};

use super::{APP_ID, Banner, Settings, Sound, completion};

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
        let Some(sound) = banner.authorized(closed, |send| {
            let block = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
                #[allow(unsafe_code)]
                // SAFETY: the center supplies non-null settings valid throughout this callback.
                let settings = unsafe { settings.as_ref() };
                let _ = send.try_send(Settings {
                    authorized: settings.authorizationStatus() == UNAuthorizationStatus::Authorized,
                    sound_enabled: settings.soundSetting() == UNNotificationSetting::Enabled,
                });
            });
            center.getNotificationSettingsWithCompletionHandler(&block);
        }) else {
            return;
        };

        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(&banner.title));
        content.setBody(&NSString::from_str(&banner.body));
        match sound {
            Sound::Silent => content.setSound(None),
            Sound::Default => content.setSound(Some(&UNNotificationSound::defaultSound())),
        }
        let request = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSUUID::UUID().UUIDString(),
            &content,
            None,
        );
        let _ = completion(banner.deadline, |send| {
            let block = RcBlock::new(move |error: *mut NSError| {
                let _ = send.try_send(error.is_null());
            });
            center.addNotificationRequest_withCompletionHandler(&request, Some(&block));
        });
    });
}
