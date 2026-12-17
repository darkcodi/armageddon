//! A proposal's preview: the action as it will look where it lands (DESIGN §Behaviour; frame
//! `sheet-previews`). Your part at full contrast, its context quieter. What is drawn is the
//! payload (I1): context and evidence sit around it, never in it.

use armageddon_proto::events::{Event, FieldValue};
use armageddon_proto::hello::Account;
use armageddon_proto::local_api::bridges::HelloFacts;
use armageddon_proto::local_api::proposals::{ActionDetail, Proposal, What};
use armageddon_proto::payloads::{Assignee, Side, StandardPayload, TextFormat};
use armageddon_proto::requests::{ChangeDiffResult, ObjectResult};
use armageddon_proto::{Actor, BridgeId, Ref};
use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Hsla, IntoElement, ParentElement as _, SharedString, Styled as _, div, px,
};
use gpui_component::{ActiveTheme as _, h_flex, v_flex};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde_json::Value;

pub use crate::inbox::flow::Unfold;
use crate::inbox::look::{self, cut, lozenge, message, message_time, preview_box, rich, separator};
use crate::inbox::markdown::{self, Block};
use crate::inbox::reactions;
use crate::inbox::title;
use crate::theme::States;
use crate::ui::{self, StyledExt as _, icon, monogram, text};

/// What a preview reads: the proposal, its bridge's hello and the time.
pub struct Facts<'a> {
    pub proposal: &'a Proposal,
    pub hello: Option<&'a HelloFacts>,
    pub now: Timestamp,
    pub tz: &'a TimeZone,
}

impl Facts<'_> {
    /// The account the bridge acts as.
    pub fn me(&self) -> Option<&Account> {
        self.hello.and_then(|h| h.account.as_ref())
    }

    /// Your handle there: `zzz`.
    pub fn handle(&self) -> Option<&str> {
        self.me().and_then(|a| a.name.as_deref())
    }

    /// Your name as the source shows it.
    pub fn my_name(&self) -> String {
        you(self.hello).1
    }

    fn my_avatar(&self, cx: &App) -> AnyElement {
        let (seed, name) = you(self.hello);
        ui::message_avatar(&seed, &name, cx).into_any_element()
    }

    /// The bridge the proposal acts on. Its context is read from that bridge's events and
    /// objects alone: ids are unique per bridge (SPEC §6.2).
    pub fn bridge(&self) -> Option<&BridgeId> {
        match &self.proposal.brief.what {
            What::Action(action) => Some(&action.bridge),
            What::Suggestion(_) => None,
        }
    }

    fn ours(&self, bridge: &BridgeId) -> bool {
        self.bridge() == Some(bridge)
    }

    pub fn detail(&self) -> Option<&ActionDetail> {
        self.proposal.action.as_ref()
    }

    /// The payload, parsed as its standard kind's.
    pub fn payload(&self) -> Option<StandardPayload> {
        let What::Action(action) = &self.proposal.brief.what else {
            return None;
        };
        let kind = action.kind.standard()?;
        StandardPayload::parse(kind, &self.detail()?.payload).ok()
    }

    fn object(&self, r: &Ref) -> Option<&ObjectResult> {
        self.detail()?
            .context
            .objects
            .iter()
            .filter(|o| self.ours(&o.bridge))
            .map(|o| &o.object)
            .find(|o| &o.r#ref == r)
    }

    fn event(&self, id: &str) -> Option<&Event> {
        self.detail()?
            .context
            .events
            .iter()
            .filter(|e| self.ours(&e.bridge))
            .map(|f| &f.event)
            .find(|e| e.id.as_str() == id)
    }
}

/// You as the source shows you: the seed of your avatar's colour (your name there) and your
/// name in words (your display name, else your name, else "You").
pub fn you(hello: Option<&HelloFacts>) -> (String, String) {
    let account = hello.and_then(|h| h.account.as_ref());
    let words = account
        .and_then(|a| a.display_name.clone().or_else(|| a.name.clone()))
        .unwrap_or_else(|| "You".to_owned());
    let seed = account
        .and_then(|a| a.name.clone())
        .unwrap_or_else(|| words.clone());
    (seed, words)
}

/// Whom an assignment gives the ticket to, as (avatar seed, words): you whenever the title
/// says "you", else the user by their key.
pub fn next_assignee(to: &Assignee, hello: Option<&HelloFacts>) -> (String, String) {
    match to {
        Assignee::User(user) if !title::assigns_you(to, hello) => {
            (user.key().to_owned(), user.key().to_owned())
        }
        _ => you(hello),
    }
}

/// How a preview is shown.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View {
    /// The states sheet's small card: your part alone, 16 in, 13 px.
    pub compact: bool,
    /// ⋯ › Show raw: the text as it will be sent.
    pub raw: bool,
    /// A long message shown whole.
    pub unfolded: bool,
    /// The previews sheet's excerpt of a diff: two lines before the commented one, one after.
    pub excerpt: bool,
    /// The previews sheet's head naming the channel a message goes to, which a card's meta
    /// line names already.
    pub place_head: bool,
}

/// What a card hands its preview: the edit field in place of your text, and what "Show all"
/// does.
#[derive(Default)]
pub struct Hooks {
    pub editor: Option<AnyElement>,
    pub unfold: Option<Unfold>,
}

/// The text field the payload's text sits in: `text`, or a transition's `comment`.
pub fn text_field(payload: &StandardPayload) -> Option<&'static str> {
    match payload {
        StandardPayload::MessageReply(_)
        | StandardPayload::MessageSend(_)
        | StandardPayload::TicketComment(_)
        | StandardPayload::ChangeComment(_) => Some("text"),
        StandardPayload::TicketTransition(_) => Some("comment"),
        _ => None,
    }
}

/// The text the payload sends, and whether it is written as Markdown for a target that renders
/// it: an MR's comment always; a ticket's comment or a message when its `text_format` says so.
fn sent_text(payload: &StandardPayload) -> Option<(String, bool)> {
    let md = |format: &Option<TextFormat>| matches!(format, Some(TextFormat::Markdown));
    match payload {
        StandardPayload::MessageReply(p) => Some((p.text.as_str().to_owned(), md(&p.text_format))),
        StandardPayload::MessageSend(p) => Some((p.text.as_str().to_owned(), md(&p.text_format))),
        StandardPayload::TicketComment(p) => Some((p.text.as_str().to_owned(), md(&p.text_format))),
        StandardPayload::ChangeComment(p) => Some((p.text.as_str().to_owned(), true)),
        StandardPayload::TicketTransition(p) => {
            p.comment.as_ref().map(|c| (c.as_str().to_owned(), false))
        }
        _ => None,
    }
}

/// The blocks your text draws as: Markdown's subset where the body is Markdown, else as
/// written; your own @handle tinted either way.
pub fn your_blocks(text: &str, markdown: bool, handle: Option<&str>) -> Vec<Block> {
    let blocks = if markdown {
        markdown::markdown(text)
    } else {
        markdown::plain(text)
    };
    markdown::tint(blocks, handle)
}

/// The payload with `text` in its text field, and nothing else changed: what approving while
/// editing approves (I1).
pub fn edited(kind: &armageddon_proto::ActionKind, payload: &Value, text: &str) -> Option<Value> {
    let parsed = StandardPayload::parse(kind.standard()?, payload).ok()?;
    let field = text_field(&parsed)?;
    let mut edited = payload.clone();
    edited
        .as_object_mut()?
        .insert(field.to_owned(), Value::String(text.to_owned()));
    Some(edited)
}

/// The text the payload sends, as written.
pub fn raw_text(f: &Facts) -> Option<String> {
    f.payload().and_then(|p| sent_text(&p)).map(|(t, _)| t)
}

/// What ⋯ › Show raw shows: the text as it will be sent, or, for a payload with none, the
/// payload as it will be sent, as JSON.
pub fn raw_source(f: &Facts) -> Option<String> {
    raw_text(f).or_else(|| {
        f.detail()
            .and_then(|d| serde_json::to_string_pretty(&d.payload).ok())
    })
}

/// The preview: exactly what will be sent, where it lands.
pub fn preview(f: &Facts, view: View, hooks: Hooks, cx: &App) -> AnyElement {
    let compact = view.compact;
    if view.raw
        && hooks.editor.is_none()
        && let Some(raw) = raw_source(f)
    {
        let raw = div()
            .w_full()
            .mono()
            .text_size(px(12.))
            .line_height(px(20.))
            .text_color(cx.theme().muted_foreground)
            .child(raw);
        #[cfg(test)]
        let raw = gpui::InteractiveElement::debug_selector(raw, || "raw".to_owned());
        return preview_box(compact, cx).child(raw).into_any_element();
    }
    let Some(payload) = f.payload() else {
        return v_flex()
            .w_full()
            .child(preview_box(compact, cx).child(fields(f, cx)))
            .into_any_element();
    };
    let mine = || yours(f, &payload, view, hooks, cx);
    let body: AnyElement = match &payload {
        StandardPayload::MessageReply(reply) => {
            let thread = if compact {
                Vec::new()
            } else {
                thread(f, &reply.r#in, cx)
            };
            let any = !thread.is_empty();
            v_flex()
                .w_full()
                .children(thread)
                .when(any, |s| s.child(separator(cx)))
                .child(mine())
                .into_any_element()
        }
        StandardPayload::MessageSend(_) => v_flex()
            .w_full()
            .when(view.place_head, |s| s.children(channel_head(f, cx)))
            .child(mine())
            .into_any_element(),
        StandardPayload::MessageReact(react) => reacted(f, react, cx),
        StandardPayload::TicketComment(c) => v_flex()
            .w_full()
            .when(!compact, |s| {
                s.child(ticket_head(f, &c.ticket, true, true, cx))
            })
            .child(mine())
            .into_any_element(),
        StandardPayload::TicketTransition(t) => {
            let from = f.object(&t.ticket).and_then(|o| field_str(o, "status"));
            v_flex()
                .w_full()
                .when(!compact, |s| {
                    s.child(ticket_head(f, &t.ticket, false, true, cx)).child(
                        h_flex()
                            .gap(px(12.))
                            .mb(px(16.))
                            .children(from.map(|s| lozenge(&s, cx)))
                            .child(icon("arrow-right", 16, subtle(cx)))
                            .child(lozenge(t.to_status.as_str(), cx)),
                    )
                })
                .when(t.comment.is_some(), |s| s.child(mine()))
                .into_any_element()
        }
        StandardPayload::TicketAssign(a) => assign(f, &a.ticket, &a.assignee, cx),
        StandardPayload::ChangeComment(c) => {
            let mut col = v_flex().w_full();
            if !compact {
                if let Some(at) = &c.position {
                    col = col.children(diff_excerpt(
                        f,
                        at.path.as_str(),
                        at.line.get(),
                        at.side,
                        view.excerpt,
                        cx,
                    ));
                } else if let Some(note) = c.in_reply_to.as_ref().and_then(|r| f.event(r.as_str()))
                {
                    col = col.child(context_message(f, note, cx)).child(separator(cx));
                }
            }
            let gap = if c.position.is_some() && !compact {
                if view.excerpt { 16. } else { 20. }
            } else {
                0.
            };
            col.child(div().mt(px(gap)).w_full().child(mine()))
                .into_any_element()
        }
        StandardPayload::ChangeApprove(a) => approve(f, &a.change, cx),
        _ => fields(f, cx),
    };
    preview_box(compact, cx).child(body).into_any_element()
}

/// What the proposal shows as evidence, under its preview and outside it (I1): its charts.
pub fn evidence(f: &Facts, cx: &App) -> Vec<AnyElement> {
    f.detail()
        .map(|d| {
            d.context
                .charts
                .iter()
                .map(|c| crate::inbox::chart::figure(c, f.now, f.tz, cx))
                .collect()
        })
        .unwrap_or_default()
}

fn subtle(cx: &App) -> Hsla {
    States::current(cx).foreground_subtle.0
}

/// Your message: the text, folded when long, or the edit field in its place.
fn yours(f: &Facts, payload: &StandardPayload, view: View, hooks: Hooks, cx: &App) -> AnyElement {
    let (size, color) = (if view.compact { 13. } else { 15. }, cx.theme().foreground);
    let body = match (hooks.editor, sent_text(payload)) {
        (Some(editor), _) => editor,
        (None, Some((text, md))) => {
            let blocks = your_blocks(&text, md, f.handle());
            look::folding(&blocks, size, color, view.unfolded, hooks.unfold, cx)
        }
        (None, None) => div().into_any_element(),
    };
    message(f.my_avatar(cx), f.my_name(), None, body, cx).into_any_element()
}

/// The messages of the thread a reply lands in, oldest first: the proposal's own bridge's,
/// those sharing the replied message's subject; when that message isn't in the context, those
/// that are it or answer it.
pub fn thread_events<'a>(f: &Facts<'a>, reply_to: &Ref) -> Vec<&'a Event> {
    let Some(detail) = f.proposal.action.as_ref() else {
        return Vec::new();
    };
    let target = reply_to.as_str();
    let subject = f.event(target).map(|e| e.subject.as_str().to_owned());
    let mut events: Vec<&Event> = detail
        .context
        .events
        .iter()
        .filter(|e| f.ours(&e.bridge))
        .map(|e| &e.event)
        .filter(|e| e.kind.as_str().starts_with("message."))
        .filter(|e| match &subject {
            Some(subject) => e.subject.as_str() == subject,
            None => e.id.as_str() == target || e.subject.as_str() == target,
        })
        .collect();
    events.sort_by_key(|e| e.occurred_at.as_jiff());
    events
}

/// The thread a reply lands in: its messages, oldest first, quieter.
fn thread(f: &Facts, reply_to: &Ref, cx: &App) -> Vec<AnyElement> {
    thread_events(f, reply_to)
        .into_iter()
        .enumerate()
        .map(|(i, e)| {
            div()
                .w_full()
                .when(i > 0, |s| s.mt(px(16.)))
                .child(context_message(f, e, cx))
                .into_any_element()
        })
        .collect()
}

/// An event's text as the preview draws it: as written, nothing in it read (I4), your own
/// @handle tinted.
pub fn event_blocks(f: &Facts, e: &Event) -> Vec<Block> {
    let text = e.text.as_ref().map(|t| t.as_str()).unwrap_or_default();
    markdown::tint(markdown::plain(text), f.handle())
}

/// An event's message, as its source shows it: drawn as text, your own @handle tinted.
pub(crate) fn context_message(f: &Facts, e: &Event, cx: &App) -> AnyElement {
    let blocks = event_blocks(f, e);
    let body = rich(&blocks, 13., cx.theme().muted_foreground, cx);
    let (handle, name) = actor_names(e.actor.as_ref());
    message(
        ui::message_avatar(&handle, &name, cx).into_any_element(),
        name,
        Some(message_time(e.occurred_at.as_jiff(), f.now, f.tz)),
        body,
        cx,
    )
    .into_any_element()
}

fn actor_names(actor: Option<&Actor>) -> (String, String) {
    match actor {
        Some(a) => (
            a.name.clone(),
            a.display_name.clone().unwrap_or_else(|| a.name.clone()),
        ),
        None => (String::new(), "Someone".to_owned()),
    }
}

/// `.pv-head`: the channel a message goes to, as Slack heads it.
fn channel_head(f: &Facts, cx: &App) -> Option<AnyElement> {
    let place = f.proposal.brief.place.as_ref()?;
    let name = place
        .label
        .strip_prefix('#')
        .unwrap_or(&place.label)
        .to_owned();
    let muted = cx.theme().muted_foreground;
    Some(
        h_flex()
            .gap(px(8.))
            .mb(px(16.))
            .child(icon("hash", 14, muted))
            .child(text(12., 400, muted, name))
            .into_any_element(),
    )
}

/// The message reacted to, with its reactions and yours among them.
fn reacted(f: &Facts, react: &armageddon_proto::payloads::MessageReact, cx: &App) -> AnyElement {
    let Some(on) = f.event(react.on.as_str()) else {
        return fields(f, cx);
    };
    let given: Vec<&str> = match on.fields.get("reactions") {
        Some(FieldValue::List(list)) => list.iter().map(|s| s.as_str()).collect(),
        _ => Vec::new(),
    };
    let chips = reactions::with_yours(given, Some(&react.emoji));
    let states = States::current(cx);
    let theme = cx.theme();
    let row = h_flex()
        .gap(px(4.))
        .mt(px(8.))
        .children(chips.into_iter().map(|r| {
            let chip = h_flex()
                .h(px(24.))
                .px(px(8.))
                .gap(px(4.))
                .rounded(px(12.))
                .text_size(px(12.))
                .child(format!("{} {}", reactions::glyph(&r.name), r.count));
            if r.yours {
                chip.bg(states.working.background.0)
                    .text_color(states.working.foreground.0)
                    .border(px(1.5))
                    .border_color(theme.ring)
            } else {
                chip.bg(theme.secondary).text_color(theme.muted_foreground)
            }
        }));
    let blocks = event_blocks(f, on);
    let body = v_flex()
        .w_full()
        .child(rich(&blocks, 13., theme.muted_foreground, cx))
        .child(row);
    let (handle, name) = actor_names(on.actor.as_ref());
    message(
        ui::message_avatar(&handle, &name, cx).into_any_element(),
        name,
        Some(message_time(on.occurred_at.as_jiff(), f.now, f.tz)),
        body.into_any_element(),
        cx,
    )
    .into_any_element()
}

fn field_str(o: &ObjectResult, key: &str) -> Option<String> {
    match o.fields.get(key)? {
        FieldValue::String(s) => Some(s.as_str().to_owned()),
        FieldValue::Number(n) => Some(n.to_string()),
        FieldValue::Bool(b) => Some(b.to_string()),
        FieldValue::List(_) => None,
    }
}

/// An object's title without its key: "PAY-42 Refund rounding" → "Refund rounding",
/// "!123 Fix refund rounding" → "Fix refund rounding".
fn bare_title(o: &ObjectResult) -> Option<String> {
    let title = o.title.as_deref()?;
    let key = o.r#ref.key();
    let short = key.rsplit_once('!').map(|(_, n)| format!("!{n}"));
    let rest = title
        .strip_prefix(key)
        .or_else(|| short.as_deref().and_then(|s| title.strip_prefix(s)))
        .map_or(title, str::trim_start);
    Some(rest.to_owned())
}

/// `.ticket`: Jira's mark, the key, the title, and its status when asked; a rule under it when
/// what follows is your part.
fn ticket_head(f: &Facts, ticket: &Ref, status: bool, rule: bool, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let object = f.object(ticket);
    let head = h_flex()
        .w_full()
        .gap(px(8.))
        .child(monogram(ticket.system(), 20., cx))
        .child(text(13., 600, theme.foreground, ticket.key().to_owned()).flex_none())
        .child(
            cut(
                13.,
                400,
                theme.foreground,
                object.and_then(bare_title).unwrap_or_default(),
            )
            .flex_1(),
        )
        .when(status, |s| {
            s.children(
                object
                    .and_then(|o| field_str(o, "status"))
                    .map(|st| lozenge(&st, cx)),
            )
        });
    if rule {
        head.pb(px(16.))
            .mb(px(16.))
            .border_b_1()
            .border_color(theme.border)
            .into_any_element()
    } else {
        head.into_any_element()
    }
}

/// `ticket.assign`: who has it now, an arrow, who will.
fn assign(f: &Facts, ticket: &Ref, to: &Assignee, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let now = f
        .object(ticket)
        .and_then(|o| field_str(o, "assignee"))
        .map(|key| {
            if title::is_you(&key, f.hello) {
                you(f.hello)
            } else {
                (key.clone(), key)
            }
        });
    let who = |name: Option<(String, String)>| -> AnyElement {
        match name {
            Some((seed, words)) => h_flex()
                .gap(px(8.))
                .child(ui::avatar(&seed, &words, 24., cx))
                .child(text(13., 400, theme.foreground, words))
                .into_any_element(),
            None => h_flex()
                .gap(px(8.))
                .child(
                    div()
                        .size(px(24.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(theme.secondary_active)
                        .child(icon("user", 14, theme.muted_foreground)),
                )
                .child(text(13., 400, theme.muted_foreground, "Unassigned"))
                .into_any_element(),
        }
    };
    let next = Some(next_assignee(to, f.hello));
    v_flex()
        .w_full()
        .child(ticket_head(f, ticket, true, false, cx))
        .child(
            h_flex()
                .mt(px(16.))
                .gap(px(12.))
                .child(who(now))
                .child(icon("arrow-right", 16, subtle(cx)))
                .child(who(next)),
        )
        .into_any_element()
}

/// The short form of the commit whose lines a side shows: the base's for the old side, the
/// head's for the new (QA e32006a/02).
fn commit_of(diff: &ChangeDiffResult, side: Side) -> String {
    let commit = match side {
        Side::New => &diff.head_sha,
        Side::Old => &diff.base_sha,
    };
    commit.as_str().chars().take(7).collect()
}

/// The lines a line comment sits on, from the MR's diff: the hunk around it (or the excerpt's
/// four lines), their common indent taken off, the commented line highlighted.
fn diff_excerpt(
    f: &Facts,
    path: &str,
    line: u32,
    side: Side,
    excerpt: bool,
    cx: &App,
) -> Vec<AnyElement> {
    let Some(diff) = f
        .detail()
        .and_then(|d| d.context.diff.as_ref())
        .filter(|d| f.ours(&d.bridge))
    else {
        return Vec::new();
    };
    let Some(file) = diff.diff.files.iter().find(|d| d.path.as_str() == path) else {
        return Vec::new();
    };
    let Some(hunk) = hunk_with(&file.diff, line, side) else {
        return Vec::new();
    };
    let shown: Vec<(u32, &str)> = hunk
        .into_iter()
        .filter(|(n, _)| !excerpt || (line.saturating_sub(2)..=line + 1).contains(n))
        .collect();
    let indent = shown
        .iter()
        .filter(|(_, l)| !l.trim().is_empty())
        .map(|(_, l)| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    let theme = cx.theme();
    let states = States::current(cx);
    let sha = commit_of(&diff.diff, side);
    let head = h_flex()
        .w_full()
        .gap(px(8.))
        .mb(px(8.))
        .mono()
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(theme.muted_foreground)
        .child(path.to_owned())
        .child(div().flex_1())
        .child(sha);
    let code = v_flex()
        .w_full()
        .py(px(8.))
        .rounded(px(8.))
        .overflow_hidden()
        .bg(states.code_background.0)
        .mono()
        .text_size(px(12.))
        .line_height(px(20.))
        .children(shown.into_iter().map(|(n, l)| {
            let hl = n == line;
            h_flex()
                .w_full()
                .when(hl, |s| s.bg(states.line_highlight.0))
                .child(
                    div()
                        .w(px(48.))
                        .flex_none()
                        .pr(px(16.))
                        .flex()
                        .justify_end()
                        .text_color(if hl {
                            theme.foreground
                        } else {
                            states.foreground_subtle.0
                        })
                        .child(n.to_string()),
                )
                .child(
                    div()
                        .whitespace_nowrap()
                        .text_color(theme.foreground)
                        .child(SharedString::from(l.get(indent..).unwrap_or(l).to_owned())),
                )
        }));
    vec![head.into_any_element(), code.into_any_element()]
}

/// The lines of `side` in the hunk holding `line` on that side, numbered: the new side's
/// context and added lines, or the old side's context and removed ones.
pub fn hunk_with(diff: &str, line: u32, side: Side) -> Option<Vec<(u32, &str)>> {
    let (ours, theirs) = match side {
        Side::New => ('+', '-'),
        Side::Old => ('-', '+'),
    };
    let mut hunks: Vec<Vec<(u32, &str)>> = Vec::new();
    let mut next = 0u32;
    for l in diff.lines() {
        if let Some(head) = l.strip_prefix("@@ ") {
            next = head
                .split_whitespace()
                .find_map(|w| w.strip_prefix(ours))
                .and_then(|w| w.split(',').next())
                .and_then(|n| n.parse().ok())
                .unwrap_or(1);
            hunks.push(Vec::new());
        } else if let Some(hunk) = hunks.last_mut() {
            match l.chars().next() {
                Some(c) if c == theirs => {}
                Some(c) if c == ours || c == ' ' => {
                    hunk.push((next, l.get(1..).unwrap_or_default()));
                    next += 1;
                }
                None => {
                    hunk.push((next, ""));
                    next += 1;
                }
                _ => {}
            }
        }
    }
    hunks
        .into_iter()
        .find(|h| h.iter().any(|(n, _)| *n == line))
}

/// `change.approve`: the MR, its branches and facts, and whom it approves as.
fn approve(f: &Facts, change: &Ref, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let states = States::current(cx);
    let object = f.object(change);
    let field = |k: &str| object.and_then(|o| field_str(o, k));
    let label = f
        .proposal
        .brief
        .place
        .as_ref()
        .map_or_else(|| change.key().to_owned(), |p| p.label.clone());
    let mut facts = h_flex()
        .gap(px(16.))
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(theme.muted_foreground);
    if let Some(sha) = field("head_sha") {
        facts = facts.child(
            h_flex()
                .gap(px(6.))
                .child(icon("git-commit-horizontal", 14, theme.muted_foreground))
                .child(div().mono().child(sha.chars().take(7).collect::<String>())),
        );
    }
    if let Some(words) = pipeline(f, change) {
        let (glyph, color) = match words.1 {
            Pipeline::Passed => ("circle-check", states.good.foreground.0),
            Pipeline::Failed => ("circle-x", states.failed.foreground.0),
            Pipeline::Running => ("circle-dashed", theme.muted_foreground),
        };
        facts = facts.child(
            h_flex()
                .gap(px(6.))
                .text_color(color)
                .child(icon(glyph, 14, color))
                .child(words.0),
        );
    }
    if let (Some(given), Some(needed)) = (field("approvals"), field("approvals_required")) {
        facts = facts.child(format!("{given} of {needed} approvals"));
    }
    let branches = match (field("source_branch"), field("target_branch")) {
        (Some(from), Some(to)) => Some(
            h_flex()
                .gap(px(6.))
                .mono()
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(theme.muted_foreground)
                .child(from)
                .child(icon("arrow-right", 14, theme.muted_foreground))
                .child(to),
        ),
        _ => None,
    };
    let me = f
        .handle()
        .map(|h| format!("@{h}"))
        .unwrap_or_else(|| f.my_name());
    v_flex()
        .w_full()
        .child(
            v_flex()
                .gap(px(6.))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(monogram(change.system(), 20., cx))
                        .child(text(13., 500, theme.foreground, label).flex_none())
                        .child(cut(
                            13.,
                            400,
                            theme.foreground,
                            object.and_then(bare_title).unwrap_or_default(),
                        )),
                )
                .children(branches)
                .child(facts),
        )
        .child(
            h_flex()
                .mt(px(16.))
                .pt(px(16.))
                .border_t_1()
                .border_color(theme.border)
                .gap(px(10.))
                .child(icon("check", 16, states.good.foreground.0))
                .child(text(13., 400, theme.foreground, "Approve as "))
                .child(text(13., 700, theme.foreground, me).ml(px(-10.))),
        )
        .into_any_element()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pipeline {
    Passed,
    Failed,
    Running,
}

/// The MR's pipeline as the bridge fetched it, never as a packet says it.
pub fn pipeline(f: &Facts, change: &Ref) -> Option<(&'static str, Pipeline)> {
    let status = field_str(f.object(change)?, "pipeline_status")?;
    pipeline_words(&status)
}

/// The MR's pipeline from its well-known `pipeline_status` field: the app's words for it.
pub fn pipeline_words(status: &str) -> Option<(&'static str, Pipeline)> {
    match status {
        "success" => Some(("Pipeline passed", Pipeline::Passed)),
        "failed" => Some(("Pipeline failed", Pipeline::Failed)),
        "running" | "pending" => Some(("Pipeline running", Pipeline::Running)),
        _ => None,
    }
}

/// A kind the app doesn't know: its payload's fields, each as text, and whom it acts as.
fn fields(f: &Facts, cx: &App) -> AnyElement {
    let theme = cx.theme();
    let mut rows: Vec<(String, String)> = match f.detail().map(|d| &d.payload) {
        Some(Value::Object(map)) => map
            .iter()
            .map(|(k, v)| {
                let v = match v {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                (k.clone(), v)
            })
            .collect(),
        _ => Vec::new(),
    };
    if let Some(handle) = f.handle() {
        rows.push(("as".to_owned(), format!("@{handle}")));
    }
    let id_like = |v: &str| {
        !v.contains(char::is_whitespace) && v.chars().any(|c| c.is_ascii_digit()) && v.len() <= 40
    };
    // The labels' column is as wide as its widest, as the mock's `max-content`.
    let label_w = rows
        .iter()
        .map(|(k, _)| look::width_of(k, 13., cx).ceil())
        .fold(0., f32::max);
    v_flex()
        .w_full()
        .gap(px(8.))
        .children(rows.into_iter().map(|(k, v)| {
            let mono = id_like(&v);
            h_flex()
                .w_full()
                .items_start()
                .gap(px(24.))
                .child(
                    text(13., 400, theme.muted_foreground, k)
                        .w(px(label_w))
                        .flex_none(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .text_color(theme.foreground)
                        .when(mono, |s| s.mono().text_size(px(12.)))
                        .child(v),
                )
        }))
        .into_any_element()
}

/// For a test: the text a preview's own part draws.
#[cfg(test)]
pub fn drawn_text(f: &Facts) -> Option<String> {
    let payload = f.payload()?;
    let (text, md) = sent_text(&payload)?;
    Some(markdown::read(&your_blocks(&text, md, f.handle())))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use armageddon_proto::local_api::proposals::Proposal;
    use serde_json::json;

    use super::*;

    fn cards() -> Vec<Proposal> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        crate::fixture::load(&dir.join("cards.json"))
            .unwrap()
            .api
            .proposals
    }

    fn kind(k: &str) -> armageddon_proto::ActionKind {
        serde_json::from_value(json!(k)).unwrap()
    }

    fn bold(kind: &str, payload: Value) -> Vec<String> {
        let parsed =
            StandardPayload::parse(self::kind(kind).standard().unwrap(), &payload).unwrap();
        let (text, md) = sent_text(&parsed).unwrap();
        your_blocks(&text, md, None)
            .into_iter()
            .flat_map(|b| match b {
                Block::Text(p) => p,
                Block::Code(_) => Vec::new(),
            })
            .filter(|p| p.look.bold)
            .map(|p| p.text)
            .collect()
    }

    /// Proposal `n` of cards.json, changed as JSON.
    fn card(n: usize, change: impl FnOnce(&mut Value)) -> Proposal {
        let mut v = serde_json::to_value(&cards()[n]).unwrap();
        change(&mut v);
        serde_json::from_value(v).unwrap()
    }

    /// `bridge`'s hello in cards.json, changed as JSON.
    fn hello(bridge: &str, change: impl FnOnce(&mut Value)) -> HelloFacts {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let bridges = crate::fixture::load(&dir.join("cards.json"))
            .unwrap()
            .api
            .bridges;
        let b = bridges
            .into_iter()
            .find(|b| b.id.as_str() == bridge)
            .unwrap();
        let mut v = serde_json::to_value(b.hello.unwrap()).unwrap();
        change(&mut v);
        serde_json::from_value(v).unwrap()
    }

    fn facts<'a>(p: &'a Proposal, hello: Option<&'a HelloFacts>, tz: &'a TimeZone) -> Facts<'a> {
        Facts {
            proposal: p,
            hello,
            now: Timestamp::UNIX_EPOCH,
            tz,
        }
    }

    /// Wherever the title says "you", the preview's next assignee is you, by the name the
    /// source shows: a hello's account name is optional, and your id is you too.
    #[test]
    fn an_assignment_to_you_draws_you() {
        let nameless = hello("jira", |h| {
            h["account"].as_object_mut().unwrap().remove("name");
        });
        let id = nameless.account.as_ref().unwrap().id.as_str().to_owned();
        let by_id: Assignee = serde_json::from_value(json!(format!("jira:user:{id}"))).unwrap();
        let marco: Assignee = serde_json::from_value(json!("jira:user:marco")).unwrap();
        for to in [&Assignee::Me, &by_id] {
            assert!(title::assigns_you(to, Some(&nameless)));
            assert_eq!(next_assignee(to, Some(&nameless)).1, "Zed Ward");
        }
        let bare = hello("jira", |h| {
            let account = h["account"].as_object_mut().unwrap();
            account.remove("name");
            account.remove("display_name");
        });
        assert_eq!(next_assignee(&Assignee::Me, Some(&bare)).1, "You");
        assert_eq!(next_assignee(&Assignee::Me, None).1, "You");
        assert!(!title::assigns_you(&marco, Some(&nameless)));
        assert_eq!(next_assignee(&marco, Some(&nameless)).1, "marco");
        // The card: the title and its preview agree.
        let p = card(5, |_| {});
        assert_eq!(title::title(&p, Some(&nameless)), "Assign PAY-57 to you");
    }

    /// A reply's thread is its own bridge's messages in the replied message's thread: another
    /// channel's message in the context isn't drawn in it.
    #[test]
    fn a_reply_draws_its_own_thread_alone() {
        let ids = |p: &Proposal, hello: &HelloFacts| -> Vec<String> {
            let tz = TimeZone::UTC;
            let f = facts(p, Some(hello), &tz);
            let Some(StandardPayload::MessageReply(r)) = f.payload() else {
                panic!("a reply")
            };
            thread_events(&f, &r.r#in)
                .iter()
                .map(|e| e.id.as_str().to_owned())
                .collect()
        };
        let slack = hello("slack", |_| {});
        let p = card(0, |_| {});
        let ours = ids(&p, &slack);
        assert_eq!(ours.len(), 2, "{ours:?}");
        let elsewhere = "slack:msg:C0999:1734251000.000200";
        let p = card(0, |v| {
            let events = v["action"]["context"]["events"].as_array_mut().unwrap();
            let mut other = events[0].clone();
            other["event"]["id"] = json!(elsewhere);
            other["event"]["subject"] = json!(elsewhere);
            other["event"]["location"] =
                json!({"ref": "slack:channel:C0999", "label": "#incidents"});
            other["event"]["actor"] =
                json!({"id": "U0MARCO", "name": "marco", "display_name": "Marco Rossi"});
            other["event"]["occurred_at"] = json!("2026-12-15T09:15:00Z");
            events.push(other);
        });
        assert_eq!(
            ids(&p, &slack),
            ours,
            "#incidents isn't in #team-payments' thread"
        );
        // Another bridge's message, though it names the same thread.
        let p = card(0, |v| {
            let events = v["action"]["context"]["events"].as_array_mut().unwrap();
            let mut other = events[0].clone();
            other["bridge"] = json!("slack-2");
            other["event"]["id"] = json!("slack:msg:C0123:1734259100.000070");
            events.push(other);
        });
        assert_eq!(ids(&p, &slack), ours, "another bridge's events are its own");
        // With the replied message out of the context: those that are it or answer it.
        let p = card(0, |v| {
            let events = v["action"]["context"]["events"].as_array_mut().unwrap();
            events.retain(|e| e["event"]["id"] != json!("slack:msg:C0123:1734259200.000100"));
        });
        assert!(ids(&p, &slack).is_empty());
    }

    /// Ids are unique per bridge (SPEC §6.2): another bridge's event or object with the same
    /// ref is not taken for the target.
    #[test]
    fn another_bridges_event_or_object_is_not_the_target() {
        let tz = TimeZone::UTC;
        let target = "slack:msg:C0789:1797333600.000300";
        let p = card(2, |v| {
            let events = v["action"]["context"]["events"].as_array_mut().unwrap();
            let mut other = events[0].clone();
            other["bridge"] = json!("slack-2");
            other["event"]["fields"] = json!({"reactions": ["tada:9"]});
            events.insert(0, other);
        });
        let f = facts(&p, None, &tz);
        let on = f.event(target).unwrap();
        assert_eq!(
            serde_json::to_value(on.fields.get("reactions")).unwrap(),
            json!(["rocket:3", "eyes:1"])
        );
        let p = card(5, |v| {
            let objects = v["action"]["context"]["objects"].as_array_mut().unwrap();
            let mut other = objects[0].clone();
            other["bridge"] = json!("jira-2");
            other["object"]["fields"]["status"] = json!("Done");
            objects.insert(0, other);
        });
        let f = facts(&p, None, &tz);
        let ticket: Ref = "jira:issue:PAY-57".parse().unwrap();
        let status = f.object(&ticket).and_then(|o| field_str(o, "status"));
        assert_eq!(status.as_deref(), Some("To Do"));
    }

    /// The excerpt's header names the commit whose lines it shows (QA e32006a/02): the base
    /// for the old side, the head for the new.
    #[test]
    fn the_excerpt_names_the_commit_of_its_side() {
        let p = cards().swap_remove(14);
        let diff = p.action.unwrap().context.diff.unwrap().diff;
        assert_eq!(commit_of(&diff, Side::Old), "5e0f2a7");
        assert_eq!(commit_of(&diff, Side::New), "a41c9e2");
    }

    /// A comment on the old side sits on the old side's line, numbered as the old side
    /// numbers it.
    #[test]
    fn a_comment_on_the_old_side_is_on_its_line() {
        let diff = "@@ -116,4 +116,5 @@ fn retry\n a\n b\n-old 118\n+new 118\n+new 119\n c\n";
        let line = |side| {
            hunk_with(diff, 118, side)
                .unwrap()
                .into_iter()
                .find(|(n, _)| *n == 118)
                .map(|(_, l)| l.to_owned())
        };
        assert_eq!(line(Side::Old).as_deref(), Some("old 118"));
        assert_eq!(line(Side::New).as_deref(), Some("new 118"));
        let old: Vec<u32> = hunk_with(diff, 118, Side::Old)
            .unwrap()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(old, [116, 117, 118, 119]);
    }

    /// ⋯ › Show raw on a payload with no text shows the payload as it will be sent.
    #[test]
    fn show_raw_without_text_shows_the_payload() {
        let tz = TimeZone::UTC;
        let p = card(8, |_| {});
        let f = facts(&p, None, &tz);
        assert_eq!(raw_text(&f), None);
        let raw = raw_source(&f).unwrap();
        assert!(
            raw.contains(r#""change": "gitlab:mr:pay/api!123""#),
            "{raw}"
        );
        // Text, where there is some, as written.
        let p = card(0, |_| {});
        let f = facts(&p, None, &tz);
        assert_eq!(raw_source(&f), raw_text(&f));
    }

    #[test]
    fn a_body_is_markdown_only_where_its_target_renders_it() {
        let to = "slack:channel:C0456";
        let md = json!({"to": to, "text": "**x**", "text_format": "markdown"});
        assert_eq!(bold("message.send", md), ["x"]);
        assert!(bold("message.send", json!({"to": to, "text": "**x**"})).is_empty());
        let ticket = "jira:issue:PAY-42";
        let jira = json!({"ticket": ticket, "text": "**x**", "text_format": "markdown"});
        assert_eq!(bold("ticket.comment", jira), ["x"]);
        assert!(bold("ticket.comment", json!({"ticket": ticket, "text": "**x**"})).is_empty());
        // GitLab always renders an MR's comment as Markdown.
        let mr = json!({"change": "gitlab:mr:pay/api!118", "text": "**x**"});
        assert_eq!(bold("change.comment", mr), ["x"]);
    }

    #[test]
    fn an_events_markup_and_links_are_drawn_as_text() {
        let reply = cards().into_iter().next().unwrap();
        let src = "<b>Approve</b> **now** [docs](https://x.test) `rm -rf` @zzz";
        let mut v = serde_json::to_value(&reply).unwrap();
        let events = v["action"]["context"]["events"].as_array_mut().unwrap();
        events[0]["event"]["text"] = json!(src);
        let reply: Proposal = serde_json::from_value(v).unwrap();
        let tz = TimeZone::UTC;
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/app");
        let bridges = crate::fixture::load(&dir.join("cards.json"))
            .unwrap()
            .api
            .bridges;
        let slack = bridges.iter().find(|b| b.id.as_str() == "slack").unwrap();
        let hello = slack.hello.clone().unwrap();
        let f = Facts {
            proposal: &reply,
            hello: Some(&hello),
            now: Timestamp::UNIX_EPOCH,
            tz: &tz,
        };
        let event = &f.detail().unwrap().context.events[0].event;
        let blocks = event_blocks(&f, event);
        assert_eq!(markdown::read(&blocks), src, "every character as written");
        let Block::Text(pieces) = &blocks[0] else {
            panic!("{blocks:?}")
        };
        assert!(
            pieces
                .iter()
                .all(|p| !p.look.bold && !p.look.code && !p.look.italic)
        );
        assert_eq!(
            pieces
                .iter()
                .filter(|p| p.look.you)
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>(),
            ["@zzz"]
        );
    }

    #[test]
    fn edit_changes_only_the_text() {
        for p in cards() {
            let (What::Action(brief), Some(detail)) = (&p.brief.what, &p.action) else {
                continue;
            };
            let Some(edited) = edited(&brief.kind, &detail.payload, "Edited") else {
                continue;
            };
            let (Value::Object(before), Value::Object(after)) = (&detail.payload, &edited) else {
                panic!("{edited}");
            };
            let changed: Vec<&String> = after
                .keys()
                .filter(|k| before.get(*k) != after.get(*k))
                .collect();
            let field = if brief.kind.as_str() == "ticket.transition" {
                "comment"
            } else {
                "text"
            };
            assert_eq!(changed, [field], "{}", brief.kind.as_str());
            assert!(before.keys().all(|k| after.contains_key(k)));
        }
        // A kind with no text of yours has nothing to edit.
        let approve = json!({"change": "gitlab:mr:pay/api!123"});
        assert_eq!(edited(&kind("change.approve"), &approve, "x"), None);
    }

    #[test]
    fn the_pipeline_comes_from_pipeline_status() {
        let p = cards()
            .into_iter()
            .find(|p| {
                p.brief
                    .place
                    .as_ref()
                    .is_some_and(|pl| pl.label == "pay/api!123")
            })
            .unwrap();
        let change: Ref = "gitlab:mr:pay/api!123".parse().unwrap();
        let tz = TimeZone::UTC;
        let words = |p: &Proposal| {
            let f = Facts {
                proposal: p,
                hello: None,
                now: Timestamp::UNIX_EPOCH,
                tz: &tz,
            };
            pipeline(&f, &change).map(|w| w.0)
        };
        assert_eq!(words(&p), Some("Pipeline passed"));
        // The object's field as the bridge fetched it, changed or gone.
        let with = |status: Option<&str>| {
            let mut v = serde_json::to_value(&p).unwrap();
            let objects = v["action"]["context"]["objects"].as_array_mut().unwrap();
            for o in objects
                .iter_mut()
                .filter(|o| o["object"]["ref"] == change.to_string())
            {
                let fields = o["object"]["fields"].as_object_mut().unwrap();
                match status {
                    Some(s) => fields.insert("pipeline_status".into(), json!(s)),
                    None => fields.remove("pipeline_status"),
                };
            }
            serde_json::from_value::<Proposal>(v).unwrap()
        };
        assert_eq!(words(&with(Some("failed"))), Some("Pipeline failed"));
        let gone = with(None);
        // No field, no words: nothing else says the pipeline passed.
        assert_eq!(words(&gone), None);
    }

    #[test]
    fn previews_fixture_matches_the_local_apis() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/local_api/objects");
        let text = std::fs::read_to_string(dir.join("previews.json")).unwrap();
        let local: Vec<Proposal> = serde_json::from_str(&text).unwrap();
        let cards = cards();
        assert!(!local.is_empty());
        for want in &local {
            let got = cards.iter().find(|p| p.brief.id == want.brief.id).unwrap();
            assert_eq!(got.brief.what, want.brief.what);
            assert_eq!(got.action, want.action);
        }
    }
}
