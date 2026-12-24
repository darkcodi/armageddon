//! Pretends to read what a bridge has from before it was connected. The plan for it, the progress
//! and the gaps are those of a real import. Only the answers are made up.
use crate::{
    backend::protocol,
    domain::*,
    history::{Answer, Asked, DAY, Trouble},
    scans::Window,
};
use armageddon_proto::ErrorCode;

/// How many windows are read in a second.
const SPEED: Time = 12;

pub(super) fn tick(s: &mut State, at: Time) {
    for i in 0..s.connections.len() {
        let c = &mut s.connections[i];
        if !c.watches.is_empty() {
            c.signed_in(at);
        }
        for n in 1..=SPEED {
            if answer(s, i, at).is_none() || ask(&mut s.connections[i], at, n).is_none() {
                break;
            }
        }
    }
}

/// Answers what was asked for, unless that isn't due yet.
fn answer(s: &mut State, i: usize, at: Time) -> Option<()> {
    let c = &mut s.connections[i];
    let Some(asked) = c.history.asked.clone() else {
        return Some(());
    };
    if asked.until > at {
        return None;
    }
    if busy(c, &asked) {
        let trouble = Trouble {
            code: ErrorCode::TooLarge,
            why: "More than 1,000 merge requests changed.".into(),
            hopeless: false,
        };
        c.import_answered(&asked.request, Answer::Partial(trouble), at);
        c.history.put_aside();
        return Some(());
    }
    let found = deliveries(c.source, &asked);
    let answer = Answer::Complete {
        from: asked.window.from,
        note: String::new(),
    };
    c.import_answered(&asked.request, answer, at);
    c.history.put_aside();
    let id = c.id;
    s.imported(id, at, found);
    Some(())
}

/// Asks for the next window. The last one of a second is answered in the next.
fn ask(c: &mut Connection, at: Time, n: Time) -> Option<()> {
    let (scope, window) = c.can_import().then(|| c.next_import(at))??;
    c.import_asked(Asked {
        request: protocol::request_id().ok()?,
        scope,
        window,
        until: at + n / SPEED,
        answered: false,
    });
    Some(())
}

/// Two days that one GitLab project can't get through, except when it is asked for them again.
fn busy(c: &Connection, asked: &Asked) -> bool {
    let Some(connected) = c.history.sort_from else {
        return false;
    };
    let crowd = Window {
        from: connected - 9 * DAY,
        to: connected - 7 * DAY,
    };
    let first = c.history.scopes.get(&asked.scope);
    c.source == Source::GitLab
        && c.watches.keys().next_back() == Some(&asked.scope)
        && first.is_some_and(|past| past.requests > 5)
        && asked.window.from < crowd.to
        && crowd.from < asked.window.to
}

fn deliveries(source: Source, asked: &Asked) -> Vec<Delivery> {
    let texts: [(&str, &str); 4] = match source {
        Source::Slack => [
            ("Maya Chen in #payments", "The retry change is on staging."),
            (
                "Sam Patel in #payments",
                "Which release has the new timeout?",
            ),
            (
                "Priya Rao in #billing",
                "The last exports match the ledger.",
            ),
            ("Jon Lee in #sdk", "I’ve started on the 2.4 changelog."),
        ],
        Source::Jira => [
            ("PAY-398  ·  Duplicate charges", "Moved to In review."),
            (
                "SDK-84  ·  Paginated invoices",
                "Alex added the acceptance test.",
            ),
            (
                "SEARCH-121  ·  Ranking weights",
                "Priority changed to Medium.",
            ),
            (
                "AUTH-57  ·  Session migration",
                "Blocked until the staging run.",
            ),
        ],
        Source::Sentry => [
            ("PAY-377  ·  TimeoutError", "12 events in release 3.16."),
            ("API-790  ·  KeyError", "Resolved in release 3.17."),
            ("PAY-402  ·  ConnectionReset", "First seen in release 3.17."),
            ("API-811  ·  ValueError", "3 events from one customer."),
        ],
        Source::Splunk => [
            ("Checkout latency", "p95 is at 790 ms."),
            ("Checkout latency", "p95 is at 840 ms."),
            ("Payments 5xx", "3 requests failed in 5 minutes."),
            ("Payments 5xx", "11 requests failed in 5 minutes."),
        ],
        _ => [
            (
                "Jon Lee on !271",
                "Can this share the client’s retry budget?",
            ),
            (
                "Merge request !265 merged",
                "Keep webhook signatures in order.",
            ),
            ("Pipeline #7102 failed", "test_export timed out."),
            ("Sam Patel opened !259", "Move sessions to the new store."),
        ],
    };
    let Window { from, to } = asked.window;
    let place: Time = asked.scope.bytes().map(Time::from).sum();
    let step = 7 * 3600 + place % 3600;
    let times = (from.div_euclid(step) + 1..).map(|n| n * step);
    let times = times.take_while(|at| *at < to);
    times
        .map(|at| {
            let pick = (at / step + place).rem_euclid(4) as usize;
            let (title, body) = texts[pick];
            Delivery {
                key: format!("{}:{at}", asked.scope),
                scope: asked.scope.clone(),
                title: title.into(),
                body: body.into(),
                at,
                ..Default::default()
            }
        })
        .collect()
}
