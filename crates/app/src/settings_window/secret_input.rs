//! The native masked input is one line. Its paste handler changes line
//! endings to spaces and drops tabs. Keep the original whitespace separately
//! at UTF-8 byte offsets. Each occupies one ASCII space in the masked editor,
//! so the selection and subsequent edits use exactly the same byte offsets.
//! No sentinel character, second copy of the secret or system clipboard write.

use gpui::{
    App, AppContext as _, Context, Div, Entity, Focusable as _, InteractiveElement as _,
    Subscription, Window,
};
use gpui_component::input::{InputEditsEvent, InputEvent, InputState, Paste};
use std::{cell::RefCell, ops::Deref, rc::Rc};
use zeroize::Zeroizing;

#[derive(Default)]
struct Whitespace(Vec<(usize, char)>);

impl Whitespace {
    fn project(&mut self, value: &str) -> String {
        self.0.clear();
        let mut shown = String::with_capacity(value.len());
        for (offset, ch) in value.char_indices() {
            if matches!(ch, '\r' | '\n' | '\t') {
                self.0.push((offset, ch));
                shown.push(' ');
            } else {
                shown.push(ch);
            }
        }
        shown
    }

    // Keep offsets in sync even for edits beside identical runs of spaces.
    fn edited(&mut self, event: &InputEditsEvent) -> bool {
        let before = self.0.len();
        for (edit, _) in event.edits() {
            self.0.retain_mut(|(at, _)| {
                if *at < edit.start_byte {
                    return true;
                }
                if *at < edit.old_end_byte {
                    return false;
                }
                *at = *at - edit.old_end_byte + edit.new_end_byte;
                true
            });
        }
        before != self.0.len()
    }
}

#[derive(Clone)]
pub(super) struct SecretField {
    input: Entity<InputState>,
    spaces: Rc<RefCell<Whitespace>>,
    _edits: Rc<Subscription>,
}

impl Deref for SecretField {
    type Target = Entity<InputState>;
    fn deref(&self) -> &Self::Target {
        &self.input
    }
}

impl SecretField {
    pub fn new<T: 'static>(
        value: &str,
        placeholder: &'static str,
        masked: bool,
        window: &mut Window,
        cx: &mut Context<T>,
    ) -> Self {
        let spaces = Rc::new(RefCell::new(Whitespace::default()));
        let shown = if masked {
            spaces.borrow_mut().project(value)
        } else {
            value.to_owned()
        };
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder(placeholder)
                .masked(masked)
                .default_value(shown)
        });
        let track = spaces.clone();
        let edits = cx.subscribe_in(
            &input,
            window,
            move |_, input, event: &InputEditsEvent, window, cx| {
                if track.borrow_mut().edited(event) {
                    // Undo would restore ordinary spaces in place of deleted breaks.
                    // Start a new history at this destructive edit.
                    input.update(cx, |i, cx| {
                        let cursor = i.selected_range();
                        i.set_value(i.value(), window, cx);
                        i.set_selected_range(cursor, cx);
                    });
                }
            },
        );
        Self {
            input,
            spaces,
            _edits: Rc::new(edits),
        }
    }

    pub fn exact(&self, cx: &App) -> String {
        let shown = self.input.read(cx).value();
        let spaces = self.spaces.borrow();
        if spaces.0.is_empty() {
            return shown.to_string();
        }
        let mut special = spaces.0.iter().copied().peekable();
        shown
            .char_indices()
            .map(|(at, ch)| {
                special
                    .next_if(|&(offset, _)| offset == at)
                    .map_or(ch, |(_, original)| original)
            })
            .collect()
    }

    pub fn clear(&self, window: &mut Window, cx: &mut App) {
        self.spaces.borrow_mut().0.clear();
        // set_value also clears the control's undo and redo history.
        self.input.update(cx, |i, cx| i.set_value("", window, cx));
    }

    pub fn field(&self, body: Div) -> Div {
        let this = self.clone();
        body.capture_action(move |_: &Paste, window, cx| {
            let i = this.input.read(cx);
            if !i.is_editable()
                || !i.focus_handle(cx).is_focused(window)
                || !i.context_menu_capabilities().is_masked()
            {
                return;
            }
            let range = i.selected_range();
            cx.stop_propagation();
            let Some(pasted) = cx
                .read_from_clipboard()
                .and_then(|c| c.text())
                .filter(|text| !text.is_empty())
                .map(Zeroizing::new)
            else {
                return;
            };
            if !pasted.contains(['\r', '\n', '\t']) {
                this.input.update(cx, |i, cx| {
                    i.replace(pasted.as_str().to_owned(), window, cx)
                });
                return;
            }
            let caret = range.start + pasted.len();
            let mut value = Zeroizing::new(this.exact(cx));
            value.replace_range(range, pasted.as_str());
            let shown = this.spaces.borrow_mut().project(&value);
            this.input.update(cx, |i, cx| {
                i.set_value(shown, window, cx);
                i.set_selected_range(caret..caret, cx);
                cx.emit(InputEvent::Change);
            });
        })
    }
}

#[cfg(test)]
pub(super) mod paste_tests {
    use gpui::{ClipboardItem, Entity, VisualTestContext};
    use gpui_component::input::{Copy, Cut, InputState, Paste, Redo, SelectAll, Undo};
    pub(in crate::settings_window) fn sample() -> String {
        format!(
            "  Δ{}\r\nsecond\n\nthird\r\n\t \r  \t \n",
            std::process::id()
        )
    }

    pub(in crate::settings_window) fn paste(
        input: &Entity<InputState>,
        value: &str,
        cx: &mut VisualTestContext,
    ) {
        cx.update(|w, cx| {
            input.update(cx, |i, cx| i.focus(w, cx));
            cx.write_to_clipboard(ClipboardItem::new_string(value.to_owned()));
        });
        cx.run_until_parked();
        cx.dispatch_action(Paste);
        cx.run_until_parked();
        cx.update(|_, cx| cx.write_to_clipboard(ClipboardItem::new_string("untouched".into())));
    }

    pub(in crate::settings_window) fn cannot_copy(cx: &mut VisualTestContext) {
        cx.dispatch_action(SelectAll);
        cx.dispatch_action(Copy);
        cx.run_until_parked();
        assert!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref() == Some("untouched"));
        cx.dispatch_action(Cut);
        cx.run_until_parked();
        assert!(cx.read_from_clipboard().and_then(|c| c.text()).as_deref() == Some("untouched"));
    }

    pub(in crate::settings_window) fn no_history(
        input: &Entity<InputState>,
        cx: &mut VisualTestContext,
    ) {
        cx.update(|w, cx| input.update(cx, |i, cx| i.focus(w, cx)));
        cx.run_until_parked();
        cx.dispatch_action(Undo);
        cx.run_until_parked();
        assert!(input.read_with(cx, |i, _| i.value().is_empty()));
        cx.dispatch_action(Redo);
        cx.run_until_parked();
        assert!(input.read_with(cx, |i, _| i.value().is_empty()));
    }
}
