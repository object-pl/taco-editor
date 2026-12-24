//! Enhanced diff view for Taco (`taco_show_diff`, agent branch Review, and Compare with saved).
//!
//! Upgrades the base diff view for long lines (e.g. wide Markdown table rows or minified config):
//! - **Word-level inline highlighting** on paired changed lines (whole changed words/tokens
//!   highlighted cleanly with `Theme` roles, never scattered single-letter splits).
//! - **Soft-wrapping long lines** (enabled by default, toggleable via the `"Wrap"` button in the
//!   toolbar) across both Unified and Side-by-side layouts, preserving syntax spans and word marks.
//! - **Auto-focus on changed words when unwrapped**: if Wrap is turned off, long changed lines
//!   shift horizontally so the changed fragment is visible instead of clipped off the right edge.
//! - **Changed-fragment preview** in the `"Changes"` list: when a change occurs far into a long
//!   line, the list item previews a window around the changed fragment (`…`) instead of only the
//!   unchanged line start.

use std::collections::HashSet;
use std::ops::Range;
use std::rc::Rc;

use rustaco_core::diff_view::revert_edit;
use rustaco_core::{DiffOptions, LineChange, Rope, diff};
use taco_render::Color;
use taco_ui::tokens::layout;
use taco_ui::widgets::{
    DiffMode, HasScroll, HunkAction, HunkInfo, HunkKind, ListState, Row, RowContent, RowKind, Scroll, Spans, list,
};
use taco_ui::{Access, Cx, Element, Entity, Id, Role, Theme, div, text};

/// Unchanged lines shown around a change.
const CONTEXT: usize = 3;
/// Width of the left "Changes" list, and the minimum total width to display it.
const HUNK_LIST_WIDTH: f32 = 230.0;
const HUNK_LIST_MIN_VIEW: f32 = 640.0;
/// Width of a line number column, in logical pixels.
const NUMBER_WIDTH: f32 = 44.0;
/// Maximum DP table size for token-level LCS before falling back to single changed middle span.
const MAX_LCS_CELLS: usize = 20_000;

/// Two texts and the difference between them, with word-level inline marks and smart previews.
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

fn lines_of(rope: &Rope) -> (Vec<String>, usize) {
    let lines: Vec<String> = rope.lines().map(|l| l.to_string().trim_end_matches(['\n', '\r']).to_owned()).collect();
    let real = match rope.len_chars() {
        0 => 0,
        n if rope.char(n - 1) == '\n' => lines.len() - 1,
        _ => lines.len(),
    };
    (lines, real)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Token {
    range: Range<usize>,
    text: String,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Tokenizes a line into char-indexed word runs, horizontal whitespace runs, and single
/// punctuation/symbol tokens so inline diffing highlights whole words cleanly.
fn tokenize_words(line: &str) -> Vec<Token> {
    let chars: Vec<char> = line.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let start = i;
        let c = chars[i];
        if is_word_char(c) {
            i += 1;
            while i < chars.len() && is_word_char(chars[i]) {
                i += 1;
            }
        } else if c == ' ' || c == '\t' {
            i += 1;
            while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
                i += 1;
            }
        } else {
            i += 1;
        }
        let text: String = chars[start..i].iter().collect();
        out.push(Token { range: start..i, text });
    }
    out
}

fn push_merged(out: &mut Vec<Range<usize>>, r: Range<usize>) {
    if r.is_empty() {
        return;
    }
    if let Some(last) = out.last_mut()
        && r.start <= last.end
    {
        last.end = last.end.max(r.end);
        return;
    }
    out.push(r);
}

/// Computes word-level changed char ranges `(old_marks, new_marks)` between two paired lines.
pub fn word_diff_line(old_line: &str, new_line: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    if old_line == new_line {
        return (Vec::new(), Vec::new());
    }
    let a = tokenize_words(old_line);
    let b = tokenize_words(new_line);

    let mut prefix = 0;
    while prefix < a.len() && prefix < b.len() && a[prefix].text == b[prefix].text {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix + prefix < a.len()
        && suffix + prefix < b.len()
        && a[a.len() - 1 - suffix].text == b[b.len() - 1 - suffix].text
    {
        suffix += 1;
    }

    let a_mid = &a[prefix..a.len() - suffix];
    let b_mid = &b[prefix..b.len() - suffix];

    if a_mid.is_empty() && b_mid.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let mut old_marks = Vec::new();
    let mut new_marks = Vec::new();

    if a_mid.is_empty() {
        if let (Some(f), Some(l)) = (b_mid.first(), b_mid.last()) {
            push_merged(&mut new_marks, f.range.start..l.range.end);
        }
        return (old_marks, new_marks);
    }
    if b_mid.is_empty() {
        if let (Some(f), Some(l)) = (a_mid.first(), a_mid.last()) {
            push_merged(&mut old_marks, f.range.start..l.range.end);
        }
        return (old_marks, new_marks);
    }

    let m = a_mid.len();
    let n = b_mid.len();
    if m.saturating_mul(n) > MAX_LCS_CELLS {
        push_merged(&mut old_marks, a_mid[0].range.start..a_mid[m - 1].range.end);
        push_merged(&mut new_marks, b_mid[0].range.start..b_mid[n - 1].range.end);
        return (old_marks, new_marks);
    }

    // Standard DP LCS over the differing middle tokens.
    let stride = n + 1;
    let mut dp = vec![0u32; (m + 1) * stride];
    for i in (0..m).rev() {
        for j in (0..n).rev() {
            dp[i * stride + j] = if a_mid[i].text == b_mid[j].text {
                dp[(i + 1) * stride + (j + 1)] + 1
            } else {
                dp[(i + 1) * stride + j].max(dp[i * stride + (j + 1)])
            };
        }
    }

    let mut i = 0;
    let mut j = 0;
    while i < m && j < n {
        if a_mid[i].text == b_mid[j].text {
            i += 1;
            j += 1;
        } else if dp[(i + 1) * stride + j] >= dp[i * stride + (j + 1)] {
            push_merged(&mut old_marks, a_mid[i].range.clone());
            i += 1;
        } else {
            push_merged(&mut new_marks, b_mid[j].range.clone());
            j += 1;
        }
    }
    while i < m {
        push_merged(&mut old_marks, a_mid[i].range.clone());
        i += 1;
    }
    while j < n {
        push_merged(&mut new_marks, b_mid[j].range.clone());
        j += 1;
    }

    (old_marks, new_marks)
}

/// First char index where two strings differ (fallback when one side had pure deletion).
fn first_diff_char(a: &str, b: &str) -> usize {
    for (idx, (ca, cb)) in a.chars().zip(b.chars()).enumerate() {
        if ca != cb {
            return idx;
        }
    }
    a.chars().count().min(b.chars().count())
}

impl DiffModel {
    pub fn new(old: &str, new: &str) -> DiffModel {
        let (old, new) = (Rope::from_str(old), Rope::from_str(new));
        let d = diff(&old, &new, DiffOptions::default(), &mut || true);
        let ((old_lines, old_real), (new_lines, new_real)) = (lines_of(&old), lines_of(&new));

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

        // Compute word-level inline marks for paired lines in every Changed hunk.
        for c in &changes {
            let paired = c.old.len().min(c.new.len());
            for k in 0..paired {
                let oi = c.old.start + k;
                let ni = c.new.start + k;
                if let (Some(ol), Some(nl)) = (old_lines.get(oi), new_lines.get(ni)) {
                    let (om, nm) = word_diff_line(ol, nl);
                    old_marks[oi] = om;
                    new_marks[ni] = nm;
                }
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

    pub fn old_marks(&self, line: usize) -> &[Range<usize>] {
        self.old_marks.get(line).map_or(&[], Vec::as_slice)
    }

    pub fn new_marks(&self, line: usize) -> &[Range<usize>] {
        self.new_marks.get(line).map_or(&[], Vec::as_slice)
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

    /// Preview shown under the hunk title in the `"Changes"` list.
    ///
    /// When a `Changed` line is long and its first word-level change occurs past the leading
    /// columns, slices a window centered on the changed fragment with `…` so the user sees what
    /// actually changed instead of the unchanged start of the line.
    pub fn preview(&self, i: usize) -> String {
        let h = self.hunk(i);
        if h.kind == HunkKind::Changed && !h.new.is_empty() && !h.old.is_empty() {
            let ni = h.new.start;
            let oi = h.old.start;
            let raw_new = self.new_lines.get(ni).map(String::as_str).unwrap_or("");
            let raw_old = self.old_lines.get(oi).map(String::as_str).unwrap_or("");
            let lead = raw_new.chars().take_while(|c| c.is_whitespace()).count();
            let trimmed: Vec<char> = raw_new.trim().chars().collect();
            let trimmed_len = trimmed.len();

            // Determine where the first changed fragment sits inside `trimmed`.
            let marks = self.new_marks(ni);
            let old_marks = self.old_marks(oi);
            let (frag_start, frag_end) = if let Some(first) = marks.first() {
                (first.start.saturating_sub(lead).min(trimmed_len), first.end.saturating_sub(lead).min(trimmed_len))
            } else {
                let at = first_diff_char(raw_old, raw_new).saturating_sub(lead).min(trimmed_len);
                (at, (at + 1).min(trimmed_len))
            };

            // Short lines or changes right near the start keep the clean full start.
            if trimmed_len <= 56 || frag_start < 16 {
                return trimmed.into_iter().take(80).collect();
            }

            // Long line with a change further right: window tightly around the changed fragment so
            // it stays visible inside the 230 px "Changes" sidebar (which fits ~28 mono chars).
            let window_chars = 48usize;
            let mut win_start = frag_start.saturating_sub(8);
            // Snap slightly backward to a whitespace or pipe boundary when close, for readability.
            let snap_floor = win_start.saturating_sub(5);
            for pos in (snap_floor..win_start).rev() {
                if trimmed[pos] == '|' || trimmed[pos] == ' ' {
                    win_start = if trimmed[pos] == ' ' { pos + 1 } else { pos };
                    break;
                }
            }
            let min_end = (frag_end + 8).min(trimmed_len);
            let win_end = (win_start + window_chars).max(min_end).min(trimmed_len);

            let mut out = String::new();
            if win_start > 0 {
                out.push('\u{2026}');
            }
            for &c in &trimmed[win_start..win_end] {
                out.push(c);
            }
            if win_end < trimmed_len {
                out.push('\u{2026}');
            }
            // If the change was a pure deletion inside a long line, mention what was removed.
            if marks.is_empty()
                && let Some(om) = old_marks.first()
            {
                let old_chars: Vec<char> = raw_old.chars().collect();
                let removed: String =
                    old_chars[om.start.min(old_chars.len())..om.end.min(old_chars.len())].iter().collect();
                let removed = removed.trim();
                if !removed.is_empty() {
                    out.push_str(&format!(" (\u{2212}{removed})"));
                }
            }
            return out;
        }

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
        if old_open && c.old.start >= old_real && old_r.start > 0 && new_r.start > 0 {
            old_r.start -= 1;
            new_r.start -= 1;
        }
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

    pub fn rows(&self, mode: DiffMode, expanded: &HashSet<usize>) -> Vec<Row> {
        let gaps = self.gaps();
        let mut rows = Vec::new();
        let last_gap = gaps.len() - 1;
        for (g, &(first, len)) in gaps.iter().enumerate() {
            let old_first = match self.changes.get(g) {
                Some(c) => c.old.start.saturating_sub(len),
                None => self.changes.last().map_or(0, |c| c.old.end),
            };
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

/// Splits `line` into char-index ranges so each wrapped chunk fits within `max_cols` display
/// columns (counting `\t` as 4 columns). Prefers breaking after spaces or `|` / `,` / `;` within
/// the last quarter of the line so words stay intact when possible.
pub fn wrap_line_ranges(line: &str, max_cols: usize) -> Vec<Range<usize>> {
    let max_cols = max_cols.max(8);
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return std::iter::once(0..0).collect();
    }
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let mut cols = 0usize;
        let mut end = start;
        let mut last_break: Option<usize> = None;
        let soft_floor = max_cols * 3 / 4;
        while end < chars.len() {
            let w = if chars[end] == '\t' { 4 } else { 1 };
            if cols + w > max_cols && end > start {
                break;
            }
            cols += w;
            end += 1;
            if cols >= soft_floor && matches!(chars[end - 1], ' ' | '\t' | '|' | ',' | ';' | '/' | '-') {
                last_break = Some(end);
            }
        }
        let split_at = if end < chars.len() { last_break.filter(|&b| b > start).unwrap_or(end) } else { end };
        chunks.push(start..split_at);
        start = split_at;
    }
    chunks
}

/// When wrapping is disabled, computes the visible `(char_range, prefix_ellipsis)` for a line so a
/// change near the end of a long line is automatically shifted into view instead of clipped off.
pub fn unwrapped_window(line: &str, marks: &[Range<usize>], max_cols: usize) -> (Range<usize>, bool) {
    let len = line.chars().count();
    let max_cols = max_cols.max(12);
    if len <= max_cols {
        return (0..len, false);
    }
    if let Some(first) = marks.first()
        && first.start >= (max_cols * 2 / 3)
    {
        let start = first.start.saturating_sub(max_cols / 3);
        let max_start = len.saturating_sub(max_cols.saturating_sub(1));
        let start = start.min(max_start);
        return (start..len, start > 0);
    }
    (0..len, false)
}

#[derive(Clone, Debug, PartialEq)]
struct Segment {
    text: String,
    color: Color,
    marked: bool,
}

fn segments_in_range(
    line: &str,
    range: Range<usize>,
    spans: &[(Range<usize>, Color)],
    marks: &[Range<usize>],
    base: Color,
) -> Vec<Segment> {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let r_start = range.start.min(n);
    let r_end = range.end.min(n).max(r_start);
    let mut cuts: Vec<usize> = vec![r_start, r_end];
    for r in spans.iter().map(|(r, _)| r).chain(marks) {
        let s = r.start.clamp(r_start, r_end);
        let e = r.end.clamp(r_start, r_end);
        cuts.push(s);
        cuts.push(e);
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

// ---- visual rows ----

#[derive(Clone, Debug)]
struct SplitSideChunk {
    line: usize,
    kind: RowKind,
    range: Range<usize>,
    prefix_ellipsis: bool,
    continuation: bool,
}

#[derive(Clone, Debug)]
enum VisualRow {
    Hunk(usize),
    Fold {
        gap: usize,
        lines: usize,
    },
    Unified {
        kind: RowKind,
        old: Option<usize>,
        new: Option<usize>,
        range: Range<usize>,
        prefix_ellipsis: bool,
        continuation: bool,
    },
    Split {
        left: Option<SplitSideChunk>,
        right: Option<SplitSideChunk>,
        continuation: bool,
    },
}

fn expand_visual_rows(model: &DiffModel, logical: &[Row], wrap: bool, max_cols: usize) -> Vec<VisualRow> {
    let mut out = Vec::with_capacity(logical.len());
    for row in logical {
        match row {
            Row::Hunk(h) => out.push(VisualRow::Hunk(*h)),
            Row::Fold { gap, lines } => out.push(VisualRow::Fold { gap: *gap, lines: *lines }),
            Row::Unified { kind, old, new } => {
                let (line_text, _, marks) = match (kind, old, new) {
                    (RowKind::Removed, Some(o), _) => side(model, true, *o),
                    (_, _, Some(n)) => side(model, false, *n),
                    (_, Some(o), None) => side(model, true, *o),
                    _ => (String::new(), &[][..], &[][..]),
                };
                if wrap {
                    for (ci, r) in wrap_line_ranges(&line_text, max_cols).into_iter().enumerate() {
                        out.push(VisualRow::Unified {
                            kind: *kind,
                            old: *old,
                            new: *new,
                            range: r,
                            prefix_ellipsis: false,
                            continuation: ci > 0,
                        });
                    }
                } else {
                    let (r, prefix_ellipsis) = unwrapped_window(&line_text, marks, max_cols);
                    out.push(VisualRow::Unified {
                        kind: *kind,
                        old: *old,
                        new: *new,
                        range: r,
                        prefix_ellipsis,
                        continuation: false,
                    });
                }
            }
            Row::Split { left, right } => {
                let side_chunks = |cell: &Option<(usize, RowKind)>, is_old: bool| -> Vec<SplitSideChunk> {
                    let Some((line_idx, kind)) = cell else {
                        return Vec::new();
                    };
                    let (line_text, _, marks) = side(model, is_old, *line_idx);
                    if wrap {
                        wrap_line_ranges(&line_text, max_cols)
                            .into_iter()
                            .enumerate()
                            .map(|(ci, r)| SplitSideChunk {
                                line: *line_idx,
                                kind: *kind,
                                range: r,
                                prefix_ellipsis: false,
                                continuation: ci > 0,
                            })
                            .collect()
                    } else {
                        let (r, prefix_ellipsis) = unwrapped_window(&line_text, marks, max_cols);
                        vec![SplitSideChunk {
                            line: *line_idx,
                            kind: *kind,
                            range: r,
                            prefix_ellipsis,
                            continuation: false,
                        }]
                    }
                };
                let lc = side_chunks(left, true);
                let rc = side_chunks(right, false);
                let n = lc.len().max(rc.len()).max(1);
                for ci in 0..n {
                    out.push(VisualRow::Split {
                        left: lc.get(ci).cloned(),
                        right: rc.get(ci).cloned(),
                        continuation: ci > 0,
                    });
                }
            }
        }
    }
    out
}

// ---- state ----

#[derive(Clone, Debug)]
pub struct DiffState {
    pub mode: DiffMode,
    /// Soft-wrap long lines so changes at the end of wide rows stay visible (default `true`).
    pub wrap: bool,
    pub current: usize,
    pub scroll: Scroll,
    pub expanded: HashSet<usize>,
    jump: Option<usize>,
    listed: Option<usize>,
}

impl Default for DiffState {
    fn default() -> Self {
        DiffState {
            mode: DiffMode::Unified,
            wrap: true,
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

/// Entity handles for one diff view.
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

// ---- widget ----

/// A small button with a label; `toggled` is `Some` for one that is on or off, and the on state has the
/// cue as its fill.
pub(crate) fn chip(
    cx: &Cx,
    id: Id,
    label: &str,
    toggled: Option<bool>,
    on_press: impl Fn(&mut Cx) + 'static,
) -> Element {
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
        .bg(if on { t.cue } else { t.control })
        .hover_bg(if on { t.cue_hover() } else { t.hover })
        .active_bg(if on { t.cue_active() } else { t.control_active() })
        .focus_ring(t.focus)
        .focus_outside()
        .child(text(label, t.ui_text(), t.toggle_icon(on)))
        .on_click(move |cx, _| click(cx))
        .on_action("button::press", move |cx| press(cx))
        .access(access)
}

fn kind_word(kind: RowKind) -> &'static str {
    match kind {
        RowKind::Context => "unchanged",
        RowKind::Added => "added",
        RowKind::Removed => "removed",
    }
}

/// The diff of `model` as a view: header with counts, Wrap toggle, Side by side toggle, and hunk
/// navigation; the left `"Changes"` list (with changed-fragment previews); and wrapped/word-marked
/// lines on the right.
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
    let (mode, wrap, expanded) = cx.read(&handles.state, |s| (s.mode, s.wrap, s.expanded.clone()));
    let logical_rows = model.rows(mode, &expanded);
    let (added, removed) = model.stats();

    let wide = cx.rect_of(id).is_none_or(|r| r.w >= HUNK_LIST_MIN_VIEW);
    let body_w = cx
        .rect_of(id.with("body"))
        .map(|r| r.w)
        .or_else(|| cx.rect_of(id).map(|r| if wide { (r.w - HUNK_LIST_WIDTH - 1.0).max(200.0) } else { r.w }))
        .unwrap_or(800.0);
    let code_style = t.code_text().line_height(16.0);
    let char_w = (cx.text.shape("MMMMMMMMMM", &code_style, None).width / 10.0).max(6.0);
    let max_cols = match mode {
        DiffMode::Unified => ((body_w - 2.0 * NUMBER_WIDTH - 14.0 - 20.0).max(120.0) / char_w).floor() as usize,
        DiffMode::Split => {
            let half = (body_w - 1.0) * 0.5;
            ((half - NUMBER_WIDTH - 14.0 - 16.0).max(80.0) / char_w).floor() as usize
        }
    }
    .max(16);

    let visual_rows = expand_visual_rows(model, &logical_rows, wrap, max_cols);

    // Keep hunk selection and jump target synchronized against visual rows.
    if n_hunks > 0 && cx.read(&handles.state, |s| s.current) >= n_hunks {
        cx.update(&handles.state, |s, _| s.goto(n_hunks - 1));
    }
    let (current, listed, jump) = cx.read(&handles.state, |s| (s.current, s.listed, s.jump));
    let selected = cx.read(&handles.hunks, |l| l.selected);
    if selected != listed && selected.is_some() {
        let to = selected.unwrap_or(0).min(n_hunks.saturating_sub(1));
        cx.update(&handles.state, |s, _| {
            s.listed = selected;
            s.goto(to);
        });
    } else if Some(current) != selected && n_hunks > 0 {
        cx.update(&handles.hunks, |l, _| {
            l.selected = Some(current.min(n_hunks - 1));
            l.scroll.reveal(current, row_h * 2.0);
        });
        cx.update(&handles.state, |s, _| s.listed = Some(current));
    }
    if let Some(h) = jump {
        let at = visual_rows.iter().position(|r| matches!(r, VisualRow::Hunk(x) if *x == h)).unwrap_or(0);
        cx.update(&handles.state, |s, _| {
            let content = visual_rows.len() as f32 * row_h;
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
        let wrap_btn = chip(cx, id.with("wrap"), "Wrap", Some(wrap), move |cx| {
            cx.update(&st, |s, _| s.wrap = !s.wrap);
        });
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
            .px(layout::TEXT_INSET)
            .h(t.bar_height())
            .no_shrink()
            .child(
                div()
                    .row()
                    .grow(1.0)
                    .clip()
                    .gap(8.0)
                    .items_center()
                    .child(text(title, t.code_text().line_height(16.0), t.text))
                    .child(text(summary, t.ui_text(), t.text_muted).no_shrink()),
            )
            .child(previous)
            .child(next)
            .child(wrap_btn)
            .child(switch)
    };

    let body: Element = if n_hunks == 0 {
        div()
            .col()
            .p(layout::TEXT_INSET)
            .child(text("The two sides are the same.", t.ui_text(), t.text_muted))
            .access(Access::new(Role::Status).label("No differences"))
    } else {
        let count = visual_rows.len();
        let content = count as f32 * row_h;
        let scroll = cx.read(&st, |s| s.scroll);
        let offset = scroll.offset.clamp(0.0, scroll.max(content));
        let (first_vis, last_vis) = if scroll.viewport > 0.0 {
            let f = (offset / row_h).floor().max(0.0) as usize;
            let l = (((offset + scroll.viewport) / row_h).ceil() as usize + 1).min(count);
            (f.min(count), l)
        } else {
            (0, count.min(60))
        };

        let mut built_rows = Vec::with_capacity(last_vis.saturating_sub(first_vis) + 2);
        if first_vis > 0 {
            built_rows.push(div().h(first_vis as f32 * row_h).no_shrink());
        }
        for (i, vrow) in visual_rows.iter().enumerate().take(last_vis).skip(first_vis) {
            built_rows.push(visual_row_element(cx, id, model, vrow, i, count, actions, handles));
        }
        if last_vis < count {
            built_rows.push(div().h((count - last_vis) as f32 * row_h).no_shrink());
        }

        let st_scroll = st;
        let st_layout = st;
        let mut lines = div()
            .id(id.with("rows"))
            .col()
            .clip()
            .grow(1.0)
            .h_full()
            .child(div().col().w_full().no_shrink().mt(-offset).children(built_rows))
            .on_scroll(move |cx, _dx, dy| {
                cx.update(&st_scroll, |s, _| s.scroll.scroll_by(dy, content));
            })
            .on_layout(move |cx, rect| {
                let known = cx.read(&st_layout, |s| s.scroll.viewport);
                if (known - rect.h).abs() > 0.5 {
                    cx.update(&st_layout, |s, _| s.scroll.viewport = rect.h);
                }
            })
            .access(Access::new(Role::List).label("Lines of the diff").size_of_set(count));
        if content > scroll.viewport && scroll.viewport > 0.0 {
            let thumb = (scroll.viewport * scroll.viewport / content).max(24.0);
            let top =
                if scroll.max(content) > 0.0 { offset / scroll.max(content) * (scroll.viewport - thumb) } else { 0.0 };
            lines = lines.child(div().absolute_right(1.0, top).w(4.0).h(thumb).bg(t.scroll_thumb).hit_transparent());
        }

        let (up, down, page_up, page_down, top, bottom) = (st, st, st, st, st, st);
        let page = ((scroll.viewport / row_h) as isize - 1).max(1) as f32;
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
                            .px(layout::TEXT_INSET)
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

#[allow(clippy::too_many_arguments)]
fn visual_row_element(
    cx: &Cx,
    id: Id,
    model: &DiffModel,
    row: &VisualRow,
    index: usize,
    count: usize,
    actions: &[HunkAction],
    handles: &DiffHandles,
) -> Element {
    let t = &cx.theme;
    let row_h = t.row_height();
    let added_bg = t.cue.faded(0.16);
    let removed_bg = t.note.faded(0.16);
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
        VisualRow::Hunk(h) => {
            let h = *h;
            let mut bar = div()
                .row()
                .items_center()
                .gap(6.0)
                .h(row_h)
                .px(8.0)
                .bg(t.paper)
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
        VisualRow::Fold { gap, lines } => {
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
        VisualRow::Unified { kind, old, new, range, prefix_ellipsis, continuation } => {
            let (line, spans, marks) = match (kind, old, new) {
                (RowKind::Removed, Some(o), _) => side(model, true, *o),
                (_, _, Some(n)) => side(model, false, *n),
                (_, Some(o), None) => side(model, true, *o),
                _ => (String::new(), &[][..], &[][..]),
            };
            let (bg, marker, marker_color, mark_bg) = tint(t, *kind, added_bg, removed_bg);
            let shown_marker = if *continuation { "\u{21aa}" } else { marker };
            let shown_marker_color = if *continuation { t.text_muted } else { marker_color };
            let content = code_chunk(cx, &line, range.clone(), *prefix_ellipsis, spans, marks, mark_bg);
            let label = if *continuation {
                let slice: String = line.chars().skip(range.start).take(range.len()).collect();
                format!("{} (continued): {slice}", kind_word(*kind))
            } else {
                format!("{}: {line}", kind_word(*kind))
            };
            let e = div()
                .row()
                .items_center()
                .h(row_h)
                .w_full()
                .bg(bg)
                .clip()
                .child(number(if *continuation { None } else { *old }))
                .child(number(if *continuation { None } else { *new }))
                .child(text(shown_marker, t.code_text().line_height(16.0), shown_marker_color).w(14.0).no_shrink())
                .child(content);
            item(e, label)
        }
        VisualRow::Split { left, right, continuation } => {
            let half = |cell: &Option<SplitSideChunk>, old_side: bool| -> (Element, String) {
                match cell {
                    Some(c) => {
                        let (text_line, spans, marks) = side(model, old_side, c.line);
                        let (bg, marker, marker_color, mark_bg) = tint(t, c.kind, added_bg, removed_bg);
                        let shown_marker = if c.continuation { "\u{21aa}" } else { marker };
                        let shown_marker_color = if c.continuation { t.text_muted } else { marker_color };
                        let label = if c.continuation {
                            let slice: String = text_line.chars().skip(c.range.start).take(c.range.len()).collect();
                            format!("{} (continued): {slice}", kind_word(c.kind))
                        } else {
                            format!("{}: {text_line}", kind_word(c.kind))
                        };
                        let content =
                            code_chunk(cx, &text_line, c.range.clone(), c.prefix_ellipsis, spans, marks, mark_bg);
                        let e = div()
                            .row()
                            .items_center()
                            .h(row_h)
                            .grow(1.0)
                            .w(0.0)
                            .bg(bg)
                            .clip()
                            .child(number((!c.continuation).then_some(c.line)))
                            .child(
                                text(shown_marker, t.code_text().line_height(16.0), shown_marker_color)
                                    .w(14.0)
                                    .no_shrink(),
                            )
                            .child(content);
                        (e, label)
                    }
                    None => (div().row().h(row_h).grow(1.0).w(0.0).bg(t.paper.faded(0.5)), String::new()),
                }
            };
            let (l, ll) = half(left, true);
            let (r, rl) = half(right, false);
            let _ = continuation;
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

fn tint(t: &Theme, kind: RowKind, added: Color, removed: Color) -> (Color, &'static str, Color, Color) {
    match kind {
        RowKind::Context => (Color::TRANSPARENT, " ", t.text_muted, Color::TRANSPARENT),
        RowKind::Added => (added, "+", t.cue, t.cue.faded(0.45)),
        RowKind::Removed => (removed, "\u{2212}", t.note, t.note.faded(0.45)),
    }
}

fn code_chunk(
    cx: &Cx,
    line: &str,
    range: Range<usize>,
    prefix_ellipsis: bool,
    spans: &[(Range<usize>, Color)],
    marks: &[Range<usize>],
    mark_bg: Color,
) -> Element {
    let t = &cx.theme;
    let style = t.code_text().line_height(16.0);
    let mut row = div().row().items_center().no_shrink();
    if prefix_ellipsis {
        row = row.child(text("\u{2026}", style.clone(), t.text_muted).pr(2.0));
    }
    for s in segments_in_range(line, range, spans, marks, t.text) {
        let piece = text(s.text, style.clone(), s.color);
        row = row.child(if s.marked { div().bg(mark_bg).child(piece) } else { div().child(piece) });
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_diff_highlights_whole_changed_word_in_long_markdown_table_row() {
        let old = "| REQ-042 | Agent UI control | Support keyboard-equivalent actions through taco-present MCP tools without pixel coordinates | team-editor | draft |";
        let new = "| REQ-042 | Agent UI control | Support keyboard-equivalent actions through taco-present MCP tools without pixel coordinates | team-editor | published |";

        let (om, nm) = word_diff_line(old, new);
        assert_eq!(om.len(), 1);
        assert_eq!(nm.len(), 1);
        let old_chars: Vec<char> = old.chars().collect();
        let new_chars: Vec<char> = new.chars().collect();
        assert_eq!(old_chars[om[0].clone()].iter().collect::<String>(), "draft");
        assert_eq!(new_chars[nm[0].clone()].iter().collect::<String>(), "published");
    }

    #[test]
    fn preview_shows_changed_fragment_for_long_line_and_line_start_for_short_line() {
        let short = DiffModel::new("fn main() {\n}\n", "xfn main() {\n}\n");
        assert_eq!(short.preview(0), "xfn main() {");

        let long_old = "| ID | Title | Detailed description spanning well over a hundred characters so the changed status cell sits far past column 120 | owner: team-b | draft |\n";
        let long_new = "| ID | Title | Detailed description spanning well over a hundred characters so the changed status cell sits far past column 120 | owner: team-b | published |\n";
        let long = DiffModel::new(long_old, long_new);
        let p = long.preview(0);
        assert!(p.starts_with('\u{2026}'), "expected leading ellipsis, got: {p}");
        assert!(p.contains("published"), "expected changed fragment in preview, got: {p}");
        assert!(!p.starts_with("| ID |"), "should not show unchanged start of long line, got: {p}");
    }

    #[test]
    fn wrap_line_ranges_splits_long_lines_preserving_every_character() {
        let line = "| REQ-042 | Agent UI control | Support keyboard-equivalent actions through taco-present MCP tools | published |";
        let chunks = wrap_line_ranges(line, 40);
        assert!(chunks.len() >= 3, "expected >=3 wrapped chunks, got {}", chunks.len());
        let chars: Vec<char> = line.chars().collect();
        let mut rebuilt = String::new();
        for c in &chunks {
            assert!(c.len() <= 40, "chunk exceeded 40 chars: {:?}", c);
            rebuilt.extend(&chars[c.clone()]);
        }
        assert_eq!(rebuilt, line);
    }

    #[test]
    fn unwrapped_window_shifts_changed_tail_into_view() {
        let line = "| col1 | col2 | very long unchanged prefix padding to push the changed token far to the right edge | published |";
        let idx = line.find("published").unwrap();
        let marks: Vec<Range<usize>> = std::iter::once(idx..(idx + "published".len())).collect();
        let (range, ellipsis) = unwrapped_window(line, &marks, 50);
        assert!(ellipsis);
        assert!(range.start <= idx && idx < range.end);
    }
}
