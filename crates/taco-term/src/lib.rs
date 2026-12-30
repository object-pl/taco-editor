//! A terminal as data: bytes from a PTY go in through [`Terminal::feed`], a grid of [`Cell`]s
//! with a cursor and a scrollback comes out. There is no drawing here; a view reads
//! [`Terminal::row`] and the accessibility tree reads [`Terminal::text_lines`].
//!
//! Supported: printable text with wide characters, the C0 controls a shell uses, cursor
//! movement and positioning, erasing, inserting and deleting lines and characters, scroll
//! regions, SGR colours (16, 256, true colour), bold, underline and reverse, cursor save and
//! restore, the alternate screen (as a second grid), cursor position reports and the window
//! title. Not supported: mouse reporting, charsets, sixel; unknown sequences are ignored.

use std::collections::VecDeque;

use unicode_width::UnicodeWidthChar;
use vte::{Params, Parser, Perform};

/// A colour as the program asked for it; the view maps it to the theme.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Colour {
    #[default]
    Default,
    /// 0..=15 the ANSI colours, 16..=255 the xterm cube and grey ramp.
    Indexed(u8),
    Rgb(u8, u8, u8),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Attrs {
    pub fg: Colour,
    pub bg: Colour,
    pub bold: bool,
    pub underline: bool,
    pub reverse: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    pub attrs: Attrs,
    /// The right half of a wide character: nothing is drawn here.
    pub spacer: bool,
}

impl Default for Cell {
    fn default() -> Cell {
        Cell { ch: ' ', attrs: Attrs::default(), spacer: false }
    }
}

/// How many lines scroll back before the oldest is dropped.
pub const SCROLLBACK: usize = 2000;

#[derive(Clone)]
struct Screen {
    cells: Vec<Cell>,
    cols: usize,
    rows: usize,
}

impl Screen {
    fn new(cols: usize, rows: usize) -> Screen {
        Screen { cells: vec![Cell::default(); cols * rows], cols, rows }
    }

    fn row(&self, r: usize) -> &[Cell] {
        &self.cells[r * self.cols..(r + 1) * self.cols]
    }

    fn row_mut(&mut self, r: usize) -> &mut [Cell] {
        &mut self.cells[r * self.cols..(r + 1) * self.cols]
    }
}

struct State {
    screen: Screen,
    /// The primary screen while the alternate one is shown.
    saved_screen: Option<Screen>,
    scrollback: VecDeque<Vec<Cell>>,
    cursor: (usize, usize),
    /// Set after a character written in the last column: the next one wraps first.
    pending_wrap: bool,
    saved_cursor: (usize, usize),
    attrs: Attrs,
    /// Scroll region, first and last row.
    region: (usize, usize),
    cursor_visible: bool,
    title: String,
    /// Bytes the terminal answers with (device status reports).
    replies: Vec<u8>,
}

impl State {
    fn new(cols: usize, rows: usize) -> State {
        State {
            screen: Screen::new(cols, rows),
            saved_screen: None,
            scrollback: VecDeque::new(),
            cursor: (0, 0),
            pending_wrap: false,
            saved_cursor: (0, 0),
            attrs: Attrs::default(),
            region: (0, rows - 1),
            cursor_visible: true,
            title: String::new(),
            replies: Vec::new(),
        }
    }

    fn blank(&self) -> Cell {
        Cell { ch: ' ', attrs: Attrs { bg: self.attrs.bg, ..Attrs::default() }, spacer: false }
    }

    fn scroll_up(&mut self, n: usize) {
        let (top, bottom) = self.region;
        let blank = self.blank();
        for _ in 0..n.min(bottom - top + 1) {
            if top == 0 && self.saved_screen.is_none() {
                self.scrollback.push_back(self.screen.row(0).to_vec());
                if self.scrollback.len() > SCROLLBACK {
                    self.scrollback.pop_front();
                }
            }
            let cols = self.screen.cols;
            self.screen.cells.copy_within((top + 1) * cols..(bottom + 1) * cols, top * cols);
            self.screen.row_mut(bottom).fill(blank);
        }
    }

    fn scroll_down(&mut self, n: usize) {
        let (top, bottom) = self.region;
        let blank = self.blank();
        let cols = self.screen.cols;
        for _ in 0..n.min(bottom - top + 1) {
            self.screen.cells.copy_within(top * cols..bottom * cols, (top + 1) * cols);
            self.screen.row_mut(top).fill(blank);
        }
    }

    fn line_feed(&mut self) {
        if self.cursor.0 == self.region.1 {
            self.scroll_up(1);
        } else if self.cursor.0 + 1 < self.screen.rows {
            self.cursor.0 += 1;
        }
    }

    fn put(&mut self, c: char) {
        let width = c.width().unwrap_or(0);
        if width == 0 {
            return;
        }
        let cols = self.screen.cols;
        if self.pending_wrap || self.cursor.1 + width > cols {
            self.cursor.1 = 0;
            self.line_feed();
            self.pending_wrap = false;
        }
        let (r, col) = self.cursor;
        let attrs = self.attrs;
        self.screen.row_mut(r)[col] = Cell { ch: c, attrs, spacer: false };
        if width == 2 && col + 1 < cols {
            self.screen.row_mut(r)[col + 1] = Cell { ch: ' ', attrs, spacer: true };
        }
        if col + width >= cols {
            self.cursor.1 = cols - 1;
            self.pending_wrap = true;
        } else {
            self.cursor.1 = col + width;
        }
    }

    fn move_to(&mut self, row: usize, col: usize) {
        self.cursor = (row.min(self.screen.rows - 1), col.min(self.screen.cols - 1));
        self.pending_wrap = false;
    }

    fn erase_line(&mut self, mode: u16) {
        let (r, c) = self.cursor;
        let blank = self.blank();
        let row = self.screen.row_mut(r);
        match mode {
            0 => row[c..].fill(blank),
            1 => row[..=c].fill(blank),
            _ => row.fill(blank),
        }
    }

    fn erase_display(&mut self, mode: u16) {
        let (r, _) = self.cursor;
        let blank = self.blank();
        match mode {
            0 => {
                self.erase_line(0);
                for i in r + 1..self.screen.rows {
                    self.screen.row_mut(i).fill(blank);
                }
            }
            1 => {
                for i in 0..r {
                    self.screen.row_mut(i).fill(blank);
                }
                self.erase_line(1);
            }
            _ => self.screen.cells.fill(blank),
        }
    }

    fn sgr(&mut self, params: &Params) {
        let flat: Vec<u16> = params.iter().flat_map(|p| p.iter().copied()).collect();
        if flat.is_empty() {
            self.attrs = Attrs::default();
            return;
        }
        let mut i = 0;
        while i < flat.len() {
            let p = flat[i];
            match p {
                0 => self.attrs = Attrs::default(),
                1 => self.attrs.bold = true,
                4 => self.attrs.underline = true,
                7 => self.attrs.reverse = true,
                22 => self.attrs.bold = false,
                24 => self.attrs.underline = false,
                27 => self.attrs.reverse = false,
                30..=37 => self.attrs.fg = Colour::Indexed((p - 30) as u8),
                39 => self.attrs.fg = Colour::Default,
                40..=47 => self.attrs.bg = Colour::Indexed((p - 40) as u8),
                49 => self.attrs.bg = Colour::Default,
                90..=97 => self.attrs.fg = Colour::Indexed((p - 90 + 8) as u8),
                100..=107 => self.attrs.bg = Colour::Indexed((p - 100 + 8) as u8),
                38 | 48 => {
                    let colour = match flat.get(i + 1) {
                        Some(5) if i + 2 < flat.len() => {
                            i += 2;
                            Some(Colour::Indexed(flat[i] as u8))
                        }
                        Some(2) if i + 4 < flat.len() => {
                            i += 4;
                            Some(Colour::Rgb(flat[i - 2] as u8, flat[i - 1] as u8, flat[i] as u8))
                        }
                        _ => None,
                    };
                    if let Some(c) = colour {
                        if p == 38 {
                            self.attrs.fg = c;
                        } else {
                            self.attrs.bg = c;
                        }
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }

    fn switch_screen(&mut self, alternate: bool) {
        if alternate && self.saved_screen.is_none() {
            let (cols, rows) = (self.screen.cols, self.screen.rows);
            self.saved_screen = Some(std::mem::replace(&mut self.screen, Screen::new(cols, rows)));
            self.saved_cursor = self.cursor;
            self.cursor = (0, 0);
        } else if !alternate && let Some(primary) = self.saved_screen.take() {
            self.screen = primary;
            self.cursor = self.saved_cursor;
        }
    }
}

/// The first parameter, `default` when it is absent or zero.
fn first(params: &Params, default: u16) -> u16 {
    params.iter().next().and_then(|p| p.first().copied()).filter(|&v| v != 0).unwrap_or(default)
}

/// The `i`-th parameter, `default` when it is absent or zero.
fn nth(params: &Params, i: usize, default: u16) -> u16 {
    params.iter().nth(i).and_then(|p| p.first().copied()).filter(|&v| v != 0).unwrap_or(default)
}

impl Perform for State {
    fn print(&mut self, c: char) {
        self.put(c);
    }

    fn execute(&mut self, byte: u8) {
        match byte {
            b'\n' | 0x0b | 0x0c => self.line_feed(),
            b'\r' => {
                self.cursor.1 = 0;
                self.pending_wrap = false;
            }
            0x08 => {
                self.cursor.1 = self.cursor.1.saturating_sub(1);
                self.pending_wrap = false;
            }
            b'\t' => {
                let next = ((self.cursor.1 / 8) + 1) * 8;
                self.cursor.1 = next.min(self.screen.cols - 1);
                self.pending_wrap = false;
            }
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, intermediates: &[u8], _ignore: bool, action: char) {
        let n = first(params, 1) as usize;
        let (row, col) = self.cursor;
        if intermediates == *b"?" {
            if action == 'h' || action == 'l' {
                let on = action == 'h';
                for p in params.iter().flat_map(|p| p.iter().copied()) {
                    match p {
                        25 => self.cursor_visible = on,
                        47 | 1047 | 1049 => self.switch_screen(on),
                        _ => {}
                    }
                }
            }
            return;
        }
        match action {
            'A' => self.move_to(row.saturating_sub(n), col),
            'B' | 'e' => self.move_to(row + n, col),
            'C' | 'a' => self.move_to(row, col + n),
            'D' => self.move_to(row, col.saturating_sub(n)),
            'E' => self.move_to(row + n, 0),
            'F' => self.move_to(row.saturating_sub(n), 0),
            'G' | '`' => self.move_to(row, n - 1),
            'd' => self.move_to(n - 1, col),
            'H' | 'f' => {
                let (r, c) = (nth(params, 0, 1) as usize, nth(params, 1, 1) as usize);
                self.move_to(r - 1, c - 1);
            }
            'J' => self.erase_display(params.iter().next().and_then(|p| p.first().copied()).unwrap_or(0)),
            'K' => self.erase_line(params.iter().next().and_then(|p| p.first().copied()).unwrap_or(0)),
            'L' if row >= self.region.0 && row <= self.region.1 => {
                let saved = self.region;
                self.region.0 = row;
                self.scroll_down(n);
                self.region = saved;
            }
            'M' if row >= self.region.0 && row <= self.region.1 => {
                let saved = self.region;
                self.region.0 = row;
                self.scroll_up(n);
                self.region = saved;
            }
            'P' => {
                let blank = self.blank();
                let cells = self.screen.row_mut(row);
                let n = n.min(cells.len() - col);
                cells.copy_within(col + n.., col);
                let len = cells.len();
                cells[len - n..].fill(blank);
            }
            '@' => {
                let blank = self.blank();
                let cells = self.screen.row_mut(row);
                let n = n.min(cells.len() - col);
                let len = cells.len();
                cells.copy_within(col..len - n, col + n);
                cells[col..col + n].fill(blank);
            }
            'X' => {
                let blank = self.blank();
                let cells = self.screen.row_mut(row);
                let end = (col + n).min(cells.len());
                cells[col..end].fill(blank);
            }
            'S' => self.scroll_up(n),
            'T' => self.scroll_down(n),
            'm' => self.sgr(params),
            'r' => {
                let top = nth(params, 0, 1) as usize;
                let bottom = nth(params, 1, self.screen.rows as u16) as usize;
                if top < bottom && bottom <= self.screen.rows {
                    self.region = (top - 1, bottom - 1);
                    self.move_to(0, 0);
                }
            }
            's' => self.saved_cursor = self.cursor,
            'u' => {
                let (r, c) = self.saved_cursor;
                self.move_to(r, c);
            }
            'n' if first(params, 0) == 6 => {
                self.replies.extend_from_slice(format!("\x1b[{};{}R", row + 1, col + 1).as_bytes());
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], _ignore: bool, byte: u8) {
        if !intermediates.is_empty() {
            return;
        }
        match byte {
            b'7' => self.saved_cursor = self.cursor,
            b'8' => {
                let (r, c) = self.saved_cursor;
                self.move_to(r, c);
            }
            b'M' => {
                if self.cursor.0 == self.region.0 {
                    self.scroll_down(1);
                } else {
                    self.cursor.0 = self.cursor.0.saturating_sub(1);
                }
            }
            b'D' => self.line_feed(),
            b'E' => {
                self.cursor.1 = 0;
                self.line_feed();
            }
            b'c' => {
                let (cols, rows) = (self.screen.cols, self.screen.rows);
                *self = State::new(cols, rows);
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, params: &[&[u8]], _bell_terminated: bool) {
        if let [code, title, ..] = params
            && (*code == b"0" || *code == b"2")
        {
            self.title = String::from_utf8_lossy(title).into_owned();
        }
    }
}

/// The terminal: a parser and the state it drives.
pub struct Terminal {
    parser: Parser,
    state: State,
    /// Incremented by every [`feed`](Terminal::feed) and [`resize`](Terminal::resize), so a view
    /// can tell when to draw again.
    pub version: u64,
}

impl Terminal {
    pub fn new(cols: usize, rows: usize) -> Terminal {
        Terminal { parser: Parser::new(), state: State::new(cols.max(2), rows.max(2)), version: 0 }
    }

    /// Output of the program.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.parser.advance(&mut self.state, bytes);
        self.version += 1;
    }

    /// Bytes the terminal wants written back to the program (cursor position reports).
    pub fn take_replies(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.state.replies)
    }

    pub fn cols(&self) -> usize {
        self.state.screen.cols
    }

    pub fn rows(&self) -> usize {
        self.state.screen.rows
    }

    /// The cells of screen row `r`.
    pub fn row(&self, r: usize) -> &[Cell] {
        self.state.screen.row(r)
    }

    /// Cursor as (row, column) and whether the program shows it.
    pub fn cursor(&self) -> (usize, usize, bool) {
        (self.state.cursor.0, self.state.cursor.1, self.state.cursor_visible)
    }

    pub fn title(&self) -> &str {
        &self.state.title
    }

    pub fn scrollback_len(&self) -> usize {
        self.state.scrollback.len()
    }

    /// A line of the scrollback, 0 being the oldest.
    pub fn scrollback_row(&self, i: usize) -> Option<&[Cell]> {
        self.state.scrollback.get(i).map(Vec::as_slice)
    }

    /// Trims only the scrollback so that at most `max_rows` used rows (scrollback plus screen)
    /// remain; the screen itself is never shortened.
    pub fn retain_last_rows(&mut self, max_rows: usize) {
        let used =
            (0..self.rows()).rev().find(|&r| self.row(r).iter().any(|c| c.ch != ' ' && !c.spacer)).map_or(0, |r| r + 1);
        let keep_sb = max_rows.saturating_sub(used);
        if self.state.scrollback.len() > keep_sb {
            let drop = self.state.scrollback.len() - keep_sb;
            self.state.scrollback.drain(..drop);
            self.state.scrollback.shrink_to_fit();
            self.version += 1;
        }
    }

    /// Changes the size, keeping what fits (rows are cut at the top into the scrollback).
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(2), rows.max(2));
        if (cols, rows) == (self.cols(), self.rows()) {
            return;
        }
        let s = &mut self.state;
        let old = std::mem::replace(&mut s.screen, Screen::new(cols, rows));
        // Keep the lines nearest the cursor: drop from the top when the screen got shorter.
        let drop_top = s.cursor.0.saturating_sub(rows - 1).min(old.rows);
        if s.saved_screen.is_none() {
            for r in 0..drop_top {
                s.scrollback.push_back(old.row(r).to_vec());
            }
        }
        for r in drop_top..old.rows {
            if r - drop_top >= rows {
                break;
            }
            let n = cols.min(old.cols);
            s.screen.row_mut(r - drop_top)[..n].copy_from_slice(&old.row(r)[..n]);
        }
        if let Some(p) = &mut s.saved_screen {
            *p = Screen::new(cols, rows);
        }
        s.cursor = (s.cursor.0 - drop_top, s.cursor.1);
        s.cursor = (s.cursor.0.min(rows - 1), s.cursor.1.min(cols - 1));
        s.region = (0, rows - 1);
        s.pending_wrap = false;
        self.version += 1;
    }

    /// Screen rows as text with trailing blanks removed; the accessibility tree and tests read
    /// this.
    pub fn text_lines(&self) -> Vec<String> {
        (0..self.rows())
            .map(|r| {
                let s: String = self.row(r).iter().filter(|c| !c.spacer).map(|c| c.ch).collect();
                s.trim_end().to_owned()
            })
            .collect()
    }

    /// The screen as text without the blank lines at the end.
    pub fn text(&self) -> String {
        let mut lines = self.text_lines();
        while lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines.join("\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(input: &str) -> Terminal {
        let mut t = Terminal::new(20, 5);
        t.feed(input.as_bytes());
        t
    }

    #[test]
    fn text_and_newlines_land_on_the_grid() {
        let t = term("hello\r\nworld");
        assert_eq!(t.text(), "hello\nworld");
        assert_eq!(t.cursor(), (1, 5, true));
    }

    #[test]
    fn long_lines_wrap_and_the_screen_scrolls_into_the_scrollback() {
        let mut t = Terminal::new(4, 2);
        t.feed(b"abcdef\r\nxy\r\nz");
        assert_eq!(t.text_lines(), vec!["xy", "z"]);
        assert_eq!(t.scrollback_len(), 2);
        let first: String = t.scrollback_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert_eq!(first, "abcd");
    }

    #[test]
    fn cursor_movement_and_erase() {
        let t = term("abcdef\x1b[3D\x1b[K!");
        assert_eq!(t.text(), "abc!");
        let t = term("one\r\ntwo\x1b[1;1H\x1b[2J");
        assert_eq!(t.text(), "");
        let t = term("\x1b[3;5Hx");
        assert_eq!(t.text_lines()[2], "    x");
    }

    #[test]
    fn colours_and_attributes_are_kept_per_cell() {
        let t = term("\x1b[1;31mR\x1b[0mp\x1b[38;5;200mI\x1b[48;2;1;2;3mT");
        let row = t.row(0);
        assert_eq!(row[0].attrs.fg, Colour::Indexed(1));
        assert!(row[0].attrs.bold);
        assert_eq!(row[1].attrs, Attrs::default());
        assert_eq!(row[2].attrs.fg, Colour::Indexed(200));
        assert_eq!(row[3].attrs.bg, Colour::Rgb(1, 2, 3));
    }

    #[test]
    fn wide_characters_take_two_cells() {
        let t = term("a\u{4e2d}b");
        assert_eq!(t.text_lines()[0], "a\u{4e2d}b");
        assert!(t.row(0)[2].spacer);
        assert_eq!(t.cursor().1, 4);
    }

    #[test]
    fn delete_and_insert_characters_and_lines() {
        let t = term("abcdef\x1b[1;2H\x1b[2P");
        assert_eq!(t.text(), "adef");
        let t = term("abc\x1b[1;2H\x1b[2@");
        assert_eq!(t.text(), "a  bc");
        let t = term("1\r\n2\r\n3\x1b[2;1H\x1b[L");
        assert_eq!(t.text_lines()[..4], ["1", "", "2", "3"]);
    }

    #[test]
    fn the_alternate_screen_leaves_the_primary_untouched() {
        let t = term("main\x1b[?1049hfull screen app\x1b[?1049l");
        assert_eq!(t.text(), "main");
    }

    #[test]
    fn title_and_cursor_report() {
        let mut t = term("\x1b]0;my shell\x07\x1b[6n");
        assert_eq!(t.title(), "my shell");
        assert_eq!(t.take_replies(), b"\x1b[1;1R");
    }

    #[test]
    fn resize_keeps_the_lines_near_the_cursor() {
        let mut t = Terminal::new(10, 4);
        t.feed(b"1\r\n2\r\n3\r\n4");
        t.resize(10, 2);
        assert_eq!(t.text_lines(), vec!["3", "4"]);
        assert_eq!(t.scrollback_len(), 2);
        t.resize(10, 6);
        assert_eq!(t.rows(), 6);
        assert_eq!(t.text(), "3\n4");
    }

    #[test]
    fn retain_last_rows_trims_only_the_scrollback() {
        let mut t = Terminal::new(12, 4);
        for i in 0..30 {
            if i > 0 {
                t.feed(b"\r\n");
            }
            t.feed(format!("line-{i}").as_bytes());
        }
        assert_eq!(t.scrollback_len(), 26);
        t.retain_last_rows(10);
        assert_eq!(t.scrollback_len(), 6);
        let first_kept: String = t.scrollback_row(0).unwrap().iter().map(|c| c.ch).collect();
        assert_eq!(first_kept.trim_end(), "line-20");
        assert_eq!(t.text(), "line-26\nline-27\nline-28\nline-29");

        // Asking for fewer rows than the used screen clears scrollback without shortening the screen.
        t.retain_last_rows(2);
        assert_eq!(t.scrollback_len(), 0);
        assert_eq!(t.text(), "line-26\nline-27\nline-28\nline-29");
    }
}
