//! The terminal panel's body: the grid of `taco-term` drawn as runs of text on a cell grid, and
//! the keyboard handling that turns keys into the bytes a program expects.

use std::cell::RefCell;
use std::rc::Rc;

use taco_render::{Color, Rect, Scene, TextStyle};
use taco_term::{Attrs, Cell, Colour};
use taco_ui::{Access, Cx, Element, Role, TextInput, Theme, canvas, div};

use crate::app::ids;
use crate::terminal::{TerminalSession, key_bytes};

/// The 16 ANSI colours, tuned for the dark theme's paper.
const ANSI: [u32; 16] = [
    0x1e1e1e, 0xe06c75, 0x98c379, 0xe5c07b, 0x61afef, 0xc678dd, 0x56b6c2, 0xd0d4d4, 0x5c6370, 0xff8a7a, 0xb5e890,
    0xf0d28a, 0x7cc4ff, 0xd999ee, 0x7adbe6, 0xf1f9f7,
];

fn indexed(i: u8) -> Color {
    match i {
        0..=15 => Color::hex(ANSI[i as usize]),
        16..=231 => {
            let n = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + v * 40 };
            Color::rgba(level(n / 36), level((n / 6) % 6), level(n % 6), 255)
        }
        _ => {
            let g = 8 + (i - 232) * 10;
            Color::rgba(g, g, g, 255)
        }
    }
}

fn colour(c: Colour, default: Color) -> Color {
    match c {
        Colour::Default => default,
        Colour::Indexed(i) => indexed(i),
        Colour::Rgb(r, g, b) => Color::rgba(r, g, b, 255),
    }
}

/// Foreground and background of a cell after reverse video; `None` for the default background.
pub(crate) fn colours(a: &Attrs, theme: &Theme) -> (Color, Option<Color>) {
    let fg = colour(a.fg, theme.text);
    let bg = (a.bg != Colour::Default).then(|| colour(a.bg, theme.paper));
    if a.reverse { (bg.unwrap_or(theme.paper), Some(fg)) } else { (fg, bg) }
}

/// Cells with the same attributes next to each other, as (first column, columns, text).
pub(crate) fn runs(row: &[Cell]) -> Vec<(usize, usize, String, Attrs)> {
    let mut out: Vec<(usize, usize, String, Attrs)> = Vec::new();
    for (i, cell) in row.iter().enumerate() {
        match out.last_mut() {
            Some((_, n, text, attrs)) if *attrs == cell.attrs => {
                *n += 1;
                if !cell.spacer {
                    text.push(cell.ch);
                }
            }
            _ => out.push((i, 1, if cell.spacer { String::new() } else { cell.ch.to_string() }, cell.attrs)),
        }
    }
    out
}

fn paint(scene: &mut Scene, cx: &mut Cx, rect: Rect, session: &Rc<RefCell<TerminalSession>>, cell: (f32, f32)) {
    let theme = cx.theme.clone();
    let (cw, lh) = cell;
    let cols = ((rect.w / cw).floor() as usize).max(2);
    let rows = ((rect.h / lh).floor() as usize).max(2);
    if (cols, rows) != (session.borrow().term.cols(), session.borrow().term.rows()) {
        session.borrow_mut().resize(cols as u16, rows as u16);
        cx.notify();
    }
    let focused = cx.is_focused(ids::terminal());
    let s = session.borrow();
    let term = &s.term;
    let style = TextStyle::mono(12.5).line_height(lh);
    for r in 0..term.rows().min(rows) {
        let y = rect.y + r as f32 * lh;
        for (start, n, text, attrs) in runs(term.row(r)) {
            let x = rect.x + start as f32 * cw;
            let (fg, bg) = colours(&attrs, &theme);
            if let Some(bg) = bg {
                scene.quad(Rect::new(x, y, n as f32 * cw, lh), bg);
            }
            if !text.trim().is_empty() {
                let mut st = style.clone();
                if attrs.bold {
                    st.weight = 700;
                }
                // Non-ASCII text is placed one char per cell so wide characters and fallback fonts
                // stay on the grid.
                if text.is_ascii() {
                    let shaped = cx.text.shape(&text, &st, None);
                    scene.text(&shaped, (x, y), fg);
                } else {
                    let mut at = x;
                    let mut buf = [0u8; 4];
                    for ch in text.chars() {
                        if !ch.is_whitespace() {
                            let shaped = cx.text.shape(ch.encode_utf8(&mut buf), &st, None);
                            scene.text(&shaped, (at, y), fg);
                        }
                        at += unicode_width::UnicodeWidthChar::width(ch).unwrap_or(1).max(1) as f32 * cw;
                    }
                }
            }
            if attrs.underline {
                scene.quad(Rect::new(x, y + lh - 2.0, n as f32 * cw, 1.0), fg);
            }
        }
    }
    let (cr, cc, visible) = term.cursor();
    if visible && cr < rows && cc < cols {
        let at = Rect::new(rect.x + cc as f32 * cw, rect.y + cr as f32 * lh, cw, lh);
        if focused {
            scene.quad(at, theme.text.faded(0.7));
        } else {
            scene.border(at, theme.text_muted, 1.0);
        }
    }
}

/// The terminal element: focusable, takes keys and typed text, and describes its text to
/// assistive technology.
pub fn terminal_view(cx: &mut Cx, session: &Rc<RefCell<TerminalSession>>, cell: (f32, f32)) -> Element {
    let t = cx.theme.clone();
    let (text, title) = {
        let s = session.borrow();
        let where_ = s.machine.as_ref().map(|m| format!("on {m}: ")).unwrap_or_default();
        let exited = s.exit.map(|c| format!("\n[process exited with code {c}]")).unwrap_or_default();
        (format!("{}{exited}", s.term.text()), format!("{where_}{}", s.term.title()))
    };
    let painter = Rc::clone(session);
    let surface = canvas(move |rect, scene, cx| paint(scene, cx, rect, &painter, cell)).w_full().h_full();
    let for_keys = Rc::clone(session);
    let for_text = Rc::clone(session);
    // The label stays "Terminal" so that it can be found; the title the shell sets (cmd.exe
    // sets one through ConPTY at once) goes into the description.
    div()
        .id(ids::terminal())
        .focusable()
        .key_context("Terminal")
        .focus_ring(taco_render::Color::TRANSPARENT)
        .clip()
        .bg(t.paper)
        .p(4.0)
        .child(surface)
        .on_key(move |cx, key| {
            // Ctrl+V is a control byte for the program, so a terminal pastes with Ctrl+Shift+V
            // or Shift+Insert.
            let paste = (key.key == "v" && key.mods.ctrl && key.mods.shift) || (key.key == "insert" && key.mods.shift);
            if paste {
                for_keys.borrow_mut().write(cx.clipboard().as_bytes());
                return true;
            }
            match key_bytes(key) {
                Some(bytes) => {
                    for_keys.borrow_mut().write(&bytes);
                    true
                }
                None => false,
            }
        })
        .on_text(move |_, input| match input {
            TextInput::Insert(s) => for_text.borrow_mut().write(s.as_bytes()),
            TextInput::DeleteLeft(n) => for_text.borrow_mut().write(&vec![0x7f; *n]),
            TextInput::Preedit(_) => {}
        })
        .access(Access::new(Role::Terminal).label("Terminal").description(title).value(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use taco_term::Terminal;

    #[test]
    fn runs_group_equal_attributes_and_keep_columns() {
        let mut t = Terminal::new(10, 2);
        t.feed(b"ab\x1b[31mcd\x1b[0mef");
        let r = runs(t.row(0));
        assert_eq!(r[0].0, 0);
        assert_eq!(r[0].2, "ab");
        assert_eq!(r[1].0, 2);
        assert_eq!(r[1].2, "cd");
        assert_eq!(r[1].3.fg, Colour::Indexed(1));
        assert_eq!(r[2].2.trim(), "ef");
    }

    #[test]
    fn colour_cube_and_grey_ramp() {
        assert_eq!(indexed(16), Color::rgba(0, 0, 0, 255));
        assert_eq!(indexed(231), Color::rgba(255, 255, 255, 255));
        assert_eq!(indexed(232), Color::rgba(8, 8, 8, 255));
        assert_eq!(indexed(1), Color::hex(0xe06c75));
    }
}
