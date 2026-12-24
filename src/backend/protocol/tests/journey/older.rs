//! Phase 6: what a link leads to from before anything was imported.
use super::*;

const LINK: &str = "https://gitlab.example.com/pay/api/-/merge_requests/77";
const OLD: [&str; 3] = [
    "gitlab:mr:pay/api!77",
    "gitlab:note:pay/api!77:701",
    "jira:issue:PAY-88",
];

/// A merge request of four months ago, its ticket and what was said about it, and a link to it
/// from last week. Returns the old discussion.
fn long_ago(home: &mut Home) -> String {
    story(home);
    let mut g = home.gitlab.lock().unwrap();
    g.mr(77, 12, &[], "First try at a retry budget", 119 * DAY);
    g.describe(77, "For PAY-88", 120 * DAY);
    g.note(
        77,
        701,
        12,
        119 * DAY,
        "This broke idempotency, so we reverted it",
    );
    drop(g);
    let mut j = home.jira.lock().unwrap();
    j.issue("PAY-88", "Refunds get lost", "", "dana", 121 * DAY);
    j.close("PAY-88", "dana", 118 * DAY);
    drop(j);
    let old = home.slack.say(
        PAYMENTS,
        "alex",
        119 * DAY,
        "PAY-88 is reverted, two refunds were lost",
    );
    let link = format!("We tried this before: <{LINK}|the first budget>");
    home.slack.say(PAYMENTS, "zed", 5 * DAY, &link);
    old
}
/// How far each bridge has read by itself, and what it was asked to import.
fn covered(s: &State) -> Vec<Value> {
    let all = s.connections.iter().map(|c| {
        let read = c.watches.iter().map(|(scope, w)| {
            let covered: Vec<_> = w.covered.iter().map(|w| w.from).collect();
            json!([scope, w.watched_since(), covered])
        });
        let summary = c.import_summary(now());
        let places = summary.places.iter().map(|p| json!([p.id, p.since]));
        json!([
            read.collect::<Vec<_>>(),
            c.history,
            places.collect::<Vec<_>>()
        ])
    });
    all.collect()
}
/// Follows the link to the merge request, from there to its ticket and to what was said.
fn plan(home: &Home, [gitlab, slack, jira]: [Id; 3]) {
    home.plan(&format!(
        r##"
if role == "Hat": return note("search", call("events_search", query="broke idempotency"))
if role == "Lead": return note("lead", [task, data["events"]])
if first:
    note("look_up", data["look_up"])
    note("asked", read({gitlab}, "thread", item=data["look_up"][0]["ref"]))
    return "I asked GitLab for !77."
found = [e["id"] for a in answers() if isinstance(a, dict) for e in a.get("events", [])]
note("found", found)
if not review["drafts"]:
    edit(dict(op="create", title="Retry budget, first try", events=found, why="Linked from #payments", sure=True, state="completed", state_because="It was reverted"))
    note("asked", read({jira}, "thread", item="jira:issue:PAY-88"))
    note("asked", read({slack}, "search", body="PAY-88"))
elif found:
    note("added", edit(dict(op="add", draft=review["drafts"][0]["draft"], events=found, why="Names PAY-88", sure=True)))
"##
    ));
}

/// The release check, as far as everything may be read.
#[test]
fn a_link_leads_to_a_merge_request_of_four_months_ago() {
    if !alone("older::a_link_leads_to_a_merge_request_of_four_months_ago") {
        return;
    }
    let mut talk = String::new();
    let (mut home, ids) = Home::at_work(Lookback::Days(30), |home| talk = long_ago(home));
    let old = || OLD.into_iter().chain([talk.as_str()]);
    assert!(old().all(|key| !home.has(key)));
    let before = covered(home.state());
    plan(&home, ids);
    home.send(Command::FindRelated {
        stream: None,
        text: format!("Everything about {LINK}"),
    });
    home.quiet();
    assert_eq!(home.review().stage, Stage::Ready);
    let d = home.draft("Retry budget, first try");
    for key in old() {
        let e = home.event(key);
        assert!(!e.pending && !e.imported && e.links.is_empty(), "{e:?}");
        let row = d.evidence.iter().find(|row| row.event == e.id);
        assert!(row.is_some_and(|row| row.included), "{key}");
    }
    // The bridges have everything of the last thirty days, and nothing of what was before.
    assert_eq!(covered(home.state()), before);
    for c in &home.state().connections {
        let from = c.history.from.unwrap();
        let note = format!("{} has nothing from before ", c.name);
        let missing = &home.review().missing;
        assert!(
            missing.iter().any(|line| line.starts_with(&note)),
            "{missing:?}"
        );
        assert!((29 * DAY..31 * DAY).contains(&(now() - from)));
    }
    // It is there for the chat as well, and a second scan doesn't take it for news.
    home.send(Command::Send {
        stream: 0,
        text: "Why was the first budget reverted?".into(),
        events: vec![],
    });
    home.quiet();
    assert!(
        home.notes("search")
            .pop()
            .unwrap()
            .contains("so we reverted it")
    );
    home.scan();
    assert!(home.pending().is_empty());

    let (id, revision) = (home.review().id, home.review().revision);
    let draft = home.review().drafts[0].id;
    let changes = vec![discovery::Change::Select { draft, on: true }];
    if !home.review().drafts[0].selected {
        home.send(Command::EditReview {
            id,
            revision,
            changes,
        });
    }
    let revision = home.review().revision;
    home.send(Command::ConfirmReview { id, revision });
    home.quiet();
    let stream = home.state().streams[0].id;
    assert!(old().all(|key| home.event(key).links == [stream]));
    assert_eq!(home.notes("lead").len(), 1);
    assert!(home.notes("lead")[0].contains("so we reverted it"));
    assert!(home.gitlab.lock().unwrap().posts.is_empty());

    // An import that comes by later leaves them as they are, and brings the months in between.
    let count = home.state().events.len();
    for id in ids {
        home.send(Command::Import(id, Lookback::Days(125)));
    }
    home.imported();
    assert!(home.state().events.len() > count);
    assert!(home.has("gitlab:mr:pay/api!60"));
    let keys: BTreeSet<_> = home.state().events.iter().map(|e| &e.data.key).collect();
    assert_eq!(keys.len(), home.state().events.len());
    assert!(old().all(|key| home.event(key).links == [stream]));
    assert!(home.pending().is_empty() && home.notes("lead").len() == 1);
}

/// The same with one lookup that the person declines, and one that isn't allowed at all.
#[test]
fn a_denied_read_leaves_a_gap_that_the_review_names() {
    if !alone("older::a_denied_read_leaves_a_gap_that_the_review_names") {
        return;
    }
    let mut talk = String::new();
    let (mut home, ids) = Home::at_work(Lookback::Days(30), |home| talk = long_ago(home));
    let [_, slack, jira] = ids;
    home.send(Command::Policy(jira, "thread".into(), Policy::Ask));
    home.send(Command::Policy(slack, "search".into(), Policy::Never));
    let before = covered(home.state());
    let calls = home.calls();
    plan(&home, ids);
    home.send(Command::FindRelated {
        stream: None,
        text: format!("Everything about {LINK}"),
    });
    let id = home.review().id;
    home.until("a question", |s| !s.review_reads(id).is_empty());
    home.quiet();
    let s = home.state();
    let reads = s.review_reads(id);
    assert_eq!(reads.len(), 1);
    assert!(reads[0].target.contains("PAY-88"), "{}", reads[0].target);
    // The search waits for the answer, and nothing was asked for without it.
    assert_eq!(s.discovery(id).unwrap().stage, Stage::Searching);
    let decide = Command::Decide {
        id: reads[0].id,
        revision: reads[0].revision,
        approve: false,
    };
    assert_eq!(home.calls()[1..], calls[1..]);
    home.send(decide);
    home.quiet();
    assert_eq!(home.review().stage, Stage::Ready);
    let missing = &home.review().missing;
    let says = |words: &str| missing.iter().any(|line| line.contains(words));
    assert!(says("You declined to look up"), "{missing:?}");
    assert!(
        says("PAY-88") && says("GitLab has nothing from before"),
        "{missing:?}"
    );
    assert!(home.has(OLD[0]) && home.has(OLD[1]));
    assert!(!home.has(OLD[2]) && !home.has(&talk));
    let asked = home.notes("asked");
    assert!(asked[2].starts_with("refused:"), "{asked:?}");
    assert_eq!(home.calls()[1..], calls[1..]);
    assert_eq!(covered(home.state()), before);
}

/// The app is killed while a service is asked for something, first for a search and then for what
/// the person has asked in the review.
#[test]
fn a_crash_during_a_lookup_loses_no_request() {
    if !alone("older::a_crash_during_a_lookup_loses_no_request") {
        return;
    }
    let mut talk = String::new();
    let (mut home, [_, slack, _]) = Home::at_work(Lookback::Days(30), |home| talk = long_ago(home));
    home.plan(&format!(
        r##"
if first and data.get("candidates") and not review["drafts"]:
    c = data["candidates"][0]
    edit(make(c, title="Payments", selected=True))
def look(): return read({slack}, "search", body="refunds were lost" if "about" in json.dumps(review.get("talk")) else "PAY-88")
if first: note("asked", look())
elif isinstance(answers()[-1], str):
    note("failed", answers()[-1])
    note("again", look())
else: note("found", [e["id"] for e in answered()["events"]])
"##
    ));
    home.send(Command::FindRelated {
        stream: None,
        text: "PAY-421".into(),
    });
    let id = home.review().id;
    home.quiet();
    assert_eq!(home.review().stage, Stage::Ready);
    assert!(home.has(&talk));

    for (n, search) in [true, false].into_iter().enumerate() {
        home.flag("slack-hangs", true);
        let revision = home.review().revision;
        home.send(match search {
            true => Command::WidenReview {
                id,
                revision,
                from: 0,
            },
            false => Command::AskReview {
                id,
                text: "What was PAY-88 about?".into(),
            },
        });
        home.until("a lookup", |s| {
            let sent = |p: &&Proposal| p.status == Status::Sending && p.payload["wire"].is_object();
            s.review_busy(id) && s.review_turn(id).is_none() && s.proposals.iter().any(|p| sent(&p))
        });
        let found = home.notes("found").len();
        home.crash();
        home.flag("slack-hangs", false);
        // The agent hears that nobody will answer, and goes on with the request by itself.
        assert!(home.state().review_busy(id));
        home.until("the bridges", |s| s.connections.iter().all(protocol::ready));
        home.quiet();
        let failed = home.notes("failed");
        assert_eq!(failed.len(), n + 1);
        assert!(
            failed[n].contains("was closed before the answer came"),
            "{failed:?}"
        );
        assert!(home.notes("again")[n].contains("proposal_id"));
        assert_eq!(home.notes("found").len(), found + 1);
        assert_eq!(home.review().stage, Stage::Ready, "{search}");
        assert_eq!(home.review().drafts.len(), 1);
    }
}
