//! The notes that agents save in a workstream. The person can change and delete them.
use super::*;
use domain::Message;

/// The note that the person is changing.
pub(super) struct NoteEdit {
    pub id: Id,
    /// None while the person is asked whether to delete it.
    pub text: Option<String>,
    /// Whether the field has had the focus.
    pub begun: bool,
    /// Whether this text was sent. If it is refused, the field stays open.
    pub sent: bool,
}

impl Live {
    /// A note is a note again once its text is saved, or once it is gone.
    pub(super) fn sync_note(&mut self, s: &State) {
        let Some(edit) = &self.note else {
            return;
        };
        let note = s.messages.iter().find(|m| m.id == edit.id);
        let text = edit.text.as_ref().filter(|_| edit.sent);
        if note.is_none_or(|m| text.is_some_and(|text| m.text == text.trim())) {
            self.note = None;
        }
    }
}

impl Desktop<'_> {
    pub(super) fn notes(&mut self, a: &mut Page, id: Id) {
        a.heading("Notes", "");
        let notes: Vec<_> = self.s.notes(id).rev().collect();
        if notes.is_empty() {
            a.note("No notes yet. Agents save here what they want to remember.");
        }
        let active = self.s.stream(id).is_some_and(|w| !w.archived);
        for note in notes {
            a.rule();
            a.y += 20.;
            self.one_note(a, note, active);
            a.y += 20.;
        }
    }

    fn one_note(&mut self, a: &mut Page, m: &Message, active: bool) {
        let (t, p) = (a.t, a.ui.painter().clone());
        let edit = self.v.note.as_mut().filter(|edit| edit.id == m.id);
        let open = edit.is_some();
        if let Some(NoteEdit {
            text: Some(text),
            begun,
            sent,
            ..
        }) = edit
        {
            let lines = typed(&p, text, a.w - 24., t.text).size().y;
            let r = rect(a.x, a.y, a.w, (lines + 24.).max(104.));
            let field = t.input(a.ui, r, &format!("note-{}", m.id), text, "", true);
            if !*begun {
                field.request_focus();
                *begun = true;
            }
            a.y = r.bottom() + 12.;
            let ready = !text.trim().is_empty();
            let save = a.action("Save", None, primary(ready));
            let cancel = t.ghost_button(a.ui, a.x, a.y, BTN_MD, "Cancel", None);
            a.y += BTN_MD;
            if save {
                *sent = true;
                (self.send)(Command::Note(m.id, Some(text.trim().to_owned())));
            } else if cancel || a.ui.input(|i| i.key_pressed(Key::Escape)) {
                self.v.note = None;
            }
            return;
        }
        let side = if active { 76. } else { 0. };
        let top = a.y;
        a.y = markdown(&*a.ui, t, a.x, a.y, a.w - side, &m.text, 16., t.text) + 10.;
        label(&p, a.x, a.y + 8., &timestamp(m.at), 13., "R", t.subtle);
        a.y += 16.;
        if open {
            a.y += 14.;
            let delete = a.action("Delete note", None, ButtonStyle::Danger);
            let cancel = t.ghost_button(a.ui, a.x, a.y, BTN_MD, "Cancel", None);
            a.y += BTN_MD;
            if delete {
                (self.send)(Command::Note(m.id, None));
            }
            if delete || cancel {
                self.v.note = None;
            }
        } else if active {
            for (name, glyph, left) in [
                ("Edit", Icon::Edit, a.end() - 66.),
                ("Delete", Icon::Delete, a.end() - 32.),
            ] {
                let r = rect(left, top - 7., 32., 32.);
                let key = ("note", m.id, name);
                let hit =
                    a.ui.interact(r, a.ui.scope_id().with(key), Sense::click())
                        .on_hover_cursor(CursorIcon::PointingHand)
                        .on_hover_text(name);
                if hit.hovered() || hit.has_focus() {
                    p.rect_filled(r, RADIUS_MD, t.hover);
                }
                if hit.has_focus() {
                    p.rect_stroke(r, RADIUS_MD, (1.5, t.orange), StrokeKind::Inside);
                }
                icon(&p, glyph, r.center(), 16., t.muted);
                if hit.clicked() {
                    self.v.note = Some(NoteEdit {
                        id: m.id,
                        text: (glyph == Icon::Edit).then(|| m.text.clone()),
                        begun: false,
                        sent: false,
                    });
                    a.ui.ctx().request_repaint();
                }
            }
        }
    }
}
