//! Whether the person asked the desktop to reduce motion, now and as it changes.
//!
//! - Linux: the settings portal (`org.freedesktop.portal.Settings`), on any desktop that has
//!   one, Wayland or X11. Of three settings, the first the portal has decides ([`Source`]):
//!   the standard `org.freedesktop.appearance` `reduced-motion`, then GNOME's
//!   `enable-animations`, then KDE's `AnimationDurationFactor`. A change arrives as the
//!   portal's `SettingChanged`. No portal: motion isn't reduced.
//! - macOS: `NSWorkspace.accessibilityDisplayShouldReduceMotion`, and its
//!   `…AccessibilityDisplayOptionsDidChangeNotification` on a change.

/// A setting that says whether to reduce motion, in the order they decide.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// `org.freedesktop.appearance` `reduced-motion`: 0 no preference, 1 reduced.
    Appearance,
    /// GNOME's `org.gnome.desktop.interface` `enable-animations`: false is reduced.
    Gnome,
    /// KDE's `org.kde.kdeglobals.KDE` `AnimationDurationFactor`: 0 is reduced.
    Kde,
}

impl Source {
    /// Every source, the one that decides first.
    pub const ALL: [Source; 3] = [Source::Appearance, Source::Gnome, Source::Kde];

    pub fn namespace(self) -> &'static str {
        match self {
            Source::Appearance => "org.freedesktop.appearance",
            Source::Gnome => "org.gnome.desktop.interface",
            Source::Kde => "org.kde.kdeglobals.KDE",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Source::Appearance => "reduced-motion",
            Source::Gnome => "enable-animations",
            Source::Kde => "AnimationDurationFactor",
        }
    }

    /// The source a portal's setting is, if it's one of these.
    pub fn of(namespace: &str, key: &str) -> Option<Source> {
        Source::ALL
            .into_iter()
            .find(|s| s.namespace() == namespace && s.key() == key)
    }

    /// Whether `value` from this source says to reduce motion; `None` when it isn't a value this
    /// source gives.
    pub fn reduces(self, value: &Value) -> Option<bool> {
        match (self, value) {
            (Source::Appearance, Value::Number(n)) => Some(*n == 1.),
            (Source::Gnome, Value::Bool(enabled)) => Some(!enabled),
            // KDE's portal gives kdeglobals' entries as text, or a number on some versions.
            (Source::Kde, Value::Number(factor)) => Some(*factor <= 0.),
            (Source::Kde, Value::Text(text)) => text.trim().parse::<f64>().ok().map(|f| f <= 0.),
            _ => None,
        }
    }
}

/// A setting's value, as far as these sources need it.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Bool(bool),
    Number(f64),
    Text(String),
}

/// What each source said last; the first that said anything decides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Readings([Option<bool>; 3]);

impl Readings {
    /// Notes what `source` says now: `None` when it says nothing (or nothing these read).
    pub fn set(&mut self, source: Source, reduces: Option<bool>) {
        let ix = Source::ALL.iter().position(|s| *s == source).unwrap_or(0);
        if let Some(slot) = self.0.get_mut(ix) {
            *slot = reduces;
        }
    }

    /// Whether to reduce motion: the first source that says, else no.
    pub fn reduce(&self) -> bool {
        self.0.iter().flatten().next().copied().unwrap_or(false)
    }
}

/// Linux: calls `changed` with whether to reduce motion as the portal says it now, then on each
/// change, until the portal goes. Returns at once where there's no portal, having called
/// nothing. Runs on any executor.
#[cfg(target_os = "linux")]
pub async fn follow(mut changed: impl FnMut(bool) + Send) {
    use ashpd::desktop::settings::Settings;
    use futures::StreamExt as _;

    let Ok(settings) = Settings::new().await else {
        return;
    };
    // Listening before reading, so a change between the two isn't lost.
    let Ok(mut changes) = settings.receive_setting_changed().await else {
        return;
    };
    let mut readings = Readings::default();
    let namespaces: Vec<&str> = Source::ALL.iter().map(|s| s.namespace()).collect();
    if let Ok(all) = settings.read_all(&namespaces).await {
        for source in Source::ALL {
            let value = all
                .get(source.namespace())
                .and_then(|ns| ns.get(source.key()))
                .and_then(|v| portal::value(v));
            readings.set(source, value.and_then(|v| source.reduces(&v)));
        }
    }
    let mut last = readings.reduce();
    changed(last);
    while let Some(setting) = changes.next().await {
        let Some(source) = Source::of(setting.namespace(), setting.key()) else {
            continue;
        };
        let value = portal::value(setting.value());
        readings.set(source, value.and_then(|v| source.reduces(&v)));
        let now = readings.reduce();
        if now != last {
            last = now;
            changed(now);
        }
    }
}

#[cfg(target_os = "linux")]
mod portal {
    use ashpd::zvariant::Value as V;

    use super::Value;

    /// A portal's value as [`Value`], looking through the variants it may be wrapped in.
    pub fn value(v: &V<'_>) -> Option<Value> {
        Some(match v {
            V::Value(inner) => return value(inner),
            V::Bool(b) => Value::Bool(*b),
            V::U8(n) => Value::Number(f64::from(*n)),
            V::U16(n) => Value::Number(f64::from(*n)),
            V::I16(n) => Value::Number(f64::from(*n)),
            V::U32(n) => Value::Number(f64::from(*n)),
            V::I32(n) => Value::Number(f64::from(*n)),
            V::F64(n) => Value::Number(*n),
            V::Str(s) => Value::Text(s.as_str().to_owned()),
            _ => return None,
        })
    }
}

/// macOS: what stops following when dropped.
#[cfg(target_os = "macos")]
pub struct Observer(
    objc2::rc::Retained<objc2::runtime::ProtocolObject<dyn objc2::runtime::NSObjectProtocol>>,
);

#[cfg(target_os = "macos")]
impl Drop for Observer {
    fn drop(&mut self) {
        let center = objc2_app_kit::NSWorkspace::sharedWorkspace().notificationCenter();
        let observer: &objc2::runtime::AnyObject = (*self.0).as_ref();
        #[allow(unsafe_code)]
        // SAFETY: the observer is the one `addObserverForName…` returned on this center.
        unsafe {
            center.removeObserver(observer)
        };
    }
}

/// macOS: calls `changed` with whether to reduce motion now, then on the main thread on each
/// change, until the [`Observer`] is dropped.
#[cfg(target_os = "macos")]
pub fn follow(changed: impl Fn(bool) + Send + 'static) -> Observer {
    use objc2_app_kit::{NSWorkspace, NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification};
    use objc2_foundation::{NSNotification, NSOperationQueue};

    let workspace = NSWorkspace::sharedWorkspace();
    changed(workspace.accessibilityDisplayShouldReduceMotion());
    let block = block2::RcBlock::new(move |_: std::ptr::NonNull<NSNotification>| {
        changed(NSWorkspace::sharedWorkspace().accessibilityDisplayShouldReduceMotion());
    });
    #[allow(unsafe_code)]
    // SAFETY: AppKit's own notification name, a static it defines for the process's life.
    let name = unsafe { NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification };
    let queue = NSOperationQueue::mainQueue();
    #[allow(unsafe_code)]
    // SAFETY: no object to match (any sender); the main queue, so the block runs on the main
    // thread; the block is `Send` (its closure is) and owns what it captures.
    let observer = unsafe {
        workspace
            .notificationCenter()
            .addObserverForName_object_queue_usingBlock(Some(name), None, Some(&queue), &block)
    };
    Observer(observer)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What each source's values mean, and which source decides when several say.
    #[test]
    fn the_first_source_that_says_decides() {
        use Source::{Appearance, Gnome, Kde};
        let n = Value::Number;
        let t = |s: &str| Value::Text(s.to_owned());
        for (source, value, reduces) in [
            (Appearance, n(1.), Some(true)),
            (Appearance, n(0.), Some(false)),
            (Appearance, Value::Bool(true), None),
            (Gnome, Value::Bool(false), Some(true)),
            (Gnome, Value::Bool(true), Some(false)),
            (Gnome, n(0.), None),
            (Kde, n(0.), Some(true)),
            (Kde, n(1.), Some(false)),
            (Kde, t("0"), Some(true)),
            (Kde, t(" 0.5"), Some(false)),
            (Kde, t("slow"), None),
        ] {
            assert_eq!(source.reduces(&value), reduces, "{source:?} {value:?}");
        }

        // (appearance, gnome, kde) → reduce
        for (said, reduce) in [
            ([None, None, None], false),
            ([None, None, Some(true)], true),
            ([None, Some(true), Some(false)], true),
            ([None, Some(false), Some(true)], false),
            ([Some(false), Some(true), Some(true)], false),
            ([Some(true), Some(false), Some(false)], true),
        ] {
            let mut readings = Readings::default();
            for (source, says) in [Appearance, Gnome, Kde].into_iter().zip(said) {
                readings.set(source, says);
            }
            assert_eq!(readings.reduce(), reduce, "{said:?}");
        }
    }

    #[test]
    fn a_portal_setting_is_known_by_its_namespace_and_key() {
        assert_eq!(
            Source::of("org.freedesktop.appearance", "reduced-motion"),
            Some(Source::Appearance)
        );
        assert_eq!(
            Source::of("org.gnome.desktop.interface", "enable-animations"),
            Some(Source::Gnome)
        );
        assert_eq!(
            Source::of("org.kde.kdeglobals.KDE", "AnimationDurationFactor"),
            Some(Source::Kde)
        );
        assert_eq!(
            Source::of("org.freedesktop.appearance", "color-scheme"),
            None
        );
    }

    /// The portal's values, plain or wrapped in a variant, as the signal and Read give them.
    #[cfg(target_os = "linux")]
    #[test]
    fn portal_values_are_read_through_their_variants() {
        use ashpd::zvariant::Value as V;
        assert_eq!(portal::value(&V::U32(1)), Some(Value::Number(1.)));
        assert_eq!(portal::value(&V::Bool(false)), Some(Value::Bool(false)));
        assert_eq!(portal::value(&V::F64(0.5)), Some(Value::Number(0.5)));
        assert_eq!(
            portal::value(&V::Value(Box::new(V::Str("0".into())))),
            Some(Value::Text("0".to_owned()))
        );
        assert_eq!(portal::value(&V::I64(3)), None);
    }
}
