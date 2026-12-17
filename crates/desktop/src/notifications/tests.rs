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
    drop(banners);
    release.send(()).unwrap();
    assert_eq!(seen.recv_timeout(WAIT).unwrap(), "false");
    assert_eq!(
        seen.recv_timeout(WAIT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
}

#[test]
fn refused_missing_and_late_callbacks_fail_closed() {
    let mut banner = Banner {
        title: TITLE.into(),
        body: BODY.into(),
        deadline: Instant::now() + WAIT,
    };
    let closed = AtomicBool::new(false);
    assert!(banner.authorized(&closed, |send| send.try_send(true).unwrap()));
    assert!(!banner.authorized(&closed, |send| send.try_send(false).unwrap()));
    assert!(!banner.authorized(&closed, drop));
    assert!(!banner.authorized(&closed, |send| {
        closed.store(true, Ordering::Release);
        send.try_send(true).unwrap();
    }));

    let closed = AtomicBool::new(false);
    banner.deadline = Instant::now();
    let mut late = None;
    assert!(!banner.authorized(&closed, |send| late = Some(send)));
    assert!(late.unwrap().try_send(true).is_err());
}
