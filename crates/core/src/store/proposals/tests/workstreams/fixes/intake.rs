use super::*;
use crate::store::{TriageWrite, events::last_change};

fn stage(s: &Store, seq: i64) -> String {
    s.connection()
        .query_row("SELECT stage FROM fix_intake WHERE seq=?1", [seq], |r| {
            r.get(0)
        })
        .unwrap()
}

fn triage(s: &mut Store) -> bool {
    let write = TriageWrite {
        at: ts("09:00"),
        through: last_change(s.connection()).unwrap(),
        events: vec![],
        record: "opaque".into(),
    };
    s.record_triage_with_work(&write, |_| false).unwrap().fixes
}
fn ready() -> (Store, i64) {
    let mut s = prepare();
    choose(&mut s, "one");
    s.begin_intake().unwrap();
    let seq = report(&mut s);
    assert_eq!(stage(&s, seq), "intake");
    assert!(triage(&mut s));
    assert_eq!(stage(&s, seq), "work");
    (s, seq)
}

#[test]
fn the_commit_of_the_actual_pipeline_range_alone_promotes_the_pair() {
    let (mut s, seq) = ready();
    report(&mut s);
    assert_eq!(stage(&s, seq), "work");
    assert_eq!(count(&s, "fix_intake"), 1);
    assert_eq!(count(&s, "requests"), 0);
}
