use super::*;
use crate::discovery::Purpose;
use gitlab_bridge::actions::RESOLVE;
use std::borrow::Cow;

pub(super) fn operation(kind: &str) -> &str {
    match kind {
        "change.comment" => "Comment on a merge request",
        "change.approve" => "Approve a merge request",
        RESOLVE => "Resolve or reopen a thread",
        "ticket.comment" => "Comment on an issue",
        "ticket.transition" => "Change issue status",
        "ticket.assign" => "Assign an issue",
        "message.send" => "Post a message",
        "message.reply" => "Reply in a thread",
        "message.react" => "React to a message",
        "thread" => "Read conversation",
        "search" => "Search",
        "object" => "Read details",
        "pipeline" => "Read pipeline",
        "change.diff" => "Read diff",
        "x.splunk.query" => "Run a table query",
        _ => kind,
    }
}

pub(super) fn title(q: &Proposal) -> &str {
    match &q.change {
        Change::Create if q.status == Status::Approved => "Workstream proposal",
        Change::Create => "Create workstream",
        Change::Archive => "Archive workstream",
        Change::Rename(_) => "Rename workstream",
        Change::Group(_) => "Move to group",
        Change::Guideline(0) => "Add guideline",
        Change::Guideline(_) => "Update guideline",
        Change::Action(k) | Change::Read(k) => q
            .reply
            .as_ref()
            .map_or_else(|| operation(k), |to| &to.title),
        Change::Push => "Push to origin",
        Change::Permission(_) => "Allow this tool call once?",
        Change::AddFolder => "Grant folder access",
        Change::Promise => "Record a promise",
        Change::Delegate => "Start subagent",
        Change::Unlink => "Unlink events",
        Change::Route(_) => "Link event",
        Change::Tool(k) => match k.as_str() {
            "Read" => "Share files for inspection",
            "Edit" => "Share files for editing",
            "Write" => "Add files to a Git commit",
            "Bash" => "Run a command",
            "WebFetch" => "Fetch a web page",
            "WebSearch" => "Search the web",
            _ => "Run MCP tool",
        },
    }
}
/// What a row says beside the title: the new name, or what the proposal is for.
fn gist(q: &Proposal) -> &str {
    let text = match q.change {
        Change::Rename(_) | Change::Group(_) => &q.body,
        _ => &q.target,
    };
    text.lines().next().unwrap_or_default().trim()
}
fn status(q: &Proposal, t: &Theme) -> (&'static str, Color32) {
    match q.status {
        Status::Pending => ("Needs review", t.orange),
        Status::Countdown(_) => ("Countdown", t.orange),
        Status::Rejected => ("Rejected", t.muted),
        Status::Approved => ("Approved", t.green),
        Status::Withdrawn => ("Withdrawn", t.muted),
        Status::Superseded => ("Outdated", t.subtle),
        Status::Sending => ("In progress", t.orange),
        Status::Sent if matches!(q.change, Change::Read(_)) => ("Read complete", t.green),
        Status::Sent if matches!(q.change, Change::Tool(_)) => ("Completed", t.green),
        Status::Sent => ("Sent", t.green),
        Status::Unknown => ("Unconfirmed", t.orange),
        Status::Failed if q.waiting() => ("Failed", t.danger),
        Status::Failed => ("Failed", t.muted),
    }
}
fn section(q: &Proposal) -> &'static str {
    if !q.waiting() {
        return "Reviewed";
    }
    match q.status {
        Status::Unknown => return "Check delivery",
        Status::Failed => return "Didn’t go through",
        _ => {}
    }
    match q.change {
        Change::Archive
        | Change::Create
        | Change::Rename(_)
        | Change::Group(_)
        | Change::Route(_) => "Workstreams",
        Change::Guideline(_) => "Guidelines",
        _ => "Actions",
    }
}
/// The changes of a push. The line ends of Windows show only in a file whose lines differ in
/// them, because there they may be a change to see.
fn changes(diff: &str) -> Cow<'_, str> {
    if !diff.contains("\r\n") {
        return diff.into();
    }
    let lines: Vec<_> = diff.split_inclusive('\n').collect();
    let mut shown = String::with_capacity(diff.len());
    // Below the heads, git puts a sign in front of each line.
    for file in lines.chunk_by(|_, next| !next.starts_with("diff --git ")) {
        let head = file.iter().take_while(|l| !l.starts_with("@@ ")).count();
        // A line without an end has a note below it.
        let ends = |i: usize| {
            i > head
                && file[i].starts_with([' ', '+', '-'])
                && !file.get(i + 1).is_some_and(|next| next.starts_with('\\'))
        };
        let same = (0..file.len()).all(|i| !ends(i) || file[i].ends_with("\r\n"));
        for (i, line) in file.iter().enumerate() {
            match line.strip_suffix("\r\n") {
                Some(line) if same && ends(i) => shown.extend([line, "\n"]),
                _ => shown.push_str(line),
            }
        }
    }
    shown.into()
}

impl Desktop<'_> {
    fn glyph(&self, q: &Proposal) -> Icon {
        match q.change {
            Change::Archive => Icon::Archive,
            Change::Rename(_) => Icon::Edit,
            Change::Group(_) => Icon::Folder,
            Change::Guideline(_) => Icon::Guideline,
            Change::Tool(_) | Change::Push => Icon::Code,
            _ if let Some(to) = &q.item => {
                self.s.connection(to.connection).map_or(Icon::Agents, |c| {
                    events::source_icon(c.builtin().unwrap_or(c.source))
                })
            }
            _ => q
                .events
                .first()
                .and_then(|id| self.s.event(*id))
                .map_or(Icon::Agents, |e| events::source_icon(e.source)),
        }
    }

    pub(super) fn queue(&mut self, a: &mut Page) {
        let waiting = self.s.waiting();
        let searches: Vec<_> = self.s.reviews.iter().rev().filter(|d| d.open()).collect();
        if waiting.is_empty() && searches.is_empty() {
            a.heading("All caught up", "No decisions waiting for review.");
        }
        self.questions(a, &waiting);
        for name in [
            "Check delivery",
            "Didn’t go through",
            "Workstreams",
            "Guidelines",
            "Actions",
            "Reviewed",
        ] {
            let rows = self.s.proposals.iter().rev();
            let mut rows = rows.filter(|q| section(q) == name).peekable();
            let searches = match name {
                "Workstreams" => searches.as_slice(),
                _ => &[],
            };
            if rows.peek().is_none() && searches.is_empty() {
                continue;
            }
            a.subhead(name);
            for d in searches {
                let (status, color) = shape::state(self.s, d, a.t);
                let mut detail = shape::summary(d);
                if let Purpose::Related(stream) = d.purpose {
                    let chat = stream.and_then(|id| self.s.stream(id));
                    let chat = chat.map_or("The Sorting Hat", |w| &w.name);
                    let gap = if detail.is_empty() { "" } else { "   ·   " };
                    detail = format!("{chat}{gap}{detail}");
                }
                let title = shape::topic(d);
                let title = visible(a.ui.painter(), &title, false);
                let key = format!("search-{}", d.id);
                if a.row(&key, Icon::Search, &title, &detail, status, color) {
                    self.v.go(Drafts(d.id));
                }
            }
            for q in rows.by_ref().take(self.v.limit) {
                let (status, color) = status(q, a.t);
                let detail = match q.change {
                    Change::Rename(_) => &q.original,
                    Change::Group(_) => &q.target,
                    _ => self.s.stream(q.stream).map_or(&q.body, |s| &s.name),
                };
                let count;
                let target = if q.change == Change::Create && q.events.len() > 1 {
                    count = format!("{} events", q.events.len());
                    &count
                } else {
                    gist(q)
                };
                if a.row(
                    &format!("review-{}", q.id),
                    self.glyph(q),
                    title(q),
                    &format!("{detail}   ·   {target}"),
                    status,
                    color,
                ) {
                    self.v.go(Review(q.id));
                }
            }
            if rows.next().is_some() {
                if a.action("Show more", Some(Icon::Down), ButtonStyle::Secondary) {
                    self.v.limit += 100;
                }
                a.y += 43.;
            }
            a.y += 20.;
        }
    }

    fn questions(&mut self, a: &mut Page, waiting: &[Waiting]) {
        let mut first = true;
        for item in waiting {
            let (id, text, child) = match item {
                Waiting::Question(m) => (m.id, m.text.as_str(), None),
                Waiting::Subagent(t) => (t.id, t.question.as_deref().unwrap_or_default(), Some(t)),
                Waiting::Decision(_) => continue,
            };
            if std::mem::take(&mut first) {
                a.subhead("Questions");
            }
            let mut detail = self
                .s
                .stream(item.stream())
                .map_or(String::new(), |s| s.name.clone());
            if let Some(task) = child {
                detail.push_str(&format!("   ·   {}", task.label));
            }
            if !a.row(
                &format!("question-{id}"),
                Icon::Question,
                &question::headline(text),
                &detail,
                "Needs answer",
                a.t.orange,
            ) {
                continue;
            }
            if child.is_some() {
                self.v.tasks.insert(id);
                self.v.go(Agents(item.stream()));
                self.v.expanded = Some(id);
            } else {
                self.v.tray_collapsed.remove(&item.stream());
                self.v.go(Chat(item.stream()));
            }
        }
        if !first {
            a.y += 20.;
        }
    }

    pub(super) fn review(&mut self, a: &mut Page, id: Id) {
        if a.back("All proposals") {
            self.v.go(Queue);
        }
        let Some(q) = self.s.proposal(id) else {
            a.note("Proposal unavailable.");
            return;
        };
        if let Some(s) = self.s.stream(q.stream) {
            sprite(
                a.ui.painter(),
                s.id as usize,
                pos2(a.x + 13., a.y + 17.),
                2.,
                a.t.dark,
            );
            fit(
                a.ui.painter(),
                a.x + 38.,
                a.y + 17.,
                &s.name,
                a.w - 245.,
                19.,
                "B",
                a.t.text,
            );
            if a.action("Open workstream", Some(Icon::Arrow), ButtonStyle::Ghost) {
                self.v.go(Chat(s.id));
            }
            a.y += 60.;
            if q.change != Change::Create
                && let Some(m) = self
                    .s
                    .messages
                    .iter()
                    .rev()
                    .find(|m| m.stream == q.stream && m.id < q.id && m.author == "Lead")
            {
                a.y = markdown(&*a.ui, a.t, a.x, a.y, a.w, &m.text, 15., a.t.muted);
                a.y += 24.;
            }
        } else {
            sorting_hat(a.ui.painter(), pos2(a.x + 13., a.y + 17.), 1.8, a.t.dark);
            fit(
                a.ui.painter(),
                a.x + 38.,
                a.y + 17.,
                "The Sorting Hat",
                a.w - 48.,
                19.,
                "B",
                a.t.text,
            );
            a.y += 60.;
        }
        self.card(a, q);
    }

    fn merge_picker(&mut self, b: &mut Page, q: &Proposal, pinned: bool) {
        let t = b.t;
        let left = b.x + measure(b.ui.painter(), "Reject", 14., "M") + 18.;
        let r = rect(left, b.y, 132., BTN_MD);
        let response =
            b.ui.interact(r, b.ui.scope_id().with("merge"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
        let align = if pinned {
            RectAlign::TOP_START
        } else {
            RectAlign::BOTTOM_START
        };
        let popup = Popup::from_toggle_button_response(&response).align(align);
        let p = b.ui.painter();
        if response.hovered() || response.has_focus() || popup.is_open() {
            p.rect_filled(r, RADIUS_MD, t.hover);
        }
        label(
            p,
            r.left() + 12.,
            r.center().y,
            "Merge into…",
            14.,
            "M",
            t.ink,
        );
        icon(
            p,
            Icon::Down,
            pos2(r.right() - 16., r.center().y),
            14.,
            t.subtle,
        );
        let frame = Frame::popup(b.ui.style())
            .inner_margin(6)
            .fill(t.pop)
            .stroke((1., t.line))
            .corner_radius(RADIUS_LG);
        popup.width(294.).frame(frame).show(|ui| {
            ui.set_width(282.);
            ScrollArea::vertical().max_height(260.).show(ui, |ui| {
                for s in self.s.streams.iter().filter(|s| !s.archived) {
                    let (_, r) = ui.allocate_space(vec2(282., BTN_MD));
                    if t.hit(ui, r, &format!("merge-{}-{}-{}", q.id, q.revision, s.id)) {
                        (self.send)(Command::Merge {
                            id: q.id,
                            revision: q.revision,
                            stream: s.id,
                        });
                    }
                    sprite(
                        ui.painter(),
                        s.id as usize,
                        pos2(r.left() + 18., r.center().y),
                        1.5,
                        t.dark,
                    );
                    fit(
                        ui.painter(),
                        r.left() + 36.,
                        r.center().y,
                        &s.name,
                        185.,
                        14.,
                        "M",
                        t.ink,
                    );
                    right(
                        ui.painter(),
                        r.right() - 9.,
                        r.center().y,
                        &format!("#{}", s.id),
                        13.,
                        t.subtle,
                    );
                }
            });
        });
    }

    pub(super) fn collapsed_card(&mut self, a: &mut Page, q: &Proposal) {
        self.collapsed_card_with_mode(a, q, true);
    }

    fn collapsed_card_with_mode(&mut self, a: &mut Page, q: &Proposal, pinned: bool) {
        let (x, y, w, t, p) = (a.x, a.y, a.w, a.t, a.ui.painter().clone());
        let r = rect(x, y, w, 44.);
        p.rect(r, RADIUS_LG, t.pop, (1., t.line), StrokeKind::Inside);
        let ui = a.ui.new_child(UiBuilder::new().max_rect(r).id_salt((
            "proposal-collapsed",
            q.id,
            q.revision,
        )));
        if t.hit(&ui, r.shrink(2.), "expand") {
            if pinned {
                self.v.pinned_cards.insert(q.id, true);
            } else {
                self.v.expanded_cards.insert(q.id);
            }
            ui.ctx().request_repaint();
        }
        let cy = r.center().y;
        icon(&p, self.glyph(q), pos2(x + 22., cy), 18., t.text);
        let (mut state, color) = status(q, t);
        let remaining;
        if let Status::Countdown(at) = q.status {
            remaining = format!("Sending in {}s", (at - domain::now()).max(0));
            state = &remaining;
            ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        let status_w = measure(&p, state, 13., "R");
        let heading = title(q);
        let avail = (w - 92. - status_w).max(40.);
        let heading_w = measure(&p, heading, 15., "M").min(avail);
        fit(&p, x + 42., cy, heading, avail, 15., "M", t.text);
        let detail = gist(q);
        let detail_x = x + 42. + heading_w + 10.;
        let detail_w = r.right() - 44. - status_w - detail_x;
        if !detail.is_empty() && detail_w > 60. {
            fit(
                &p,
                detail_x,
                cy,
                &format!("·  {detail}"),
                detail_w,
                13.,
                "R",
                t.muted,
            );
        }
        right(&p, r.right() - 34., cy, state, 13., color);
        icon(&p, Icon::Arrow, pos2(r.right() - 18., cy), 15., t.subtle);
        a.y = r.bottom() + 8.;
    }

    /// Renders an inline proposal card inside a chat thread. Approved and
    /// completed cards start collapsed so auto-approved ("Always allow")
    /// requests stay compact. Returns `true` when rendered collapsed.
    pub(super) fn inline_card(&mut self, a: &mut Page, q: &Proposal) -> bool {
        let collapsible = matches!(q.status, Status::Approved | Status::Sent);
        if collapsible && !self.v.expanded_cards.contains(&q.id) {
            self.collapsed_card_with_mode(a, q, false);
            return true;
        }
        self.card_with_mode(a, q, false, collapsible);
        false
    }

    pub(super) fn pinned_card(&mut self, a: &mut Page, q: &Proposal) {
        self.card_with_mode(a, q, true, true);
    }

    pub(super) fn card(&mut self, a: &mut Page, q: &Proposal) {
        self.card_with_mode(a, q, false, false);
    }

    fn card_with_mode(&mut self, a: &mut Page, q: &Proposal, pinned: bool, can_collapse: bool) {
        // Each card has an independent scope. A new version invalidates the
        // previous version's button IDs even when the pointer is held down.
        let (x, y, w, t, p) = (a.x, a.y, a.w, a.t, a.ui.painter().clone());
        let bg = p.add(Shape::Noop);
        let mut ui = a.ui.new_child(
            UiBuilder::new()
                .max_rect(rect(x, y, w, 1.))
                .id_salt(("proposal", q.id, q.revision)),
        );
        let mut b = Page {
            ui: &mut ui,
            x: x + 22.,
            w: w - 44.,
            y: y + 18.,
            t,
        };
        let collapsible = can_collapse && !self.v.edits.contains_key(&q.id);
        if collapsible {
            let header = rect(b.x - 8., b.y - 2., b.w + 16., 34.);
            if t.hit(b.ui, header, "collapse") {
                if pinned {
                    self.v.pinned_cards.insert(q.id, false);
                } else {
                    self.v.expanded_cards.remove(&q.id);
                }
                b.ui.ctx().request_repaint();
            }
        }
        icon(&p, self.glyph(q), pos2(b.x + 11., b.y + 15.), 22., t.text);
        fit(
            &p,
            b.x + 34.,
            b.y + 15.,
            title(q),
            b.w - if collapsible { 209. } else { 185. },
            16.,
            "B",
            t.text,
        );
        let (mut state, color) = status(q, t);
        let remaining;
        if let Status::Countdown(at) = q.status {
            remaining = format!("Sending in {}s", (at - domain::now()).max(0));
            state = &remaining;
            b.ui.ctx().request_repaint_after(Duration::from_millis(500));
        }
        let status_end = if collapsible { b.end() - 24. } else { b.end() };
        right(&p, status_end, b.y + 15., state, 14., color);
        if collapsible {
            icon(&p, Icon::Down, pos2(b.end() - 8., b.y + 15.), 15., t.subtle);
        }
        b.y += 40.;
        let exact = match &q.change {
            // What only one bridge can do takes JSON.
            Change::Action(k) => operation(k) == k,
            Change::Read(_)
            | Change::Push
            | Change::Tool(_)
            | Change::Permission(_)
            | Change::AddFolder => true,
            _ => false,
        };
        let (left, width) = (b.x, b.w);
        // Nothing that is approved may stay unseen.
        let show = |y, text: &str, size, color| {
            let shown = visible(&p, text, exact);
            if exact {
                verbatim(&p, left, y, width, &shown, size, color)
            } else {
                para(&p, left, y, width, &shown, size, color)
            }
        };
        let show_payload = |y, text: &str, size, color| {
            let shown = visible(&p, text, exact);
            if exact {
                t.code_box(&p, left, y, width, &shown, 14.)
            } else {
                para(&p, left, y, width, &shown, size, color)
            }
        };
        if !q.group().is_empty() {
            let (cy, group) = (b.y + 11., visible(&p, q.group(), false));
            icon(&p, Icon::Folder, pos2(left + 8., cy), 15., t.muted);
            fit(&p, left + 24., cy, &group, width - 24., 14., "M", t.muted);
            b.y += 32.;
        }
        if q.change == Change::Create && q.events.len() > 1 {
            b.note(&format!("{} related events", q.events.len()));
            b.y += 15.;
        } else if let Some((name, url)) = self.s.comment_mr(q) {
            let name = visible(&p, &name, false);
            if let Some(url) = url {
                let mut link = b.ui.new_child(
                    UiBuilder::new()
                        .id_salt(("mr", url.as_str()))
                        .max_rect(rect(left, b.y, width, 22.))
                        .layout(Layout::left_to_right(Align::Center)),
                );
                link.style_mut().wrap_mode = Some(TextWrapMode::Truncate);
                link.visuals_mut().hyperlink_color = t.orange;
                link.hyperlink_to(
                    RichText::new(name).font(font(14., "M")).color(t.orange),
                    url,
                );
            } else {
                fit(&p, left, b.y + 11., &name, width, 14., "M", t.muted);
            }
            b.y += 32.;
        } else if !q.target.is_empty() {
            let target = if matches!(q.change, Change::Permission(_)) {
                domain::format_permission_target(&q.target)
            } else {
                Cow::Borrowed(q.target.as_str())
            };
            b.y = show(b.y, &target, 15., t.muted) + 15.;
        }
        if matches!(q.change, Change::Guideline(_)) && !self.v.edits.contains_key(&q.id) {
            let scope = self.s.proposed_scope(q);
            let mut saved = self.s.guidelines.iter();
            let saved = saved.find(|g| pending(q) && q.change == Change::Guideline(g.id));
            let text = match saved.filter(|g| g.scope != scope) {
                Some(g) => format!("Applies to {}  →  {}", g.scope.summary(), scope.summary()),
                None => format!("Applies to {}", scope.summary()),
            };
            b.y = show(b.y - 9., &text, 15., t.muted) + 15.;
        }
        if matches!(&q.change, Change::Tool(k) if matches!(k.as_str(), "Read" | "Edit")) {
            b.note(if q.change == Change::Tool("Edit".into()) {
                "Approving lets the subagent edit temporary copies for this turn. A Git push needs separate approval."
            } else {
                "Approving lets Claude Code inspect temporary copies of the selected files for this turn."
            });
            b.y += 15.;
        }
        // Another name alone leaves the text of a guideline as it is, which shows once.
        let renames = matches!(q.change, Change::Guideline(_)) && q.original == q.body;
        if !q.original.is_empty() && !renames {
            b.note(if q.change == Change::Push {
                "Changes"
            } else {
                "Original"
            });
            let original = if q.change == Change::Push {
                changes(&q.original)
            } else {
                q.original.as_str().into()
            };
            b.y = show_payload(b.y + 5., &original, 15., t.ink) + 16.;
            if q.change != Change::Push {
                b.note("Proposed");
                b.y += 5.;
            }
        }
        let comment_draft = comment::parse_comment(q);
        // The title says what happens to the thread, and there is nothing to write.
        let resolves = matches!(&q.change, Change::Action(k) if k == RESOLVE);
        let reply_ctx = (comment_draft.is_some() || resolves)
            .then(|| comment::find_reply_context(self.s, q))
            .flatten();
        let comment_pos = comment_draft
            .as_ref()
            .and_then(|d| d.position.as_ref())
            .or_else(|| reply_ctx.as_ref().and_then(|r| r.position.as_ref()));
        let comment_excerpt = comment_pos.and_then(|pos| self.comment_excerpt(&mut b, q, pos));
        let slack_ctx = slack::slack_kind(q).map(|k| slack::resolve_context(self.s, q, k));
        let editing = self.v.edits.get_mut(&q.id);
        if let Some(edit) = editing {
            if comment_pos.is_some() || reply_ctx.as_ref().is_some_and(|r| !r.text.is_empty()) {
                b.y = comment::render_context(
                    &p,
                    t,
                    left,
                    b.y,
                    width,
                    comment_pos,
                    comment_excerpt.as_ref(),
                    reply_ctx.as_ref(),
                ) + 14.;
            } else if let Some(sctx) = &slack_ctx
                && (!sctx.messages.is_empty() || sctx.channel.is_some())
            {
                b.y = slack::render_edit_context(&p, t, sctx, left, b.y, width) + 14.;
            }
            let (name, height) = match q.change {
                Change::Rename(_) => ("Name", 46.),
                Change::Group(_) => ("Group", 46.),
                _ => ("Draft", 120.),
            };
            b.field(name, &mut edit.body, name, height);
            if let Some(scope) = &mut edit.scope {
                b.scope(scope);
            }
            let some = edit.scope.is_none_or(|scope| !scope.is_empty());
            let valid = edit.revision == q.revision && (pending(q) || q.failed_send());
            if !valid {
                b.note("This proposal changed. Copy your edits before closing this draft.");
                b.y += 10.;
            }
            if b.action(
                "Save draft",
                None,
                primary(valid && some && !edit.body.trim().is_empty()),
            ) {
                let body = match &comment_draft {
                    Some(draft) => comment::encode_edited(q, draft, &edit.body),
                    None => edit.body.trim().into(),
                };
                let (id, revision) = (q.id, q.revision);
                (self.send)(match edit.scope {
                    Some(scope) => Command::EditGuideline {
                        id,
                        revision,
                        body,
                        scope,
                    },
                    None => Command::Edit { id, revision, body },
                });
            }
            if t.ghost_button(b.ui, b.x, b.y, BTN_MD, "Cancel", None) {
                self.v.edits.remove(&q.id);
            }
            b.y += BTN_MD;
        } else {
            if !q.body.is_empty() {
                if let Some(draft) = &comment_draft {
                    b.y = comment::render_comment(
                        &p,
                        t,
                        self.s,
                        q,
                        draft,
                        comment_pos,
                        comment_excerpt.as_ref(),
                        reply_ctx.as_ref(),
                        left,
                        b.y,
                        width,
                    ) + 15.;
                } else if resolves && reply_ctx.is_some() {
                    b.y = comment::render_context(
                        &p,
                        t,
                        left,
                        b.y,
                        width,
                        comment_pos,
                        comment_excerpt.as_ref(),
                        reply_ctx.as_ref(),
                    ) + 15.;
                } else if let Some(sctx) = &slack_ctx {
                    b.y = slack::render_slack(&p, t, sctx, &q.body, left, b.y, width) + 15.;
                } else {
                    b.y = show_payload(b.y, &q.body, 16., t.text) + 15.;
                }
            }
            if !q.note.is_empty() {
                b.y = show(b.y, &q.note, 15., t.muted) + 14.;
            }
            if let Some(id) = q.changed_by
                && !q.events.contains(&id)
            {
                b.note("New evidence");
                self.evidence(&mut b, &[id]);
                b.y += 10.;
            }
            if matches!(q.change, Change::Action(_)) && q.item.is_some() && !q.events.is_empty() {
                b.note("Supporting evidence");
                b.y += 8.;
            } else if matches!(q.change, Change::Action(_)) && q.events.len() > 1 {
                b.note("Target and supporting evidence");
                b.y += 8.;
            }
            self.evidence(&mut b, &q.events);
            b.y += 14.;
            let decide = |approve| Command::Decide {
                id: q.id,
                revision: q.revision,
                approve,
            };
            if q.status == Status::Unknown {
                b.note("Check the destination before recording the outcome. Neither button resends the action.");
                b.y += 14.;
                if b.action("Verified sent", Some(Icon::Check), ButtonStyle::Secondary) {
                    (self.send)(decide(true));
                }
                if t.button(
                    b.ui,
                    rect(b.x, b.y, 160., BTN_MD),
                    "Verified not sent",
                    None,
                    ButtonStyle::Secondary,
                ) {
                    (self.send)(decide(false));
                }
                b.y += BTN_MD;
            } else if pending(q) {
                if t.ghost_button(b.ui, b.x, b.y, BTN_MD, "Reject", None) {
                    (self.send)(decide(false));
                }
                if q.change == Change::Create && self.s.streams.iter().any(|s| !s.archived) {
                    self.merge_picker(&mut b, q, pinned);
                }
                if matches!(q.status, Status::Countdown(_)) {
                    if b.action("Hold for review", None, ButtonStyle::Secondary) {
                        (self.send)(Command::Edit {
                            id: q.id,
                            revision: q.revision,
                            body: q.body.clone(),
                        });
                    }
                } else {
                    let (approve, left) =
                        b.action_at(b.end(), "Approve", Some(Icon::Check), ButtonStyle::Primary);
                    if approve {
                        (self.send)(decide(true));
                    }
                    if matches!(
                        q.change,
                        Change::Action(_)
                            | Change::Create
                            | Change::Rename(_)
                            | Change::Group(_)
                            | Change::Guideline(_)
                    ) && !resolves
                        && b.action_at(left - 10., "Edit", Some(Icon::Edit), ButtonStyle::Secondary)
                            .0
                    {
                        self.v.edits.insert(
                            q.id,
                            TextEditState {
                                revision: q.revision,
                                body: comment_draft
                                    .as_ref()
                                    .map_or_else(|| q.body.clone(), |d| d.text.clone()),
                                scope: matches!(q.change, Change::Guideline(_))
                                    .then(|| self.s.proposed_scope(q)),
                            },
                        );
                    }
                }
                b.y += BTN_MD;
            } else if q.waiting() || self.s.can_send_again(q) {
                // A send that failed, until it is put aside.
                if !q.waiting() {
                    let made = format!("{}   ·   Proposal #{}", timestamp(q.at), q.id);
                    fit(&p, b.x, b.y + 18., &made, b.w - 210., 15., "R", t.muted);
                } else if t.ghost_button(b.ui, b.x, b.y, BTN_MD, "Put aside", None) {
                    (self.send)(decide(false));
                }
                if self.s.can_send_again(q) {
                    let style = if q.waiting() {
                        ButtonStyle::Primary
                    } else {
                        ButtonStyle::Secondary
                    };
                    let (retry, left) = b.action_at(b.end(), "Try again", None, style);
                    if retry {
                        (self.send)(decide(true));
                    }
                    if matches!(q.change, Change::Action(_))
                        && !resolves
                        && b.action_at(left - 10., "Edit", Some(Icon::Edit), ButtonStyle::Secondary)
                            .0
                    {
                        self.v.edits.insert(
                            q.id,
                            TextEditState {
                                revision: q.revision,
                                body: comment_draft
                                    .as_ref()
                                    .map_or_else(|| q.body.clone(), |d| d.text.clone()),
                                scope: None,
                            },
                        );
                    }
                }
                b.y += BTN_MD;
            } else {
                b.note(&format!("{}   ·   Proposal #{}", timestamp(q.at), q.id));
            }
        }
        let r = rect(x, y, w, b.y - y + 20.);
        p.set(bg, Shape::rect_filled(r, RADIUS_XL, t.pop));
        p.rect_stroke(r, RADIUS_XL, (1., t.line), StrokeKind::Inside);
        a.y = r.bottom() + 12.;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_waiting_proposal_uses_danger_color() {
        let mut q = Proposal {
            change: Change::Action("message.send".into()),
            status: Status::Failed,
            undelivered: true,
            ..Default::default()
        };
        for dark in [false, true] {
            let t = Theme::new(dark);
            let (label, color) = status(&q, &t);
            assert_eq!(label, "Failed");
            assert_eq!(color, t.danger);
        }
        q.undelivered = false;
        let t = Theme::new(false);
        assert_eq!(status(&q, &t), ("Failed", t.muted));
    }

    #[test]
    fn permission_card_draws_recessed_code_box_with_escaped_command() {
        let ctx = Context::default();
        setup(&ctx);
        let t = Theme::new(false);
        let mut live = Live::new(&ctx);
        let state = State::default();
        let q = Proposal {
            id: 1,
            change: Change::Permission(0),
            target: "Subagent · Bash".into(),
            body: "echo \u{202e}safe".into(),
            status: Status::Pending,
            ..Default::default()
        };

        let mut send = |_cmd| {};
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            let mut page = Page {
                ui,
                t: &t,
                x: 20.,
                y: 20.,
                w: 600.,
            };
            let mut desktop = Desktop {
                v: &mut live,
                s: &state,
                send: &mut send,
                reasons: BTreeMap::new(),
            };
            desktop.card(&mut page, &q);
        });
        out.textures_delta.clear();

        assert!(out.shapes.iter().any(|s| {
            matches!(&s.shape, Shape::Rect(r) if r.fill == t.side && r.stroke.color == t.line)
        }));
        assert!(out.shapes.iter().any(|s| {
            matches!(
                &s.shape,
                Shape::Text(text)
                    if text.galley.job.sections.iter().all(|sec| sec.format.font_id.family == FontFamily::Monospace)
                        && text.galley.text().contains("echo \\u{202e}safe")
            )
        }));
    }

    #[test]
    fn edit_and_approve_buttons_have_exact_ten_pixel_gap() {
        let ctx = Context::default();
        setup(&ctx);
        let t = Theme::new(false);
        let mut live = Live::new(&ctx);
        let state = State::default();
        let q = Proposal {
            id: 2,
            change: Change::Action("message.send".into()),
            target: "#eng".into(),
            body: "Shipped the fix.".into(),
            status: Status::Pending,
            ..Default::default()
        };

        let mut send = |_cmd| {};
        let mut out = ctx.run_ui(RawInput::default(), |ui| {
            let mut page = Page {
                ui,
                t: &t,
                x: 20.,
                y: 20.,
                w: 600.,
            };
            let mut desktop = Desktop {
                v: &mut live,
                s: &state,
                send: &mut send,
                reasons: BTreeMap::new(),
            };
            desktop.card(&mut page, &q);
        });
        out.textures_delta.clear();

        let approve_rect = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Rect(r)
                    if r.fill == rgb(0xd14111) && (r.rect.height() - BTN_MD).abs() < 0.1 =>
                {
                    Some(r.rect)
                }
                _ => None,
            })
            .expect("Approve button rect should be drawn");

        let edit_rect = out
            .shapes
            .iter()
            .find_map(|s| match &s.shape {
                Shape::Rect(r) if r.fill == t.pop && (r.rect.height() - BTN_MD).abs() < 0.1 => {
                    Some(r.rect)
                }
                _ => None,
            })
            .expect("Edit button rect should be drawn");

        assert!(
            edit_rect.right() < approve_rect.left(),
            "Edit ({edit_rect:?}) and Approve ({approve_rect:?}) must not overlap"
        );
        assert!(
            (approve_rect.left() - edit_rect.right() - 10.).abs() < 0.1,
            "Expected 10px gap, got {}",
            approve_rect.left() - edit_rect.right()
        );
    }
}
