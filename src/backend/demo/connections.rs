use crate::{domain::*, providers, scans::Window};

enum Report {
    Gap,
    Partial,
    Failed,
}

// Each watch carries the original daily count and any missing or incomplete
// half-hour windows. Build real scan history so coverage and recovery work.
struct History(&'static str, usize, &'static [(usize, Report)]);

pub(super) fn seed(s: &mut State, at: Time) {
    use Report::*;
    use Source::*;
    let mut add = |source: Source, address: &str, interval, watches: &[History]| {
        let (actions, reads) = providers::capabilities(source);
        let mut c = Connection {
            id: s.id(),
            source,
            name: source.name().into(),
            address: address.into(),
            interval,
            username: if source == Jira {
                "alex@acme.example"
            } else {
                ""
            }
            .into(),
            account: "@alex".into(),
            enabled: true,
            revision: 1,
            mentions: source == Slack,
            dms: source == Slack,
            scopes: watches
                .iter()
                .filter(|w| !w.0.starts_with('@'))
                .map(|w| w.0.into())
                .collect(),
            policies: reads
                .iter()
                .map(|key| (key.clone(), Policy::Always))
                .collect(),
            actions,
            reads,
            ..Default::default()
        };
        c.prepare_scans(at - 86_400 + i64::from(interval) * 60, false);
        for i in 0..48 {
            let to = at - (47 - i) as Time * 1800;
            let reports = watches
                .iter()
                .filter_map(|History(scope, total, issues)| {
                    let report = issues.iter().find(|(slot, _)| *slot == i).map(|(_, r)| r);
                    if matches!(report, Some(Gap)) {
                        return None;
                    }
                    // Spread the daily total across windows that returned data.
                    let missing = |slot| {
                        issues
                            .iter()
                            .filter(|(n, r)| *n < slot && matches!(r, Gap | Failed))
                            .count()
                    };
                    let slots = 48 - missing(48);
                    let count = if matches!(report, Some(Failed)) {
                        0
                    } else {
                        total / slots + usize::from(i - missing(i) < total % slots)
                    };
                    Some(Coverage {
                        at: to,
                        window: Some(Window {
                            from: to - 1800,
                            to,
                        }),
                        scope: (*scope).into(),
                        count,
                        partial: matches!(report, Some(Partial)),
                        error: match report {
                            Some(Failed) => Some("Request timed out".into()),
                            Some(Partial) => Some("Result limit reached".into()),
                            _ => None,
                        },
                    })
                })
                .collect();
            c.record_scans(reports, to);
        }
        c.status = if c.coverage.iter().any(|r| r.at == at && r.error.is_some()) {
            "Partial"
        } else if c.watches.values().any(|w| w.incomplete()) {
            "Catching up"
        } else {
            "Complete"
        }
        .into();
        s.connections.push(c);
    };
    add(
        GitLab,
        "https://gitlab.com/acme",
        2,
        &[
            History("@mine", 18, &[]),
            History("@review", 32, &[(17, Partial)]),
            History("acme/hooks", 46, &[(28, Gap), (29, Gap), (30, Failed)]),
            History("acme/sdk", 21, &[(37, Partial)]),
        ],
    );
    add(
        Slack,
        providers::SLACK_MCP,
        2,
        &[
            History("@mentions", 12, &[]),
            History("@dms", 7, &[(19, Partial)]),
            History("C06PAYM3NTS", 64, &[(14, Gap), (15, Gap)]),
            History("C06SDK24DEV", 23, &[]),
        ],
    );
    add(
        Jira,
        "https://acme.atlassian.net",
        5,
        &[
            History("@assigned", 6, &[]),
            History("@watching", 13, &[(34, Partial)]),
            History("SDK", 28, &[]),
        ],
    );
    add(
        Splunk,
        "https://logs.acme.dev",
        2,
        &[
            History(
                "checkout-latency=index=app service=checkout duration_ms>5000",
                1204,
                &[(12, Gap), (13, Gap), (47, Partial)],
            ),
            History(
                "payments-5xx=index=app service=payments status>=500",
                87,
                &[(12, Gap), (13, Gap), (39, Failed), (47, Failed)],
            ),
        ],
    );
    add(
        Sentry,
        "https://sentry.io/acme",
        5,
        &[
            History("@assigned", 4, &[]),
            History("payments", 35, &[(5, Partial)]),
            History("api", 16, &[]),
        ],
    );
}

pub(super) fn scan(s: &mut State, at: Time) {
    for i in 0..s.connections.len() {
        let c = &s.connections[i];
        if !c.enabled || at < c.last_scan + i64::from(c.interval) * 60 {
            continue;
        }
        let coverage = c
            .scan_windows(at)
            .into_iter()
            .map(|(scope, window)| Coverage {
                at,
                scope: scope.into(),
                window: Some(window),
                ..Default::default()
            })
            .collect();
        let scan = Scan {
            account: "@alex".into(),
            coverage,
            ..Default::default()
        };
        s.scanned(c.id, c.revision, at, Ok(scan));
    }
}
