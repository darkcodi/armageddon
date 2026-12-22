//! A bridge looks at a few of its places at a time. The others wait for their turn, and a
//! healthy one says nothing about it.
use super::*;

const PLACES: [&str; 5] = ["mentions", "dms", "C1", "C2", "C3"];
const BEHIND: [&str; 1] = ["Jira is behind"];

/// A bridge with five places after a weekend, with this many scans that had failed before it.
struct Monday {
    app: Engine,
    _dir: tempfile::TempDir,
}
impl Monday {
    fn new(failures: u8) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut app = jira(dir.path());
        let mut hello = hello("ok", "alice");
        let place = hello["scopes"][0].clone();
        let places = PLACES.iter().map(|id| {
            let mut place = place.clone();
            place["id"] = json!(id);
            place
        });
        hello["scopes"] = places.collect();
        push(&mut app, "/v1/hello", hello);
        let friday = now() - 62 * 3600;
        for place in PLACES {
            watch(&mut app, place, "watched_since", friday - 60);
            let covered = json!([{"from":friday - 60,"to":friday}]);
            watch(&mut app, place, "covered", covered);
            watch(&mut app, place, "failures", failures);
            watch(&mut app, place, "next_due", friday + 300);
        }
        Self { app, _dir: dir }
    }
    /// The bridge had a look at a place: at its next hours, or it couldn't.
    fn scan(&mut self, place: &str, hours: Option<i64>) {
        let watch = &self.app.state.connections[0].watches[place];
        let from = watch.covered.last().unwrap().to;
        let time = |at| jiff::Timestamp::from_second(at).unwrap();
        let mut report = json!({
            "scan_id":p::ScanId::try_from(format!("scan_{:.26}", uuid::Uuid::new_v4().simple())).unwrap(),
            "scope":place,"window":{"from":time(from),"to":time((from + hours.unwrap_or(1) * 3600).min(now()))},
            "status":"complete","events":0,"started_at":time(now()),"finished_at":time(now())
        });
        if hours.is_none() {
            report["status"] = json!("failed");
            report["error"] = json!({"code":"unavailable","message":"No route to host"});
        }
        let before = watch.clone();
        push(&mut self.app, "/v1/scans", json!({"scans":[report]}));
        assert_ne!(self.app.state.connections[0].watches[place], before);
    }
    fn lines(&mut self, seconds: u64) -> Vec<String> {
        lines(&mut self.app, seconds)
    }
    fn condition(&self) -> crate::domain::Condition {
        self.app.state.connections[0].condition(now())
    }
}

#[test]
fn places_that_wait_for_their_turn_are_no_problem() {
    // Also if the network was gone before the app was closed.
    for failures in [0, 3] {
        let mut w = Monday::new(failures);
        assert!(w.lines(0).is_empty());
        let mut seconds = 0;
        for turn in PLACES.chunks(3) {
            for _ in 0..6 {
                seconds += 40;
                for place in turn {
                    w.scan(place, Some(12));
                }
                let lines = w.lines(seconds);
                assert!(lines.is_empty(), "{failures} failures, {seconds} s");
            }
        }
        assert_eq!(w.condition(), crate::domain::Condition::Connected);
    }
}

#[test]
fn a_place_that_no_longer_gets_a_turn_is_one() {
    let mut w = Monday::new(0);
    assert!(w.lines(0).is_empty());
    for seconds in [30, 60, 90] {
        w.scan("dms", Some(1));
        assert!(w.lines(seconds).is_empty());
    }
    // Now nothing moves any more.
    assert!(w.lines(200).is_empty());
    assert_eq!(w.lines(215), BEHIND);
}

#[test]
fn a_place_that_keeps_failing_is_one_while_others_catch_up() {
    let mut w = Monday::new(3);
    assert!(w.lines(0).is_empty());
    let mut shown = None;
    for step in 1..=30 {
        w.scan("dms", Some(1));
        w.scan("C1", Some(2));
        // Its first turn comes a bit later.
        if step % 4 == 0 {
            w.scan("mentions", None);
        }
        if !w.lines(step * 10).is_empty() {
            shown = Some(step * 10);
            break;
        }
    }
    // Two minutes from its first failure, not from the last.
    assert!(matches!(shown, Some(150..=170)), "{shown:?}");
}

#[test]
fn one_scan_that_fails_after_waking_up_is_no_problem() {
    // The network needs a moment longer than the bridge.
    let mut w = Monday::new(0);
    assert!(w.lines(0).is_empty());
    for place in PLACES {
        w.scan(place, None);
    }
    for seconds in [20, 150, 290] {
        assert!(w.lines(seconds).is_empty(), "{seconds} s");
    }
    for place in PLACES {
        w.scan(place, Some(70));
    }
    assert!(w.lines(320).is_empty());
    assert_eq!(w.condition(), crate::domain::Condition::Connected);

    // The next try never comes.
    let mut w = Monday::new(0);
    w.scan("dms", None);
    watch(&mut w.app, "dms", "next_due", now());
    assert!(w.lines(0).is_empty());
    assert_eq!(w.lines(LONG), BEHIND);
    // Shown once, it stays when a scan fails at last.
    w.scan("dms", None);
    for seconds in [160, 170, 180] {
        assert_eq!(w.lines(seconds), BEHIND, "{seconds} s");
    }
}
