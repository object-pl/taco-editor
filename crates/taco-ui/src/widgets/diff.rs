//! The diff view: two texts compared, shown unified or side by side, with syntax colours, the
//! words that changed inside a line marked, hunk navigation and an action per hunk.
//!
//! [`DiffModel`] is the data (Rustaco's line diff with a char pass inside changed lines, the
//! rows of either layout, the edit that reverts a hunk, the patch of one hunk). [`diff_view`] is
//! the widget. The application decides what the two sides are (a buffer and its file, the
//! working tree and the index, an agent's branch and its base) and which actions a hunk
//! offers; the widget only runs them with the hunk's index. The agents panel and the test
//! explorer use the same widget with their own sources and actions.
//!
//! Accessibility (spec 5.1): the diff is a list of changes. The left list has one option per
//! hunk ("Changed lines 12 to 14: text"), the body is a list of lines each named "added",
//! "removed" or "unchanged" with its text, and every hunk starts with a header that carries its
//! actions as buttons. F7 and Shift+F7 move between hunks from anywhere in the view.

use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use accesskit::Role;
use rustaco_core::diff_view::revert_edit;
use rustaco_core::{DiffOptions, LineChange, Rope, diff};
use taco_render::Color;

use super::list::{ListState, RowContent, list};
use super::scroll::{HasScroll, Scroll, rows};
use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::element::{Element, Id, div, text};

/// Colours of the characters of each line: char ranges within the line and the colour.
pub type Spans = Vec<Vec<(Range<usize>, Color)>>;

/// Unchanged lines shown around a change.
const CONTEXT: usize = 3;
/// Width of the list of hunks, and the width of the view below which it is left out.
const HUNK_LIST_WIDTH: f32 = 230.0;
const HUNK_LIST_MIN_VIEW: f32 = 640.0;
/// Width of a line number column, in logical pixels.
const NUMBER_WIDTH: f32 = 44.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffMode {
    Unified,
    Split,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowKind {
    Context,
    Added,
    Removed,
}

impl RowKind {
    fn word(self) -> &'static str {
        match self {
            RowKind::Context => "unchanged",
            RowKind::Added => "added",
            RowKind::Removed => "removed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkKind {
    Added,
    Removed,
    Changed,
}

/// A row of the body, in either layout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    /// The start of hunk `0`, with its actions.
    Hunk(usize),
    /// Unchanged lines left out; a click shows them. `gap` identifies the stretch.
    Fold { gap: usize, lines: usize },
    /// A line of the unified layout; `old` and `new` are 0-based line numbers.
    Unified { kind: RowKind, old: Option<usize>, new: Option<usize> },
    /// A line of each side of the split layout.
    Split { left: Option<(usize, RowKind)>, right: Option<(usize, RowKind)> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HunkInfo {
    pub kind: HunkKind,
    /// Lines of the old text, 0-based.
    pub old: Range<usize>,
    /// Lines of the new text, 0-based.
    pub new: Range<usize>,
}

/// Two texts and the difference between them.
pub struct DiffModel {
    old: Rope,
    new: Rope,
    old_lines: Vec<String>,
    new_lines: Vec<String>,
    /// The hunks, with their line ranges inside the real lines of each text.
    changes: Vec<LineChange>,
    /// The diff's own changes, which count the empty line after a final line break; reverting
    /// goes by these. `raw_of[i]` is the one of `changes[i]`.
    raw: Vec<LineChange>,
    raw_of: Vec<usize>,
    old_spans: Spans,
    new_spans: Spans,
    old_marks: Vec<Vec<Range<usize>>>,
    new_marks: Vec<Vec<Range<usize>>>,
}

/// The lines of a rope without their breaks, and how many of them are real: a text that ends
/// with a break has an empty last "line" that is not shown.
fn lines_of(rope: &Rope) -> (Vec<String>, usize) {
    let lines: Vec<String> = rope.lines().map(|l| l.to_string().trim_end_matches(['\n', '\r']).to_owned()).collect();
    let real = match rope.len_chars() {
        0 => 0,
        n if rope.char(n - 1) == '\n' => lines.len() - 1,
        _ => lines.len(),
    };
    (lines, real)
}

/// Spreads a char range of `rope` over the lines it touches, as ranges within each line.
fn spread(rope: &Rope, range: Range<usize>, out: &mut [Vec<Range<usize>>]) {
    let len = rope.len_chars();
    let (mut at, end) = (range.start.min(len), range.end.min(len));
    while at < end {
        let line = rope.char_to_line(at);
        let start = rope.line_to_char(line);
        let line_end = if line + 1 < rope.len_lines() { rope.line_to_char(line + 1) } else { len };
        let to = end.min(line_end);
        if let Some(marks) = out.get_mut(line) {
            marks.push(at - start..to - start);
        }
        at = to.max(at + 1);
    }
}

impl DiffModel {
    pub fn new(old: &str, new: &str) -> DiffModel {
        let (old, new) = (Rope::from_str(old), Rope::from_str(new));
        let d = diff(&old, &new, DiffOptions::default(), &mut || true);
        let ((old_lines, old_real), (new_lines, new_real)) = (lines_of(&old), lines_of(&new));
        // The empty "line" after a final line break is not a line: a change that only touches it
        // is a change of the break, which the view does not show, and one that replaces it is
        // an addition.
        let mut changes = Vec::new();
        let mut raw_of = Vec::new();
        for (i, c) in d.changes.iter().enumerate() {
            let mut c = c.clone();
            c.old = c.old.start.min(old_real)..c.old.end.min(old_real);
            c.new = c.new.start.min(new_real)..c.new.end.min(new_real);
            if !c.old.is_empty() || !c.new.is_empty() {
                changes.push(c);
                raw_of.push(i);
            }
        }
        let mut old_marks = vec![Vec::new(); old_lines.len()];
        let mut new_marks = vec![Vec::new(); new_lines.len()];
        for c in &d.changes {
            for i in &c.inner {
                spread(&old, i.old.clone(), &mut old_marks);
                spread(&new, i.new.clone(), &mut new_marks);
            }
        }
        DiffModel {
            old_spans: vec![Vec::new(); old_lines.len()],
            new_spans: vec![Vec::new(); new_lines.len()],
            old,
            new,
            old_lines,
            new_lines,
            changes,
            raw: d.changes,
            raw_of,
            old_marks,
            new_marks,
        }
    }

    /// Syntax colours of the two sides, one list per line.
    pub fn with_spans(mut self, old: Spans, new: Spans) -> DiffModel {
        self.old_spans = old;
        self.new_spans = new;
        self
    }

    pub fn old_text(&self) -> String {
        self.old.to_string()
    }

    pub fn new_text(&self) -> String {
        self.new.to_string()
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    pub fn hunk_count(&self) -> usize {
        self.changes.len()
    }

    pub fn hunk(&self, i: usize) -> HunkInfo {
        let c = &self.changes[i];
        let kind = if c.old.is_empty() {
            HunkKind::Added
        } else if c.new.is_empty() {
            HunkKind::Removed
        } else {
            HunkKind::Changed
        };
        HunkInfo { kind, old: c.old.clone(), new: c.new.clone() }
    }

    /// Lines added and removed over all hunks.
    pub fn stats(&self) -> (usize, usize) {
        self.changes.iter().fold((0, 0), |(a, r), c| (a + c.new.len(), r + c.old.len()))
    }

    /// "Changed lines 12 to 14", as the list of changes and the screen reader say it.
    pub fn describe(&self, i: usize) -> String {
        let h = self.hunk(i);
        let plural = |n: usize| if n == 1 { "line" } else { "lines" };
        match h.kind {
            HunkKind::Added if h.new.len() == 1 => format!("Added line {}", h.new.start + 1),
            HunkKind::Added => format!("Added {} lines from line {}", h.new.len(), h.new.start + 1),
            HunkKind::Removed => {
                format!("Removed {} {} after line {}", h.old.len(), plural(h.old.len()), h.new.start)
            }
            HunkKind::Changed if h.new.len() == 1 => format!("Changed line {}", h.new.start + 1),
            HunkKind::Changed => format!("Changed lines {} to {}", h.new.start + 1, h.new.end),
        }
    }

    /// The first line the hunk shows: an added or changed line of the new text, else the first
    /// removed line.
    pub fn preview(&self, i: usize) -> String {
        let h = self.hunk(i);
        let line = if h.new.is_empty() { self.old_lines.get(h.old.start) } else { self.new_lines.get(h.new.start) };
        let s = line.map(|l| l.trim()).unwrap_or("");
        s.chars().take(80).collect()
    }

    /// The edit to the new text that puts the old lines of hunk `i` back: the char range to
    /// replace and the text to put there.
    pub fn revert_edit(&self, i: usize) -> (Range<usize>, String) {
        revert_edit(&self.old, &self.new, &self.raw[self.raw_of[i]])
    }

    /// A unified patch of hunk `i` alone against `path`, without context lines, for
    /// `git apply --cached --unidiff-zero`.
    pub fn hunk_patch(&self, i: usize, path: &str) -> String {
        let c = &self.changes[i];
        let (old_real, new_real) = (lines_of(&self.old).1, lines_of(&self.new).1);
        let old_open = self.old.len_chars() > 0 && self.old.char(self.old.len_chars() - 1) != '\n';
        let new_open = self.new.len_chars() > 0 && self.new.char(self.new.len_chars() - 1) != '\n';
        let mut old_r = c.old.start.min(old_real)..c.old.end.min(old_real);
        let mut new_r = c.new.start.min(new_real)..c.new.end.min(new_real);
        // Lines are compared without their breaks, so lines added after a last line that has
        // no break change that line too: the patch replaces it.
        if old_open && c.old.start >= old_real && old_r.start > 0 && new_r.start > 0 {
            old_r.start -= 1;
            new_r.start -= 1;
        }
        // With nothing on a side the hunk header names the line before the change.
        let start = |r: &Range<usize>| if r.is_empty() { r.start } else { r.start + 1 };
        let mut out = format!(
            "--- a/{path}\n+++ b/{path}\n@@ -{},{} +{},{} @@\n",
            start(&old_r),
            old_r.len(),
            start(&new_r),
            new_r.len()
        );
        for l in old_r.clone() {
            out.push('-');
            out.push_str(&self.old_lines[l]);
            out.push('\n');
            if l + 1 == old_real && old_open {
                out.push_str("\\ No newline at end of file\n");
            }
        }
        for l in new_r.clone() {
            out.push('+');
            out.push_str(&self.new_lines[l]);
            out.push('\n');
            if l + 1 == new_real && new_open {
                out.push_str("\\ No newline at end of file\n");
            }
        }
        out
    }

    // ---- rows ----

    /// Stretches of unchanged lines between hunks: (first new line, number of lines, gap id).
    fn gaps(&self) -> Vec<(usize, usize)> {
        let new_real = lines_of(&self.new).1;
        let mut at = 0;
        let mut gaps = Vec::new();
        for c in &self.changes {
            gaps.push((at, c.new.start.saturating_sub(at)));
            at = c.new.end;
        }
        gaps.push((at, new_real.saturating_sub(at)));
        gaps
    }

    /// The rows of a layout. Unchanged stretches longer than twice the context are folded
    /// unless their gap is in `expanded`.
    pub fn rows(&self, mode: DiffMode, expanded: &HashSet<usize>) -> Vec<Row> {
        let gaps = self.gaps();
        let mut rows = Vec::new();
        let last_gap = gaps.len() - 1;
        for (g, &(first, len)) in gaps.iter().enumerate() {
            // The old line that goes with `first`: an unchanged stretch has the same length on
            // both sides and ends where the next change starts.
            let old_first = match self.changes.get(g) {
                Some(c) => c.old.start.saturating_sub(len),
                None => self.changes.last().map_or(0, |c| c.old.end),
            };
            // Top of the file shows only the end of the stretch, the bottom only its start.
            let keep_head = if g == 0 { 0 } else { CONTEXT };
            let keep_tail = if g == last_gap { 0 } else { CONTEXT };
            let fold = len > keep_head + keep_tail + 1 && !expanded.contains(&g);
            let context = |rows: &mut Vec<Row>, i: usize| {
                let (old, new) = (old_first + i, first + i);
                rows.push(match mode {
                    DiffMode::Unified => Row::Unified { kind: RowKind::Context, old: Some(old), new: Some(new) },
                    DiffMode::Split => {
                        Row::Split { left: Some((old, RowKind::Context)), right: Some((new, RowKind::Context)) }
                    }
                });
            };
            if fold {
                (0..keep_head).for_each(|i| context(&mut rows, i));
                rows.push(Row::Fold { gap: g, lines: len - keep_head - keep_tail });
                (len - keep_tail..len).for_each(|i| context(&mut rows, i));
            } else {
                (0..len).for_each(|i| context(&mut rows, i));
            }
            let Some(c) = self.changes.get(g) else { continue };
            rows.push(Row::Hunk(g));
            match mode {
                DiffMode::Unified => {
                    for l in c.old.clone() {
                        rows.push(Row::Unified { kind: RowKind::Removed, old: Some(l), new: None });
                    }
                    for l in c.new.clone() {
                        rows.push(Row::Unified { kind: RowKind::Added, old: None, new: Some(l) });
                    }
                }
                DiffMode::Split => {
                    for k in 0..c.old.len().max(c.new.len()) {
                        let side = |r: &Range<usize>, kind| (k < r.len()).then(|| (r.start + k, kind));
                        rows.push(Row::Split {
                            left: side(&c.old, RowKind::Removed),
                            right: side(&c.new, RowKind::Added),
                        });
                    }
                }
            }
        }
        rows
    }
}

/// Part of a line in one colour, marked when it is among the chars that changed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Segment {
    pub text: String,
    pub color: Color,
    pub marked: bool,
}

/// Cuts a line at every change of colour or mark.
pub(crate) fn segments(
    line: &str,
    spans: &[(Range<usize>, Color)],
    marks: &[Range<usize>],
    base: Color,
) -> Vec<Segment> {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut cuts: Vec<usize> = vec![0, n];
    for r in spans.iter().map(|(r, _)| r).chain(marks) {
        cuts.push(r.start.min(n));
        cuts.push(r.end.min(n));
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut out: Vec<Segment> = Vec::new();
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a == b {
            continue;
        }
        let color = spans.iter().find(|(r, _)| r.start <= a && a < r.end).map_or(base, |(_, c)| *c);
        let marked = marks.iter().any(|r| r.start <= a && a < r.end);
        let piece: String =
            chars[a..b].iter().map(|c| if *c == '\t' { "    ".to_owned() } else { c.to_string() }).collect();
        match out.last_mut() {
            Some(last) if last.color == color && last.marked == marked => last.text.push_str(&piece),
            _ => out.push(Segment { text: piece, color, marked }),
        }
    }
    out
}

// ---- state ----

#[derive(Clone, Debug)]
pub struct DiffState {
    pub mode: DiffMode,
    /// The hunk the list and F7 are on.
    pub current: usize,
    pub scroll: Scroll,
    /// Folded stretches the user opened.
    pub expanded: HashSet<usize>,
    /// Scroll to this hunk at the next frame.
    jump: Option<usize>,
    /// The list's selection as the view last saw it.
    listed: Option<usize>,
}

impl Default for DiffState {
    fn default() -> Self {
        DiffState {
            mode: DiffMode::Unified,
            current: 0,
            scroll: Scroll::default(),
            expanded: HashSet::new(),
            jump: Some(0),
            listed: None,
        }
    }
}

impl HasScroll for DiffState {
    fn scroll(&self) -> &Scroll {
        &self.scroll
    }

    fn scroll_mut(&mut self) -> &mut Scroll {
        &mut self.scroll
    }
}

impl DiffState {
    /// Moves to hunk `i` and scrolls to it.
    pub fn goto(&mut self, i: usize) {
        self.current = i;
        self.jump = Some(i);
    }

    fn step(&mut self, forward: bool, count: usize) {
        if count == 0 {
            return;
        }
        let next = if forward { (self.current + 1) % count } else { (self.current + count - 1) % count };
        self.goto(next);
    }
}

/// The entities of one diff view. The application keeps them as long as the view lives and gives
/// them back with [`DiffHandles::release`].
#[derive(Clone, Copy)]
pub struct DiffHandles {
    pub state: Entity<DiffState>,
    pub hunks: Entity<ListState>,
}

impl DiffHandles {
    pub fn new(cx: &mut Cx) -> DiffHandles {
        DiffHandles {
            state: cx.new_entity(DiffState::default()),
            hunks: cx.new_entity(ListState { selected: Some(0), ..ListState::default() }),
        }
    }

    pub fn release(self, cx: &mut Cx) {
        cx.remove(self.state);
        cx.remove(self.hunks);
    }
}

/// What a hunk offers to do: a name and what to run with the hunk's index.
#[derive(Clone)]
pub struct HunkAction {
    pub label: String,
    pub run: Rc<dyn Fn(&mut Cx, usize)>,
}

impl HunkAction {
    pub fn new(label: &str, run: impl Fn(&mut Cx, usize) + 'static) -> HunkAction {
        HunkAction { label: label.to_owned(), run: Rc::new(run) }
    }
}

// ---- the widget ----

/// A small text button of the view: the actions of a hunk, the layout switch.
fn chip(cx: &Cx, id: Id, label: &str, toggled: Option<bool>, on_press: impl Fn(&mut Cx) + 'static) -> Element {
    let t = &cx.theme;
    let press: Rc<dyn Fn(&mut Cx)> = Rc::new(on_press);
    let click = press.clone();
    let on = toggled == Some(true);
    let mut access = Access::new(Role::Button).label(label);
    if let Some(on) = toggled {
        access = access.toggled(on);
    }
    div()
        .id(id)
        .focusable()
        .key_context("Button")
        .row()
        .items_center()
        .h(t.row_height() - 2.0)
        .px(8.0)
        .no_shrink()
        .bg(if on { t.selection } else { Color::TRANSPARENT })
        .border(t.line)
        .hover_bg(t.hover)
        .focus_ring(t.focus)
        .child(text(label, t.ui_text(), t.text))
        .on_click(move |cx, _| click(cx))
        .on_action("button::press", move |cx| press(cx))
        .access(access)
}

/// The diff of `model` as a view: header with the counts and the layout switch, the list of
/// changes on the left (when there is room) and the lines on the right.
pub fn diff_view(
    cx: &mut Cx,
    id: Id,
    title: &str,
    handles: &DiffHandles,
    model: &DiffModel,
    actions: &[HunkAction],
) -> Element {
    let t = cx.theme.clone();
    let row_h = t.row_height();
    let n_hunks = model.hunk_count();
    let (mode, expanded) = cx.read(&handles.state, |s| (s.mode, s.expanded.clone()));
    let all_rows = model.rows(mode, &expanded);
    let (added, removed) = model.stats();

    // A diff that got shorter may leave the current hunk past its end.
    if n_hunks > 0 && cx.read(&handles.state, |s| s.current) >= n_hunks {
        cx.update(&handles.state, |s, _| s.goto(n_hunks - 1));
    }
    // Keep the list, F7 and the scroll position in step.
    let (current, listed, jump) = cx.read(&handles.state, |s| (s.current, s.listed, s.jump));
    let selected = cx.read(&handles.hunks, |l| l.selected);
    if selected != listed && selected.is_some() {
        // The list moved: follow it.
        let to = selected.unwrap_or(0).min(n_hunks.saturating_sub(1));
        cx.update(&handles.state, |s, _| {
            s.listed = selected;
            s.goto(to);
        });
    } else if Some(current) != selected && n_hunks > 0 {
        // F7 or a button moved: put the list there.
        cx.update(&handles.hunks, |l, _| {
            l.selected = Some(current.min(n_hunks - 1));
            l.scroll.reveal(current, row_h * 2.0);
        });
        cx.update(&handles.state, |s, _| s.listed = Some(current));
    }
    if let Some(h) = jump {
        let at = all_rows.iter().position(|r| *r == Row::Hunk(h)).unwrap_or(0);
        cx.update(&handles.state, |s, _| {
            let content = all_rows.len() as f32 * row_h;
            s.scroll.offset = (at as f32 * row_h).min(s.scroll.max(content));
            s.jump = None;
        });
    }

    let st = handles.state;
    let header = {
        let summary = if n_hunks == 0 {
            "No differences".to_owned()
        } else {
            format!("+{added} \u{2212}{removed}, {n_hunks} {}", if n_hunks == 1 { "change" } else { "changes" })
        };
        let switch = chip(cx, id.with("mode"), "Side by side", Some(mode == DiffMode::Split), move |cx| {
            cx.update(&st, |s, _| s.mode = if s.mode == DiffMode::Split { DiffMode::Unified } else { DiffMode::Split })
        });
        let previous = chip(cx, id.with("previous"), "Previous change", None, move |cx| {
            cx.update(&st, |s, _| s.step(false, n_hunks))
        });
        let next =
            chip(cx, id.with("next"), "Next change", None, move |cx| cx.update(&st, |s, _| s.step(true, n_hunks)));
        div()
            .row()
            .items_center()
            .gap(8.0)
            .px(12.0)
            .h(t.bar_height())
            .no_shrink()
            .child(text(title, t.code_text().line_height(16.0), t.text))
            .child(text(summary, t.ui_text(), t.text_muted))
            .child(div().grow(1.0))
            .child(previous)
            .child(next)
            .child(switch)
    };

    let body: Element = if n_hunks == 0 {
        div()
            .col()
            .p(12.0)
            .child(text("The two sides are the same.", t.ui_text(), t.text_muted))
            .access(Access::new(Role::Status).label("No differences"))
    } else {
        let count = all_rows.len();
        let lines = rows(cx, id.with("rows"), &handles.state, count, row_h, |i| {
            row_element(cx, id, model, &all_rows[i], i, count, actions, handles)
        })
        .access(Access::new(Role::List).label("Lines of the diff").size_of_set(count));
        let (up, down, page_up, page_down, top, bottom) = (st, st, st, st, st, st);
        let page = ((cx.read(&st, |s| s.scroll.viewport) / row_h) as isize - 1).max(1) as f32;
        let content = count as f32 * row_h;
        let scroll_rows = move |cx: &mut Cx, state: Entity<DiffState>, by: f32| {
            cx.update(&state, |s, _| s.scroll.scroll_by(by * row_h, content))
        };
        let lines_box = div()
            .id(id.with("body"))
            .focusable()
            .key_context("DiffBody")
            .col()
            .focus_ring(t.focus)
            .child(lines.grow(1.0))
            .on_action("diff::up", move |cx| scroll_rows(cx, up, -1.0))
            .on_action("diff::down", move |cx| scroll_rows(cx, down, 1.0))
            .on_action("diff::page_up", move |cx| scroll_rows(cx, page_up, -page))
            .on_action("diff::page_down", move |cx| scroll_rows(cx, page_down, page))
            .on_action("diff::top", move |cx| cx.update(&top, |s, _| s.scroll.offset = 0.0))
            .on_action("diff::bottom", move |cx| cx.update(&bottom, |s, _| s.scroll.offset = content));
        let wide = cx.rect_of(id).is_none_or(|r| r.w >= HUNK_LIST_MIN_VIEW);
        if wide {
            let source = (0..n_hunks).map(|i| (model.describe(i), model.preview(i))).collect::<Vec<_>>();
            let source = Rc::new(source);
            let changes = list(
                cx,
                id.with("hunks"),
                "Changes",
                &handles.hunks,
                n_hunks,
                row_h * 2.0,
                move |cx, i, _| {
                    let t = &cx.theme;
                    let (what, preview) = &source[i];
                    RowContent {
                        element: div()
                            .col()
                            .px(10.0)
                            .grow(1.0)
                            .justify_center()
                            .clip()
                            .child(text(what, t.ui_text(), t.text))
                            .child(text(preview, t.code_text().line_height(16.0), t.text_muted)),
                        label: format!("{what}: {preview}"),
                    }
                },
                Some(Rc::new(move |cx, i| cx.update(&st, |s, _| s.goto(i)))),
            );
            div()
                .row()
                .child(div().w(HUNK_LIST_WIDTH).no_shrink().col().child(changes.grow(1.0)))
                .child(div().w(1.0).bg(t.line).no_shrink())
                .child(lines_box.grow(1.0))
        } else {
            lines_box
        }
    };

    div()
        .id(id)
        .key_context("Diff")
        .col()
        .bg(t.paper)
        .child(header)
        .child(div().h(1.0).bg(t.line).no_shrink())
        .child(body.grow(1.0))
        .on_action("diff::next", move |cx| cx.update(&st, |s, _| s.step(true, n_hunks)))
        .on_action("diff::previous", move |cx| cx.update(&st, |s, _| s.step(false, n_hunks)))
        .clip()
        .access(Access::new(Role::Group).label(format!("Diff: {title}")))
}

/// The keys of the diff view: F7 and Shift+F7 between hunks anywhere in the view, the arrows,
/// pages, Home and End in the body.
pub fn bind_keys(keymap: &mut crate::keymap::Keymap) {
    keymap.bind("f7", "diff::next", Some("Diff")).bind("shift-f7", "diff::previous", Some("Diff"));
    keymap.bind("alt-down", "diff::next", Some("Diff")).bind("alt-up", "diff::previous", Some("Diff"));
    keymap.bind("up", "diff::up", Some("DiffBody")).bind("down", "diff::down", Some("DiffBody"));
    keymap.bind("pageup", "diff::page_up", Some("DiffBody")).bind("pagedown", "diff::page_down", Some("DiffBody"));
    keymap.bind("home", "diff::top", Some("DiffBody")).bind("end", "diff::bottom", Some("DiffBody"));
}

#[allow(clippy::too_many_arguments, reason = "a row needs the model, its position and the view's settings")]
fn row_element(
    cx: &Cx,
    id: Id,
    model: &DiffModel,
    row: &Row,
    index: usize,
    count: usize,
    actions: &[HunkAction],
    handles: &DiffHandles,
) -> Element {
    let t = &cx.theme;
    let row_h = t.row_height();
    let added_bg = t.focus.faded(0.16);
    let removed_bg = t.error.faded(0.16);
    let number = |n: Option<usize>| {
        div().w(NUMBER_WIDTH).no_shrink().row().justify_end().pr(8.0).child(text(
            n.map(|n| (n + 1).to_string()).unwrap_or_default(),
            t.code_text().line_height(16.0),
            t.text_muted,
        ))
    };
    let item =
        |e: Element, label: String| e.access(Access::new(Role::ListItem).label(label).position(index + 1, count));
    match row {
        Row::Hunk(h) => {
            let h = *h;
            let mut bar = div()
                .row()
                .items_center()
                .gap(6.0)
                .h(row_h)
                .px(8.0)
                .bg(t.panel)
                .child(text(model.describe(h), t.ui_text().weight(600), t.text))
                .child(div().grow(1.0));
            for (k, a) in actions.iter().enumerate() {
                let run = a.run.clone();
                let label = format!("{} hunk {}", a.label, h + 1);
                bar = bar.child(
                    chip(cx, id.with(format!("action-{h}-{k}")), &a.label, None, move |cx| run(cx, h))
                        .access(Access::new(Role::Button).label(label)),
                );
            }
            item(bar, format!("Change {}: {}", h + 1, model.describe(h)))
        }
        Row::Fold { gap, lines } => {
            let gap = *gap;
            let state = handles.state;
            let label = format!("{lines} unchanged lines hidden");
            div()
                .id(id.with(format!("fold-{gap}")))
                .row()
                .items_center()
                .h(row_h)
                .px(8.0)
                .hover_bg(t.hover)
                .child(text(format!("\u{22ef} {lines} unchanged lines"), t.ui_text(), t.text_muted))
                .on_click(move |cx, _| {
                    cx.update(&state, |s, _| {
                        s.expanded.insert(gap);
                    })
                })
                .access(Access::new(Role::Button).label(format!("Show {label}")))
        }
        Row::Unified { kind, old, new } => {
            let (line, spans, marks) = match (kind, old, new) {
                (RowKind::Removed, Some(o), _) => side(model, true, *o),
                (_, _, Some(n)) => side(model, false, *n),
                (_, Some(o), None) => side(model, true, *o),
                _ => (String::new(), &[][..], &[][..]),
            };
            let (bg, marker, marker_color, mark_bg) = tint(t, *kind, added_bg, removed_bg);
            let label = format!("{}: {}", kind.word(), line);
            let content = code(cx, &line, spans, marks, mark_bg);
            let e = div()
                .row()
                .items_center()
                .h(row_h)
                .w_full()
                .bg(bg)
                .clip()
                .child(number(*old))
                .child(number(*new))
                .child(text(marker, t.code_text().line_height(16.0), marker_color).w(14.0).no_shrink())
                .child(content);
            item(e, label)
        }
        Row::Split { left, right } => {
            let half = |cell: &Option<(usize, RowKind)>, old_side: bool| -> (Element, String) {
                match cell {
                    Some((line, kind)) => {
                        let (text_line, spans, marks) = side(model, old_side, *line);
                        let (bg, marker, marker_color, mark_bg) = tint(t, *kind, added_bg, removed_bg);
                        let label = format!("{}: {}", kind.word(), text_line);
                        let content = code(cx, &text_line, spans, marks, mark_bg);
                        let e = div()
                            .row()
                            .items_center()
                            .h(row_h)
                            .grow(1.0)
                            .w(0.0)
                            .bg(bg)
                            .clip()
                            .child(number(Some(*line)))
                            .child(text(marker, t.code_text().line_height(16.0), marker_color).w(14.0).no_shrink())
                            .child(content);
                        (e, label)
                    }
                    None => (div().row().h(row_h).grow(1.0).w(0.0).bg(t.panel.faded(0.5)), String::new()),
                }
            };
            let (l, ll) = half(left, true);
            let (r, rl) = half(right, false);
            let label = match (ll.is_empty(), rl.is_empty()) {
                (false, false) => format!("{ll}; {rl}"),
                (false, true) => ll,
                _ => rl,
            };
            item(div().row().w_full().h(row_h).child(l).child(div().w(1.0).bg(t.line).no_shrink()).child(r), label)
        }
    }
}

type SideLine<'a> = (String, &'a [(Range<usize>, Color)], &'a [Range<usize>]);

fn side(model: &DiffModel, old: bool, line: usize) -> SideLine<'_> {
    let (lines, spans, marks) = if old {
        (&model.old_lines, &model.old_spans, &model.old_marks)
    } else {
        (&model.new_lines, &model.new_spans, &model.new_marks)
    };
    (
        lines.get(line).cloned().unwrap_or_default(),
        spans.get(line).map_or(&[][..], Vec::as_slice),
        marks.get(line).map_or(&[][..], Vec::as_slice),
    )
}

/// Background, marker, marker colour and the stronger background of changed words.
fn tint(t: &crate::theme::Theme, kind: RowKind, added: Color, removed: Color) -> (Color, &'static str, Color, Color) {
    match kind {
        RowKind::Context => (Color::TRANSPARENT, " ", t.text_muted, Color::TRANSPARENT),
        RowKind::Added => (added, "+", t.focus, t.focus.faded(0.4)),
        RowKind::Removed => (removed, "\u{2212}", t.error, t.error.faded(0.4)),
    }
}

/// One line of code as segments of text in the monospace font.
fn code(cx: &Cx, line: &str, spans: &[(Range<usize>, Color)], marks: &[Range<usize>], mark_bg: Color) -> Element {
    let t = &cx.theme;
    let style = t.code_text().line_height(16.0);
    let mut row = div().row().items_center().no_shrink();
    for s in segments(line, spans, marks, t.text) {
        let piece = text(s.text, style.clone(), s.color);
        row = row.child(if s.marked { div().bg(mark_bg).child(piece) } else { div().child(piece) });
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(a: &str, b: &str) -> DiffModel {
        DiffModel::new(a, b)
    }

    #[test]
    fn hunks_are_described_the_way_a_list_of_changes_reads() {
        let m = model("one\ntwo\nthree\nfour\nfive\n", "one\n2\ntwo-b\nthree\nfive\nsix\n");
        assert_eq!(m.hunk_count(), 3);
        assert_eq!(m.stats(), (3, 2));
        assert_eq!(m.describe(0), "Changed lines 2 to 3");
        assert_eq!(m.hunk(0).kind, HunkKind::Changed);
        assert_eq!(m.describe(1), "Removed 1 line after line 4");
        assert_eq!(m.describe(2), "Added line 6");
        assert_eq!(m.preview(0), "2");
        assert_eq!(m.preview(1), "four");
    }

    #[test]
    fn unified_rows_fold_long_unchanged_stretches_and_show_both_sides_of_a_change() {
        let old: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let new = old.replace("line 15\n", "changed 15\n");
        let m = model(&old, &new);
        let rows = m.rows(DiffMode::Unified, &HashSet::new());
        // Three lines of context each side, a fold above and below, the hunk with a removed and
        // an added line.
        assert_eq!(rows.iter().filter(|r| matches!(r, Row::Fold { .. })).count(), 2);
        assert!(rows.contains(&Row::Fold { gap: 0, lines: 12 }), "{rows:?}");
        assert!(rows.contains(&Row::Fold { gap: 1, lines: 11 }), "{rows:?}");
        let at = rows.iter().position(|r| *r == Row::Hunk(0)).unwrap();
        assert_eq!(rows[at + 1], Row::Unified { kind: RowKind::Removed, old: Some(15), new: None });
        assert_eq!(rows[at + 2], Row::Unified { kind: RowKind::Added, old: None, new: Some(15) });
        // Opening a fold shows its lines.
        let open: HashSet<usize> = [0].into();
        assert!(!m.rows(DiffMode::Unified, &open).contains(&Row::Fold { gap: 0, lines: 12 }));
        assert!(m.rows(DiffMode::Unified, &open).len() > rows.len());
    }

    #[test]
    fn split_rows_pair_the_lines_of_a_change() {
        let m = model("a\nb\nc\n", "a\nB\nB2\nB3\nc\n");
        let rows = m.rows(DiffMode::Split, &HashSet::new());
        let at = rows.iter().position(|r| *r == Row::Hunk(0)).unwrap();
        assert_eq!(rows[at + 1], Row::Split { left: Some((1, RowKind::Removed)), right: Some((1, RowKind::Added)) });
        assert_eq!(rows[at + 2], Row::Split { left: None, right: Some((2, RowKind::Added)) });
        assert_eq!(rows[at + 3], Row::Split { left: None, right: Some((3, RowKind::Added)) });
    }

    #[test]
    fn reverting_every_hunk_gives_the_old_text_back() {
        for (a, b) in [("a\nb\nc\n", "a\nX\nc\nd\n"), ("a\nb", "a\nb\nc"), ("x\n", ""), ("", "new\n")] {
            let mut text = Rope::from_str(b);
            let mut m = model(a, &text.to_string());
            while m.hunk_count() > 0 {
                let (range, with) = m.revert_edit(0);
                text.remove(range.clone());
                text.insert(range.start, &with);
                m = model(a, &text.to_string());
            }
            assert_eq!(text.to_string(), a, "{a:?} to {b:?}");
        }
    }

    #[test]
    fn the_patch_of_a_hunk_names_its_lines_without_context() {
        let m = model("one\ntwo\nthree\n", "one\nTWO\nthree\nfour\n");
        assert_eq!(m.hunk_patch(0, "src/a.rs"), "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -2,1 +2,1 @@\n-two\n+TWO\n");
        assert_eq!(m.hunk_patch(1, "src/a.rs"), "--- a/src/a.rs\n+++ b/src/a.rs\n@@ -3,0 +4,1 @@\n+four\n");
        // A text that does not end with a line break says so.
        let open = model("a\nb", "a\nb\nc");
        assert_eq!(
            open.hunk_patch(0, "f"),
            "--- a/f\n+++ b/f\n@@ -2,1 +2,2 @@\n-b\n\\ No newline at end of file\n+b\n+c\n\\ No newline at end of file\n"
        );
    }

    #[test]
    fn a_line_is_cut_where_the_colour_or_the_mark_changes() {
        let red = Color::hex(0xff0000);
        let base = Color::hex(0xffffff);
        let s = segments("let\tx = 1", &[(0..3, red)], std::slice::from_ref(&(4..5)), base);
        assert_eq!(
            s,
            vec![
                Segment { text: "let".into(), color: red, marked: false },
                Segment { text: "    ".into(), color: base, marked: false },
                Segment { text: "x".into(), color: base, marked: true },
                Segment { text: " = 1".into(), color: base, marked: false },
            ]
        );
        assert!(segments("", &[], &[], base).is_empty());
    }

    #[test]
    fn changed_words_are_marked_inside_a_changed_line() {
        let m = model("let value = 1;\n", "let value = 2;\n");
        assert_eq!(m.old_marks[0], vec![12..13]);
        assert_eq!(m.new_marks[0], vec![12..13]);
    }
}
