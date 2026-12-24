use super::*;
use crate::domain::{Coverage, Registration, Source};
use serde_json::json;

const NOW: Time = 1000 * DAY;

fn win(from: Time, to: Time) -> Window {
    Window { from, to }
}
fn id(n: usize) -> RequestId {
    RequestId::try_from(format!("req_{n:026}").as_str()).unwrap()
}
fn hello(places: &[&str], limits: serde_json::Value) -> Hello {
    let scopes: Vec<_> = places
        .iter()
        .map(|id| json!({"id":id,"kind":"room","label":format!("Room {id}")}))
        .collect();
    serde_json::from_value(json!({
        "protocol":"1.0","bridge":{"name":"Mock","version":"1"},"base_url":"http://127.0.0.1:8888",
        "system":"echo","account":{"id":"alice"},"state":"ok","scopes":scopes,"event_kinds":[],
        "action_kinds":[{"kind":"test.echo","label":"Test"}],
        "request_kinds":[{"kind":"test.ping"},{"kind":"history"}],"limits":limits
    }))
    .unwrap()
}
/// A bridge that signs in now and watches these places.
fn connect(places: &[&str], wanted: Lookback) -> Connection {
    let mut c = Connection {
        id: 1,
        name: "Mock".into(),
        source: Source::Protocol,
        account: "alice".into(),
        enabled: true,
        interval: 5,
        history: History {
            wanted,
            ..Default::default()
        },
        wire: Some(Box::new(Registration {
            online: true,
            ..Default::default()
        })),
        ..Default::default()
    };
    watch(&mut c, places, NOW);
    c.signed_in(NOW);
    c
}
fn watch(c: &mut Connection, places: &[&str], at: Time) {
    c.scopes = places.iter().map(|&s| s.into()).collect();
    c.wire.as_mut().unwrap().hello = Some(hello(places, json!({})));
    c.prepare_scans(at, false);
}
fn limit(c: &mut Connection, seconds: Time) {
    let limits = json!({"history_seconds":seconds});
    c.wire.as_mut().unwrap().hello.as_mut().unwrap().limits =
        serde_json::from_value(limits).unwrap();
}
fn trouble(code: ErrorCode) -> Trouble {
    Trouble {
        why: format!("It said {code}."),
        code,
        hopeless: false,
    }
}
fn complete(w: Window) -> Answer {
    Answer::Complete {
        from: w.from,
        note: String::new(),
    }
}
/// Asks for the next window, without an answer yet.
fn ask(c: &mut Connection, at: Time) -> Option<Asked> {
    let (scope, window) = c.next_import(at)?;
    let past = c.history.scopes.values().map(|p| p.requests as usize);
    let asked = Asked {
        request: id(past.sum::<usize>() + 1000 * c.history.late.len()),
        scope,
        window,
        until: at + PATIENCE + GRACE,
        answered: false,
    };
    c.import_asked(asked.clone());
    Some(asked)
}
/// Runs an import until nothing is left to ask for, and returns what was asked for. Waits for
/// whatever is due later.
fn run(c: &mut Connection, answer: impl Fn(&str, Window) -> Answer) -> Vec<(String, Window)> {
    let (mut at, mut all) = (NOW, vec![]);
    loop {
        if let Some(asked) = ask(c, at) {
            c.import_answered(&asked.request, answer(&asked.scope, asked.window), at);
            c.history.put_aside();
            all.push((asked.scope, asked.window));
        } else {
            let due = c.history.scopes.values().map(|p| p.due);
            let Some(next) = due.filter(|due| *due > at).min() else {
                return all;
            };
            at = next;
        }
        assert!(all.len() < 10_000, "endless: {:?}", all.last());
    }
}
/// What the bridge has read in its own scans.
fn scanned(c: &mut Connection, scope: &str, window: Window) {
    let report = Coverage {
        scope: scope.into(),
        window: Some(window),
        at: window.to,
        ..Default::default()
    };
    c.record_scans(vec![report], window.to);
}
fn state(c: &Connection) -> Progress {
    c.import_summary(NOW).state
}
fn place(c: &Connection, n: usize) -> Place {
    c.import_summary(NOW).places[n].clone()
}

#[test]
fn both_dates_are_set_once_when_the_bridge_connects() {
    let mut c = connect(&["a"], Lookback::Days(30));
    let dates = |c: &Connection| (c.history.from, c.history.sort_from);
    assert_eq!(dates(&c), (Some(NOW - 30 * DAY), Some(NOW)));
    assert_eq!(c.watches["a"].watched_since(), NOW);
    // Other hellos follow, and the choice for the next connection doesn't matter any more.
    c.history.wanted = Lookback::Days(90);
    for day in 1..4 {
        watch(&mut c, &["a"], NOW + day * DAY);
        c.signed_in(NOW + day * DAY);
        assert_eq!(dates(&c), (Some(NOW - 30 * DAY), Some(NOW)));
    }
    assert_eq!(state(&c), Progress::Running(0.));
}

#[test]
fn from_now_on_asks_for_nothing() {
    let mut c = connect(&["a", "b"], Lookback::Now);
    assert_eq!(c.history.from, Some(NOW));
    assert_eq!(c.history.sort_from, Some(NOW));
    assert_eq!(c.next_import(NOW), None);
    assert_eq!(state(&c), Progress::NotAsked);
    // Not for a place that is added later either.
    watch(&mut c, &["a", "b", "c"], NOW + DAY);
    assert_eq!(c.next_import(NOW + DAY), None);
    assert_eq!(state(&c), Progress::NotAsked);
}

#[test]
fn a_date_of_ones_own_is_kept_within_reason() {
    assert_eq!(Lookback::Since(NOW - 5).from(NOW), Some(NOW - 5));
    assert_eq!(Lookback::Since(-7).from(NOW), Some(0));
    assert_eq!(Lookback::Since(NOW).from(NOW), None);
    let mut c = connect(&["a"], Lookback::Now);
    assert!(c.import(Lookback::Since(NOW + DAY), NOW).is_err());
    assert_eq!(c.history.from, Some(NOW));
    assert!(!c.history.running);
}

#[test]
fn windows_come_newest_first_across_all_places() {
    let mut c = connect(&["a", "b"], Lookback::Days(3));
    let asked = run(&mut c, |_, w| complete(w));
    let day = |scope: &str, n| (scope.to_owned(), win(NOW - (n + 1) * DAY, NOW - n * DAY));
    let wanted = [0, 1, 2].map(|n| [day("a", n), day("b", n)]).concat();
    assert_eq!(asked, wanted);
    assert_eq!(state(&c), Progress::Complete);
    let summary = c.import_summary(NOW);
    assert_eq!(summary.since, Some(NOW - 3 * DAY));
    assert_eq!(summary.places[1].label, "Room b");
    assert_eq!(summary.places[1].fraction, 1.);
    assert!(!summary.can_retry());
}

#[test]
fn only_one_window_is_asked_for_at_a_time() {
    let mut c = connect(&["a", "b"], Lookback::Days(3));
    let asked = ask(&mut c, NOW).unwrap();
    assert_eq!(c.next_import(NOW), None);
    // The report comes before the end of the request. Only then is the bridge free.
    c.import_answered(&asked.request, complete(asked.window), NOW + 5);
    assert_eq!(c.next_import(NOW), None);
    assert_eq!(c.history.asked.as_ref().unwrap().until, NOW + 5 + GRACE);
    assert_eq!(c.history.put_aside(), None);
    assert_eq!(c.next_import(NOW).unwrap().0, "b");
}

#[test]
fn a_bridge_names_the_longest_window_that_it_takes() {
    let mut c = connect(&["a"], Lookback::Days(30));
    limit(&mut c, 10 * DAY);
    let asked = run(&mut c, |_, w| complete(w));
    assert_eq!(asked.len(), 3);
    assert!(asked.iter().all(|(_, w)| w.to - w.from == 10 * DAY));

    let mut c = connect(&["a"], Lookback::Since(NOW - 3000));
    limit(&mut c, 600);
    assert_eq!(run(&mut c, |_, w| complete(w)).len(), 5);
}

#[test]
fn an_extension_asks_only_for_the_missing_period() {
    let mut c = connect(&["a"], Lookback::Days(30));
    run(&mut c, |_, w| complete(w));
    c.import(Lookback::Days(90), NOW + DAY).unwrap();
    let from = NOW + DAY - 90 * DAY;
    assert_eq!(c.history.from, Some(from));
    assert_eq!(c.history.sort_from, Some(NOW));
    let asked = run(&mut c, |_, w| complete(w));
    assert_eq!(asked[0].1, win(NOW - 31 * DAY, NOW - 30 * DAY));
    assert_eq!(asked.last().unwrap().1.from, from);
    assert_eq!(asked.len(), 59);
    // The date never moves forward.
    c.import(Lookback::Days(7), NOW + DAY).unwrap();
    assert_eq!(c.history.from, Some(from));
    assert_eq!(c.next_import(NOW), None);
    assert_eq!(state(&c), Progress::Complete);
}

#[test]
fn what_scans_have_read_is_not_asked_for() {
    let mut c = connect(&["a"], Lookback::Days(2));
    let first = Coverage {
        scope: "a".into(),
        window: Some(win(NOW - 300, NOW + 60)),
        at: NOW + 60,
        ..Default::default()
    };
    c.record_scans(vec![first], NOW + 60);
    let asked = run(&mut c, |_, w| complete(w));
    assert_eq!(asked[0].1, win(NOW - 300 - DAY, NOW - 300));
    assert_eq!(state(&c), Progress::Complete);
    assert_eq!(c.watches["a"].covered, [win(NOW - 300, NOW + 60)]);
}

#[test]
fn a_window_with_too_much_in_it_is_halved_and_grows_again() {
    let mut c = connect(&["a"], Lookback::Days(30));
    // Only the newest day has more than fits into six hours.
    let asked = run(&mut c, |_, w| {
        if w.to > NOW - DAY && w.to - w.from > 6 * HOUR {
            Answer::Partial(trouble(ErrorCode::TooLarge))
        } else {
            complete(w)
        }
    });
    let hours: Vec<_> = asked.iter().map(|(_, w)| (w.to - w.from) / HOUR).collect();
    assert_eq!(hours[..7], [24, 12, 6, 6, 6, 6, 12]);
    assert!(
        hours[12..hours.len() - 1].iter().all(|h| *h == 24),
        "{hours:?}"
    );
    assert_eq!(state(&c), Progress::Complete);
}

#[test]
fn what_cant_be_narrowed_further_stays_a_gap_with_the_reason() {
    let mut c = connect(&["a"], Lookback::Days(3));
    let busy = win(NOW - DAY - 2 * HOUR, NOW - DAY - HOUR);
    let asked = run(&mut c, |_, w| {
        if w.from < busy.to && busy.from < w.to {
            Answer::Partial(trouble(ErrorCode::TooLarge))
        } else {
            complete(w)
        }
    });
    assert!(asked.iter().all(|(_, w)| w.to - w.from >= HOUR));
    assert_eq!(state(&c), Progress::Partial);
    let place = place(&c, 0);
    assert_eq!(place.since, busy.to);
    let hole: Time = place
        .gaps
        .iter()
        .map(|gap| gap.window.to - gap.window.from)
        .sum();
    assert!(hole <= 3 * HOUR, "{:?}", place.gaps);
    assert!(
        place
            .gaps
            .iter()
            .all(|gap| !gap.lost && gap.why == "It said too_large.")
    );
    assert!(place.fraction > 0.9 && place.fraction < 1.);
    assert!(c.import_summary(NOW).can_retry());
}

#[test]
fn a_place_that_is_never_complete_doesnt_take_thousands_of_requests() {
    let mut c = connect(&["a"], Lookback::Days(90));
    let asked = run(&mut c, |_, _| {
        Answer::Partial(trouble(ErrorCode::UpstreamError))
    });
    // Something else is wrong than the length, so what there is comes in long windows.
    assert!(asked.len() < 110, "{}", asked.len());
    assert_eq!(state(&c), Progress::Partial);
    let place = place(&c, 0);
    assert_eq!(place.gaps.len(), 1, "one reason, one gap: {:?}", place.gaps);
    assert_eq!(place.gaps[0].window, win(NOW - 90 * DAY, NOW));
    assert_eq!(place.fraction, 0.);
}

#[test]
fn a_limit_or_an_outage_lets_all_places_wait_and_then_stops() {
    for code in [ErrorCode::RateLimited, ErrorCode::Unavailable] {
        let mut c = connect(&["a", "b"], Lookback::Days(2));
        let first = ask(&mut c, NOW).unwrap();
        c.import_answered(&first.request, Answer::Failed(trouble(code.clone())), NOW);
        c.history.put_aside();
        assert_eq!(c.next_import(NOW + PAUSE - 1), None);
        assert_eq!(place(&c, 1).waits_until, Some(NOW + PAUSE));
        // The same window: a shorter one is no help.
        assert_eq!(c.next_import(NOW + PAUSE).unwrap().1, first.window);

        let asked = run(&mut c, |_, _| Answer::Failed(trouble(code.clone())));
        // Each place also tries one older window, in case only the first one is at fault.
        assert_eq!(asked.len(), 2 * usize::from(MOST_FAILURES + 1) - 1);
        assert_eq!(state(&c), Progress::Partial);
        assert_eq!(place(&c, 0).gaps[0].window, win(NOW - 2 * DAY, NOW));

        // It is over, and the person tries again.
        c.import(Lookback::Now, NOW).unwrap();
        assert_eq!(state(&c), Progress::Running(0.));
        assert_eq!(run(&mut c, |_, w| complete(w)).len(), 4);
        assert_eq!(state(&c), Progress::Complete);
    }
}

#[test]
fn a_window_that_always_fails_doesnt_keep_the_older_ones_away() {
    let bad = win(NOW - 2 * DAY - HOUR, NOW - 2 * DAY);
    for (code, most) in [
        (ErrorCode::Unavailable, DAY),
        // These are tried with less.
        (ErrorCode::Internal, 2 * HOUR),
        (ErrorCode::Expired, 2 * HOUR),
    ] {
        let mut c = connect(&["a"], Lookback::Days(30));
        let read = |_: &str, w: Window| {
            if bad.from < w.to && w.from < bad.to {
                Answer::Failed(trouble(code.clone()))
            } else {
                complete(w)
            }
        };
        run(&mut c, read);
        for _ in 0..2 {
            assert_eq!(state(&c), Progress::Partial);
            let gaps = place(&c, 0).gaps;
            let [gap] = &gaps[..] else {
                panic!("{code}: {gaps:?}");
            };
            assert!(gap.window.from <= bad.from && bad.to <= gap.window.to);
            let long = gap.window.to - gap.window.from;
            assert!(long <= most, "{code}: {} hours are missing", long / HOUR);
            // Only that is tried again.
            c.import(Lookback::Now, NOW).unwrap();
            let again = run(&mut c, read);
            assert!(again.iter().all(|(_, w)| w.to <= gap.window.to));
            assert!(again.iter().all(|(_, w)| gap.window.from <= w.from));
        }
        c.import(Lookback::Now, NOW).unwrap();
        run(&mut c, |_, w| complete(w));
        assert_eq!(state(&c), Progress::Complete);
    }
}

#[test]
fn a_timeout_is_tried_with_less() {
    let mut c = connect(&["a"], Lookback::Days(1));
    let asked = run(&mut c, |_, w| {
        if w.to - w.from > 6 * HOUR {
            Answer::Failed(trouble(ErrorCode::Expired))
        } else {
            complete(w)
        }
    });
    assert_eq!(asked[1].1, win(NOW - 12 * HOUR, NOW));
    assert_eq!(asked[2].1, win(NOW - 6 * HOUR, NOW));
    assert_eq!(state(&c), Progress::Complete);
}

#[test]
fn only_failed_windows_are_tried_again() {
    let mut c = connect(&["a", "b"], Lookback::Days(3));
    let bad = win(NOW - 2 * DAY, NOW - DAY);
    run(&mut c, |scope, w| {
        if scope == "a" && w.from < bad.to && bad.from < w.to {
            Answer::Failed(Trouble {
                hopeless: true,
                ..trouble(ErrorCode::UpstreamError)
            })
        } else {
            complete(w)
        }
    });
    // A place that can't be read stops at once. The others go on.
    assert_eq!(place(&c, 0).gaps[0].window, win(NOW - 3 * DAY, bad.to));
    assert_eq!(place(&c, 1).fraction, 1.);
    c.import(Lookback::Now, NOW).unwrap();
    let again = run(&mut c, |_, w| complete(w));
    assert!(
        again
            .iter()
            .all(|(scope, w)| scope == "a" && w.to <= bad.to)
    );
    assert_eq!(state(&c), Progress::Complete);
}

#[test]
fn a_service_that_has_nothing_older_settles_the_rest() {
    let mut c = connect(&["a"], Lookback::Days(30));
    let since = NOW - 5 * DAY + 100;
    let keeps = |_: &str, w: Window| Answer::Complete {
        from: since.max(w.from),
        note: "Kept for 5 days.".into(),
    };
    let asked = run(&mut c, keeps);
    assert_eq!(asked.len(), 5, "older windows aren't even asked for");
    let gap = Gap {
        window: win(NOW - 30 * DAY, since),
        why: "Kept for 5 days.".into(),
        lost: true,
    };
    let summary = c.import_summary(NOW);
    assert_eq!(summary.state, Progress::Partial);
    assert_eq!(summary.places[0].since, since);
    assert_eq!(summary.places[0].gaps, [gap]);
    assert!(!summary.can_retry());

    // Going back further asks once more, for the new period only.
    c.import(Lookback::Days(60), NOW).unwrap();
    assert_eq!(run(&mut c, keeps).len(), 1);
    assert_eq!(place(&c, 0).gaps[0].window, win(NOW - 60 * DAY, since));
    // Asked for in so many words, it is looked for again.
    c.import(Lookback::Now, NOW).unwrap();
    assert_eq!(run(&mut c, |_, w| complete(w)).len(), 56);
    assert_eq!(state(&c), Progress::Complete);
}

#[test]
fn a_window_with_nothing_left_in_it_is_lost_whole() {
    let mut c = connect(&["a"], Lookback::Days(2));
    let gone = |_: &str, w: Window| Answer::Complete {
        from: w.to + DAY,
        note: String::new(),
    };
    assert_eq!(run(&mut c, gone).len(), 1);
    let gap = &place(&c, 0).gaps[0];
    assert_eq!(gap.window, win(NOW - 2 * DAY, NOW));
    assert_eq!(gap.why, "The service has nothing older.");
    assert!(c.history.scopes["a"].covered.is_empty());
}

#[test]
fn a_restart_goes_on_where_it_was() {
    let mut c = connect(&["a"], Lookback::Days(30));
    run(&mut c, |_, w| complete(w));
    c.import(Lookback::Days(90), NOW).unwrap();
    for _ in 0..20 {
        let asked = ask(&mut c, NOW).unwrap();
        c.import_answered(&asked.request, complete(asked.window), NOW);
        c.history.put_aside();
    }
    let open = ask(&mut c, NOW).unwrap();
    let watches = c.watches.clone();
    let mut c: Connection = serde_json::from_value(json!(c)).unwrap();
    c.prepare_scans(NOW + 900, false);
    c.signed_in(NOW + 900);
    assert_eq!(c.history.asked, Some(open.clone()));
    assert_eq!(state(&c), Progress::Waiting);
    c.wire.as_mut().unwrap().online = true;
    // Nobody could answer while the app was closed, so the window is asked for as it was.
    assert!(!c.import_overdue(NOW + 60));
    assert!(c.import_overdue(NOW + 900));
    assert_eq!(c.drop_import(NOW + 900), Some(open.request.clone()));
    assert_eq!(c.next_import(NOW + 900), Some(("a".into(), open.window)));
    let rest = run(&mut c, |_, w| complete(w));
    assert_eq!(rest.len(), 40);
    assert_eq!(state(&c), Progress::Complete);
    assert_eq!(c.watches, watches);
}

#[test]
fn a_bridge_that_doesnt_answer_in_time_is_asked_for_less() {
    let mut c = connect(&["a"], Lookback::Days(30));
    let asked = ask(&mut c, NOW).unwrap();
    assert_eq!(c.drop_import(asked.until), Some(asked.request.clone()));
    assert_eq!(c.history.scopes["a"].failures, 1);
    let next = c.next_import(asked.until + PAUSE).unwrap().1;
    assert_eq!(next, win(NOW - DAY / 2, NOW));
    // Its answer comes after all, and is as good as any.
    c.import_answered(&asked.request, complete(asked.window), asked.until + 5);
    let next = c.next_import(asked.until + PAUSE).unwrap().1;
    assert_eq!(next.to, NOW - DAY);

    // A bridge that was away has had no chance.
    let asked = ask(&mut c, NOW + DAY).unwrap();
    c.wire.as_mut().unwrap().online = false;
    c.drop_import(asked.until);
    assert_eq!(c.history.scopes["a"].failures, 1);
    // Neither has one that has lost only the end of it.
    c.wire.as_mut().unwrap().online = true;
    let asked = ask(&mut c, NOW + DAY).unwrap();
    c.import_answered(&asked.request, complete(asked.window), NOW + DAY);
    assert_eq!(c.drop_import(NOW + DAY + GRACE), None);
    assert_eq!(c.history.scopes["a"].failures, 0);
}

#[test]
fn a_cancel_keeps_what_is_here_and_takes_a_late_answer() {
    let mut c = connect(&["a"], Lookback::Days(3));
    let first = ask(&mut c, NOW).unwrap();
    c.import_answered(&first.request, complete(first.window), NOW);
    c.history.put_aside();
    let second = ask(&mut c, NOW).unwrap();
    assert_eq!(c.history.cancel(), Some(second.request.clone()));
    assert_eq!(c.next_import(NOW), None);
    let summary = c.import_summary(NOW);
    assert_eq!(summary.state, Progress::Cancelled);
    assert_eq!(summary.places[0].since, NOW - DAY);
    assert_eq!(
        summary.places[0].gaps[0].window,
        win(NOW - 3 * DAY, NOW - DAY)
    );
    assert!(summary.can_retry());
    // A failure doesn't matter any more, but what was read does.
    let failed = Answer::Failed(trouble(ErrorCode::Expired));
    c.import_answered(&second.request, failed, NOW);
    assert_eq!(c.history.scopes["a"].failures, 0);
    c.import_answered(&second.request, complete(second.window), NOW);
    assert_eq!(place(&c, 0).since, NOW - 2 * DAY);
    c.import(Lookback::Now, NOW).unwrap();
    assert_eq!(run(&mut c, |_, w| complete(w)).len(), 1);
    assert_eq!(state(&c), Progress::Complete);
}

#[test]
fn a_late_answer_or_a_scan_fills_a_gap() {
    let mut c = connect(&["a"], Lookback::Days(1));
    let asked = ask(&mut c, NOW).unwrap();
    let t = Trouble {
        hopeless: true,
        ..trouble(ErrorCode::UpstreamError)
    };
    c.import_answered(&asked.request, Answer::Failed(t), NOW);
    c.history.put_aside();
    assert_eq!(state(&c), Progress::Partial);
    let half = Coverage {
        scope: "a".into(),
        window: Some(win(NOW - DAY / 2, NOW)),
        at: NOW,
        ..Default::default()
    };
    c.record_scans(vec![half], NOW);
    let gaps = place(&c, 0).gaps;
    assert_eq!(gaps.len(), 1);
    assert_eq!(gaps[0].window, win(NOW - DAY, NOW - DAY / 2));
    c.import_answered(&asked.request, complete(asked.window), NOW);
    assert_eq!(state(&c), Progress::Complete);
    assert!(place(&c, 0).gaps.is_empty());
}

#[test]
fn an_answer_can_only_speak_for_its_own_window() {
    let mut c = connect(&["a"], Lookback::Days(9));
    let asked = ask(&mut c, NOW).unwrap();
    let all = Answer::Complete {
        from: 0,
        note: String::new(),
    };
    c.import_answered(&asked.request, all.clone(), NOW);
    assert_eq!(c.history.scopes["a"].covered, [asked.window]);
    // Nobody has asked for this one.
    c.import_answered(&id(999_999), all, NOW);
    assert_eq!(c.history.scopes["a"].covered, [asked.window]);
}

#[test]
fn places_come_and_go() {
    let mut c = connect(&["a", "b"], Lookback::Days(2));
    let first = Coverage {
        scope: "b".into(),
        window: Some(win(NOW - 300, NOW + DAY)),
        at: NOW + DAY,
        ..Default::default()
    };
    c.record_scans(vec![first], NOW + DAY);
    run(&mut c, |_, w| complete(w));
    // A new place gets its past too, up to when it was added.
    watch(&mut c, &["a", "c"], NOW + DAY);
    let asked = run(&mut c, |_, w| complete(w));
    assert_eq!(asked.len(), 3);
    assert!(asked.iter().all(|(scope, _)| scope == "c"));
    assert_eq!(asked[0].1.to, NOW + DAY);
    // One that comes back only lacks the time that it was gone.
    watch(&mut c, &["a", "b", "c"], NOW + 3 * DAY);
    let asked = run(&mut c, |_, w| complete(w));
    let gone = [(NOW + 2 * DAY, NOW + 3 * DAY), (NOW + DAY, NOW + 2 * DAY)];
    assert_eq!(asked, gone.map(|(from, to)| ("b".into(), win(from, to))));
    // A window of a place that is gone isn't waited for.
    c.import(Lookback::Days(30), NOW + 3 * DAY).unwrap();
    let asked = ask(&mut c, NOW + 3 * DAY).unwrap();
    assert_eq!(asked.scope, "a");
    watch(&mut c, &["b"], NOW + 3 * DAY);
    assert!(c.import_overdue(NOW + 3 * DAY));
    assert_eq!(c.drop_import(NOW + 3 * DAY), Some(asked.request));
    assert_eq!(c.next_import(NOW + 3 * DAY).unwrap().0, "b");
}

#[test]
fn a_bridge_without_history_says_so_and_one_that_is_away_just_waits() {
    let mut c = connect(&["a"], Lookback::Days(7));
    c.enabled = false;
    assert_eq!(state(&c), Progress::Waiting);
    c.enabled = true;
    c.wire.as_mut().unwrap().hello.as_mut().unwrap().state = BridgeState::NeedsSettings;
    assert!(!c.can_import());
    assert_eq!(state(&c), Progress::Waiting);
    let mut hello = hello(&["a"], json!({}));
    hello.request_kinds = Default::default();
    c.wire.as_mut().unwrap().hello = Some(hello);
    assert!(!c.can_import());
    assert_eq!(state(&c), Progress::Unsupported);
    let refused = c.import(Lookback::Days(30), NOW).unwrap_err();
    assert_eq!(refused, "Mock can't import older events.");
    assert_eq!(c.history.from, Some(NOW - 7 * DAY));

    // Before the bridge has signed in for the first time, the choice is only kept.
    let mut c = Connection::default();
    assert_eq!(state(&c), Progress::NotAsked);
    c.import(Lookback::Days(7), NOW).unwrap();
    assert_eq!(c.history.wanted, Lookback::Days(7));
    assert_eq!(state(&c), Progress::Waiting);
    c.history.cancel();
    assert_eq!(state(&c), Progress::NotAsked);
}

#[test]
fn another_server_starts_over_with_the_same_dates() {
    let mut c = connect(&["a"], Lookback::Days(3));
    run(&mut c, |_, w| complete(w));
    c.history.scopes.get_mut("a").unwrap().events = 7;
    // Its scans have gone on for two days before it moves.
    let moved = NOW + 2 * DAY;
    scanned(&mut c, "a", win(NOW - 300, moved));
    assert_eq!(state(&c), Progress::Complete);
    let dates = (c.history.from, c.history.sort_from);
    assert_eq!(c.forget(&BTreeSet::from(["a".into()]), moved), None);
    assert_eq!(state(&c), Progress::Running(0.));
    assert_eq!(c.import_summary(NOW).since, Some(moved));
    assert_eq!(c.import_summary(NOW).events, 7);
    // They go on from there, and an import has to bring the rest.
    watch(&mut c, &["a"], moved + 60);
    scanned(&mut c, "a", win(moved - 300, moved + DAY));
    let asked = run(&mut c, |_, w| complete(w));
    assert_eq!(asked[0].1, win(moved - DAY, moved));
    assert_eq!(asked.len(), 5);
    assert_eq!(state(&c), Progress::Complete);
    // Sorting starts where it did.
    assert_eq!(dates, (c.history.from, c.history.sort_from));
    assert_eq!(c.watches["a"].watched_since(), NOW);
    assert_eq!(place(&c, 0).sort_from, NOW);
}

#[test]
fn only_the_places_that_read_something_else_start_over() {
    let mut c = connect(&["a", "b"], Lookback::Days(3));
    let first = ask(&mut c, NOW).unwrap();
    c.import_answered(&first.request, complete(first.window), NOW);
    c.history.put_aside();
    let open = ask(&mut c, NOW).unwrap();
    assert_eq!((first.scope.as_str(), open.scope.as_str()), ("a", "b"));
    // The answers to what was asked before don't count for it.
    let edited = BTreeSet::from(["a".into()]);
    assert_eq!(c.forget(&edited, NOW + HOUR), None);
    assert_eq!(c.history.request(&first.request), None);
    assert_eq!(c.history.asked, Some(open.clone()));
    let edited = BTreeSet::from(["b".into()]);
    assert_eq!(c.forget(&edited, NOW + HOUR), Some(open.request.clone()));
    assert_eq!(c.history.request(&open.request), None);
    run(&mut c, |_, w| complete(w));

    // It isn't watched for a while. When it is back, its scans count from the change on.
    scanned(&mut c, "a", win(NOW, NOW + 2 * DAY));
    let edited = BTreeSet::from(["a".into()]);
    c.forget(&edited, NOW + DAY);
    watch(&mut c, &["b"], NOW + 2 * DAY);
    let kept = [win(NOW + DAY, NOW + 2 * DAY)];
    assert_eq!(c.history.scopes["a"].covered, kept);
    watch(&mut c, &["a", "b"], NOW + 3 * DAY);
    let asked = run(&mut c, |_, w| complete(w));
    assert!(asked.iter().all(|(scope, _)| scope == "a"));
    let days: Time = asked.iter().map(|(_, w)| w.to - w.from).sum();
    assert_eq!(days, 5 * DAY);
    assert_eq!(state(&c), Progress::Complete);
}

#[test]
fn a_bridge_that_has_new_settings_is_asked_once_it_has_said_hello() {
    let mut c = connect(&["a"], Lookback::Days(3));
    c.wire.as_mut().unwrap().edited = true;
    assert!(!c.can_import());
    assert_eq!(state(&c), Progress::Waiting);
    c.wire.as_mut().unwrap().edited = false;
    assert!(c.can_import());
}

#[test]
fn the_number_of_requests_is_bounded() {
    let mut c = connect(&["a"], Lookback::Since(0));
    limit(&mut c, 600);
    let asked = run(&mut c, |_, w| complete(w));
    assert_eq!(asked.len(), MOST_REQUESTS as usize);
    let gap = &place(&c, 0).gaps[0];
    assert!(!gap.lost && gap.window.from == 0, "{gap:?}");
    c.import(Lookback::Now, NOW).unwrap();
    assert!(c.next_import(NOW).unwrap().1.to < NOW - 1_000_000);
    // Only the last requests are remembered.
    assert_eq!(c.history.late.len(), KEPT);
}

#[test]
fn a_service_that_keeps_just_as_long_as_was_asked_for_leaves_no_gap() {
    let run_with = |lost: Time| {
        let mut c = connect(&["all"], Lookback::Days(90));
        let kept = NOW - 90 * DAY + lost;
        run(&mut c, |_, w| Answer::Complete {
            from: w.from.max(kept.min(w.to)),
            note: "It keeps 90 days.".into(),
        });
        (c.import_summary(NOW), kept)
    };
    // The oldest window is read an hour after the person asked.
    let (summary, kept) = run_with(HOUR);
    assert_eq!(summary.state, Progress::Complete);
    assert!(summary.places[0].gaps.is_empty());
    assert_eq!(summary.since, Some(kept), "the date is still the true one");
    // A week is worth a word.
    let (summary, kept) = run_with(7 * DAY);
    assert_eq!(summary.state, Progress::Partial);
    let gap = &summary.places[0].gaps[..];
    assert!(matches!(gap, [gap] if gap.lost && gap.window.to == kept));
}
