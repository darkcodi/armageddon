//! Slack-style rendering for `message.send`, `message.reply`, and `message.react`
//! proposals, showing the channel/thread context and original message(s).
use super::*;

/// Maximum number of characters shown per parent thread message.
const MAX_PARENT_MSG_CHARS: usize = 420;
/// Maximum number of thread context messages shown above the drafted reply.
const MAX_THREAD_MESSAGES: usize = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SlackKind {
    Send,
    Reply,
    React,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ThreadMessage {
    pub author: String,
    pub is_bot: bool,
    pub at: Option<domain::Time>,
    pub text: String,
    pub reactions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SlackContext {
    pub kind: SlackKind,
    pub channel: Option<String>,
    pub account: Option<String>,
    pub messages: Vec<ThreadMessage>,
    pub hidden_count: usize,
}

/// Returns the Slack action kind if `q` is a Slack message action.
pub(super) fn slack_kind(q: &Proposal) -> Option<SlackKind> {
    let Change::Action(kind) = &q.change else {
        return None;
    };
    match kind.as_str() {
        "message.send" => Some(SlackKind::Send),
        "message.reply" => Some(SlackKind::Reply),
        "message.react" => Some(SlackKind::React),
        _ => None,
    }
}

/// Resolves channel, account, and parent message/thread context for a Slack
/// proposal from stored events and connection metadata.
pub(super) fn resolve_context(s: &State, q: &Proposal, kind: SlackKind) -> SlackContext {
    let target_event = q.target_event().and_then(|id| s.event(id));
    let account = s
        .carrier(q)
        .and_then(|cid| s.connection(cid))
        .map(|c| c.account.trim())
        .filter(|a| !a.is_empty())
        .map(str::to_owned);
    let channel = resolve_channel(target_event, q);

    let mut messages = Vec::new();
    let mut hidden_count = 0;

    if matches!(kind, SlackKind::Reply | SlackKind::React)
        && let Some(e) = target_event
    {
        let v1 = &e.data.target["v1"];
        if kind == SlackKind::Reply
            && let Some(ctx_rows) = v1["context"].as_array()
        {
            for row in ctx_rows {
                if let Some(msg) = message_from_context_row(row) {
                    messages.push(msg);
                }
            }
        }
        if let Some(msg) = message_from_event(e) {
            messages.push(msg);
        }
        if messages.len() > MAX_THREAD_MESSAGES {
            // Keep the thread root (first) and the most recent messages.
            let keep_tail = MAX_THREAD_MESSAGES - 1;
            let drop_end = messages.len().saturating_sub(keep_tail);
            hidden_count = drop_end.saturating_sub(1);
            let tail = messages.split_off(drop_end);
            messages.truncate(1);
            messages.extend(tail);
        }
    }

    SlackContext {
        kind,
        channel,
        account,
        messages,
        hidden_count,
    }
}

fn resolve_channel(event: Option<&domain::Event>, q: &Proposal) -> Option<String> {
    if let Some(e) = event {
        let label = e.data.target["v1"]["location"]["label"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(label) = label {
            return Some(label.to_owned());
        }
        let scope = e.data.scope.trim();
        if !scope.is_empty() {
            return Some(scope.to_owned());
        }
    }
    if let Some(item) = &q.item {
        let title = item.title.trim();
        if !title.is_empty() {
            return Some(title.to_owned());
        }
    }
    None
}

fn message_from_context_row(row: &serde_json::Value) -> Option<ThreadMessage> {
    let text = row["text"].as_str().map(str::trim).unwrap_or_default();
    if text.is_empty() {
        return None;
    }
    let actor = &row["actor"];
    let author = actor_display(actor, "");
    let is_bot = actor["is_bot"] == true;
    let at = parse_timestamp(&row["occurred_at"]);
    Some(ThreadMessage {
        author,
        is_bot,
        at,
        text: text.to_owned(),
        reactions: Vec::new(),
    })
}

fn message_from_event(e: &domain::Event) -> Option<ThreadMessage> {
    let v1 = &e.data.target["v1"];
    let body = if !e.data.body.trim().is_empty() {
        e.data.body.trim()
    } else {
        v1["text"].as_str().map(str::trim).unwrap_or_default()
    };
    if body.is_empty() {
        return None;
    }
    let author = actor_display(&v1["actor"], &e.data.title);
    let is_bot = v1["actor"]["is_bot"] == true;
    let at = (e.data.at > 0)
        .then_some(e.data.at)
        .or_else(|| (e.received > 0).then_some(e.received))
        .or_else(|| parse_timestamp(&v1["occurred_at"]));
    let reactions = v1["fields"]["reactions"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    Some(ThreadMessage {
        author,
        is_bot,
        at,
        text: body.to_owned(),
        reactions,
    })
}

fn actor_display(actor: &serde_json::Value, fallback_title: &str) -> String {
    if actor["is_me"] == true {
        return "You".into();
    }
    for key in ["name", "handle"] {
        if let Some(name) = actor[key].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return name.to_owned();
        }
    }
    // Demo fixtures format Slack titles as "Maya Chen in #payments".
    if let Some((who, _)) = fallback_title.split_once(" in ") {
        let who = who.trim();
        if !who.is_empty() {
            return who.to_owned();
        }
    }
    "Message".into()
}

fn parse_timestamp(v: &serde_json::Value) -> Option<domain::Time> {
    if let Some(ts) = v.as_i64() {
        return Some(ts);
    }
    let s = v.as_str()?;
    s.parse::<jiff::Timestamp>().ok().map(|t| t.as_second())
}

fn clip_text(text: &str) -> std::borrow::Cow<'_, str> {
    if text.chars().count() <= MAX_PARENT_MSG_CHARS {
        return std::borrow::Cow::Borrowed(text);
    }
    let mut clipped: String = text.chars().take(MAX_PARENT_MSG_CHARS).collect();
    while clipped.ends_with(|c: char| c.is_whitespace()) {
        clipped.pop();
    }
    clipped.push('…');
    std::borrow::Cow::Owned(clipped)
}

fn initials(name: &str) -> String {
    let clean = name.trim().trim_start_matches('@');
    let mut parts = clean.split_whitespace().filter(|p| !p.is_empty());
    let first = parts.next().and_then(|p| p.chars().next());
    let second = parts.next().and_then(|p| p.chars().next());
    match (first, second) {
        (Some(a), Some(b)) => format!("{}{}", a.to_uppercase(), b.to_uppercase()),
        (Some(a), None) => a.to_uppercase().to_string(),
        _ => "S".into(),
    }
}

fn avatar_color(name: &str, dark: bool) -> Color32 {
    const LIGHT: [u32; 6] = [0x4a6fa5, 0x2f7d6d, 0x7c5295, 0x9c5a2b, 0x3b7a9e, 0x6b705c];
    const DARK: [u32; 6] = [0x3b5984, 0x266357, 0x624178, 0x7d4822, 0x2e617d, 0x545948];
    let hash = name.bytes().fold(0usize, |acc, b| {
        acc.wrapping_mul(31).wrapping_add(b as usize)
    });
    let palette = if dark { &DARK } else { &LIGHT };
    rgb(palette[hash % palette.len()])
}

fn emoji_glyph(p: &Painter, size: f32, weight: &str, name: &str) -> Option<&'static str> {
    let glyph = match name.trim().trim_matches(':') {
        "eyes" => "👀",
        "thumbsup" | "+1" => "👍",
        "thumbsdown" | "-1" => "👎",
        "white_check_mark" | "heavy_check_mark" => "✅",
        "tada" => "🎉",
        "rocket" => "🚀",
        "heart" => "❤️",
        "fire" => "🔥",
        "pray" => "🙏",
        "wave" => "👋",
        "100" => "💯",
        "warning" => "⚠️",
        "thinking_face" => "🤔",
        "clap" => "👏",
        _ => return None,
    };
    let first = glyph.chars().next()?;
    let fid = font(size, weight);
    let supported = p.ctx().fonts_mut(|f| f.has_glyph(&fid, first));
    supported.then_some(glyph)
}

/// Renders the parent thread / target message context above the Draft editor
/// while editing a Slack reply or reaction.
pub(super) fn render_edit_context(
    p: &Painter,
    t: &Theme,
    ctx: &SlackContext,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    if ctx.messages.is_empty() && ctx.channel.is_none() {
        return y;
    }
    let mut cursor = y;
    let has_messages = !ctx.messages.is_empty();
    if let Some(channel) = &ctx.channel {
        cursor = draw_channel_header(p, t, x, cursor, w, channel, ctx.kind, !has_messages);
    }
    if has_messages {
        cursor = draw_thread_messages(p, t, ctx, x, cursor, w, ctx.channel.is_none(), true);
    }
    let frame = rect(x, y, w, cursor - y);
    p.rect_stroke(frame, RADIUS_MD, (1., t.line), StrokeKind::Inside);
    cursor
}

/// Renders a Slack-style message, thread reply, or reaction card.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_slack(
    p: &Painter,
    t: &Theme,
    ctx: &SlackContext,
    body: &str,
    x: f32,
    y: f32,
    w: f32,
) -> f32 {
    let mut cursor = y;
    let has_header = ctx.channel.is_some();
    if let Some(channel) = &ctx.channel {
        cursor = draw_channel_header(p, t, x, cursor, w, channel, ctx.kind, false);
    }
    match ctx.kind {
        SlackKind::React => {
            if !ctx.messages.is_empty() {
                cursor = draw_thread_messages(p, t, ctx, x, cursor, w, !has_header, false);
                t.rule(p, x, cursor, w);
            }
            cursor = draw_reaction_bar(
                p,
                t,
                ctx,
                body,
                x,
                cursor,
                w,
                !has_header && ctx.messages.is_empty(),
            );
        }
        SlackKind::Reply | SlackKind::Send => {
            if !ctx.messages.is_empty() {
                cursor = draw_thread_messages(p, t, ctx, x, cursor, w, !has_header, false);
                t.rule(p, x, cursor, w);
            }
            cursor = draw_draft_message(
                p,
                t,
                ctx,
                body,
                x,
                cursor,
                w,
                !has_header && ctx.messages.is_empty(),
            );
        }
    }
    let frame = rect(x, y, w, cursor - y);
    p.rect_stroke(frame, RADIUS_MD, (1., t.line), StrokeKind::Inside);
    cursor
}

#[allow(clippy::too_many_arguments)]
fn draw_channel_header(
    p: &Painter,
    t: &Theme,
    x: f32,
    y: f32,
    w: f32,
    channel: &str,
    kind: SlackKind,
    round_bottom: bool,
) -> f32 {
    let h = 26.;
    let r = rect(x, y, w, h);
    let radii = CornerRadius {
        nw: RADIUS_MD,
        ne: RADIUS_MD,
        sw: if round_bottom { RADIUS_MD } else { 0 },
        se: if round_bottom { RADIUS_MD } else { 0 },
    };
    p.rect_filled(r, radii, t.side);
    if !round_bottom {
        t.rule(p, x, r.bottom(), w);
    }
    let cy = r.center().y;
    icon(p, Icon::Slack, pos2(x + 17., cy), 14., t.muted);
    let shown = visible(p, channel, false);
    let label_x = x + 31.;
    let tag = match kind {
        SlackKind::Reply => "Thread",
        SlackKind::React => "Reaction",
        SlackKind::Send => "Message",
    };
    let tag_w = measure(p, tag, 11.5, "M") + 12.;
    let max_w = (w - 42. - tag_w).max(40.);
    fit(p, label_x, cy, &shown, max_w, 13., "B", t.text);
    let pill = rect(x + w - 10. - tag_w, cy - 9.5, tag_w, 19.);
    p.rect_filled(pill, RADIUS_SM, t.hover);
    label(p, pill.left() + 6., cy, tag, 11.5, "M", t.muted);
    r.bottom()
}

#[allow(clippy::too_many_arguments)]
fn draw_thread_messages(
    p: &Painter,
    t: &Theme,
    ctx: &SlackContext,
    x: f32,
    y: f32,
    w: f32,
    round_top: bool,
    round_bottom: bool,
) -> f32 {
    let bg = p.add(Shape::Noop);
    let pad_x = 14.;
    let pad_top = 8.;
    let pad_bottom = 8.;
    let avatar_size = 26.;
    let text_x = x + pad_x + avatar_size + 10.;
    let text_w = (w - (text_x - x) - pad_x).max(40.);

    let mut cursor = y + pad_top;
    for (idx, msg) in ctx.messages.iter().enumerate() {
        if idx == 1 && ctx.hidden_count > 0 {
            let note = if ctx.hidden_count == 1 {
                "1 earlier reply".to_owned()
            } else {
                format!("{} earlier replies", ctx.hidden_count)
            };
            label(p, text_x, cursor + 7., &note, 12., "M", t.subtle);
            cursor += 20.;
        } else if idx > 0 {
            cursor += 10.;
        }
        let av_r = rect(x + pad_x, cursor + 1., avatar_size, avatar_size);
        let av_bg = avatar_color(&msg.author, t.dark);
        p.rect_filled(av_r, 6, av_bg);
        p.text(
            av_r.center(),
            Align2::CENTER_CENTER,
            initials(&msg.author),
            font(11.5, "B"),
            Color32::WHITE,
        );

        let header_y = cursor + 8.;
        let shown_author = visible(p, &msg.author, false);
        let mut hx = text_x;
        let aw = label(p, hx, header_y, &shown_author, 13., "B", t.text);
        hx += aw + 6.;
        if msg.is_bot {
            let bw = measure(p, "APP", 10., "B") + 8.;
            let br = rect(hx, header_y - 7.5, bw, 15.);
            p.rect_filled(br, 3, t.hover);
            label(p, br.left() + 4., header_y, "APP", 10., "B", t.muted);
            hx += bw + 6.;
        }
        if let Some(at) = msg.at {
            label(p, hx, header_y, &timestamp(at), 11.5, "R", t.subtle);
        }

        let clipped = clip_text(&msg.text);
        let shown = visible(p, &clipped, false);
        let text_bottom = para(p, text_x, cursor + 16., text_w, &shown, 14., t.ink);
        cursor = text_bottom.max(av_r.bottom());
    }
    cursor += pad_bottom;
    let r = rect(x, y, w, cursor - y);
    let radii = CornerRadius {
        nw: if round_top { RADIUS_MD } else { 0 },
        ne: if round_top { RADIUS_MD } else { 0 },
        sw: if round_bottom { RADIUS_MD } else { 0 },
        se: if round_bottom { RADIUS_MD } else { 0 },
    };
    p.set(bg, Shape::rect_filled(r, radii, t.side));
    cursor
}

#[allow(clippy::too_many_arguments)]
fn draw_draft_message(
    p: &Painter,
    t: &Theme,
    ctx: &SlackContext,
    body: &str,
    x: f32,
    y: f32,
    w: f32,
    round_top: bool,
) -> f32 {
    let bg = p.add(Shape::Noop);
    let pad_x = 14.;
    let pad_top = 8.;
    let pad_bottom = 9.;
    let show_chrome = ctx.account.is_some() || !ctx.messages.is_empty() || ctx.channel.is_some();

    let mut cursor = y + pad_top;
    if show_chrome {
        let avatar_size = 26.;
        let av_r = rect(x + pad_x, cursor + 1., avatar_size, avatar_size);
        let author = ctx.account.as_deref().unwrap_or("You");
        let av_bg = if t.dark { rgb(0xb8370d) } else { rgb(0xd14111) };
        p.rect_filled(av_r, 6, av_bg);
        p.text(
            av_r.center(),
            Align2::CENTER_CENTER,
            initials(author),
            font(11.5, "B"),
            Color32::WHITE,
        );

        let text_x = x + pad_x + avatar_size + 10.;
        let text_w = (w - (text_x - x) - pad_x).max(40.);
        let header_y = cursor + 8.;
        let shown_author = visible(p, author, false);
        let aw = label(p, text_x, header_y, &shown_author, 13., "B", t.text);
        let status = match ctx.kind {
            SlackKind::Reply => "Draft reply",
            SlackKind::Send => "Draft message",
            SlackKind::React => "Draft",
        };
        label(p, text_x + aw + 7., header_y, status, 12., "R", t.muted);

        let shown = visible(p, body, false);
        let text_bottom = para(p, text_x, cursor + 17., text_w, &shown, 15., t.text);
        cursor = text_bottom.max(av_r.bottom());
    } else {
        let shown = visible(p, body, false);
        cursor = para(
            p,
            x + pad_x,
            cursor,
            (w - pad_x * 2.).max(40.),
            &shown,
            15.,
            t.text,
        );
    }
    cursor += pad_bottom;
    let r = rect(x, y, w, cursor - y);
    let radii = CornerRadius {
        nw: if round_top { RADIUS_MD } else { 0 },
        ne: if round_top { RADIUS_MD } else { 0 },
        sw: RADIUS_MD,
        se: RADIUS_MD,
    };
    p.set(bg, Shape::rect_filled(r, radii, t.bg));
    cursor
}

#[allow(clippy::too_many_arguments)]
fn draw_reaction_bar(
    p: &Painter,
    t: &Theme,
    ctx: &SlackContext,
    emoji_name: &str,
    x: f32,
    y: f32,
    w: f32,
    round_top: bool,
) -> f32 {
    let pad_x = 14.;
    let pad_y = 10.;
    let pill_h = 26.;
    let row_h = pill_h + pad_y * 2.;
    let r = rect(x, y, w, row_h);
    let radii = CornerRadius {
        nw: if round_top { RADIUS_MD } else { 0 },
        ne: if round_top { RADIUS_MD } else { 0 },
        sw: RADIUS_MD,
        se: RADIUS_MD,
    };
    p.rect_filled(r, radii, t.bg);

    let cy = r.center().y;
    let mut cx = x + pad_x;
    let shown_emoji = visible(p, emoji_name.trim(), false);
    let proposed = match emoji_glyph(p, 13., "M", emoji_name) {
        Some(glyph) => format!("{glyph}  :{shown_emoji}:  +1"),
        None => format!(":{shown_emoji}:  +1"),
    };
    let pw = measure(p, &proposed, 13., "M") + 18.;
    let pr = rect(cx, cy - pill_h / 2., pw.min(w - pad_x * 2.), pill_h);
    p.rect(pr, 13, t.warm, (1., t.orange), StrokeKind::Inside);
    fit(
        p,
        pr.left() + 9.,
        cy,
        &proposed,
        pr.width() - 18.,
        13.,
        "M",
        t.orange,
    );
    cx = pr.right() + 8.;

    if let Some(last) = ctx.messages.last() {
        for existing in &last.reactions {
            let (name, count) = existing.rsplit_once(':').unwrap_or((existing, "1"));
            let shown = visible(p, name, false);
            let pill_text = match emoji_glyph(p, 12.5, "R", name) {
                Some(glyph) => format!("{glyph} {count}"),
                None => format!(":{shown}: {count}"),
            };
            let ew = measure(p, &pill_text, 12.5, "R") + 16.;
            if cx + ew > x + w - pad_x {
                break;
            }
            let er = rect(cx, cy - pill_h / 2., ew, pill_h);
            p.rect(er, 13, t.side, (1., t.line), StrokeKind::Inside);
            label(p, er.left() + 8., cy, &pill_text, 12.5, "R", t.muted);
            cx = er.right() + 6.;
        }
    }
    r.bottom()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    #[test]
    fn resolves_slack_thread_context_and_collapses_middle_replies() {
        let mut s = State::default();
        s.connections.push(Connection {
            id: 4,
            source: Source::Slack,
            name: "Slack".into(),
            account: "alex".into(),
            ..Default::default()
        });
        s.events.push(domain::Event {
            id: 10,
            connection: 4,
            source: Source::Slack,
            data: domain::Delivery {
                key: "slack:msg:C123:1700000003.000100".into(),
                scope: "#payments".into(),
                body: "Is the fix deployed yet?".into(),
                at: 1_700_000_003,
                target: json!({
                    "v1": {
                        "id": "slack:msg:C123:1700000003.000100",
                        "kind": "message.thread_reply",
                        "subject": "slack:msg:C123:1700000000.000100",
                        "actor": { "id": "U2", "name": "Maya Chen", "is_me": false, "is_bot": false },
                        "location": { "ref": "slack:channel:C123", "label": "#payments" },
                        "context": [
                            { "id": "m0", "text": "Seeing timeouts on checkout.", "actor": { "name": "Maya Chen" } },
                            { "id": "m1", "text": "Looking into it now.", "actor": { "name": "Sam Patel" } },
                            { "id": "m2", "text": "Found a shared 5s timeout.", "actor": { "name": "Sam Patel" } }
                        ]
                    }
                }),
                ..Default::default()
            }.into(),
            ..Default::default()
        });
        let q = Proposal {
            id: 11,
            stream: 1,
            change: Change::Action("message.reply".into()),
            events: vec![10],
            target: "Slack · #payments".into(),
            body: "Local fix is ready, deploying after review.".into(),
            status: Status::Pending,
            ..Default::default()
        };
        let ctx = resolve_context(&s, &q, SlackKind::Reply);
        assert_eq!(ctx.channel.as_deref(), Some("#payments"));
        assert_eq!(ctx.account.as_deref(), Some("alex"));
        assert_eq!(ctx.hidden_count, 1);
        assert_eq!(ctx.messages.len(), 3);
        assert_eq!(ctx.messages[0].text, "Seeing timeouts on checkout.");
        assert_eq!(ctx.messages[1].text, "Found a shared 5s timeout.");
        assert_eq!(ctx.messages[2].text, "Is the fix deployed yet?");
    }

    #[test]
    fn renders_slack_reply_and_reaction_cards_in_both_themes_and_escapes_bidi() {
        let mut s = State::default();
        s.connections.push(Connection {
            id: 4,
            source: Source::Slack,
            name: "Slack".into(),
            account: "alex".into(),
            ..Default::default()
        });
        s.events.push(domain::Event {
            id: 10,
            connection: 4,
            source: Source::Slack,
            data: domain::Delivery {
                key: "slack:msg:C123:1700000001.000100".into(),
                scope: "#payments".into(),
                body: "Checkout timing out \u{202e}now?".into(),
                at: 1_700_000_001,
                target: json!({
                    "v1": {
                        "actor": { "name": "Maya Chen", "is_bot": false },
                        "location": { "label": "#payments" },
                        "fields": { "reactions": ["thumbsup:2"] }
                    }
                }),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });

        let reply = Proposal {
            id: 11,
            stream: 1,
            change: Change::Action("message.reply".into()),
            events: vec![10],
            target: "Slack · #payments".into(),
            body: "Fix is ready \u{202e}locally.".into(),
            status: Status::Pending,
            ..Default::default()
        };
        let react = Proposal {
            id: 12,
            stream: 1,
            change: Change::Action("message.react".into()),
            events: vec![10],
            target: "Slack · #payments".into(),
            body: "eyes".into(),
            status: Status::Pending,
            ..Default::default()
        };

        for dark in [false, true] {
            let ctx = Context::default();
            setup(&ctx);
            let t = Theme::new(dark);
            let mut live = Live::new(&ctx);
            let mut send = |_cmd| {};
            let mut out = ctx.run_ui(RawInput::default(), |ui| {
                let mut page = Page {
                    ui,
                    t: &t,
                    x: 20.,
                    y: 20.,
                    w: 640.,
                };
                let mut desktop = Desktop {
                    v: &mut live,
                    s: &s,
                    send: &mut send,
                    reasons: BTreeMap::new(),
                };
                desktop.card(&mut page, &reply);
                desktop.card(&mut page, &react);
            });
            out.textures_delta.clear();

            let texts: Vec<String> = out
                .shapes
                .iter()
                .filter_map(|cs| match &cs.shape {
                    Shape::Text(text) => Some(text.galley.text().to_owned()),
                    _ => None,
                })
                .collect();
            for want in [
                "#payments",
                "Maya Chen",
                "Checkout timing out \\u{202e}now?",
                "Fix is ready \\u{202e}locally.",
                "Draft reply",
            ] {
                assert!(
                    texts.iter().any(|s| s == want),
                    "missing {want:?} (dark={dark}): {texts:?}"
                );
            }
            assert!(
                texts.iter().any(|s| s.contains(":eyes:")),
                "missing reaction pill (dark={dark}): {texts:?}"
            );
        }
    }
}
