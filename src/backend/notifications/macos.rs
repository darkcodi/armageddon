use super::{permission::*, *};
use block2::RcBlock;
use objc2::{rc::autoreleasepool, runtime::Bool};
use objc2_foundation::{NSBundle, NSError, NSString, NSUUID};
use objc2_user_notifications::{
    UNAuthorizationOptions, UNAuthorizationStatus, UNMutableNotificationContent,
    UNNotificationRequest, UNNotificationSetting, UNNotificationSettings, UNNotificationSound,
    UNUserNotificationCenter,
};
use std::ptr::NonNull;

pub fn desktop() -> Show {
    Box::new(|banner, closed| autoreleasepool(|_| show(banner, closed)))
}

fn show(banner: &Banner, closed: &AtomicBool) -> bool {
    // Only the installed app can have permission. In particular, don't ask for a notification
    // center from an unbundled binary.
    let bundle = NSBundle::mainBundle();
    if bundle.bundleIdentifier().as_deref() != Some(&NSString::from_str(crate::APP_ID))
        || !bundle.bundlePath().to_string().ends_with(".app")
    {
        return false;
    }
    let center = UNUserNotificationCenter::currentNotificationCenter();
    let allowed = banner.allowed(
        closed,
        |send| {
            let block = RcBlock::new(move |settings: NonNull<UNNotificationSettings>| {
                #[allow(unsafe_code)]
                // SAFETY: the center supplies non-null settings valid throughout this callback.
                let settings = unsafe { settings.as_ref() };
                let _ = send.try_send(match settings.authorizationStatus() {
                    UNAuthorizationStatus::NotDetermined => Permission::Unasked,
                    UNAuthorizationStatus::Authorized => Permission::Granted {
                        sound: settings.soundSetting() == UNNotificationSetting::Enabled,
                    },
                    _ => Permission::Denied,
                });
            });
            center.getNotificationSettingsWithCompletionHandler(&block);
        },
        |send| {
            let block = RcBlock::new(move |granted: Bool, _: *mut NSError| {
                let _ = send.try_send(granted.as_bool());
            });
            center.requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &block,
            );
        },
    );
    let sound = match allowed {
        Allowed::Yes { sound } => sound,
        Allowed::JustNow => return true,
        Allowed::No => return false,
    };
    let content = UNMutableNotificationContent::new();
    content.setTitle(&NSString::from_str(&banner.title));
    content.setBody(&NSString::from_str(&banner.body));
    if sound {
        content.setSound(Some(&UNNotificationSound::defaultSound()));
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
    false
}
