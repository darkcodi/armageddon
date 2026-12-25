//! The fictional Acme session, translated into normal workspace records.
use super::sdk;
use crate::domain::*;
use Source::*;

pub(super) const CHECKOUT: Id = 1;
pub(super) const HOOKS: Id = 2;
const SDK: Id = 3;
const CI: Id = 4;
const SEARCH: Id = 5;
const BILLING: Id = 6;
const AUTH: Id = 7;
const EXPORT_RULE: &str = "Check that billing exports match the ledger.";

#[derive(Clone, Copy)]
pub(super) struct Sample(
    pub Source,
    pub &'static str,
    pub &'static str,
    pub &'static str,
);
pub(super) enum Turn {
    Wake(&'static [Sample]),
    User(&'static str),
    Lead(&'static str, &'static str),
}

// Keep the original intervals, with 09:46 anchored to the moment the demo opens.
fn time(start: Time, clock: &str) -> Result<Time, &'static str> {
    let (h, m) = clock.split_once(':').ok_or("Invalid demo time")?;
    let hour = h.parse::<Time>().map_err(|_| "Invalid demo hour")?;
    let minute = m.parse::<Time>().map_err(|_| "Invalid demo minute")?;
    Ok(start + ((hour - 9) * 60 + minute - 46) * 60)
}

pub(super) fn seed(start: Time) -> Result<State, &'static str> {
    let mut s = State {
        demo: true,
        // Its work is all there.
        setup: Default::default(),
        ..State::new_profile()
    };
    s.settings.tools.extend([
        ("mcp:github".into(), Policy::Never),
        ("mcp:linear".into(), Policy::Ask),
    ]);
    for (id, name) in [
        (CHECKOUT, "Checkout timeouts"),
        (HOOKS, "Webhook retries"),
        (SDK, "SDK release 2.4"),
        (CI, "CI cache misses"),
        (SEARCH, "Search relevance"),
        (BILLING, "Billing exports"),
        (AUTH, "Auth migration"),
    ] {
        s.next = id;
        s.streams.push(Workspace {
            id,
            name: name.into(),
            ..Default::default()
        });
    }
    for (scope, name, text) in [
        (
            GuidelineScope::sorting_hat(),
            "Checkout release alerts",
            "Link Sentry alerts and Slack reports about the same checkout release to one workstream.",
        ),
        (
            GuidelineScope::lead_and_subagents(),
            "Incident update checklist",
            "When you investigate a production incident, include the last deploy and the tests you ran in your update.",
        ),
        (GuidelineScope::all(), "Billing exports", EXPORT_RULE),
    ] {
        let id = s.id();
        s.guidelines.push(Guideline {
            scope,
            id,
            name: name.into(),
            text: text.into(),
            revision: 1,
        });
    }
    super::connections::seed(&mut s, start);
    super::past::seed(&mut s, start, AUTH);
    deliveries(&mut s, start)?;
    conversations(&mut s, start)?;
    proposals(&mut s)?;
    batches(&mut s, start)?;
    s.refresh_deadline();
    Ok(s)
}

fn deliveries(s: &mut State, start: Time) -> Result<(), &'static str> {
    let mut rows = vec![
        (
            Sample(
                Sentry,
                "09:44",
                "API-829  ·  Invoice PDF failures",
                "16 invoice exports failed with a missing font error.",
            ),
            None,
        ),
        (
            Sample(
                Splunk,
                "09:38",
                "Checkout latency  ·  Scheduled scan",
                "p95 rose from 820 ms to 5.2 s. Slow requests all hit the payment retry path.",
            ),
            Some(CHECKOUT),
        ),
        (
            Sample(
                Slack,
                "09:37",
                "Maya Chen in #payments",
                "Seeing timeouts on checkout since the deploy. Does anyone know what changed?",
            ),
            Some(CHECKOUT),
        ),
        (
            Sample(
                Sentry,
                "09:36",
                "PAY-421  ·  TimeoutError",
                "Checkout requests are timing out after 5 seconds. First seen in release 3.18.",
            ),
            Some(CHECKOUT),
        ),
        (
            Sample(
                GitLab,
                "09:42",
                "Jon Lee on !284",
                "Can we avoid replaying a delivery that already succeeded?",
            ),
            Some(HOOKS),
        ),
        (
            Sample(
                Jira,
                "09:40",
                "SDK-91  ·  Release checklist",
                "The staging build is ready for review.",
            ),
            Some(SDK),
        ),
        (
            Sample(
                GitLab,
                "08:31",
                "Pipeline #7321  ·  Cache miss",
                "The Linux runner downloaded the full dependency tree again.",
            ),
            Some(CI),
        ),
        (
            Sample(
                Jira,
                "08:18",
                "SEARCH-138  ·  Ranking weights",
                "Compare exact matches against last week’s results before rolling out.",
            ),
            Some(SEARCH),
        ),
        (
            Sample(
                Slack,
                "09:39",
                "Priya Rao in #billing",
                "Can someone verify the timestamps and totals on the April exports?",
            ),
            Some(BILLING),
        ),
        (
            Sample(
                GitLab,
                "09:41",
                "Merge request !217  ·  Auth migration",
                "Sam approved the migration after the staging run passed.",
            ),
            Some(AUTH),
        ),
    ];
    for (time, request) in [
        ("09:43", "POST /checkout exceeded 5 s  ·  req_89d2"),
        ("09:41", "POST /checkout exceeded 5 s  ·  req_88a4"),
        ("09:39", "POST /checkout exceeded 5 s  ·  req_87e2"),
        ("09:38", "POST /checkout exceeded 5 s  ·  req_86b3"),
        ("09:37", "POST /checkout exceeded 5 s  ·  req_85a1"),
        ("09:37", "POST /checkout exceeded 5 s  ·  req_83c6"),
        ("09:36", "POST /checkout exceeded 5 s  ·  req_826f"),
        ("09:36", "POST /checkout exceeded 5 s  ·  req_805c"),
    ] {
        rows.push((
            Sample(Sentry, time, "PAY-421  ·  TimeoutError", request),
            None,
        ));
    }
    for (time, job) in [
        ("09:43", "Pipeline #7349  ·  acme/docs"),
        ("09:33", "Pipeline #7348  ·  acme/mobile"),
        ("09:29", "Pipeline #7347  ·  acme/sdk"),
        ("09:21", "Pipeline #7346  ·  acme/web"),
        ("09:07", "Pipeline #7345  ·  acme/hooks"),
    ] {
        rows.push((Sample(GitLab, time, job, "Pipeline passed on main."), None));
    }
    for turn in sdk::HISTORY {
        if let Turn::Wake(events) = turn {
            rows.extend(events.iter().map(|&event| (event, Some(SDK))));
        }
    }
    rows.push((
        Sample(
            Slack,
            "09:46",
            "Maya Chen in #payments",
            "Another checkout timed out on release 3.18. Is the fix ready?",
        ),
        None,
    ));
    rows.push((
        Sample(
            GitLab,
            "09:45",
            "Sam Patel on !284",
            "I reproduced the webhook retry after restarting the worker.",
        ),
        None,
    ));
    // Events are indexed by increasing ID, and the UI displays them newest first.
    rows.sort_by_key(|(sample, _)| sample.1);
    for (Sample(source, clock, title, body), stream) in rows {
        let id = s.id();
        let c = s
            .connections
            .iter()
            .find(|c| c.source == source)
            .ok_or("Missing demo connection")?;
        let at = time(start, clock)?;
        let scope = match (source, stream) {
            (Slack, Some(SDK)) => "#sdk",
            (Slack, Some(BILLING)) => "#billing",
            (Slack, _) => "#payments",
            (GitLab, Some(SDK)) => "acme/sdk",
            (GitLab, _) if title.contains("!284") => "acme/hooks",
            (GitLab, _) => "@mine",
            (Sentry, _) if title.starts_with("PAY-") => "payments",
            (Sentry, _) => "api",
            (Jira, Some(SDK)) => "SDK",
            (Jira, _) => "@watching",
            (Splunk, _) => "checkout-latency",
            (Protocol | Archived, _) => return Err("Unsupported demo source"),
        };
        s.events.push(Event {
            id,
            connection: c.id,
            source,
            received: at,
            revision: 1,
            pending: clock > "09:44",
            links: stream.into_iter().collect(),
            data: Delivery {
                key: format!("sample-{id}"),
                scope: scope.into(),
                at,
                title: title.into(),
                body: body.into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });
    }
    Ok(())
}

fn message(s: &mut State, stream: Id, at: Time, author: &str, text: &str, events: Vec<Id>) {
    let id = s.id();
    s.messages.push(Message {
        id,
        stream,
        at,
        author: author.into(),
        text: text.into(),
        events,
        proposal: None,
        ask: None,
    });
}

fn conversations(s: &mut State, start: Time) -> Result<(), &'static str> {
    let mut release = s
        .events
        .iter()
        .filter(|e| e.links.contains(&SDK))
        .map(|e| (e.id, e.received))
        .collect::<Vec<_>>()
        .into_iter();
    let mut at = start;
    for turn in sdk::HISTORY {
        match turn {
            Turn::Wake(events) => {
                let ids = release
                    .by_ref()
                    .take(events.len())
                    .map(|(id, t)| {
                        at = t;
                        id
                    })
                    .collect();
                message(s, SDK, at, "Wake", "", ids);
            }
            Turn::User(text) => message(s, SDK, at, "You", text, vec![]),
            Turn::Lead(clock, text) => {
                at = time(start, clock)?;
                message(s, SDK, at, "Lead", text, vec![]);
            }
        }
    }
    for stream in [CHECKOUT, HOOKS, SDK, CI, SEARCH, BILLING, AUTH] {
        let events: Vec<_> = if stream == SDK {
            // The checklist arrived after the historical conversation.
            release.by_ref().map(|(id, _)| id).collect()
        } else {
            s.events
                .iter()
                .filter(|e| e.links.contains(&stream) && !e.imported)
                .map(|e| e.id)
                .collect()
        };
        let at = events
            .last()
            .and_then(|&id| s.event(id))
            .ok_or("Missing demo wake event")?
            .received;
        let notes: &[&str] = match stream {
            CHECKOUT => &[
                "Post updates in #payments, not #incidents. Nadia asked for that after the last spike.",
            ],
            SDK => &[
                "**Release rule:** nothing is published until the person confirms. A green pipeline isn’t enough.",
                "The billing job is the reference for upgrades:\n\n- 237 invoices for April in Priya’s sandbox\n- compare the IDs, not only the count\n- the default page size stays at 100",
                "Supported range for 2.4 is Python 3.9 through 3.13.",
            ],
            _ => &[],
        };
        for note in notes {
            message(s, stream, at, NOTE, note, vec![]);
        }
        message(s, stream, at, "Wake", "", events);
        let (request, tasks, answer): (&str, &[(SubagentCapability, &str, &str)], &str) =
            match stream {
                CHECKOUT => (
                    "Can you trace the spike and draft an update for #payments?",
                    &[
                        (
                            SubagentCapability::ReadOnly,
                            "Traced 47 failed requests",
                            "All 47 failures used the same retry path. Splunk shows the first attempt took 4.6 seconds on average, leaving only 400 ms for the retry.",
                        ),
                        (
                            SubagentCapability::WriteFolders,
                            "Patched the retry logic",
                            "Moved the timeout inside the retry loop in checkout/retry.rs and added a slow-first-attempt regression test. Local only. No commits pushed.",
                        ),
                    ],
                    "I traced the spike to a retry change in the latest deploy. Two retries now share a single 5-second timeout. I have a fix locally, and all 28 checkout tests pass.",
                ),
                HOOKS => (
                    "",
                    &[
                        (
                            SubagentCapability::WriteFolders,
                            "Guarded against duplicate delivery",
                            "The worker now checks the delivery log before retrying.",
                        ),
                        (
                            SubagentCapability::ReadOnly,
                            "Verified the restart case",
                            "The new test failed before the patch and passed after it. No schema changes.",
                        ),
                    ],
                    "The worker retried successful deliveries after a restart. I added a check for the delivery ID and a regression test. Both changes are local.",
                ),
                SDK => (
                    "Give me a go or no-go with a reason. Hold the release until I confirm.",
                    &[(
                        SubagentCapability::ReadOnly,
                        "Checking the public API",
                        "Comparing exported signatures in 2.3 and 2.4. The new pagination helper is backward compatible so far.",
                    )],
                    "The release is on hold. I’m checking the notes against the public API while a subagent checks for breaking changes.",
                ),
                CI => (
                    "",
                    &[(
                        SubagentCapability::ReadOnly,
                        "Compared pipeline logs",
                        "Each retry produced another warning for the same cache key.",
                    )],
                    "Six cache warnings came from the same pipeline. I grouped them here and drafted a guideline for future runs.",
                ),
                SEARCH => (
                    "",
                    &[],
                    "I compared the new ranking weights with last week’s results. Exact matches now appear first in all 12 examples.",
                ),
                BILLING => (
                    "",
                    &[],
                    "The totals match the ledger, but a local time conversion moved two sales to the next day. I’d check the time zone on future exports too.",
                ),
                AUTH => (
                    "",
                    &[],
                    "The migration passed staging. I’ll watch for the production rollout event.",
                ),
                _ => return Err("Unknown demo workstream"),
            };
        if !request.is_empty() {
            message(s, stream, at, "You", request, vec![]);
        }
        let at = time(start, if stream == CHECKOUT { "09:42" } else { "09:44" })?;
        for &(capability, prompt, result) in tasks {
            let id = s.id();
            s.tasks.push(Task {
                id,
                stream,
                role: "Subagent".into(),
                capability,
                label: prompt.into(),
                prompt: prompt.into(),
                result: result.into(),
                cost: (stream != SDK).then_some(0.38),
                at,
                status: if stream == SDK {
                    "Running"
                } else {
                    "Completed"
                }
                .into(),
                ..Default::default()
            });
        }
        message(s, stream, at, "Lead", answer, vec![]);
    }
    Ok(())
}

fn proposals(s: &mut State) -> Result<(), &'static str> {
    let slack = s
        .events
        .iter()
        .find(|e| e.source == Slack && e.links.contains(&CHECKOUT))
        .ok_or("Missing demo Slack thread")?;
    s.propose(Proposal {
        stream: CHECKOUT,
        change: Change::Action("message.reply".into()),
        base: s.connection(slack.connection).ok_or("Missing demo Slack connection")?.revision,
        events: vec![slack.id],
        target: "Slack · Reply in #payments · Maya Chen’s thread".into(),
        body: "Found the cause of the checkout timeouts. The last deploy gave all retries a shared 5-second limit. I’ve tested a fix locally that gives each attempt its own timeout. It hasn’t been deployed yet.".into(),
        ..Default::default()
    });
    s.propose(Proposal {
        stream: HOOKS,
        change: Change::Push,
        target: "acme/hooks  ·  !284".into(),
        body: "fix/webhook-retries".into(),
        original:
            "Guard against duplicate deliveries after a worker restart and add a regression test."
                .into(),
        payload: serde_json::json!({"branch":"fix/webhook-retries","additions":[]}),
        ..Default::default()
    });
    s.propose(Proposal {
        stream: CI,
        change: Change::Guideline(0),
        target: "Event categorization".into(),
        payload: serde_json::json!({"scope": GuidelineScope::sorting_hat()}),
        body: "Group cache warnings from the same GitLab pipeline into one workstream, even when the jobs run on different runners.".into(),
        ..Default::default()
    });
    let invoice = s
        .events
        .iter()
        .find(|e| e.data.title.starts_with("API-829"))
        .ok_or("Missing demo invoice event")?;
    s.propose(Proposal {
        change: Change::Create,
        target: "API-829  ·  16 new errors".into(),
        body: "Invoice PDF failures".into(),
        events: vec![invoice.id],
        ..Default::default()
    });
    let rule = s
        .guidelines
        .iter()
        .find(|g| g.text == EXPORT_RULE)
        .ok_or("Missing demo guideline")?;
    s.propose(Proposal {
        stream: BILLING,
        change: Change::Guideline(rule.id),
        base: rule.revision,
        original: rule.text.clone(),
        target: "Billing exports".into(),
        body: "Check that billing exports match the ledger and use UTC for the reporting period."
            .into(),
        ..Default::default()
    });
    s.propose(Proposal {
        stream: SEARCH,
        change: Change::Archive,
        target: "Ranking check complete".into(),
        body:
            "Remove this workstream from the sidebar and keep its conversation and linked events."
                .into(),
        ..Default::default()
    });
    Ok(())
}

fn batches(s: &mut State, start: Time) -> Result<(), &'static str> {
    // Imports are never sorted by themselves. They came first.
    let mut cursor = s.events.iter().take_while(|e| e.imported).count();
    for clock in [
        "07:50", "08:02", "08:16", "08:18", "08:27", "08:31", "08:37", "08:51", "09:06", "09:20",
        "09:33", "09:38", "09:40", "09:44",
    ] {
        let at = time(start, clock)?;
        let id = s.id();
        let mut decisions = Vec::new();
        for e in s.events[cursor..].iter().take_while(|e| e.received <= at) {
            let proposal = s
                .proposals
                .iter()
                .find(|p| p.change == Change::Create && p.events.contains(&e.id));
            let reason = if let Some(w) = e.links.first().and_then(|&id| s.stream(id)) {
                format!("I linked this to {}.", w.name)
            } else if proposal.is_some() {
                "The invoice errors need a separate investigation.".into()
            } else if e.source == Sentry {
                "Duplicate of the checkout timeout alert.".into()
            } else {
                "I skipped this successful pipeline run.".into()
            };
            decisions.push(Routing {
                event: e.id,
                links: e.links.clone(),
                reason,
                proposal: proposal.map(|p| p.id),
                propose: proposal.map(|p| p.body.clone()).unwrap_or_default(),
                ..Default::default()
            });
            cursor += 1;
        }
        s.batches.push(Batch {
            id,
            at,
            decisions,
            cached: false,
        });
    }
    Ok(())
}
