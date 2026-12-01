//! winit events into the normalized events of `taco-platform`.

use taco_platform::Event;
use taco_ui::{Button, Keystroke, Modifiers, TextInput, Touch, TouchPhase};
use winit::event::{ElementState, Ime, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::keyboard::{Key, ModifiersState, NamedKey};
#[cfg(not(target_os = "android"))]
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

/// What the host remembers between events to convert them.
#[derive(Default)]
pub struct Converter {
    mods: ModifiersState,
    cursor: (f32, f32),
}

/// The keymap's name of a key, `None` for keys it does not know (modifiers alone).
pub fn key_name(key: &Key) -> Option<String> {
    Some(match key {
        Key::Character(s) => s.to_lowercase(),
        Key::Named(n) => match n {
            NamedKey::ArrowUp => "arrowup",
            NamedKey::ArrowDown => "arrowdown",
            NamedKey::ArrowLeft => "arrowleft",
            NamedKey::ArrowRight => "arrowright",
            NamedKey::Enter => "enter",
            NamedKey::Tab => "tab",
            NamedKey::Space => " ",
            NamedKey::Backspace => "backspace",
            NamedKey::Delete => "delete",
            NamedKey::Escape => "escape",
            NamedKey::Home => "home",
            NamedKey::End => "end",
            NamedKey::PageUp => "pageup",
            NamedKey::PageDown => "pagedown",
            NamedKey::Insert => "insert",
            NamedKey::F1 => "f1",
            NamedKey::F2 => "f2",
            NamedKey::F3 => "f3",
            NamedKey::F4 => "f4",
            NamedKey::F5 => "f5",
            NamedKey::F6 => "f6",
            NamedKey::F7 => "f7",
            NamedKey::F8 => "f8",
            NamedKey::F9 => "f9",
            NamedKey::F10 => "f10",
            NamedKey::F11 => "f11",
            NamedKey::F12 => "f12",
            _ => return None,
        }
        .to_owned(),
        _ => return None,
    })
}

impl Converter {
    /// Follows the modifier keys from the key events themselves. winit 0.30 on Android sends no
    /// `ModifiersChanged`, so without this Ctrl+C on a hardware keyboard arrives as a plain `c`.
    #[cfg(any(target_os = "android", test))]
    fn track_modifier(&mut self, key: &Key, state: ElementState) {
        let flag = match key {
            Key::Named(NamedKey::Control) => ModifiersState::CONTROL,
            Key::Named(NamedKey::Shift) => ModifiersState::SHIFT,
            Key::Named(NamedKey::Alt) => ModifiersState::ALT,
            Key::Named(NamedKey::Super | NamedKey::Meta) => ModifiersState::SUPER,
            _ => return,
        };
        self.mods.set(flag, state == ElementState::Pressed);
    }

    #[cfg(target_os = "android")]
    fn is_modifier(&self, key: &Key) -> bool {
        matches!(
            key,
            Key::Named(NamedKey::Control | NamedKey::Shift | NamedKey::Alt | NamedKey::Super | NamedKey::Meta)
        )
    }

    pub fn modifiers(&self) -> Modifiers {
        Modifiers {
            ctrl: self.mods.control_key(),
            shift: self.mods.shift_key(),
            alt: self.mods.alt_key(),
            meta: self.mods.super_key(),
        }
    }

    fn key(&self, event: &KeyEvent) -> Event {
        #[cfg(not(target_os = "android"))]
        let key = event.key_without_modifiers();
        #[cfg(target_os = "android")]
        let key = event.logical_key.clone();
        let mods = self.modifiers();
        match key_name(&key) {
            Some(name) => {
                let typed = if mods.ctrl || mods.meta { None } else { event.text.as_deref() };
                Event::Key { keystroke: Keystroke::new(&name, mods), text: typed.map(str::to_owned) }
            }
            // A soft keyboard sends text with no key the keymap knows.
            None => Event::Text(TextInput::Insert(event.text.as_deref().unwrap_or_default().to_owned())),
        }
    }

    /// The normalized event for a window event, `None` for those the UI does not use. `scale` is
    /// the window's scale factor.
    pub fn convert(&mut self, event: &WindowEvent, scale: f64) -> Option<Event> {
        Some(match event {
            WindowEvent::CloseRequested => Event::CloseRequested,
            WindowEvent::Resized(size) => {
                Event::Resized { width: size.width, height: size.height, scale: scale as f32 }
            }
            WindowEvent::Focused(on) => Event::FocusChanged(*on),
            WindowEvent::ModifiersChanged(m) => {
                self.mods = m.state();
                return None;
            }
            #[cfg(target_os = "android")]
            WindowEvent::KeyboardInput { event, .. } if self.is_modifier(&event.logical_key) => {
                self.track_modifier(&event.logical_key, event.state);
                return None;
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => match self.key(event) {
                Event::Text(TextInput::Insert(t)) if t.is_empty() => return None,
                e => e,
            },
            WindowEvent::Ime(Ime::Preedit(text, _)) => Event::Text(TextInput::Preedit(text.clone())),
            WindowEvent::Ime(Ime::Commit(text)) => Event::Text(TextInput::Insert(text.clone())),
            WindowEvent::CursorMoved { position, .. } => {
                let p = position.to_logical::<f32>(scale);
                self.cursor = (p.x, p.y);
                Event::PointerMove { x: p.x, y: p.y, mods: self.modifiers() }
            }
            WindowEvent::CursorLeft { .. } => Event::PointerLeft,
            WindowEvent::MouseInput { state, button, .. } => {
                let button = match button {
                    MouseButton::Left => Button::Primary,
                    MouseButton::Right => Button::Secondary,
                    MouseButton::Middle => Button::Middle,
                    _ => return None,
                };
                let (x, y) = self.cursor;
                let mods = self.modifiers();
                match state {
                    ElementState::Pressed => Event::PointerDown { x, y, button, mods },
                    ElementState::Released => Event::PointerUp { x, y, button, mods },
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (dx, dy) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => (-x * 48.0, -y * 48.0),
                    MouseScrollDelta::PixelDelta(p) => (-(p.x / scale) as f32, -(p.y / scale) as f32),
                };
                let (x, y) = self.cursor;
                Event::Scroll { x, y, dx, dy }
            }
            WindowEvent::Touch(t) => {
                let p = t.location.to_logical::<f32>(scale);
                let phase = match t.phase {
                    winit::event::TouchPhase::Started => TouchPhase::Start,
                    winit::event::TouchPhase::Moved => TouchPhase::Move,
                    winit::event::TouchPhase::Ended => TouchPhase::End,
                    winit::event::TouchPhase::Cancelled => TouchPhase::Cancel,
                };
                Event::Touch(Touch { id: t.id, phase, x: p.x, y: p.y })
            }
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modifier_keys_set_and_clear_the_state_without_modifiers_changed() {
        let mut c = Converter::default();
        c.track_modifier(&Key::Named(NamedKey::Control), ElementState::Pressed);
        assert!(c.modifiers().ctrl && !c.modifiers().shift);
        c.track_modifier(&Key::Named(NamedKey::Shift), ElementState::Pressed);
        assert!(c.modifiers().ctrl && c.modifiers().shift);
        c.track_modifier(&Key::Named(NamedKey::Control), ElementState::Released);
        assert!(!c.modifiers().ctrl && c.modifiers().shift);
        c.track_modifier(&Key::Character("a".into()), ElementState::Pressed);
        assert!(c.modifiers().shift);
    }
}
