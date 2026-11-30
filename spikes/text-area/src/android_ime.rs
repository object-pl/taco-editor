//! The soft keyboard on Android, read straight from GameActivity's text input state.
//!
//! winit 0.30 drops GameActivity's text events, so typed text never arrives as a window
//! event. This reads the IME's buffer after each round of events and applies the change
//! since the last read: removed chars become Backspaces, added chars are typed. A word the
//! keyboard is still composing is typed as it grows and corrected the same way when a
//! suggestion replaces it.
//!
//! The buffer is never written back. Writing reaches the IME later than the next reads, and
//! those reads would return the old text again (each letter typed two to four times).

use winit::platform::android::activity::AndroidApp;

use crate::editor::TextArea;

/// Applies the IME's change since `last` (the text it held at the previous read) to `area`;
/// true when something changed.
pub fn poll(app: &AndroidApp, area: &mut TextArea, last: &mut String) -> bool {
    let text = app.text_input_state().text;
    if text == *last {
        return false;
    }
    let old: Vec<char> = last.chars().collect();
    let new: Vec<char> = text.chars().collect();
    let common = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    let removed = old.len() - common;
    let added: String = new[common..].iter().collect();
    log::info!("ime: remove {removed}, add {added:?}");
    area.delete_left(removed);
    area.insert_text(&added);
    *last = text;
    true
}
