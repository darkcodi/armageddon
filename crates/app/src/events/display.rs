//! Structured display model and GPUI renderer for stored bridge events.
//!
//! Surfaces source-specific context without parsing untrusted event text as markup:
//! - GitLab: repo and MR (`pay/api!118`) as a clickable link (with MR title when distinct), plus
//!   clickable short commit SHAs for `"New commits"` push events.
//! - Slack: channel/DM and thread (with clickable links when safe web URLs are present).

use armageddon_proto::events::FieldValue;
use armageddon_proto::local_api::events::FoundEvent;
use armageddon_proto::{Event, Link};
use gpui::{
    AnyElement, App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div, prelude::FluentBuilder as _, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};

use crate::agents::words::visible;
use crate::theme::States;
use crate::ui::{self, StyledExt as _, text};

const SHORT_SHA_LEN: usize = 8;
const MAX_THREAD_TOPIC_CHARS: usize = 60;
const MAX_URL_BYTES: usize = 2048;

/// An inline label paired with an optional safe external web URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EventLink {
    pub label: String,
    pub url: Option<String>,
    pub tooltip: Option<String>,
}

/// One clickable short commit SHA for a GitLab push (`New commits`) event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CommitLink {
    /// Short SHA for display (up to 8 lowercase hex chars, matching GitLab's `short_id`).
    pub short: String,
    /// Full (or longest known) SHA used in the commit URL and tooltip.
    pub sha: String,
    pub url: Option<String>,
}

/// Source-specific place/context header shown above an event's summary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum EventContext {
    /// GitLab event with repo and optional MR (clickable link) plus optional MR title.
    GitLab {
        /// Primary clickable reference: `<repo>!<iid>` when linked to an MR, else `<repo>`.
        link: EventLink,
        /// Optional MR title (omitted when empty or redundant with the event's own title).
        mr_title: Option<String>,
    },
    /// Slack event with channel/DM and optional thread.
    Slack {
        /// Channel (e.g. `#team-payments`) or DM (e.g. `DM · Dana Kim`).
        channel: EventLink,
        /// Present when this message is a reply inside a thread (`thread: <topic>` or `thread`).
        thread: Option<EventLink>,
    },
}

/// Complete structured presentation for one stored event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EventDisplay {
    pub context: Option<EventContext>,
    pub summary: String,
    pub commits: Vec<CommitLink>,
}

impl EventDisplay {
    /// Builds a structured, UI-safe display model from a stored [`FoundEvent`].
    pub(crate) fn from_found(found: &FoundEvent) -> Self {
        let event = &found.event;
        let summary = build_summary(event);
        if event.deleted {
            let context = if is_gitlab(found) {
                gitlab_context(event, false).0
            } else if is_slack(found) {
                slack_context(event, false)
            } else {
                None
            };
            return Self {
                context,
                summary,
                commits: Vec::new(),
            };
        }
        if is_gitlab(found) {
            let (context, project_url) = gitlab_context(event, true);
            let commits = gitlab_commits(event, project_url.as_deref());
            Self {
                context,
                summary,
                commits,
            }
        } else if is_slack(found) {
            Self {
                context: slack_context(event, true),
                summary,
                commits: Vec::new(),
            }
        } else {
            Self {
                context: None,
                summary,
                commits: Vec::new(),
            }
        }
    }

    /// Plain-text context string for compact list rows (e.g. Activity list meta).
    pub(crate) fn plain_context(&self) -> Option<String> {
        match self.context.as_ref()? {
            EventContext::GitLab { link, .. } => Some(link.label.clone()),
            EventContext::Slack { channel, thread } => match thread {
                Some(thr) => Some(format!("{} · {}", channel.label, thr.label)),
                None => Some(channel.label.clone()),
            },
        }
    }

    /// Plain-text short commit list joined by `, `, if any commits were extracted.
    pub(crate) fn plain_commits(&self) -> Option<String> {
        if self.commits.is_empty() {
            return None;
        }
        Some(
            self.commits
                .iter()
                .map(|c| c.short.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        )
    }
}

/// Validates that `raw` is a safe absolute `http://` or `https://` URL without userinfo,
/// backslashes, bridge tokens, or invisible/control characters.
pub(crate) fn safe_web_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let link = Link::try_from(trimmed).ok()?;
    safe_link(&link)
}

fn safe_link(link: &Link) -> Option<String> {
    let url = link.web()?;
    let (_, rest) = url.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    let ok = !host.is_empty()
        && !host.contains('@')
        && url.len() <= MAX_URL_BYTES
        && !url.contains('\\')
        && !url.contains("armb_")
        && !url.chars().any(char::is_control)
        && visible(url) == url;
    ok.then(|| url.to_owned())
}

fn collapse_visible(raw: &str) -> String {
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    visible(&collapsed)
}

fn build_summary(event: &Event) -> String {
    if event.deleted {
        return "Deleted event".to_owned();
    }
    let actor = event
        .actor
        .as_ref()
        .map(|a| a.display_name.as_deref().unwrap_or(&a.name))
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mut snippet = event
        .title
        .as_deref()
        .or_else(|| event.text.as_ref().map(|t| t.as_str()))
        .unwrap_or(event.kind.as_str())
        .to_owned();
    if let Some(actor) = actor
        && !snippet.starts_with(actor)
    {
        snippet = format!("{actor}: {snippet}");
    }
    visible(&snippet)
}

fn is_system(value: &str, prefix: &str) -> bool {
    value == prefix
        || value
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('-'))
}

fn is_gitlab(found: &FoundEvent) -> bool {
    let event = &found.event;
    is_system(event.subject.system(), "gitlab")
        || event
            .location
            .as_ref()
            .and_then(|l| l.r#ref.as_ref())
            .is_some_and(|r| is_system(r.system(), "gitlab"))
        || is_system(found.bridge.as_str(), "gitlab")
}

fn is_slack(found: &FoundEvent) -> bool {
    let event = &found.event;
    is_system(event.subject.system(), "slack")
        || event
            .location
            .as_ref()
            .and_then(|l| l.r#ref.as_ref())
            .is_some_and(|r| is_system(r.system(), "slack"))
        || is_system(found.bridge.as_str(), "slack")
}

fn is_commit_sha(text: &str) -> bool {
    (7..=40).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_hexdigit())
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(SHORT_SHA_LEN).collect()
}

fn parse_mr_key(key: &str) -> Option<(&str, &str)> {
    let (path, iid) = key.rsplit_once('!')?;
    if path.is_empty() || iid.is_empty() || !iid.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((path, iid))
}

fn parse_mr_from_url(url: &str) -> Option<(&str, &str)> {
    let (_, after_scheme) = url.split_once("://")?;
    let (_, path) = after_scheme.split_once('/')?;
    let (project, tail) = path.split_once("/-/merge_requests/")?;
    let iid_len = tail.bytes().take_while(u8::is_ascii_digit).count();
    if project.is_empty() || iid_len == 0 {
        return None;
    }
    Some((project, tail.get(..iid_len)?))
}

fn gitlab_project_url(event: &Event) -> Option<String> {
    if let Some(url) = event
        .location
        .as_ref()
        .and_then(|l| l.url.as_ref())
        .and_then(safe_link)
    {
        return Some(url.trim_end_matches('/').to_owned());
    }
    let event_url = event.url.as_ref().and_then(safe_link)?;
    let (project, _) = event_url.split_once("/-/")?;
    safe_web_url(project.trim_end_matches('/'))
}

fn gitlab_mr_title(event: &Event, mr_iid: &str) -> Option<String> {
    let raw = event.subject_title.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let marker = format!("!{mr_iid}");
    let extracted = if let Some(rest) = raw.strip_prefix(&marker) {
        rest.trim()
    } else if let Some((_, rest)) = raw.split_once(&format!(" {marker} ")) {
        rest.trim()
    } else if raw.ends_with(&format!(" {marker}")) {
        ""
    } else {
        raw
    };
    let cleaned = collapse_visible(extracted);
    if cleaned.is_empty() {
        return None;
    }
    // Avoid repeating the MR title when the event's own title already is the MR title (e.g. change.opened).
    if let Some(ev_title) = event.title.as_deref() {
        let ev_clean = collapse_visible(ev_title);
        let ev_stripped = ev_clean
            .strip_prefix(&marker)
            .map(str::trim)
            .unwrap_or(&ev_clean);
        if ev_stripped.eq_ignore_ascii_case(&cleaned) {
            return None;
        }
    }
    Some(cleaned)
}

fn gitlab_context(event: &Event, allow_links: bool) -> (Option<EventContext>, Option<String>) {
    let project_url = allow_links.then(|| gitlab_project_url(event)).flatten();
    let safe_event_url = allow_links
        .then(|| event.url.as_ref().and_then(safe_link))
        .flatten();

    let mr_from_subject = (event.subject.ref_type() == "mr")
        .then(|| parse_mr_key(event.subject.key()))
        .flatten();
    let mr_from_refs = event
        .refs
        .iter()
        .find(|r| r.ref_type() == "mr")
        .and_then(|r| parse_mr_key(r.key()));
    let mr_from_url = event
        .url
        .as_ref()
        .and_then(|u| u.web())
        .and_then(parse_mr_from_url);

    let mr_pair = mr_from_subject.or(mr_from_refs).or(mr_from_url);

    let repo_from_loc_ref = event
        .location
        .as_ref()
        .and_then(|l| l.r#ref.as_ref())
        .filter(|r| r.ref_type() == "project")
        .map(|r| r.key())
        .filter(|s| !s.is_empty());
    let repo_from_loc_label = event
        .location
        .as_ref()
        .map(|l| l.label.trim())
        .filter(|s| !s.is_empty());
    let repo_from_pipeline = (event.subject.ref_type() == "pipeline")
        .then(|| event.subject.key().rsplit_once('#').map(|(p, _)| p))
        .flatten()
        .filter(|s| !s.is_empty());

    let repo_path = repo_from_loc_ref
        .or(repo_from_loc_label)
        .or_else(|| mr_pair.map(|(p, _)| p))
        .or(repo_from_pipeline)
        .map(collapse_visible)
        .filter(|s| !s.is_empty());

    if let Some((_, iid)) = mr_pair {
        let label = match &repo_path {
            Some(repo) => format!("{repo}!{iid}"),
            None => format!("!{iid}"),
        };
        let url = if allow_links {
            project_url
                .as_deref()
                .and_then(|base| safe_web_url(&format!("{base}/-/merge_requests/{iid}")))
                .or_else(|| {
                    safe_event_url
                        .as_deref()
                        .filter(|u| u.contains("/-/merge_requests/"))
                        .map(str::to_owned)
                })
        } else {
            None
        };
        let mr_title = gitlab_mr_title(event, iid);
        let context = EventContext::GitLab {
            link: EventLink {
                label,
                tooltip: url.clone(),
                url,
            },
            mr_title,
        };
        return (Some(context), project_url);
    }

    if let Some(repo) = repo_path {
        let url = if allow_links {
            project_url.clone()
        } else {
            None
        };
        let context = EventContext::GitLab {
            link: EventLink {
                label: repo,
                tooltip: url.clone(),
                url,
            },
            mr_title: None,
        };
        return (Some(context), project_url);
    }

    (None, project_url)
}

fn gitlab_commits(event: &Event, project_url: Option<&str>) -> Vec<CommitLink> {
    let mut shas: Vec<String> = Vec::new();
    if let Some(FieldValue::List(items)) = event.fields.get("commits") {
        for item in items.iter() {
            let candidate = item.as_str().trim();
            if is_commit_sha(candidate) {
                let lower = candidate.to_ascii_lowercase();
                if !shas.contains(&lower) {
                    shas.push(lower);
                }
            }
        }
    }
    let is_push_event = event.id.ref_type() == "version"
        || event
            .title
            .as_deref()
            .is_some_and(|t| t.trim() == "New commits");
    if shas.is_empty()
        && is_push_event
        && let Some(FieldValue::String(head)) = event.fields.get("head_sha")
    {
        let candidate = head.as_str().trim();
        if is_commit_sha(candidate) {
            shas.push(candidate.to_ascii_lowercase());
        }
    }
    shas.into_iter()
        .map(|sha| {
            let short = short_sha(&sha);
            let url = project_url.and_then(|base| safe_web_url(&format!("{base}/-/commit/{sha}")));
            CommitLink { short, sha, url }
        })
        .collect()
}

fn derive_slack_channel_url(message_url: Option<&str>) -> Option<String> {
    let url = message_url?;
    let (scheme_host, rest) = url.split_once("/archives/")?;
    let channel = rest.split(['/', '?', '#']).next()?;
    if channel.is_empty() || !channel.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return None;
    }
    safe_web_url(&format!("{scheme_host}/archives/{channel}"))
}

fn slack_url_has_other_thread_ts(url: &str, msg_ts: Option<&str>) -> bool {
    let Some((_, query)) = url.split_once('?') else {
        return false;
    };
    query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| *k == "thread_ts")
        .is_some_and(|(_, ts)| msg_ts.is_none_or(|m| m != ts))
}

fn slack_channel_and_ts(reference: &armageddon_proto::Ref) -> Option<(&str, &str)> {
    (reference.ref_type() == "msg")
        .then(|| reference.key().split_once(':'))
        .flatten()
        .filter(|(ch, ts)| !ch.is_empty() && !ts.is_empty())
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut cut: String = text.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

fn slack_thread_topic(
    event: &Event,
    raw_place: Option<&str>,
    channel_label: &str,
) -> Option<String> {
    if let Some(raw_subject) = event.subject_title.as_deref() {
        let cleaned = collapse_visible(raw_subject);
        if !cleaned.is_empty() {
            let stripped = raw_place
                .and_then(|p| cleaned.strip_prefix(&format!("{p}: ")))
                .or_else(|| cleaned.strip_prefix(&format!("{channel_label}: ")))
                .map(str::trim);
            let candidate = match stripped {
                Some(rest) if !rest.is_empty() => Some(rest),
                Some(_) => None,
                None => {
                    let same_as_place = raw_place.is_some_and(|p| cleaned == p)
                        || cleaned == channel_label
                        || cleaned.trim_start_matches('#') == channel_label.trim_start_matches('#');
                    (!same_as_place).then_some(cleaned.as_str())
                }
            };
            if let Some(topic) = candidate {
                return Some(truncate_chars(topic, MAX_THREAD_TOPIC_CHARS));
            }
        }
    }
    if let Some(first) = event.context.first() {
        let line = first
            .text
            .as_str()
            .lines()
            .find(|l| !l.trim().is_empty())
            .map(collapse_visible)
            .filter(|s| !s.is_empty());
        if let Some(topic) = line {
            return Some(truncate_chars(&topic, MAX_THREAD_TOPIC_CHARS));
        }
    }
    None
}

fn slack_context(event: &Event, allow_links: bool) -> Option<EventContext> {
    let channel_from_loc = event
        .location
        .as_ref()
        .and_then(|l| l.r#ref.as_ref())
        .filter(|r| r.ref_type() == "channel")
        .map(|r| r.key())
        .filter(|s| !s.is_empty());
    let subject_parts = slack_channel_and_ts(&event.subject);
    let id_parts = slack_channel_and_ts(&event.id);
    let channel_id = channel_from_loc
        .or_else(|| subject_parts.map(|(ch, _)| ch))
        .or_else(|| id_parts.map(|(ch, _)| ch));

    let is_dm =
        event.kind.as_str() == "message.dm" || channel_id.is_some_and(|id| id.starts_with('D'));

    let raw_place = event
        .location
        .as_ref()
        .map(|l| collapse_visible(&l.label))
        .filter(|s| !s.is_empty());

    let channel_label = if is_dm {
        match raw_place.as_deref() {
            None | Some("Direct message") | Some("DM") => "DM".to_owned(),
            Some(label) if label.starts_with("DM") || label.starts_with("Group DM") => {
                label.to_owned()
            }
            Some(label) => format!("DM · {label}"),
        }
    } else if let Some(label) = &raw_place {
        if label.starts_with('#') {
            label.clone()
        } else {
            format!("#{label}")
        }
    } else {
        let id = channel_id?;
        format!("#{id}")
    };

    let msg_ts = id_parts.map(|(_, ts)| ts);
    let is_thread = (event.subject.ref_type() == "msg" && event.subject != event.id)
        || event.kind.as_str() == "message.thread_reply"
        || event
            .url
            .as_ref()
            .and_then(|u| u.web())
            .is_some_and(|u| slack_url_has_other_thread_ts(u, msg_ts));

    let message_url = allow_links
        .then(|| event.url.as_ref().and_then(safe_link))
        .flatten();
    let channel_url = if allow_links {
        event
            .location
            .as_ref()
            .and_then(|l| l.url.as_ref())
            .and_then(safe_link)
            .or_else(|| derive_slack_channel_url(message_url.as_deref()))
    } else {
        None
    };

    if is_thread {
        let topic = slack_thread_topic(event, raw_place.as_deref(), &channel_label);
        let thread_label = match topic {
            Some(topic) => format!("thread: {topic}"),
            None => "thread".to_owned(),
        };
        let thread_url = if allow_links {
            message_url.or_else(|| {
                event
                    .context
                    .first()
                    .and_then(|c| c.url.as_ref())
                    .and_then(safe_link)
            })
        } else {
            None
        };
        Some(EventContext::Slack {
            channel: EventLink {
                label: channel_label,
                tooltip: channel_url.clone(),
                url: channel_url,
            },
            thread: Some(EventLink {
                label: thread_label,
                tooltip: thread_url.clone(),
                url: thread_url,
            }),
        })
    } else {
        let primary_url = message_url.or(channel_url);
        Some(EventContext::Slack {
            channel: EventLink {
                label: channel_label,
                tooltip: primary_url.clone(),
                url: primary_url,
            },
            thread: None,
        })
    }
}

/// Renders an [`EventLink`] as either a clickable `theme.link` element (hover-underlined with URL
/// tooltip) or plain muted text when no safe web URL is available.
fn render_link(
    id: String,
    selector: String,
    link: &EventLink,
    size: f32,
    weight: u16,
    truncate_flex: bool,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let color = if link.url.is_some() {
        theme.link
    } else {
        theme.muted_foreground
    };
    let label = text(size, weight, color, link.label.clone()).line_height(px(18.));
    let base = div()
        .id(SharedString::from(id.clone()))
        .debug_selector(move || selector.clone())
        .when(truncate_flex, |d| d.flex_1().min_w_0())
        .when(!truncate_flex, |d| d.flex_none().max_w(px(280.)))
        .child(label.truncate());
    if let Some(url) = link.url.clone() {
        let tip = link.tooltip.clone().unwrap_or_else(|| url.clone());
        base.cursor_pointer()
            .hover(|s| s.underline())
            .tooltip(ui::whole_text_tip(format!("{id}-tip"), tip))
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                cx.open_url(&url);
            })
            .into_any_element()
    } else {
        base.into_any_element()
    }
}

/// Renders the clickable commit SHA chips for a GitLab push event.
pub(crate) fn render_commit_chips(
    commits: &[CommitLink],
    key_prefix: &str,
    cx: &App,
) -> Vec<AnyElement> {
    let theme = cx.theme();
    let states = States::current(cx);
    commits
        .iter()
        .enumerate()
        .map(|(i, commit)| {
            let id = format!("event-commit-{key_prefix}-{i}");
            let selector = format!("event-commit-{key_prefix}-{}", commit.short);
            let chip = div()
                .id(SharedString::from(id.clone()))
                .debug_selector(move || selector.clone())
                .mono()
                .text_size(px(12.))
                .line_height(px(18.))
                .px(px(5.))
                .py(px(1.))
                .rounded(px(4.))
                .bg(states.code_background.0)
                .flex_none()
                .child(commit.short.clone());
            if let Some(url) = commit.url.clone() {
                let tip = if commit.sha != commit.short {
                    format!("{}\n{url}", commit.sha)
                } else {
                    url.clone()
                };
                chip.text_color(theme.link)
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .tooltip(ui::whole_text_tip(format!("{id}-tip"), tip))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        cx.open_url(&url);
                    })
                    .into_any_element()
            } else {
                chip.text_color(theme.muted_foreground)
                    .tooltip(ui::whole_text_tip(format!("{id}-tip"), commit.sha.clone()))
                    .into_any_element()
            }
        })
        .collect()
}

/// Renders the source-specific context header line (GitLab repo/MR or Slack channel/thread).
pub(crate) fn render_context_line(
    context: &EventContext,
    key_prefix: &str,
    cx: &App,
) -> AnyElement {
    let theme = cx.theme();
    let states = States::current(cx);
    let muted = theme.muted_foreground;
    let subtle = states.foreground_subtle.0;

    match context {
        EventContext::GitLab { link, mr_title } => h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(6.))
            .child(render_link(
                format!("event-gl-{key_prefix}"),
                format!("event-gitlab-link-{key_prefix}"),
                link,
                12.,
                500,
                mr_title.is_none(),
                cx,
            ))
            .when_some(mr_title.as_ref(), |row, title| {
                row.child(text(12., 400, subtle, "·").flex_none()).child(
                    text(12., 400, muted, title.clone())
                        .line_height(px(18.))
                        .truncate()
                        .flex_1()
                        .min_w_0(),
                )
            })
            .into_any_element(),
        EventContext::Slack { channel, thread } => h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(6.))
            .child(render_link(
                format!("event-sl-ch-{key_prefix}"),
                format!("event-slack-channel-{key_prefix}"),
                channel,
                12.,
                500,
                thread.is_none(),
                cx,
            ))
            .when_some(thread.as_ref(), |row, thr| {
                row.child(text(12., 400, subtle, "·").flex_none())
                    .child(render_link(
                        format!("event-sl-th-{key_prefix}"),
                        format!("event-slack-thread-{key_prefix}"),
                        thr,
                        12.,
                        400,
                        true,
                        cx,
                    ))
            })
            .into_any_element(),
    }
}

/// Renders an event's full body: optional source context line (GitLab repo/MR, Slack
/// channel/thread), main summary, and clickable short commit SHAs for GitLab pushes.
pub(crate) fn render_event_body(found: &FoundEvent, key_prefix: &str, cx: &App) -> AnyElement {
    let display = EventDisplay::from_found(found);
    render_event_display(&display, key_prefix, false, cx)
}

/// Renders a pre-built [`EventDisplay`]. When `truncate_summary` is true (compact evidence lists),
/// single-line summaries without commit chips truncate with an ellipsis.
pub(crate) fn render_event_display(
    display: &EventDisplay,
    key_prefix: &str,
    truncate_summary: bool,
    cx: &App,
) -> AnyElement {
    let fg = cx.theme().foreground;
    let context_el = display
        .context
        .as_ref()
        .map(|ctx| render_context_line(ctx, key_prefix, cx));

    let summary_el: AnyElement = if display.commits.is_empty() {
        let summary_text = if truncate_summary {
            collapse_visible(&display.summary)
        } else {
            display.summary.clone()
        };
        let line = text(13., 400, fg, summary_text)
            .min_w_0()
            .line_height(px(20.));
        if truncate_summary {
            line.truncate().into_any_element()
        } else {
            line.into_any_element()
        }
    } else {
        let chips = render_commit_chips(&display.commits, key_prefix, cx);
        h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap_x(px(6.))
            .gap_y(px(3.))
            .child(text(13., 400, fg, display.summary.clone()).line_height(px(20.)))
            .children(chips)
            .into_any_element()
    };

    v_flex()
        .flex_1()
        .min_w_0()
        .gap(px(2.))
        .children(context_el)
        .child(summary_el)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn found(value: serde_json::Value) -> FoundEvent {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn gitlab_mr_comment_displays_repo_mr_link_and_mr_title() {
        let ev = found(json!({
            "bridge": "gitlab",
            "event": {
                "id": "gitlab:note:pay/api!118:902",
                "kind": "change.commented",
                "occurred_at": "2026-12-15T09:52:00Z",
                "scope": "reviews",
                "subject": "gitlab:mr:pay/api!118",
                "subject_title": "!118 Retry budget for the payment client",
                "text": "nit: call it `budget`",
                "actor": {"id": "19", "name": "dana", "display_name": "Dana Kim"},
                "location": {
                    "ref": "gitlab:project:pay/api",
                    "label": "pay/api",
                    "url": "https://gitlab.example.com/pay/api"
                },
                "url": "https://gitlab.example.com/pay/api/-/merge_requests/118#note_902",
                "fields": {"head_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"}
            },
            "observed_at": "2026-12-15T09:52:05Z",
            "received_at": "2026-12-15T09:52:05Z",
            "revised_at": "2026-12-15T09:52:05Z",
            "revision": 1
        }));

        let d = EventDisplay::from_found(&ev);
        assert_eq!(d.summary, "Dana Kim: nit: call it `budget`");
        assert!(d.commits.is_empty(), "non-push event must not list commits");
        assert_eq!(
            d.context,
            Some(EventContext::GitLab {
                link: EventLink {
                    label: "pay/api!118".into(),
                    url: Some("https://gitlab.example.com/pay/api/-/merge_requests/118".into()),
                    tooltip: Some("https://gitlab.example.com/pay/api/-/merge_requests/118".into()),
                },
                mr_title: Some("Retry budget for the payment client".into()),
            })
        );
    }

    #[test]
    fn gitlab_opened_does_not_duplicate_mr_title() {
        let ev = found(json!({
            "bridge": "gitlab",
            "event": {
                "id": "gitlab:mr:pay/api!120",
                "kind": "change.opened",
                "occurred_at": "2026-12-15T09:57:00Z",
                "scope": "mine",
                "subject": "gitlab:mr:pay/api!120",
                "subject_title": "!120 Billing: move to minor units",
                "title": "Billing: move to minor units",
                "actor": {"id": "42", "name": "zzz", "display_name": "Zed Ward"},
                "location": {
                    "ref": "gitlab:project:pay/api",
                    "label": "pay/api",
                    "url": "https://gitlab.example.com/pay/api"
                },
                "url": "https://gitlab.example.com/pay/api/-/merge_requests/120"
            },
            "observed_at": "2026-12-15T09:57:01Z",
            "received_at": "2026-12-15T09:57:01Z",
            "revised_at": "2026-12-15T09:57:01Z",
            "revision": 1
        }));

        let d = EventDisplay::from_found(&ev);
        assert_eq!(d.summary, "Zed Ward: Billing: move to minor units");
        assert_eq!(
            d.context,
            Some(EventContext::GitLab {
                link: EventLink {
                    label: "pay/api!120".into(),
                    url: Some("https://gitlab.example.com/pay/api/-/merge_requests/120".into()),
                    tooltip: Some("https://gitlab.example.com/pay/api/-/merge_requests/120".into()),
                },
                mr_title: None,
            })
        );
    }

    #[test]
    fn gitlab_new_commits_enumerates_clickable_short_shas_and_falls_back_to_head_sha() {
        // Multi-commit push with `fields.commits`.
        let multi = found(json!({
            "bridge": "gitlab",
            "event": {
                "id": "gitlab:version:pay/api!118:12",
                "kind": "change.updated",
                "occurred_at": "2026-12-15T09:53:00Z",
                "scope": "reviews",
                "subject": "gitlab:mr:pay/api!118",
                "subject_title": "!118 Retry budget for the payment client",
                "title": "New commits",
                "actor": {"id": "12", "name": "sam", "display_name": "Sam Patel"},
                "location": {
                    "ref": "gitlab:project:pay/api",
                    "label": "pay/api",
                    "url": "https://gitlab.example.com/pay/api"
                },
                "url": "https://gitlab.example.com/pay/api/-/merge_requests/118/diffs?diff_id=12",
                "fields": {
                    "head_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
                    "commits": [
                        "1111aaaa",
                        "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"
                    ]
                }
            },
            "observed_at": "2026-12-15T09:53:05Z",
            "received_at": "2026-12-15T09:53:05Z",
            "revised_at": "2026-12-15T09:53:05Z",
            "revision": 1
        }));

        let d = EventDisplay::from_found(&multi);
        assert_eq!(d.summary, "Sam Patel: New commits");
        assert_eq!(
            d.commits,
            vec![
                CommitLink {
                    short: "1111aaaa".into(),
                    sha: "1111aaaa".into(),
                    url: Some("https://gitlab.example.com/pay/api/-/commit/1111aaaa".into()),
                },
                CommitLink {
                    short: "a41c9e2f".into(),
                    sha: "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e".into(),
                    url: Some(
                        "https://gitlab.example.com/pay/api/-/commit/a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e".into()
                    ),
                },
            ]
        );
        assert_eq!(d.plain_commits().as_deref(), Some("1111aaaa, a41c9e2f"));

        // Legacy stored version event with only `head_sha` (no `commits` field yet).
        let legacy = found(json!({
            "bridge": "gitlab",
            "event": {
                "id": "gitlab:version:pay/api!118:11",
                "kind": "change.updated",
                "occurred_at": "2026-12-15T09:00:00Z",
                "scope": "reviews",
                "subject": "gitlab:mr:pay/api!118",
                "title": "New commits",
                "url": "https://gitlab.example.com/pay/api/-/merge_requests/118/diffs?diff_id=11",
                "fields": {
                    "head_sha": "5e0f2a7c9b4d1e6a3f8c0b2d7e9a4c6f1b3d5e80"
                }
            },
            "observed_at": "2026-12-15T09:00:05Z",
            "received_at": "2026-12-15T09:00:05Z",
            "revised_at": "2026-12-15T09:00:05Z",
            "revision": 1
        }));
        let d_legacy = EventDisplay::from_found(&legacy);
        assert_eq!(d_legacy.commits.len(), 1);
        assert_eq!(d_legacy.commits[0].short, "5e0f2a7c");
        assert_eq!(
            d_legacy.commits[0].url.as_deref(),
            Some(
                "https://gitlab.example.com/pay/api/-/commit/5e0f2a7c9b4d1e6a3f8c0b2d7e9a4c6f1b3d5e80"
            )
        );

        // Description edit (`change.updated` on a note, NOT a push) must NOT list commits.
        let desc = found(json!({
            "bridge": "gitlab",
            "event": {
                "id": "gitlab:note:pay/api!118:910",
                "kind": "change.updated",
                "occurred_at": "2026-12-15T09:55:00Z",
                "scope": "reviews",
                "subject": "gitlab:mr:pay/api!118",
                "text": "changed the description",
                "fields": {"head_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"}
            },
            "observed_at": "2026-12-15T09:55:05Z",
            "received_at": "2026-12-15T09:55:05Z",
            "revised_at": "2026-12-15T09:55:05Z",
            "revision": 1
        }));
        assert!(EventDisplay::from_found(&desc).commits.is_empty());
    }

    #[test]
    fn gitlab_pipeline_extracts_repo_and_mr_from_refs_and_subject_title() {
        let ev = found(json!({
            "bridge": "gitlab",
            "event": {
                "id": "gitlab:pipeline:pay/api#77:2026-12-15T09:58:30Z",
                "kind": "pipeline.failed",
                "occurred_at": "2026-12-15T09:58:30Z",
                "scope": "mine",
                "subject": "gitlab:pipeline:pay/api#77",
                "subject_title": "Pipeline #77 of !120 Billing: move to minor units",
                "title": "Pipeline failed: lint, test_proration",
                "location": {
                    "ref": "gitlab:project:pay/api",
                    "label": "pay/api",
                    "url": "https://gitlab.example.com/pay/api"
                },
                "url": "https://gitlab.example.com/pay/api/-/pipelines/77",
                "refs": ["gitlab:mr:pay/api!120"]
            },
            "observed_at": "2026-12-15T09:58:31Z",
            "received_at": "2026-12-15T09:58:31Z",
            "revised_at": "2026-12-15T09:58:31Z",
            "revision": 1
        }));
        let d = EventDisplay::from_found(&ev);
        assert_eq!(
            d.context,
            Some(EventContext::GitLab {
                link: EventLink {
                    label: "pay/api!120".into(),
                    url: Some("https://gitlab.example.com/pay/api/-/merge_requests/120".into()),
                    tooltip: Some("https://gitlab.example.com/pay/api/-/merge_requests/120".into()),
                },
                mr_title: Some("Billing: move to minor units".into()),
            })
        );
    }

    #[test]
    fn slack_displays_channel_for_top_level_and_channel_with_thread_for_replies() {
        let top = found(json!({
            "bridge": "slack",
            "event": {
                "id": "slack:msg:C0123:1734199920.000300",
                "kind": "message.channel",
                "occurred_at": "2026-12-14T16:12:00Z",
                "scope": "channel:C0123",
                "subject": "slack:msg:C0123:1734199920.000300",
                "subject_title": "#team-payments: Rounding should be half-up",
                "text": "Rounding should be half-up",
                "actor": {"id": "U0DANA", "name": "dana", "display_name": "Dana Kim"},
                "location": {
                    "ref": "slack:channel:C0123",
                    "label": "#team-payments",
                    "url": "https://acme.slack.com/archives/C0123"
                },
                "url": "https://acme.slack.com/archives/C0123/p1734199920000300"
            },
            "observed_at": "2026-12-14T16:12:01Z",
            "received_at": "2026-12-14T16:12:01Z",
            "revised_at": "2026-12-14T16:12:01Z",
            "revision": 1
        }));
        let d_top = EventDisplay::from_found(&top);
        assert_eq!(
            d_top.context,
            Some(EventContext::Slack {
                channel: EventLink {
                    label: "#team-payments".into(),
                    url: Some("https://acme.slack.com/archives/C0123/p1734199920000300".into()),
                    tooltip: Some("https://acme.slack.com/archives/C0123/p1734199920000300".into()),
                },
                thread: None,
            })
        );

        let reply = found(json!({
            "bridge": "slack",
            "event": {
                "id": "slack:msg:C0123:1734259200.000100",
                "kind": "message.mention",
                "occurred_at": "2026-12-15T09:21:00Z",
                "scope": "mentions",
                "subject": "slack:msg:C0123:1734259000.000050",
                "subject_title": "#team-payments: release planning",
                "text": "@zzz can you look at PAY-42?",
                "actor": {"id": "U0DANA", "name": "dana", "display_name": "Dana Kim"},
                "location": {
                    "ref": "slack:channel:C0123",
                    "label": "#team-payments",
                    "url": "https://acme.slack.com/archives/C0123"
                },
                "url": "https://acme.slack.com/archives/C0123/p1734259200000100?thread_ts=1734259000.000050&cid=C0123"
            },
            "observed_at": "2026-12-15T09:21:40Z",
            "received_at": "2026-12-15T09:21:42Z",
            "revised_at": "2026-12-15T09:21:42Z",
            "revision": 1
        }));
        let d_reply = EventDisplay::from_found(&reply);
        assert_eq!(
            d_reply.context,
            Some(EventContext::Slack {
                channel: EventLink {
                    label: "#team-payments".into(),
                    url: Some("https://acme.slack.com/archives/C0123".into()),
                    tooltip: Some("https://acme.slack.com/archives/C0123".into()),
                },
                thread: Some(EventLink {
                    label: "thread: release planning".into(),
                    url: Some("https://acme.slack.com/archives/C0123/p1734259200000100?thread_ts=1734259000.000050&cid=C0123".into()),
                    tooltip: Some("https://acme.slack.com/archives/C0123/p1734259200000100?thread_ts=1734259000.000050&cid=C0123".into()),
                }),
            })
        );

        // Thread reply without fetched root text still displays `thread`.
        let mention_no_root = found(json!({
            "bridge": "slack",
            "event": {
                "id": "slack:msg:C0PAY00001:1797328720.000100",
                "kind": "message.mention",
                "occurred_at": "2026-12-15T09:58:40Z",
                "scope": "mentions",
                "subject": "slack:msg:C0PAY00001:1797320000.000200",
                "subject_title": "#pay-team",
                "text": "@zzz please look",
                "location": {
                    "ref": "slack:channel:C0PAY00001",
                    "label": "#pay-team"
                },
                "url": "https://acme.slack.com/archives/C0PAY00001/p1797328720000100?thread_ts=1797320000.000200&cid=C0PAY00001"
            },
            "observed_at": "2026-12-15T09:58:41Z",
            "received_at": "2026-12-15T09:58:41Z",
            "revised_at": "2026-12-15T09:58:41Z",
            "revision": 1
        }));
        let d_no_root = EventDisplay::from_found(&mention_no_root);
        assert_eq!(
            d_no_root.context,
            Some(EventContext::Slack {
                channel: EventLink {
                    label: "#pay-team".into(),
                    url: Some("https://acme.slack.com/archives/C0PAY00001".into()),
                    tooltip: Some("https://acme.slack.com/archives/C0PAY00001".into()),
                },
                thread: Some(EventLink {
                    label: "thread".into(),
                    url: Some("https://acme.slack.com/archives/C0PAY00001/p1797328720000100?thread_ts=1797320000.000200&cid=C0PAY00001".into()),
                    tooltip: Some("https://acme.slack.com/archives/C0PAY00001/p1797328720000100?thread_ts=1797320000.000200&cid=C0PAY00001".into()),
                }),
            })
        );

        // DM event displays `DM · <person>`.
        let dm = found(json!({
            "bridge": "slack",
            "event": {
                "id": "slack:msg:D0DANA0001:1797328710.000200",
                "kind": "message.dm",
                "occurred_at": "2026-12-15T09:58:30Z",
                "scope": "dms",
                "subject": "slack:msg:D0DANA0001:1797328710.000200",
                "subject_title": "Dana Kim: got a minute?",
                "text": "got a minute?",
                "actor": {"id": "U0DANA0001", "name": "Dana Kim"},
                "location": {
                    "ref": "slack:channel:D0DANA0001",
                    "label": "Dana Kim",
                    "url": "https://acme.slack.com/archives/D0DANA0001"
                },
                "url": "https://acme.slack.com/archives/D0DANA0001/p1797328710000200"
            },
            "observed_at": "2026-12-15T09:58:31Z",
            "received_at": "2026-12-15T09:58:31Z",
            "revised_at": "2026-12-15T09:58:31Z",
            "revision": 1
        }));
        let d_dm = EventDisplay::from_found(&dm);
        assert_eq!(
            d_dm.context,
            Some(EventContext::Slack {
                channel: EventLink {
                    label: "DM · Dana Kim".into(),
                    url: Some(
                        "https://acme.slack.com/archives/D0DANA0001/p1797328710000200".into()
                    ),
                    tooltip: Some(
                        "https://acme.slack.com/archives/D0DANA0001/p1797328710000200".into()
                    ),
                },
                thread: None,
            })
        );
    }

    #[test]
    fn unsafe_urls_and_invalid_commit_shas_are_rejected() {
        let bad = found(json!({
            "bridge": "gitlab",
            "event": {
                "id": "gitlab:version:pay/api!118:12",
                "kind": "change.updated",
                "occurred_at": "2026-12-15T09:53:00Z",
                "scope": "reviews",
                "subject": "gitlab:mr:pay/api!118",
                "title": "New commits",
                "location": {
                    "ref": "gitlab:project:pay/api",
                    "label": "pay/api",
                    "url": "https://user@evil.example.com/pay/api"
                },
                "url": "javascript:alert(1)",
                "fields": {
                    "head_sha": "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e",
                    "commits": ["../evil", "short", "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e"]
                }
            },
            "observed_at": "2026-12-15T09:53:05Z",
            "received_at": "2026-12-15T09:53:05Z",
            "revised_at": "2026-12-15T09:53:05Z",
            "revision": 1
        }));
        let d = EventDisplay::from_found(&bad);
        assert_eq!(
            d.context,
            Some(EventContext::GitLab {
                link: EventLink {
                    label: "pay/api!118".into(),
                    url: None,
                    tooltip: None,
                },
                mr_title: None,
            })
        );
        assert_eq!(
            d.commits,
            vec![CommitLink {
                short: "a41c9e2f".into(),
                sha: "a41c9e2f0b6d4c1e9a7f3b5d2c8e6a4f1b0d9c7e".into(),
                url: None,
            }]
        );
    }

    #[test]
    fn gitlab_standalone_repo_and_nested_group_work_and_deleted_omits_links() {
        let standalone = found(json!({
            "bridge": "gitlab-work",
            "event": {
                "id": "gitlab:pipeline:org/team/service#99:2026-12-15T09:58:30Z",
                "kind": "pipeline.succeeded",
                "occurred_at": "2026-12-15T09:58:30Z",
                "scope": "project:org/team/service",
                "subject": "gitlab:pipeline:org/team/service#99",
                "title": "Pipeline passed",
                "location": {
                    "ref": "gitlab:project:org/team/service",
                    "label": "org/team/service",
                    "url": "https://gitlab.example.com/org/team/service"
                },
                "url": "https://gitlab.example.com/org/team/service/-/pipelines/99"
            },
            "observed_at": "2026-12-15T09:58:31Z",
            "received_at": "2026-12-15T09:58:31Z",
            "revised_at": "2026-12-15T09:58:31Z",
            "revision": 1
        }));
        let d = EventDisplay::from_found(&standalone);
        assert_eq!(
            d.context,
            Some(EventContext::GitLab {
                link: EventLink {
                    label: "org/team/service".into(),
                    url: Some("https://gitlab.example.com/org/team/service".into()),
                    tooltip: Some("https://gitlab.example.com/org/team/service".into()),
                },
                mr_title: None,
            })
        );

        let deleted = found(json!({
            "bridge": "gitlab",
            "event": {
                "id": "gitlab:version:pay/api!118:12",
                "kind": "change.updated",
                "occurred_at": "2026-12-15T09:53:00Z",
                "subject": "gitlab:mr:pay/api!118",
                "location": {
                    "ref": "gitlab:project:pay/api",
                    "label": "pay/api",
                    "url": "https://gitlab.example.com/pay/api"
                },
                "url": "https://gitlab.example.com/pay/api/-/merge_requests/118/diffs?diff_id=12",
                "fields": {"commits": ["1111aaaa"]},
                "deleted": true
            },
            "observed_at": "2026-12-15T09:53:05Z",
            "received_at": "2026-12-15T09:53:05Z",
            "revised_at": "2026-12-15T09:53:05Z",
            "revision": 1
        }));
        let d_del = EventDisplay::from_found(&deleted);
        assert_eq!(d_del.summary, "Deleted event");
        assert!(d_del.commits.is_empty());
        assert_eq!(
            d_del.context,
            Some(EventContext::GitLab {
                link: EventLink {
                    label: "pay/api!118".into(),
                    url: None,
                    tooltip: None,
                },
                mr_title: None,
            })
        );
    }

    #[test]
    fn slack_thread_falls_back_to_context_root_and_handles_dm_threads() {
        let reply = found(json!({
            "bridge": "slack",
            "event": {
                "id": "slack:msg:D0DANA0001:1797328800.000300",
                "kind": "message.dm",
                "occurred_at": "2026-12-15T10:00:00Z",
                "scope": "dms",
                "subject": "slack:msg:D0DANA0001:1797328710.000200",
                "subject_title": "Dana Kim",
                "text": "Sure, calling now",
                "location": {
                    "ref": "slack:channel:D0DANA0001",
                    "label": "Dana Kim",
                    "url": "https://acme.slack.com/archives/D0DANA0001"
                },
                "url": "https://acme.slack.com/archives/D0DANA0001/p1797328800000300?thread_ts=1797328710.000200&cid=D0DANA0001",
                "context": [
                    {
                        "id": "slack:msg:D0DANA0001:1797328710.000200",
                        "text": "Got a minute to sync?\nSecond line"
                    }
                ]
            },
            "observed_at": "2026-12-15T10:00:01Z",
            "received_at": "2026-12-15T10:00:01Z",
            "revised_at": "2026-12-15T10:00:01Z",
            "revision": 1
        }));
        let d = EventDisplay::from_found(&reply);
        assert_eq!(
            d.context,
            Some(EventContext::Slack {
                channel: EventLink {
                    label: "DM · Dana Kim".into(),
                    url: Some("https://acme.slack.com/archives/D0DANA0001".into()),
                    tooltip: Some("https://acme.slack.com/archives/D0DANA0001".into()),
                },
                thread: Some(EventLink {
                    label: "thread: Got a minute to sync?".into(),
                    url: Some("https://acme.slack.com/archives/D0DANA0001/p1797328800000300?thread_ts=1797328710.000200&cid=D0DANA0001".into()),
                    tooltip: Some("https://acme.slack.com/archives/D0DANA0001/p1797328800000300?thread_ts=1797328710.000200&cid=D0DANA0001".into()),
                }),
            })
        );
        assert_eq!(
            d.plain_context().as_deref(),
            Some("DM · Dana Kim · thread: Got a minute to sync?")
        );
    }
}
