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

use taco_platform::{ImeClient, ImeTarget};
use taco_platform_winit::winit::platform::android::activity::AndroidApp;
use taco_platform_winit::winit::platform::android::activity::input::{TextInputState, TextSpan};
use taco_ui::{ImeState, ImeWindow, TextInput};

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
    /// What the keyboard served at the last sync.
    target: Option<ImeTarget>,
    /// The text an editor left in the keyboard when a field took over, until the keyboard shows
    /// the empty state written over it: reads that still show it are not the user's typing.
    left_over: Option<(String, u32)>,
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
    pub fn sync(&mut self, app: &AndroidApp, client: &mut dyn ImeClient) {
        let target = client.ime_target();
        let before = self.target.replace(target);
        match target {
            ImeTarget::Editor => self.sync_editor(app, client),
            ImeTarget::Field => {
                self.window = None;
                self.pending = None;
                if before != Some(ImeTarget::Field) {
                    // A field starts empty. The keyboard still holds the text of the editor that
                    // had the focus (or of the field before), and reading that as typing would
                    // paste the whole document into the field.
                    let old = app.text_input_state().text;
                    if !old.is_empty() {
                        app.set_text_input_state(to_android(&ImeState::default()));
                        self.left_over = Some((old, PENDING_POLLS));
                    }
                    self.last_text.clear();
                    return;
                }
                self.sync_field(app, client);
            }
            ImeTarget::None => {
                self.window = None;
                self.pending = None;
                self.left_over = None;
                self.last_text.clear();
            }
        }
    }

    fn sync_editor(&mut self, app: &AndroidApp, client: &mut dyn ImeClient) {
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
                client.ime_apply(&window.clone(), &read);
                log::info!("ime: keyboard changed the text");
            }
        }
        let Some(current) = client.ime_window() else { return };
        if self.window.as_ref().is_none_or(|w| w.differs(&current)) {
            app.set_text_input_state(to_android(current.state()));
            self.pending = Some((read, PENDING_POLLS));
            self.window = Some(current);
        }
    }

    fn sync_field(&mut self, app: &AndroidApp, client: &mut dyn ImeClient) {
        let text = app.text_input_state().text;
        if let Some((old, polls)) = &mut self.left_over {
            *polls -= 1;
            if text == *old && *polls > 0 {
                return;
            }
            self.left_over = None;
        }
        if text == self.last_text {
            return;
        }
        let old: Vec<char> = self.last_text.chars().collect();
        let new: Vec<char> = text.chars().collect();
        let common = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
        let removed = old.len() - common;
        let added: String = new[common..].iter().collect();
        if removed > 0 {
            client.text_input(TextInput::DeleteLeft(removed));
        }
        if !added.is_empty() {
            client.text_input(TextInput::Insert(added));
        }
        self.last_text = text;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offsets_convert_between_bytes_and_characters() {
        let text = "zażółć";
        assert_eq!(byte_of(text, 3), 4);
        assert_eq!(char_of(text, 4), 3);
        assert_eq!(char_of(text, 100), 6);
    }

    #[test]
    fn a_keyboard_state_round_trips() {
        let state = ImeState { text: "żółw".into(), selection: 1..3, composing: Some(0..2) };
        assert_eq!(from_android(&to_android(&state)), state);
    }
}
