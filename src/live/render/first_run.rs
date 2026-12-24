//! The pages of the setup, for their pictures. All names and numbers are made up.
use super::*;
use crate::{
    discovery::{Stage, Totals},
    history::{DAY, Lookback},
    scans::Window,
    setup::{Readiness, Setup, USUAL},
};
use armageddon_proto::BridgeState;
use serde_json::json;

type Failure = Box<dyn std::error::Error>;

/// A bridge that has signed in a minute ago, with this many events from before.
fn signed_in(id: Id, source: Source, events: usize) -> Result<Connection, Failure> {
    let now = domain::now();
    let (site, settings, places) = match source {
        Source::GitLab => (
            "https://gitlab.example.com",
            json!({"base_url":"https://gitlab.example.com","projects":["acme/web","acme/api"]}),
            vec!["acme/web", "acme/api"],
        ),
        Source::Jira => (
            "https://acme.example.com",
            json!({"site":"https://acme.example.com","email":"dana@example.com","projects":["PAY"]}),
            vec!["PAY"],
        ),
        _ => (
            "https://acme.example.com",
            json!({"channels":["C06PAY"],"watch_mentions":true}),
            vec!["#payments"],
        ),
    };
    let scopes: Vec<_> = places
        .iter()
        .map(|id| json!({"id":id,"kind":"room","label":id}))
        .collect();
    let hello = json!({
        "protocol":"1.0", "bridge":{"name":source.name(),"version":"1"},
        "base_url":"http://127.0.0.1:9", "system":source.name().to_lowercase(), "state":"ok",
        "account":{"id":"dana","display_name":"Dana Kim"}, "scopes":scopes, "event_kinds":[],
        "action_kinds":[], "request_kinds":[{"kind":"scan"},{"kind":"history"}]
    });
    let secrets = if source.needs_token() {
        vec![crate::providers::token_field(source)]
    } else {
        vec![]
    };
    let settings = json!({"revision":"r1","values":settings,"secrets_set":secrets});
    let mut c = Connection {
        id,
        source: Source::Protocol,
        name: source.name().into(),
        address: site.into(),
        account: "dana".into(),
        enabled: true,
        revision: 1,
        interval: 5,
        status: "Ready".into(),
        scopes: places.iter().map(|&s| s.into()).collect(),
        wire: Some(Box::new(domain::Registration {
            mode: domain::BridgeMode::Builtin(source),
            hello: Some(serde_json::from_value(hello)?),
            settings: Some(serde_json::from_value(settings)?),
            online: true,
            ..Default::default()
        })),
        ..Default::default()
    };
    c.history.wanted = Lookback::Days(30);
    c.prepare_scans(now - 60, false);
    c.signed_in(now - 60);
    reach(&mut c, events, 30);
    Ok(c)
}

/// Lets the import have come this many days back, with this many events.
fn reach(c: &mut Connection, events: usize, days: i64) {
    let from = domain::now() - 60 - days * DAY;
    let each = events / c.watches.len().max(1);
    for (scope, watch) in &c.watches {
        let past = c.history.scopes.entry(scope.clone()).or_default();
        past.covered.clear();
        let to = watch.watched_since();
        past.cover(Window { from, to });
        past.events = each;
    }
}

/// How a bridge stands that has never signed in.
fn unsigned(c: &mut Connection, state: BridgeState, status: &str) {
    c.account.clear();
    c.history = Default::default();
    c.status = status.into();
    if let Some(hello) = c.wire.as_mut().and_then(|w| w.hello.as_mut()) {
        hello.state = state;
        hello.account = None;
    }
}

fn stored(s: &mut State, c: &Connection, events: usize) {
    let now = domain::now();
    for n in 0..events {
        s.next += 1;
        s.events.push(domain::Event {
            id: s.next,
            connection: c.id,
            source: c.builtin().unwrap_or_default(),
            data: domain::Delivery {
                at: now - 3600 - n as i64 * 600,
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });
    }
}

/// Each picture with its state, and the review pages with what the demo has found.
pub(super) fn states(
    found: &[(&'static str, State)],
) -> Result<Vec<(&'static str, State)>, Failure> {
    let mut all = vec![];
    let mut keep = |name, state: &State| all.push((name, state.clone()));
    let mut s = State {
        next: 10,
        readiness: Readiness::Ready,
        ..State::new_profile()
    };
    keep("setup-welcome", &s);
    s.setup.step = Step::Tools;
    keep("setup-tools-none", &s);
    keep("setup-tools", &s);
    let mut told = s.clone();
    told.notice = "Choose a service, or skip the setup and connect one later.".into();
    keep("setup-notice", &told);

    let tools = vec![Source::GitLab, Source::Slack, Source::Jira];
    s.setup.tools = tools.clone();
    s.setup.step = Step::Connect;
    keep("setup-connect", &s);
    keep("setup-connect-small", &s);
    let at = |s: &State, at| State {
        setup: Setup {
            at,
            ..s.setup.clone()
        },
        ..s.clone()
    };
    keep("setup-connect-slack", &at(&s, 1));
    keep("setup-connect-jira", &at(&s, 2));
    let mut splunk = s.clone();
    (splunk.setup.tools, splunk.setup.at) = (vec![Source::Sentry, Source::Splunk], 0);
    keep("setup-connect-sentry", &splunk);
    splunk.setup.at = 1;
    keep("setup-connect-splunk-small", &splunk);
    let gitlab = signed_in(1, Source::GitLab, 342)?;
    let with = |s: &State, c: Connection| {
        let mut s = s.clone();
        s.setup.connected = vec![(Source::GitLab, c.id)];
        s.connections = vec![c].into();
        s
    };
    let mut c = gitlab.clone();
    unsigned(&mut c, BridgeState::Ok, "Starting bridge…");
    c.wire = Some(Box::new(domain::Registration {
        mode: domain::BridgeMode::Builtin(Source::GitLab),
        ..Default::default()
    }));
    keep("setup-connecting", &with(&s, c.clone()));
    c.status = "Bridge exited. Check its configuration.".into();
    keep("setup-connect-away", &with(&s, c));
    let mut c = gitlab.clone();
    let why = "Check settings · GitLab refused the token. It may have expired.";
    unsigned(&mut c, BridgeState::NeedsSettings, why);
    keep("setup-connect-refused", &with(&s, c.clone()));
    keep("setup-connect-refused-small", &with(&s, c));
    let mut c = gitlab.clone();
    (c.enabled, c.status) = (false, domain::OTHER_ACCOUNT.into());
    keep("setup-connect-account", &with(&s, c));
    let mut c = gitlab.clone();
    reach(&mut c, 204, 17);
    keep("setup-connected", &with(&s, c));

    let slack = signed_in(2, Source::Slack, 2184)?;
    let mut jira = signed_in(3, Source::Jira, 315)?;
    reach(&mut jira, 315, 12);
    s.setup.step = Step::Discover;
    s.setup.back = USUAL;
    s.setup.connected = vec![(Source::GitLab, 1), (Source::Slack, 2), (Source::Jira, 3)];
    s.connections = vec![gitlab, slack, jira].into();
    let empty = s.clone();
    for (i, n) in [342, 2184, 315].into_iter().enumerate() {
        let c = s.connections[i].clone();
        stored(&mut s, &c, n);
    }
    keep("setup-discover", &s);
    keep("setup-discover-small", &s);
    let mut out = s.clone();
    out.readiness = Readiness::Not(
        "Claude Code isn’t signed in. Run claude auth login in a terminal, then try again.".into(),
    );
    keep("setup-discover-signed-out", &out);
    let mut none = empty;
    for c in &mut none.connections {
        c.history = Default::default();
        c.signed_in(domain::now() - 60);
    }
    keep("setup-discover-empty", &none);
    let mut again = s.clone();
    again.setup.holding = false;
    again.setup.step = Step::Tools;
    again.setup.tools = tools;
    keep("setup-again", &again);

    let review = |name: &str| {
        let state = found.iter().find(|(of, _)| *of == name);
        let mut state = state
            .map(|(_, s)| s.clone())
            .ok_or("Missing preview review")?;
        state.demo = false;
        state.notice.clear();
        state.setup = Setup {
            step: Step::Review,
            holding: true,
            review: state.reviews.last().map(|d| d.id),
            ..s.setup.clone()
        };
        Ok::<_, Failure>(state)
    };
    keep("setup-discovering", &review("discovering")?);
    let ready = review("review")?;
    keep("setup-review", &ready);
    keep("setup-review-small", &ready);
    let mut open = ready.clone();
    open.setup.step = Step::Discover;
    keep("setup-discover-open", &open);
    keep("setup-nothing", &review("review-nothing")?);
    let mut failed = review("discovering")?;
    if let Some(d) = failed.reviews.last_mut() {
        d.stage = Stage::Failed("You've hit your limit · resets 9pm".into());
    }
    keep("setup-failed", &failed);
    let asks = lookup(ready)?;
    keep("setup-lookup", &asks);
    keep("setup-lookup-small", &asks);

    s.setup.step = Step::Finished;
    s.setup.totals = Some(Totals {
        created: 7,
        guidelines: 3,
        linked: 96,
        ..Default::default()
    });
    keep("setup-finished", &s);
    Ok(all)
}

/// The Sorting Hat asks to read something for the review.
pub(super) fn lookup(mut s: State) -> Result<State, Failure> {
    let review = s.reviews.last().map(|d| d.id);
    s.tasks.retain(|t| t.review.is_none());
    s.next += 2;
    s.tasks.push(domain::Task {
        id: s.next - 1,
        role: "Discover".into(),
        status: "Completed".into(),
        review,
        ..Default::default()
    });
    let slack = s.connections.iter().find(|c| c.source == Source::Slack);
    let slack = slack.ok_or("Missing preview bridge")?;
    s.proposals.push(Proposal {
        id: s.next,
        change: Change::Read("search".into()),
        target: format!("{} · {}", slack.name, slack.address),
        body: serde_json::to_string_pretty(&json!({"query":"PAY-448 double charges","limit":20}))?,
        requester: Some(s.next - 1),
        ..Default::default()
    });
    Ok(s)
}
