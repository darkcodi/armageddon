use super::*;

// Only channels known to this offline session have resolved display names.
pub(super) fn channel_name(workspace: &str, id: &str) -> Option<&'static str> {
    if workspace != "acme.slack.com" {
        return None;
    }
    match id {
        "C06PAYM3NTS" => Some("#payments"),
        "C06SDK24DEV" => Some("#sdk"),
        _ => None,
    }
}

impl Bridge {
    pub fn samples() -> Vec<Self> {
        use Report::*;
        let action = |kind, label| Capability {
            kind,
            label,
            level: Level::Ask,
            sensitive: false,
        };
        let read = |kind, label| Capability {
            kind,
            label,
            level: Level::Always,
            sensitive: false,
        };
        let issues = || {
            vec![
                action("ticket.comment", "Comment on an issue"),
                action("ticket.transition", "Change issue status"),
                action("ticket.assign", "Assign an issue"),
            ]
        };
        let sample = |source: Source,
                      address: &str,
                      interval: u32,
                      watches,
                      history: Vec<History>,
                      actions,
                      requests| {
            let settings = Settings {
                name: source.title().into(),
                config: address.into(),
                interval: interval.to_string(),
                source,
                watches,
                mentions: source == Source::Slack,
                dms: source == Source::Slack,
            };
            let account = Some("@alex");
            let targets = settings.targets(account);
            assert_eq!(targets.len(), history.len());
            Self {
                settings,
                enabled: true,
                account,
                reports: targets.into_iter().zip(history).collect(),
                actions,
                requests,
                scanned_at: None,
            }
        };
        vec![
            sample(
                Source::GitLab,
                "gitlab.com/acme",
                2,
                vec![Watch::new("acme/hooks"), Watch::new("acme/sdk")],
                vec![
                    History::new(18, &[]),
                    History::new(32, &[(17, Partial)]),
                    History::new(46, &[(28, Gap), (29, Gap), (30, Failed)]),
                    History::new(21, &[(37, Partial)]),
                ],
                vec![
                    action("change.comment", "Comment on a merge request"),
                    action("change.approve", "Approve a merge request"),
                    // Local executor action for this bridge. Never eligible for automatic dispatch.
                    action("git.push", "Push a fix to the source branch"),
                ],
                vec![
                    read("object", "Read a merge request or pipeline"),
                    read("change.diff", "Read a diff"),
                    read("thread", "Read review threads"),
                    read("search", "Find merge requests"),
                ],
            ),
            sample(
                Source::Slack,
                "acme.slack.com",
                2,
                vec![Watch::new("C06PAYM3NTS"), Watch::new("C06SDK24DEV")],
                vec![
                    History::new(12, &[]),
                    History::new(7, &[(19, Partial)]),
                    History::new(64, &[(14, Gap), (15, Gap)]),
                    History::new(23, &[]),
                ],
                vec![
                    action("message.reply", "Reply in a thread"),
                    action("message.send", "Post a message"),
                    action("message.react", "React to a message"),
                ],
                vec![
                    read("thread", "Read a thread"),
                    read("search", "Search messages"),
                ],
            ),
            sample(
                Source::Jira,
                "acme.atlassian.net",
                5,
                vec![Watch::new("SDK")],
                vec![
                    History::new(6, &[]),
                    History::new(13, &[(34, Partial)]),
                    History::new(28, &[]),
                ],
                issues(),
                vec![
                    read("object", "Read an issue"),
                    read("thread", "Read issue history and comments"),
                    read("search", "Find issues"),
                ],
            ),
            sample(
                Source::Splunk,
                "logs.acme.dev",
                2,
                vec![
                    Watch::query(
                        "checkout-latency",
                        "index=app service=checkout duration_ms>5000",
                    ),
                    Watch::query("payments-5xx", "index=app service=payments status>=500"),
                ],
                vec![
                    History::new(1204, &[(12, Gap), (13, Gap), (47, Partial)]),
                    History::new(87, &[(12, Gap), (13, Gap), (39, Failed), (47, Failed)]),
                ],
                vec![],
                vec![
                    Capability {
                        sensitive: true,
                        ..read("search", "Search logs with SPL")
                    },
                    read("thread", "Read surrounding log lines"),
                    read("object", "Read a log line or watched query"),
                    read("x.splunk.query", "Run a table query"),
                ],
            ),
            sample(
                Source::Sentry,
                "sentry.io/acme",
                5,
                vec![Watch::new("payments"), Watch::new("api")],
                vec![
                    History::new(4, &[]),
                    History::new(35, &[(5, Partial)]),
                    History::new(16, &[]),
                ],
                issues(),
                vec![
                    read("object", "Read an issue and stack trace"),
                    read("thread", "Read issue activity"),
                    read("search", "Find issues"),
                ],
            ),
        ]
    }
}
