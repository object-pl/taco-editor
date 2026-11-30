//! The soft keyboard on Android through GameActivity's text input state.
//!
//! For the Rustaco text area the window model of `rustaco-input` keeps the keyboard's copy of
//! the text in step with the document: what the keyboard changes is applied with
//! `ime_apply`, and after the caret moves (a touch) or the text changes any other way, a new
//! window is written to the keyboard. That is what makes Backspace work after a touch moved the
//! caret. A write reaches the keyboard later than the next read, so while a write is pending
//! a read that still shows the old state is ignored.
//!
//! Single-line fields have no window model: the change since the last read is reported as
//! backspaces and inserted text.

use taco_ui::{Cx, ImeState, ImeWindow, TextInput, Ui};
use winit::platform::android::activity::AndroidApp;
use winit::platform::android::activity::input::{TextInputState, TextSpan};

use crate::Gallery;

/// Reads without a change after which a pending write is given up.
const PENDING_POLLS: u32 = 40;

#[derive(Default)]
pub struct ImeSync {
    /// The window the keyboard was last given for the focused editor.
    window: Option<ImeWindow>,
    /// A write the keyboard has not shown yet: the state we replaced and polls left.
    pending: Option<(ImeState, u32)>,
    /// The keyboard's text at the last read, for single-line fields.
    last_text: String,
}

fn byte_of(text: &str, chars: usize) -> usize {
    text.char_indices().nth(chars).map_or(text.len(), |(i, _)| i)
}

fn char_of(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())].chars().count()
}

fn from_android(s: &TextInputState) -> ImeState {
    let (a, b) = (s.selection.start.min(s.selection.end), s.selection.start.max(s.selection.end));
    ImeState {
        text: s.text.clone(),
        selection: char_of(&s.text, a)..char_of(&s.text, b),
        composing: s.compose_region.map(|c| {
            let (x, y) = (c.start.min(c.end), c.start.max(c.end));
            char_of(&s.text, x)..char_of(&s.text, y)
        }),
    }
}

fn to_android(s: &ImeState) -> TextInputState {
    let span = |r: &std::ops::Range<usize>| TextSpan { start: byte_of(&s.text, r.start), end: byte_of(&s.text, r.end) };
    TextInputState {
        text: s.text.clone(),
        selection: span(&s.selection),
        compose_region: s.composing.as_ref().map(span),
    }
}

impl ImeSync {
    pub fn sync(&mut self, app: &AndroidApp, ui: &mut Ui, gallery: &Gallery) {
        if let Some(editor) = gallery.focused_editor(&mut ui.cx) {
            self.sync_editor(app, &mut ui.cx, &editor);
        } else {
            self.window = None;
            self.pending = None;
            self.sync_field(app, ui);
        }
    }

    fn sync_editor(&mut self, app: &AndroidApp, cx: &mut Cx, editor: &taco_ui::Entity<taco_ui::RustacoEditor>) {
        let read = from_android(&app.text_input_state());
        if let Some(window) = &self.window {
            let stale = match &mut self.pending {
                Some((old, polls)) => {
                    *polls -= 1;
                    let wait = read == *old && *polls > 0;
                    if read == *window.state() || !wait {
                        self.pending = None;
                    }
                    wait
                }
                None => false,
            };
            if !stale && read != *window.state() {
                let window = window.clone();
                cx.update(editor, |e, _| {
                    e.ime_apply(&window, &read);
                });
                log::info!("ime: keyboard changed the text");
            }
        }
        let current = cx.read(editor, |e| e.ime_window());
        if self.window.as_ref().is_none_or(|w| w.differs(&current)) {
            app.set_text_input_state(to_android(current.state()));
            self.pending = Some((read, PENDING_POLLS));
            self.window = Some(current);
        }
    }

    fn sync_field(&mut self, app: &AndroidApp, ui: &mut Ui) {
        if !ui.wants_text_input() {
            self.last_text.clear();
            return;
        }
        let text = app.text_input_state().text;
        if text == self.last_text {
            return;
        }
        let old: Vec<char> = self.last_text.chars().collect();
        let new: Vec<char> = text.chars().collect();
        let common = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let removed = old.len() - common;
        let added: String = new[common..].iter().collect();
        if removed > 0 {
            ui.text_input(&TextInput::DeleteLeft(removed));
        }
        if !added.is_empty() {
            ui.text_input(&TextInput::Insert(added));
        }
        self.last_text = text;
    }
}
