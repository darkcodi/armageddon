//! What a text names, in the form that the bridges use for it (SPEC §6.1). A provider's text can
//! name anything: this only says what stands there, and the search looks at what exists.
use std::borrow::Cow;

/// Standards, versions, models, severities and years that look like a Jira key.
const NOT_JIRA: [&str; 20] = [
    "AES", "ANSI", "COVID", "CVE", "CWE", "FY", "GPL", "GPT", "HTTP", "IEEE", "ISO", "PEP", "PHP",
    "RFC", "RSA", "SEV", "SHA", "TLS", "UTF", "UTC",
];
/// Whether this is no project of Jira. Priorities, quarters and halves look like one too, as in
/// P0-1 and Q4-2026.
fn is_other(project: &str) -> bool {
    NOT_JIRA.contains(&project)
        || matches!(project.as_bytes(), [b'P' | b'Q' | b'H', digit] if digit.is_ascii_digit())
}
/// The systems of the built-in bridges, and GitHub, which SPEC §6.1 has too.
const SYSTEMS: [&str; 6] = ["gitlab", "github", "jira", "sentry", "slack", "splunk"];

/// Something that a text names.
pub(super) struct Named<'t> {
    pub name: String,
    /// Where a link goes. A name without one can't be checked.
    pub host: Option<&'t str>,
    /// Another name of the same item: the reply that a link to a thread is for.
    pub also: Option<String>,
}
impl Named<'_> {
    fn plain(name: String) -> Self {
        Self {
            name,
            host: None,
            also: None,
        }
    }
}

/// The parts of a text between spaces, brackets and quotes.
pub(super) fn tokens(text: &str) -> impl Iterator<Item = &str> {
    let ends = |c: char| match c {
        '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '`' | '|' | ',' | ';' => true,
        _ if c.is_ascii() => c.is_ascii_whitespace() || c.is_ascii_control(),
        '“' | '”' | '„' | '«' | '»' | '‘' | '’' => true,
        _ => c.is_whitespace() || c.is_control(),
    };
    text.split(ends).filter(|token| !token.is_empty())
}

/// Everything that a text names, in its order. `project` is the GitLab project that it is in, where
/// `!12` alone means something.
pub(super) fn read<'t>(text: &'t str, project: Option<&str>, add: &mut impl FnMut(Named<'t>)) {
    for token in tokens(text) {
        if token.len() > 2048 {
            continue;
        }
        if token.contains("://") {
            link(token, add);
        } else if let Some((path, number)) = token.rsplit_once('!') {
            let number = number.trim_end_matches(|c: char| !c.is_ascii_digit());
            let path = path.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
            let path = if path.is_empty() { project } else { Some(path) };
            let name = path.and_then(|path| in_project("mr", path, '!', number));
            name.into_iter().for_each(|name| add(Named::plain(name)));
        }
        jira(token, add);
        if let Some(id) = short_id(token) {
            add(Named::plain(format!("short:{id}")));
        }
    }
}

/// How Sentry calls an issue in texts, such as PAYMENTS-API-1A.
pub(super) fn short_id(token: &str) -> Option<&str> {
    let id = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
    let fits = |b: u8| b.is_ascii_uppercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_');
    let good = (4..=64).contains(&id.len()) && id.contains('-') && id.bytes().all(fits);
    good.then_some(id)
}

fn number(text: &str) -> bool {
    let digits = text.bytes().all(|b| b.is_ascii_digit());
    digits && (1..=18).contains(&text.len()) && !text.starts_with('0')
}
/// `gitlab:mr:group/project!12`, if the path can be one of a project.
fn in_project(kind: &str, path: &str, sign: char, id: &str) -> Option<String> {
    let segment = |s: &str| {
        !s.bytes().all(|b| b == b'.')
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    };
    let good = path.len() <= 192 && path.contains('/') && path.split('/').all(segment);
    (good && number(id)).then(|| format!("gitlab:{kind}:{path}{sign}{id}"))
}
/// Whether a text is the time of a Slack message.
fn is_ts(text: &str) -> bool {
    text.split_once('.').is_some_and(|(seconds, micros)| {
        (9..=11).contains(&seconds.len()) && micros.len() == 6 && number(seconds) && {
            micros.bytes().all(|b| b.is_ascii_digit())
        }
    })
}
fn message(channel: &str, ts: &str) -> Option<String> {
    let good = channel.len() >= 3 && channel.bytes().all(|b| b.is_ascii_alphanumeric());
    (good && is_ts(ts)).then(|| format!("slack:msg:{channel}:{ts}"))
}

/// The host, path and query of a web address, without what a sentence adds after it.
fn parts(token: &str) -> Option<(&str, &str, &str)> {
    let rest = token
        .split_once("https://")
        .or_else(|| token.split_once("http://"))?
        .1;
    let rest = rest.trim_end_matches(['.', ':', '!', '?', '*', '_', '~', '…']);
    let rest = rest.split_once('#').map_or(rest, |(rest, _)| rest);
    let (rest, query) = rest.split_once('?').unwrap_or((rest, ""));
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    // What stands before an @ only looks like the host.
    let good = !host.is_empty() && !host.contains('@') && host.is_ascii();
    good.then_some((host, path.trim_end_matches('/'), query))
}

/// An address in the same form for everybody who writes it. Splunk adds the language.
pub(super) fn address(token: &str) -> Option<String> {
    let (host, path, query) = parts(token)?;
    let path = path.strip_prefix("en-US/").unwrap_or(path);
    let mark = if query.is_empty() { "" } else { "?" };
    let host = host.to_ascii_lowercase();
    Some(format!("url:https://{host}/{path}{mark}{query}"))
}

fn link<'t>(token: &'t str, add: &mut impl FnMut(Named<'t>)) {
    let Some((host, path, query)) = parts(token) else {
        return;
    };
    let known = known_link(&host.to_ascii_lowercase(), path, query);
    let known = known.or_else(|| address(token).map(|name| (name, None)));
    if let Some((name, also)) = known {
        add(Named {
            name,
            host: Some(host),
            also,
        });
    }
}

fn known_link(host: &str, path: &str, query: &str) -> Option<(String, Option<String>)> {
    let value = |key: &str| {
        let mut pairs = url::form_urlencoded::parse(query.as_bytes());
        pairs.find(|(name, _)| name == key).map(|(_, v)| v)
    };
    let all: Vec<&str> = path.split('/').collect();
    let one = |name: String| Some((name, None));
    if host.ends_with(".slack.com") {
        return match *all.as_slice() {
            ["archives", channel, message_id] => {
                let digits = message_id.strip_prefix('p')?;
                let (seconds, micros) = digits.split_at_checked(digits.len().checked_sub(6)?)?;
                let this = message(channel, &format!("{seconds}.{micros}"))?;
                let root = value("thread_ts").and_then(|ts| message(channel, &ts));
                match root.filter(|root| *root != this) {
                    Some(root) => Some((root, Some(this))),
                    None => one(this),
                }
            }
            ["client", _, _, "thread", thread] => {
                let (channel, ts) = thread.split_once('-')?;
                one(message(channel, ts)?)
            }
            _ => None,
        };
    }
    if host == "github.com" {
        return match *all.as_slice() {
            [owner, repo, kind @ ("pull" | "issues"), id, ..] if number(id) => {
                let kind = if kind == "pull" { "pr" } else { "issue" };
                one(format!("github:{kind}:{owner}/{repo}#{id}"))
            }
            _ => None,
        };
    }
    // Older GitLab versions have no "-" in front.
    for (part, kind, sign) in [
        ("/merge_requests/", "mr", '!'),
        ("/-/issues/", "issue", '#'),
        ("/-/work_items/", "issue", '#'),
        ("/-/pipelines/", "pipeline", '#'),
    ] {
        if let Some((project, rest)) = path.split_once(part) {
            let project = project.strip_suffix("/-").unwrap_or(project);
            let id = rest.split('/').next().unwrap_or_default();
            return one(in_project(kind, project, sign, id)?);
        }
    }
    if host.contains("sentry") || all.contains(&"organizations") {
        let at = all.iter().position(|part| *part == "issues")?;
        let id = all.get(at + 1).filter(|id| number(id))?;
        return one(format!("sentry:issue:{id}"));
    }
    if host.contains("splunk") {
        // /app/<app>/alert?s=/servicesNS/nobody/<app>/saved/searches/<name>
        let saved = value("s")?;
        let (before, name) = saved.split_once("/saved/searches/")?;
        let app = before.rsplit('/').next()?;
        let good = |s: &str| !s.is_empty() && !s.contains(char::is_whitespace);
        return (good(app) && good(name)).then(|| (format!("splunk:search:{app}/{name}"), None));
    }
    None
}

/// Jira keys, such as PAY-42, by the rules of the bridges.
fn jira<'t>(token: &'t str, add: &mut impl FnMut(Named<'t>)) {
    let bytes = token.as_bytes();
    let at = |i: usize| bytes.get(i).copied().unwrap_or_default();
    let run = |from: usize, fits: fn(u8) -> bool| {
        let rest = bytes.get(from..).unwrap_or_default();
        from + rest.iter().take_while(|b| fits(**b)).count()
    };
    let mut i = 0;
    while i < bytes.len() {
        // The end of PAYMENTS-API-1 is no key of its own.
        let inside = i > 0 && at(i - 1).is_ascii_alphanumeric()
            || i > 1 && at(i - 1) == b'-' && (at(i - 2).is_ascii_uppercase());
        if inside || !at(i).is_ascii_uppercase() {
            i += 1;
            continue;
        }
        let dash = run(i, |b| {
            b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'
        });
        let end = run(dash + 1, |b| b.is_ascii_digit());
        let version = at(end) == b'.' && at(end + 1).is_ascii_digit();
        let project = token.get(i..dash).unwrap_or_default();
        let good = at(dash) == b'-'
            && (2..=10).contains(&project.len())
            && number(token.get(dash + 1..end).unwrap_or_default())
            && !at(end).is_ascii_alphanumeric()
            && !version
            && !is_other(project);
        if good {
            let key = token.get(i..end).unwrap_or_default();
            add(Named::plain(format!("jira:issue:{key}")));
        }
        i = if good { end } else { dash.max(i + 1) };
    }
}

/// A key in small letters, or in a branch such as pay-42-retries. Much else looks like that, so it
/// only counts when there is such an item.
pub(super) fn small_key(text: &str) -> Option<String> {
    let mut parts = text.split(['-', '_']);
    let (project, id) = (parts.next()?, parts.next()?);
    let good = (2..=10).contains(&project.len())
        && project.bytes().all(|b| b.is_ascii_alphanumeric())
        && project.starts_with(|c: char| c.is_ascii_alphabetic());
    (good && number(id)).then(|| format!("jira:issue:{}-{id}", project.to_ascii_uppercase()))
}

/// The system, the type and the key of a name.
pub(super) fn split(name: &str) -> (&str, &str, &str) {
    let (system, rest) = name.split_once(':').unwrap_or((name, ""));
    let (kind, key) = rest.split_once(':').unwrap_or((rest, ""));
    // slack-acme is Slack too.
    let system = system.split('-').next().unwrap_or(system);
    (system, kind, key)
}
/// Whether a word is a name in the bridges' own form.
pub(super) fn is_ref(text: &str) -> bool {
    SYSTEMS.contains(&split(text).0) && armageddon_proto::Ref::try_from(text.to_owned()).is_ok()
}
/// Whether a bridge took something else for a Jira key.
pub(super) fn is_junk(name: &str) -> bool {
    let key = name.strip_prefix("jira:issue:");
    key.and_then(|key| key.split_once('-'))
        .is_some_and(|(project, _)| is_other(project))
}
/// The item that a comment, a push or a change of status belongs to. Others are their own.
pub(super) fn item(name: &str) -> Cow<'_, str> {
    let (system, kind, key) = split(name);
    let kind = match (system, kind) {
        ("gitlab", "note" | "version" | "state") => "mr",
        ("jira", "comment" | "changelog" | "assignment" | "transition") => "issue",
        ("sentry", "activity" | "comment") => "issue",
        _ => return Cow::Borrowed(name),
    };
    let system = name.split(':').next().unwrap_or(system);
    let key = key.split(':').next().unwrap_or(key);
    Cow::Owned(format!("{system}:{kind}:{key}"))
}
/// Whether a name is that of a place or a person. What is in the same one isn't related.
pub(super) fn is_place(name: &str) -> bool {
    matches!(
        split(name).1,
        "channel" | "project" | "user" | "group" | "team" | "board" | "sprint" | "repo"
    )
}
