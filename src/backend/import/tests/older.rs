//! What v0.3.0 knew of an item is older than anything that is known here.
use super::*;
use crate::backend::import::Import;

const JIRA: Id = 1;
const GITLAB: Id = 2;
const OTHER_JIRA: Id = 3;

fn state(rows: impl IntoIterator<Item = (Id, &'static str, serde_json::Value)>) -> State {
    let mut s = State::default();
    for id in [JIRA, GITLAB, OTHER_JIRA] {
        s.connections.push(Connection {
            id,
            account: "me".into(),
            ..Default::default()
        });
    }
    s.next = OTHER_JIRA;
    for (connection, item, fields) in rows {
        let id = s.id();
        s.events.push(Event {
            id,
            connection,
            data: Delivery {
                key: format!("{item}:{fields}"),
                target: json!({"object":item,"v1":{"subject":item,"fields":fields}}),
                ..Default::default()
            },
            ..Default::default()
        });
    }
    s
}

fn import(s: &mut State, old: State) {
    let same = [JIRA, GITLAB, OTHER_JIRA].map(|id| (id, id, "me".to_owned()));
    s.import(Import {
        state: old,
        same: same.into(),
        notice: String::new(),
    })
    .unwrap();
}

#[test]
fn an_old_commit_or_status_counts_only_for_what_nothing_here_tells() {
    let mut s = state([
        (JIRA, "jira:issue:PAY-1", json!({"status":"Done"})),
        (JIRA, "jira:issue:PAY-2", json!({"status":""})),
        (GITLAB, "gitlab:mr:pay/api!3", json!({"head_sha":"b"})),
        (OTHER_JIRA, "jira:issue:PAY-4", json!({"status":"Done"})),
    ]);
    let old = state([
        (JIRA, "jira:issue:PAY-1", json!({"status":"To Do"})),
        (JIRA, "jira:issue:PAY-1", json!({"status":"Open"})),
        (JIRA, "jira:issue:PAY-2", json!({"status":"To Do"})),
        (GITLAB, "gitlab:mr:pay/api!3", json!({"head_sha":"a"})),
        (JIRA, "jira:issue:PAY-4", json!({"status":"To Do"})),
    ]);
    let count = s.events.len();
    import(&mut s, old);
    let older = |e: &Event| [0, 1].map(|field| e.moved[field] == Some((0, String::new())));
    let older: Vec<_> = s.events[count..].iter().map(older).collect();
    let (commit, status, none) = ([true, false], [false, true], [false, false]);
    assert_eq!(older, [status, status, none, commit, none]);
}

/// Approvals and bridges wait for it.
#[test]
fn a_long_history_joins_another_one_quickly() {
    let comment = |n: usize| {
        (
            GITLAB,
            "gitlab:mr:pay/api!3",
            json!({"head_sha":n.to_string()}),
        )
    };
    let mut s = state((0..10_000).map(comment));
    let old = state((10_000..20_000).map(comment));
    let start = Instant::now();
    import(&mut s, old);
    let took = start.elapsed();
    assert!(took < Duration::from_secs(5), "{took:?}");
    assert_eq!(s.events.len(), 20_000);
}
