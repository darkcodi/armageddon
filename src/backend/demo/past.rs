//! The two weeks before the demo opens, as an import has brought them: work that the Sorting Hat
//! can discover, in the form in which the bridges send it.
use crate::{domain::*, history::Gap, scans::Window};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const DAY: Time = 86_400;
const ME: &str = "Alex Reed";

/// What happened, and how long before the demo opens: the day, and the minute of that day.
struct Row {
    source: Source,
    days: Time,
    minutes: Time,
    who: &'static str,
    /// The thread, issue or merge request.
    item: &'static str,
    kind: &'static str,
    text: &'static str,
    refs: &'static [&'static str],
}

/// Merge requests and issues: the reference, title, author and state.
const ITEMS: [(&str, &str, &str, &str); 9] = [
    (
        "acme/payments!306",
        "Give each retry its own idempotency key",
        ME,
        "opened",
    ),
    (
        "acme/payments!301",
        "Stop charging twice after a timeout",
        ME,
        "merged",
    ),
    (
        "acme/accounts!221",
        "Replace service passwords with OAuth",
        ME,
        "opened",
    ),
    (
        "acme/accounts!214",
        "Read client secrets from the vault",
        ME,
        "merged",
    ),
    (
        "acme/web!298",
        "Limit requests to the public API",
        "Jon Lee",
        "opened",
    ),
    (
        "acme/docs!88",
        "Describe the new deploy steps",
        ME,
        "merged",
    ),
    (
        "PAY-448",
        "Customers are charged twice",
        "Maya Chen",
        "In Progress",
    ),
    (
        "AUTH-72",
        "Move service logins to OAuth",
        "Priya Rao",
        "In Progress",
    ),
    ("DOC-18", "Update the deployment guide", ME, "Done"),
];

const ROWS: &[Row] = {
    use Source::{GitLab, Jira, Slack};
    const fn row(
        source: Source,
        (days, minutes): (Time, Time),
        who: &'static str,
        item: &'static str,
        kind: &'static str,
        text: &'static str,
        refs: &'static [&'static str],
    ) -> Row {
        Row {
            source,
            days,
            minutes,
            who,
            item,
            kind,
            text,
            refs,
        }
    }
    const PAY: &[&str] = &["PAY-448"];
    const AUTH: &[&str] = &["AUTH-72"];
    &[
        row(
            Slack,
            (12, 90),
            "Maya Chen",
            "payments:1",
            "message.channel",
            "Two customers say that we charged them twice today. Is somebody looking at this?",
            &[],
        ),
        row(
            Slack,
            (12, 84),
            ME,
            "payments:1",
            "message.thread_reply",
            "I am. It happens when the first attempt times out and the retry goes through.",
            &[],
        ),
        row(
            Jira,
            (12, 60),
            "Maya Chen",
            "PAY-448",
            "ticket.created",
            "Charges are sent again after a timeout, without a key that says they are the same.",
            &[],
        ),
        row(
            Slack,
            (12, 52),
            "Maya Chen",
            "payments:1",
            "message.thread_reply",
            "I filed PAY-448 for it.",
            PAY,
        ),
        row(
            Jira,
            (11, 300),
            ME,
            "PAY-448",
            "ticket.commented",
            "The provider keeps a key for 24 hours. One key for each charge is enough.",
            &[],
        ),
        row(
            GitLab,
            (10, 200),
            ME,
            "acme/payments!301",
            "change.opened",
            "Checks for a charge that went through before it tries again. For PAY-448.",
            PAY,
        ),
        row(
            GitLab,
            (10, 80),
            "Sam Patel",
            "acme/payments!301",
            "change.commented",
            "Can the provider still accept the first one after our check?",
            &[],
        ),
        row(
            GitLab,
            (9, 340),
            ME,
            "acme/payments!301",
            "change.commented",
            "Yes, for a few seconds. The next merge request gives each charge a key.",
            &[],
        ),
        row(
            GitLab,
            (9, 20),
            "Sam Patel",
            "acme/payments!301",
            "change.merged",
            "",
            &[],
        ),
        row(
            Slack,
            (8, 260),
            "Priya Rao",
            "payments:2",
            "message.channel",
            "What should customers see while a retry of PAY-448 is running?",
            PAY,
        ),
        row(
            Slack,
            (8, 250),
            ME,
            "payments:2",
            "message.thread_reply",
            "Only that the payment is being checked. Support asked for the same.",
            &[],
        ),
        row(
            Slack,
            (8, 244),
            "Priya Rao",
            "payments:2",
            "message.thread_reply",
            "Then I'll write that text.",
            &[],
        ),
        row(
            GitLab,
            (4, 170),
            ME,
            "acme/payments!306",
            "change.opened",
            "Second part of PAY-448.",
            PAY,
        ),
        row(
            GitLab,
            (3, 400),
            "Sam Patel",
            "acme/payments!306",
            "change.commented",
            "What happens to charges that were started before the deploy?",
            &[],
        ),
        row(
            GitLab,
            (3, 320),
            ME,
            "acme/payments!306",
            "change.commented",
            "They have no key, so they keep the old check for a day.",
            &[],
        ),
        row(
            Slack,
            (1, 200),
            "Maya Chen",
            "payments:3",
            "message.channel",
            "No new double charges since the first fix. When does acme/payments!306 land?",
            &["acme/payments!306"],
        ),
        row(
            Slack,
            (1, 190),
            ME,
            "payments:3",
            "message.thread_reply",
            "This week, once Sam has looked at it again.",
            &[],
        ),
        row(
            Slack,
            (2, 220),
            "Sam Patel",
            "support:1",
            "message.channel",
            "A customer asks why a payment takes so long to retry. Alex, is that ours?",
            &[],
        ),
        row(
            Jira,
            (13, 100),
            "Priya Rao",
            "AUTH-72",
            "ticket.created",
            "Services still sign in with passwords that never change.",
            &[],
        ),
        row(
            Slack,
            (13, 40),
            "Priya Rao",
            "platform:1",
            "message.channel",
            "Alex, can you take AUTH-72? The audit is in January.",
            AUTH,
        ),
        row(
            Slack,
            (13, 30),
            ME,
            "platform:1",
            "message.thread_reply",
            "Sure. I start with the client secrets.",
            &[],
        ),
        row(
            GitLab,
            (9, 420),
            ME,
            "acme/accounts!214",
            "change.opened",
            "First step of AUTH-72.",
            AUTH,
        ),
        row(
            GitLab,
            (8, 100),
            "Jon Lee",
            "acme/accounts!214",
            "change.merged",
            "",
            &[],
        ),
        row(
            GitLab,
            (6, 260),
            ME,
            "acme/accounts!221",
            "change.opened",
            "For AUTH-72. Works next to the old logins.",
            AUTH,
        ),
        row(
            GitLab,
            (5, 330),
            "Jon Lee",
            "acme/accounts!221",
            "change.commented",
            "Do we need the old logins after the audit?",
            &[],
        ),
        row(
            Jira,
            (5, 100),
            ME,
            "AUTH-72",
            "ticket.commented",
            "Four of nine services use OAuth now. The rest wait for !221.",
            &["acme/accounts!221"],
        ),
        row(
            Slack,
            (2, 100),
            "Priya Rao",
            "platform:2",
            "message.channel",
            "How far is AUTH-72? I have to report to the auditors.",
            AUTH,
        ),
        row(
            Slack,
            (2, 90),
            ME,
            "platform:2",
            "message.thread_reply",
            "Two more services this week, and three are left after that.",
            &[],
        ),
        row(
            GitLab,
            (3, 120),
            "Jon Lee",
            "acme/web!298",
            "change.review_requested",
            "",
            &[],
        ),
        row(
            GitLab,
            (2, 380),
            ME,
            "acme/web!298",
            "change.commented",
            "What does a client get when it is over the limit?",
            &[],
        ),
        row(
            GitLab,
            (2, 330),
            "Jon Lee",
            "acme/web!298",
            "change.commented",
            "A 429 with the time to wait. I'll add that to the docs.",
            &[],
        ),
        row(
            Jira,
            (12, 400),
            ME,
            "DOC-18",
            "ticket.created",
            "The guide still names the old servers.",
            &[],
        ),
        row(
            GitLab,
            (11, 200),
            ME,
            "acme/docs!88",
            "change.opened",
            "For DOC-18.",
            &["DOC-18"],
        ),
        row(
            GitLab,
            (11, 40),
            "Priya Rao",
            "acme/docs!88",
            "change.merged",
            "",
            &[],
        ),
        row(Jira, (11, 35), ME, "DOC-18", "ticket.transitioned", "", &[]),
        row(
            Slack,
            (7, 150),
            "Jon Lee",
            "random:1",
            "message.channel",
            "The coffee machine on the second floor works again.",
            &[],
        ),
    ]
};

fn iso(at: Time) -> String {
    chrono::DateTime::from_timestamp(at, 0).map_or_else(String::new, |at| {
        at.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    })
}
fn reference(name: &str) -> String {
    let kind = if name.contains('!') {
        "gitlab:mr"
    } else {
        "jira:issue"
    };
    format!("{kind}:{name}")
}

impl Row {
    fn at(&self, start: Time) -> Time {
        start - self.days * DAY - self.minutes * 60
    }

    /// What the bridge sends. `roots` has when each thread began.
    fn wire(&self, at: Time, roots: &mut BTreeMap<&'static str, Time>) -> Value {
        let me = self.who == ME;
        let mut v = json!({
            "kind": self.kind,
            "occurred_at": iso(at),
            "text": self.text,
            "refs": self.refs.iter().map(|name| reference(name)).collect::<Vec<_>>(),
            "actor": {"id": self.who, "name": self.who, "is_me": me, "is_bot": false},
        });
        if self.source == Source::Slack {
            let root = *roots.entry(self.item).or_insert(at);
            let channel = self.item.split(':').next().unwrap_or_default();
            let id = format!("C0{}", channel.to_uppercase());
            v["id"] = json!(format!("slack:msg:{id}:{at}.000100"));
            v["subject"] = json!(format!("slack:msg:{id}:{root}.000100"));
            v["subject_title"] = json!(format!("#{channel}"));
            v["location"] =
                json!({"ref": format!("slack:channel:{id}"), "label": format!("#{channel}")});
            v["url"] = json!(format!("https://acme.slack.com/archives/{id}/p{at}000100"));
            v["mentions_me"] = json!(self.text.contains("Alex"));
            return v;
        }
        let item = ITEMS.iter().find(|(name, ..)| *name == self.item);
        let (name, title, author, state) = item.copied().unwrap_or((self.item, "", "", ""));
        let own = reference(name);
        v["subject"] = json!(own);
        v["id"] = match self.kind {
            "change.opened" | "ticket.created" => json!(own),
            kind => json!(format!("{own}:{kind}:{at}")),
        };
        match self.kind {
            "change.opened" | "ticket.created" => v["title"] = json!(title),
            "change.merged" => v["title"] = json!("Merged"),
            "change.review_requested" => v["title"] = json!("Review requested"),
            "ticket.transitioned" => v["title"] = json!("In Progress → Done"),
            _ => {}
        }
        if let Some((path, number)) = name.split_once('!') {
            v["subject_title"] = json!(format!("!{number} {title}"));
            v["url"] = json!(format!(
                "https://gitlab.com/{path}/-/merge_requests/{number}"
            ));
            v["location"] = json!({"ref": format!("gitlab:project:{path}"), "label": path});
            let reviewers = if author == ME { "Sam Patel" } else { ME };
            v["fields"] =
                json!({"state": state, "draft": false, "author": author, "reviewers": [reviewers]});
        } else {
            let project = name.split('-').next().unwrap_or_default();
            v["subject_title"] = json!(format!("{name} {title}"));
            v["url"] = json!(format!("https://acme.atlassian.net/browse/{name}"));
            v["location"] = json!({"ref": format!("jira:project:{project}"), "label": project});
            v["fields"] =
                json!({"status": state, "project": project, "summary": title, "assignee": ME});
            if self.kind == "ticket.transitioned" {
                v["fields"]["from_status"] = json!("In Progress");
                v["fields"]["to_status"] = json!("Done");
            }
        }
        v
    }
}

/// Stores the events, and that the bridges have read 30 days before they were connected. One of
/// them couldn't read all of it. `linked` is a workstream that has some of this already.
pub(super) fn seed(s: &mut State, start: Time, linked: Id) {
    let mut rows: Vec<_> = ROWS.iter().map(|row| (row.at(start), row)).collect();
    rows.sort_by_key(|(at, _)| *at);
    let mut roots = BTreeMap::new();
    for (at, row) in rows {
        let connection = s.connections.iter().find(|c| c.source == row.source);
        let Some(connection) = connection.map(|c| c.id) else {
            continue;
        };
        let v = row.wire(at, &mut roots);
        let text = |key: &str| v[key].as_str().unwrap_or_default().to_owned();
        let title = [text("title"), text("subject_title")];
        let title = title.into_iter().find(|title| !title.is_empty());
        let id = s.id();
        s.events.push(Event {
            id,
            connection,
            source: row.source,
            received: start - DAY,
            revision: 1,
            imported: true,
            links: (row.item == "acme/accounts!214").then_some(linked).into_iter().collect(),
            data: Delivery {
                key: text("id"),
                scope: text("scope"),
                at,
                title: title.unwrap_or_default(),
                body: text("text"),
                url: text("url"),
                urgent: false,
                target: json!({"object": v["subject"], "own": row.who == ME, "requested": true, "v1": v}),
            }
            .into(),
            ..Default::default()
        });
    }
    for c in &mut s.connections {
        let since = c.watches.values().map(|w| w.watched_since()).min();
        let Some(since) = since else { continue };
        let from = start - 30 * DAY;
        c.history.from = Some(from);
        c.history.sort_from = Some(since);
        for (scope, watch) in &c.watches {
            let past = c.history.scopes.entry(scope.clone()).or_default();
            let to = watch.watched_since();
            past.events =
                s.events.iter().filter(|e| e.connection == c.id).count() / c.watches.len();
            let gap = Window {
                from: start - 11 * DAY,
                to: start - 9 * DAY,
            };
            if c.source == Source::Jira && scope == "@watching" {
                past.cover(Window { from, to: gap.from });
                past.cover(Window { from: gap.to, to });
                past.gaps.push(Gap {
                    window: gap,
                    why: "Jira has more changes than it lists for these days.".into(),
                    lost: false,
                });
            } else {
                past.cover(Window { from, to });
            }
        }
    }
}
