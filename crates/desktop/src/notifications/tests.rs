use super::*;

const TITLE: &str = "Allow a Splunk search?";
const BODY: &str = "Investigator is paused until you answer";
const WAIT: Duration = Duration::from_secs(5);

#[test]
fn respects_the_apps_words_and_skips_expired_work() {
    let (send, seen) = mpsc::channel();
    let banners = Banners::with_sink(move |banner, _| {
        send.send((banner.title.clone(), banner.body.clone()))
            .unwrap();
    })
    .unwrap();
    banners
        .send
        .try_send(Banner {
            title: "too late".into(),
            body: String::new(),
            sound: Sound::Silent,
            deadline: Instant::now(),
        })
        .unwrap();
    banners.try_show(TITLE, BODY).unwrap();
    assert_eq!(
        seen.recv_timeout(WAIT).unwrap(),
        (TITLE.into(), BODY.into())
    );
    let title = "é".repeat(256);
    let body = "界".repeat(1024);
    banners.try_show(&title, &body).unwrap();
    assert_eq!(seen.recv_timeout(WAIT).unwrap(), (title, body));
}

#[test]
fn sound_is_opt_in_per_banner_on_the_same_queue() {
    let (send, seen) = mpsc::channel();
    let banners = Banners::with_sink(move |banner, _| {
        send.send((banner.title.clone(), banner.body.clone(), banner.sound))
            .unwrap();
    })
    .unwrap();
    assert_eq!(
        banners.try_show_with_sound(TITLE, "a\nb"),
        Err(Error::Invalid)
    );
    banners.try_show_with_sound(TITLE, BODY).unwrap();
    banners.try_show(TITLE, BODY).unwrap();
    for sound in [Sound::Default, Sound::Silent] {
        assert_eq!(
            seen.recv_timeout(WAIT).unwrap(),
            (TITLE.into(), BODY.into(), sound)
        );
    }
}

#[test]
fn rejects_controls_and_long_or_blank_text_before_queueing() {
    let (send, seen) = mpsc::channel();
    let banners =
        Banners::with_sink(move |banner, _| send.send(banner.title.clone()).unwrap()).unwrap();
    for control in ['\0', '\n', '\u{1b}', '\u{200b}', '\u{202e}', '\u{2069}'] {
        let value = format!("a{control}b");
        assert_eq!(banners.try_show(&value, BODY), Err(Error::Invalid));
        assert_eq!(banners.try_show(TITLE, &value), Err(Error::Invalid));
    }
    for title in ["", "   ", &"a".repeat(257)] {
        assert_eq!(banners.try_show(title, BODY), Err(Error::Invalid));
    }
    assert_eq!(
        banners.try_show(TITLE, &"a".repeat(1025)),
        Err(Error::Invalid)
    );
    banners.try_show(TITLE, "").unwrap();
    assert_eq!(seen.recv_timeout(WAIT).unwrap(), TITLE);
}

#[test]
fn overflow_is_immediate_and_disposal_discards_the_queue() {
    let (send, seen) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    let banners = Banners::with_sink(move |banner, closed| {
        send.send(banner.title.clone()).unwrap();
        if banner.title == TITLE {
            gate.recv_timeout(WAIT).unwrap();
            send.send(banner.current(closed).to_string()).unwrap();
        }
    })
    .unwrap();
    banners.try_show(TITLE, BODY).unwrap();
    assert_eq!(seen.recv_timeout(WAIT).unwrap(), TITLE);
    for _ in 0..8 {
        banners.try_show("queued", BODY).unwrap();
    }
    assert_eq!(banners.try_show("extra", BODY), Err(Error::Full));
    assert_eq!(banners.try_show_with_sound("extra", BODY), Err(Error::Full));
    drop(banners);
    release.send(()).unwrap();
    assert_eq!(seen.recv_timeout(WAIT).unwrap(), "false");
    assert_eq!(
        seen.recv_timeout(WAIT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

fn banner(sound: Sound) -> Banner {
    Banner {
        title: TITLE.into(),
        body: BODY.into(),
        sound,
        deadline: Instant::now() + WAIT,
    }
}

#[test]
fn sound_needs_both_authorization_and_the_system_sound_setting() {
    let closed = AtomicBool::new(false);
    for sound in [Sound::Silent, Sound::Default] {
        let check = |authorized, sound_enabled| {
            banner(sound).authorized(&closed, |send| {
                send.try_send(Settings {
                    authorized,
                    sound_enabled,
                })
                .unwrap();
            })
        };
        assert_eq!(check(false, false), None);
        assert_eq!(check(false, true), None);
        assert_eq!(check(true, false), Some(Sound::Silent));
        assert_eq!(check(true, true), Some(sound));
    }
}

#[test]
fn missing_and_late_callbacks_fail_closed() {
    let mut banner = banner(Sound::Default);
    let permission = || Settings {
        authorized: true,
        sound_enabled: true,
    };
    let closed = AtomicBool::new(false);
    assert_eq!(banner.authorized(&closed, drop), None);
    assert_eq!(
        banner.authorized(&closed, |send| {
            closed.store(true, Ordering::Release);
            send.try_send(permission()).unwrap();
        }),
        None
    );

    let closed = AtomicBool::new(false);
    banner.deadline = Instant::now();
    let mut late = None;
    assert_eq!(banner.authorized(&closed, |send| late = Some(send)), None);
    assert!(late.unwrap().try_send(permission()).is_err());
}
