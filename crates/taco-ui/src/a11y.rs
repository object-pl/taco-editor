//! Accessibility: every widget describes itself with an [`Access`], the UI turns the laid out tree
//! into an AccessKit `TreeUpdate`, and [`A11yTree`] lets tests ask that tree questions (spec 5.1:
//! a widget without a node fails review and tests).

use std::collections::HashMap;

use accesskit::{
    Action, Live, Node, NodeId, Orientation, Role, TextDirection, TextPosition, TextSelection, Toggled, TreeId,
    TreeInfo, TreeUpdate,
};

use crate::element::Id;
use crate::layout::Laid;

/// What a widget tells assistive technology about itself.
#[derive(Clone, Debug)]
pub struct Access {
    pub role: Role,
    pub label: Option<String>,
    pub value: Option<String>,
    pub description: Option<String>,
    pub placeholder: Option<String>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    /// The element opens a menu (a menu item with a submenu).
    pub has_popup: bool,
    pub toggled: Option<bool>,
    pub disabled: bool,
    pub read_only: bool,
    pub modal: bool,
    pub hidden: bool,
    pub level: Option<usize>,
    pub position_in_set: Option<(usize, usize)>,
    pub size_of_set: Option<usize>,
    pub live: Option<Live>,
    pub orientation: Option<Orientation>,
    /// Current, minimum and maximum of a slider-like control.
    pub numeric: Option<(f64, f64, f64)>,
    /// The child that is "current" while focus stays on this node (list, tree, menu).
    pub active_descendant: Option<Id>,
    /// Text content as a run, with the selection (anchor, focus) in characters.
    pub text_run: Option<(String, (usize, usize))>,
    /// The lines of a multi-line text area, one text run each, with the selection.
    pub text_lines: Option<TextLines>,
    pub shortcut: Option<String>,
}

/// One line of a text area, as a text run: what a screen reader moves through by character,
/// word and line.
#[derive(Clone, Debug)]
pub struct TextLine {
    /// Zero-based line number in the document.
    pub number: usize,
    /// Char offset of the first char of the line in the document.
    pub start: usize,
    /// The text without its line break.
    pub text: String,
    /// The line break after the text (`"\n"` or `"\r\n"`), empty on the last line of the document.
    pub breaks: String,
    /// Top and height in logical pixels, relative to the top of the text area.
    pub top: f32,
    pub height: f32,
}

impl TextLine {
    /// Chars of the run: the text and its line break.
    pub fn chars(&self) -> usize {
        self.text.chars().count() + self.breaks.chars().count()
    }
}

/// The lines of a text area that are exposed (a window around the visible lines and the caret)
/// and the selection as char offsets of the document. The line numbers of the gutter are not
/// part of any run, so a screen reader never reads them as content.
#[derive(Clone, Debug)]
pub struct TextLines {
    pub lines: Vec<TextLine>,
    /// A char put before the line break of a line that has text and a break, so that the char after
    /// the caret at the end of the line is not the break itself (NVDA says "line feed" for it). The
    /// columns of a run then differ from the document's by one after the end of the text.
    pub filler: Option<char>,
    pub anchor: usize,
    pub focus: usize,
    /// Left edge of the text and the width of one cell, in logical pixels.
    pub left: f32,
    pub cell: f32,
}

impl TextLines {
    /// The line (index into `lines`) and the column in chars an offset of the document stands
    /// for. An offset outside the exposed window is clamped to its nearest end.
    pub fn locate(&self, offset: usize) -> (usize, usize) {
        let Some(last) = self.lines.len().checked_sub(1) else { return (0, 0) };
        for (i, l) in self.lines.iter().enumerate() {
            if offset < l.start {
                return (i, 0);
            }
            let end = l.start + l.chars();
            // The start of the next line is the end of this one: the offset belongs to the next.
            if offset < end || (i == last && offset <= end) {
                return (i, self.run_column(l, offset - l.start));
            }
        }
        (last, self.run_column(&self.lines[last], self.lines[last].chars()))
    }

    /// The chars of the run of a line: its text, the filler when there is one, and the line break.
    pub fn run_chars(&self, line: &TextLine) -> Vec<char> {
        let mut chars: Vec<char> = line.text.chars().collect();
        if self.has_filler(line) {
            chars.extend(self.filler);
        }
        chars.extend(line.breaks.chars());
        chars
    }

    fn has_filler(&self, line: &TextLine) -> bool {
        self.filler.is_some() && !line.text.is_empty() && !line.breaks.is_empty()
    }

    /// The column in the run of a column of the document's line.
    fn run_column(&self, line: &TextLine, column: usize) -> usize {
        if self.has_filler(line) && column > line.text.chars().count() { column + 1 } else { column }
    }

    /// The offset in the document of a column of the run of a line.
    pub fn offset(&self, line: usize, column: usize) -> usize {
        let Some(l) = self.lines.get(line) else { return 0 };
        let text = l.text.chars().count();
        let column = if self.has_filler(l) && column > text { (column - 1).max(text) } else { column };
        l.start + column.min(l.chars())
    }
}

/// Where the words of `text` start, in chars: a word is a run of letters, digits and underscores,
/// or a run of other symbols, together with the white space after it; white space at the start
/// is a word of its own. These are the stops of Ctrl+Left and Ctrl+Right in a screen reader. A
/// run keeps starts in a byte, so a start after the 255th char is not listed.
pub fn word_starts(text: &str) -> Vec<u8> {
    all_word_starts(text).into_iter().map_while(|i| u8::try_from(i).ok()).collect()
}

/// Like [`word_starts`], without the limit of a byte.
fn all_word_starts(text: &str) -> Vec<usize> {
    #[derive(PartialEq, Clone, Copy)]
    enum Class {
        Word,
        Symbol,
        Space,
    }
    let class = |c: char| {
        if c.is_alphanumeric() || c == '_' {
            Class::Word
        } else if c.is_whitespace() {
            Class::Space
        } else {
            Class::Symbol
        }
    };
    let mut starts = Vec::new();
    let mut previous: Option<Class> = None;
    for (i, c) in text.chars().enumerate() {
        let now = class(c);
        let joins = match (previous, now) {
            (None, _) => false,
            // White space ends the word before it, and a run of it stays together.
            (Some(_), Class::Space) => true,
            (Some(Class::Space), _) => false,
            (Some(a), b) => a == b,
        };
        if !joins {
            starts.push(i);
        }
        previous = Some(now);
    }
    starts
}

impl Access {
    pub fn new(role: Role) -> Access {
        Access {
            role,
            label: None,
            value: None,
            description: None,
            placeholder: None,
            selected: None,
            expanded: None,
            has_popup: false,
            toggled: None,
            disabled: false,
            read_only: false,
            modal: false,
            hidden: false,
            level: None,
            position_in_set: None,
            size_of_set: None,
            live: None,
            orientation: None,
            numeric: None,
            active_descendant: None,
            text_run: None,
            text_lines: None,
            shortcut: None,
        }
    }

    pub fn label(mut self, s: impl Into<String>) -> Self {
        self.label = Some(s.into());
        self
    }

    pub fn value(mut self, s: impl Into<String>) -> Self {
        self.value = Some(s.into());
        self
    }

    pub fn description(mut self, s: impl Into<String>) -> Self {
        self.description = Some(s.into());
        self
    }

    pub fn placeholder(mut self, s: impl Into<String>) -> Self {
        self.placeholder = Some(s.into());
        self
    }

    pub fn selected(mut self, on: bool) -> Self {
        self.selected = Some(on);
        self
    }

    pub fn expanded(mut self, on: bool) -> Self {
        self.expanded = Some(on);
        self
    }

    /// The element opens a menu: a menu item with a submenu. Pair it with [`Access::expanded`].
    pub fn has_popup(mut self) -> Self {
        self.has_popup = true;
        self
    }

    pub fn toggled(mut self, on: bool) -> Self {
        self.toggled = Some(on);
        self
    }

    pub fn disabled(mut self) -> Self {
        self.disabled = true;
        self
    }

    pub fn modal(mut self) -> Self {
        self.modal = true;
        self
    }

    pub fn hidden(mut self) -> Self {
        self.hidden = true;
        self
    }

    pub fn level(mut self, level: usize) -> Self {
        self.level = Some(level);
        self
    }

    /// 1-based position of this item and the size of its set.
    pub fn position(mut self, position: usize, of: usize) -> Self {
        self.position_in_set = Some((position, of));
        self
    }

    pub fn size_of_set(mut self, n: usize) -> Self {
        self.size_of_set = Some(n);
        self
    }

    pub fn live(mut self, live: Live) -> Self {
        self.live = Some(live);
        self
    }

    pub fn orientation(mut self, o: Orientation) -> Self {
        self.orientation = Some(o);
        self
    }

    pub fn numeric(mut self, value: f64, min: f64, max: f64) -> Self {
        self.numeric = Some((value, min, max));
        self
    }

    pub fn active_descendant(mut self, id: Id) -> Self {
        self.active_descendant = Some(id);
        self
    }

    /// The text of an edit field and its selection in characters; `anchor == focus` is a caret.
    pub fn text_run(mut self, text: impl Into<String>, anchor: usize, focus: usize) -> Self {
        self.text_run = Some((text.into(), (anchor, focus)));
        self
    }

    /// The lines of a multi-line text area; they replace the single run of [`Access::text_run`].
    pub fn text_lines(mut self, lines: TextLines) -> Self {
        self.text_lines = Some(lines);
        self
    }

    pub fn read_only(mut self, on: bool) -> Self {
        self.read_only = on;
        self
    }

    pub fn shortcut(mut self, keys: impl Into<String>) -> Self {
        self.shortcut = Some(keys.into());
        self
    }
}

/// The id of the window node.
const ROOT: NodeId = NodeId(1);

fn mix(a: u64, b: u64) -> u64 {
    let mut h = a ^ 0x9e3779b97f4a7c15u64.wrapping_mul(b.wrapping_add(1));
    h = h.wrapping_mul(0xff51afd7ed558ccd);
    h ^ (h >> 32)
}

/// A run keeps the start of each word in a byte, so a line longer than that is exposed as
/// several runs of at most this many chars, linked as one visual line.
const RUN_CHARS: usize = 200;

/// The char ranges of the runs a line is exposed as: one run for a line a byte can address, else
/// pieces of at most [`RUN_CHARS`] that start at a word, so that no word is cut in two.
fn run_ranges(text: &[char]) -> Vec<std::ops::Range<usize>> {
    if text.len() <= 255 {
        return std::iter::once(0..text.len()).collect();
    }
    let starts = all_word_starts(&text.iter().collect::<String>());
    let mut ranges = Vec::new();
    let mut from = 0;
    while from < text.len() {
        let limit = from + RUN_CHARS;
        let to = if limit >= text.len() {
            text.len()
        } else {
            starts.iter().copied().rfind(|&s| s > from && s <= limit).unwrap_or(limit)
        };
        ranges.push(from..to);
        from = to;
    }
    ranges
}

/// The id of a text run under the node `parent`: the chunk of a line of a text area, or the
/// only run of a single-line field.
fn run_node_id(parent: u64, line: Option<(usize, usize)>) -> NodeId {
    match line {
        Some((n, chunk)) => NodeId(mix(mix(mix(parent, 0x7e48), n as u64), chunk as u64)),
        None => NodeId(mix(parent, 0x7e47)),
    }
}

fn text_run_node(text: &str) -> Node {
    let mut run = Node::new(Role::TextRun);
    run.set_value(text);
    run.set_character_lengths(text.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
    run.set_word_starts(word_starts(text));
    run.set_text_direction(TextDirection::LeftToRight);
    run
}

/// The selection an assistive technology asked for, as char offsets in the text of the node at
/// `index`: the document for a text area, the field's text for a single-line field.
pub(crate) fn requested_selection(laid: &Laid, index: usize, request: &TextSelection) -> Option<(usize, usize)> {
    let (ids, _) = node_ids(laid);
    let access = laid.nodes[index].access.as_ref()?;
    let parent = ids[index];
    let resolve = |p: &TextPosition| -> Option<usize> {
        if let Some(lines) = &access.text_lines {
            for (at, line) in lines.lines.iter().enumerate() {
                let text: Vec<char> = lines.run_chars(line);
                for (k, range) in run_ranges(&text).into_iter().enumerate() {
                    if run_node_id(parent, Some((line.number, k))) == p.node {
                        return Some(lines.offset(at, range.start + p.character_index));
                    }
                }
            }
            None
        } else if let Some((text, _)) = &access.text_run {
            (run_node_id(parent, None) == p.node).then(|| p.character_index.min(text.chars().count()))
        } else {
            None
        }
    };
    Some((resolve(&request.anchor)?, resolve(&request.focus)?))
}

/// The laid out node an accessibility node id stands for.
pub(crate) fn find_node(laid: &Laid, id: NodeId) -> Option<usize> {
    let (ids, order) = node_ids(laid);
    order.into_iter().find(|&i| ids[i] == id.0 && laid.nodes[i].access.is_some())
}

/// A node id for every laid out node, from its element id or its place in the tree, and the
/// nodes in tree order.
fn node_ids(laid: &Laid) -> (Vec<u64>, Vec<usize>) {
    let mut ids: Vec<u64> = vec![0; laid.nodes.len()];
    let mut order = Vec::with_capacity(laid.nodes.len());
    if let Some(&main) = laid.roots.first() {
        let mut stack = vec![(main, ROOT.0)];
        while let Some((i, parent_id)) = stack.pop() {
            let node = &laid.nodes[i];
            let position = node.parent.map_or(0, |p| laid.nodes[p].children.iter().position(|&c| c == i).unwrap_or(0));
            ids[i] = match node.id {
                Some(id) => id.0 | 2,
                None => mix(parent_id, position as u64),
            };
            order.push(i);
            for &c in node.children.iter().rev() {
                stack.push((c, ids[i]));
            }
        }
    }
    (ids, order)
}

/// Builds the accessibility tree of a laid out UI. Positions are scaled to physical pixels.
pub(crate) fn build(laid: &Laid, focus: Option<usize>, scale: f64, title: &str) -> TreeUpdate {
    let (ids, order) = node_ids(laid);
    // The nearest ancestor with an accessibility node, per node.
    let mut accessible_parent: Vec<Option<usize>> = vec![None; laid.nodes.len()];
    for &i in &order {
        let node = &laid.nodes[i];
        accessible_parent[i] =
            node.parent.and_then(|p| if laid.nodes[p].access.is_some() { Some(p) } else { accessible_parent[p] });
    }
    let mut children: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    for &i in &order {
        if laid.nodes[i].access.is_some() {
            children.entry(accessible_parent[i]).or_default().push(i);
        }
    }

    let mut nodes: Vec<(NodeId, Node)> = Vec::new();
    for &i in &order {
        let laid_node = &laid.nodes[i];
        let Some(access) = &laid_node.access else { continue };
        let id = NodeId(ids[i]);
        let mut n = Node::new(access.role);
        let r = laid_node.rect;
        n.set_bounds(accesskit::Rect {
            x0: r.x as f64 * scale,
            y0: r.y as f64 * scale,
            x1: r.right() as f64 * scale,
            y1: r.bottom() as f64 * scale,
        });
        if let Some(s) = &access.label {
            // A live region is read from its name: UI Automation raises its live region event when
            // the name changes, not when the value does, and TalkBack reads the content description.
            // So the text of a live region that has a label is part of its name ("Task status: running").
            let live = access.live.is_some_and(|l| l != Live::Off);
            match &access.value {
                Some(v) if live && !v.is_empty() => n.set_label(format!("{s}: {v}")),
                _ => n.set_label(s.as_str()),
            }
        }
        if let Some(s) = &access.value {
            n.set_value(s.as_str());
        }
        if let Some(s) = &access.description {
            n.set_description(s.as_str());
        }
        if let Some(s) = &access.placeholder {
            n.set_placeholder(s.as_str());
        }
        if let Some(s) = &access.shortcut {
            n.set_keyboard_shortcut(s.as_str());
        }
        if let Some(b) = access.selected {
            n.set_selected(b);
        }
        if let Some(b) = access.expanded {
            n.set_expanded(b);
        }
        if access.has_popup {
            n.set_has_popup(accesskit::HasPopup::Menu);
        }
        if let Some(b) = access.toggled {
            n.set_toggled(if b { Toggled::True } else { Toggled::False });
        }
        if access.disabled {
            n.set_disabled();
        }
        if access.read_only {
            n.set_read_only();
        }
        if access.modal {
            n.set_modal();
        }
        if access.hidden {
            n.set_hidden();
        }
        if let Some(l) = access.level {
            n.set_level(l);
        }
        if let Some((p, of)) = access.position_in_set {
            n.set_position_in_set(p);
            n.set_size_of_set(of);
        }
        if let Some(of) = access.size_of_set {
            n.set_size_of_set(of);
        }
        if let Some(l) = access.live {
            n.set_live(l);
        }
        if let Some(o) = access.orientation {
            n.set_orientation(o);
        }
        if let Some((v, lo, hi)) = access.numeric {
            n.set_numeric_value(v);
            n.set_min_numeric_value(lo);
            n.set_max_numeric_value(hi);
        }
        if let Some(d) = access.active_descendant {
            n.set_active_descendant(NodeId(d.0 | 2));
        }
        if laid_node.behavior.focusable {
            n.add_action(Action::Focus);
        }
        if laid_node.behavior.on_click.is_some() {
            n.add_action(Action::Click);
        }
        if laid_node.behavior.on_set_selection.is_some() {
            n.add_action(Action::SetTextSelection);
        }
        let mut child_ids: Vec<NodeId> =
            children.get(&Some(i)).map(|v| v.iter().map(|&c| NodeId(ids[c])).collect()).unwrap_or_default();
        if let Some(lines) = &access.text_lines {
            let (a, f) = (lines.locate(lines.anchor), lines.locate(lines.focus));
            for line in &lines.lines {
                let text: Vec<char> = lines.run_chars(line);
                let ranges = run_ranges(&text);
                let ids_of: Vec<NodeId> =
                    (0..ranges.len()).map(|k| run_node_id(ids[i], Some((line.number, k)))).collect();
                for (k, range) in ranges.iter().enumerate() {
                    let chunk: String = text[range.clone()].iter().collect();
                    let mut run = text_run_node(&chunk);
                    let (x0, y0) = (r.x + lines.left + range.start as f32 * lines.cell, r.y + line.top);
                    run.set_bounds(accesskit::Rect {
                        x0: x0 as f64 * scale,
                        y0: y0 as f64 * scale,
                        x1: r.right().max(x0) as f64 * scale,
                        y1: (y0 + line.height) as f64 * scale,
                    });
                    // Where each char sits in its run, for bounding rectangles (magnifier, mouse).
                    let (mut positions, mut widths, mut at) = (Vec::new(), Vec::new(), 0.0f32);
                    for &c in &text[range.clone()] {
                        let cells = match c {
                            '\t' => 4.0,
                            '\n' | '\r' => 0.0,
                            c if Some(c) == lines.filler => 0.0,
                            c => unicode_width::UnicodeWidthChar::width(c).unwrap_or(1).max(1) as f32,
                        };
                        positions.push(at * lines.cell * scale as f32);
                        widths.push(cells * lines.cell * scale as f32);
                        at += cells;
                    }
                    run.set_character_positions(positions);
                    run.set_character_widths(widths);
                    if k > 0 {
                        run.set_previous_on_line(ids_of[k - 1]);
                    }
                    if k + 1 < ids_of.len() {
                        run.set_next_on_line(ids_of[k + 1]);
                    }
                    nodes.push((ids_of[k], run));
                    child_ids.push(ids_of[k]);
                }
            }
            // The run and the column in it for a line and a column of the line.
            let position = |(line, column): (usize, usize)| {
                let l = &lines.lines[line];
                let chars: Vec<char> = lines.run_chars(l);
                let ranges = run_ranges(&chars);
                let k = ranges.iter().position(|r| column < r.end).unwrap_or(ranges.len() - 1);
                TextPosition {
                    node: run_node_id(ids[i], Some((l.number, k))),
                    character_index: column.saturating_sub(ranges[k].start),
                }
            };
            if !lines.lines.is_empty() {
                n.set_text_selection(TextSelection { anchor: position(a), focus: position(f) });
            }
        } else if let Some((text, (anchor, focus_at))) = &access.text_run {
            let run_id = run_node_id(ids[i], None);
            let mut run = text_run_node(text);
            run.set_bounds(accesskit::Rect {
                x0: r.x as f64 * scale,
                y0: r.y as f64 * scale,
                x1: r.right() as f64 * scale,
                y1: r.bottom() as f64 * scale,
            });
            nodes.push((run_id, run));
            child_ids.push(run_id);
            n.set_text_selection(TextSelection {
                anchor: TextPosition { node: run_id, character_index: *anchor },
                focus: TextPosition { node: run_id, character_index: *focus_at },
            });
        }
        n.set_children(child_ids);
        nodes.push((id, n));
    }

    let mut root = Node::new(Role::Window);
    root.set_label(title);
    root.set_children(
        children.get(&None).map(|v| v.iter().map(|&c| NodeId(ids[c])).collect::<Vec<_>>()).unwrap_or_default(),
    );
    nodes.push((ROOT, root));

    let focus = focus.filter(|&f| laid.nodes[f].access.is_some()).map_or(ROOT, |f| NodeId(ids[f]));
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo { root: ROOT, toolkit_name: Some("taco-ui".into()), toolkit_version: None }),
        tree_id: TreeId::ROOT,
        focus,
    }
}

/// A queryable copy of an accessibility tree, for tests and tools.
pub struct A11yTree {
    nodes: HashMap<NodeId, Node>,
    root: NodeId,
    focus: NodeId,
    update: TreeUpdate,
}

/// One node of an [`A11yTree`].
#[derive(Clone, Copy)]
pub struct A11yNode<'a> {
    tree: &'a A11yTree,
    id: NodeId,
}

impl A11yTree {
    pub fn new(update: TreeUpdate) -> A11yTree {
        let root = update.tree.as_ref().map_or(ROOT, |t| t.root);
        A11yTree {
            nodes: update.nodes.iter().map(|(i, n)| (*i, n.clone())).collect(),
            root,
            focus: update.focus,
            update,
        }
    }

    /// The raw update, as an AccessKit adapter takes it.
    pub fn update(&self) -> &TreeUpdate {
        &self.update
    }

    pub fn root(&self) -> A11yNode<'_> {
        A11yNode { tree: self, id: self.root }
    }

    /// The node with this id, if the tree has it.
    pub fn node(&self, id: NodeId) -> Option<A11yNode<'_>> {
        self.nodes.contains_key(&id).then_some(A11yNode { tree: self, id })
    }

    /// The actions the node offers to assistive technology (`click`, `focus`, `set_text_selection`).
    pub fn actions_of(&self, id: NodeId) -> Vec<&'static str> {
        let Some(n) = self.nodes.get(&id) else { return Vec::new() };
        [
            (Action::Click, "click"),
            (Action::Focus, "focus"),
            (Action::SetTextSelection, "set_text_selection"),
            (Action::ScrollIntoView, "scroll_into_view"),
        ]
        .into_iter()
        .filter(|(a, _)| n.supports_action(*a))
        .map(|(_, name)| name)
        .collect()
    }

    pub fn focused(&self) -> A11yNode<'_> {
        A11yNode { tree: self, id: self.focus }
    }

    /// Every node, parents before children, in reading order.
    pub fn all(&self) -> Vec<A11yNode<'_>> {
        let mut out = Vec::new();
        let mut stack = vec![self.root];
        while let Some(id) = stack.pop() {
            out.push(A11yNode { tree: self, id });
            if let Some(n) = self.nodes.get(&id) {
                for &c in n.children().iter().rev() {
                    stack.push(c);
                }
            }
        }
        out
    }

    pub fn by_role(&self, role: Role) -> Vec<A11yNode<'_>> {
        self.all().into_iter().filter(|n| n.role() == role).collect()
    }

    pub fn by_label(&self, label: &str) -> Vec<A11yNode<'_>> {
        self.all().into_iter().filter(|n| n.label() == Some(label)).collect()
    }

    pub fn find(&self, role: Role, label: &str) -> Option<A11yNode<'_>> {
        self.all().into_iter().find(|n| n.role() == role && n.label() == Some(label))
    }

    /// Like [`A11yTree::find`], but panics with the whole tree when the node is missing.
    pub fn expect(&self, role: Role, label: &str) -> A11yNode<'_> {
        self.find(role, label)
            .unwrap_or_else(|| panic!("no {role:?} labelled {label:?} in the accessibility tree:\n{}", self.dump()))
    }

    /// An indented outline: role, label, value and the states that are set.
    pub fn dump(&self) -> String {
        fn walk(tree: &A11yTree, id: NodeId, depth: usize, out: &mut String) {
            let Some(n) = tree.nodes.get(&id) else {
                out.push_str(&format!("{}<missing {:?}>\n", "  ".repeat(depth), id));
                return;
            };
            out.push_str(&"  ".repeat(depth));
            out.push_str(&format!("{:?}", n.role()));
            if let Some(l) = n.label() {
                out.push_str(&format!(" {l:?}"));
            }
            if let Some(v) = n.value() {
                out.push_str(&format!(" value={v:?}"));
            }
            if n.is_selected() == Some(true) {
                out.push_str(" selected");
            }
            if let Some(e) = n.is_expanded() {
                out.push_str(if e { " expanded" } else { " collapsed" });
            }
            if n.has_popup().is_some() {
                out.push_str(" haspopup");
            }
            if let Some(t) = n.toggled() {
                out.push_str(&format!(" {t:?}"));
            }
            if let Some(l) = n.level() {
                out.push_str(&format!(" level={l}"));
            }
            if id == tree.focus {
                out.push_str(" (focus)");
            }
            out.push('\n');
            for &c in n.children() {
                walk(tree, c, depth + 1, out);
            }
        }
        let mut s = String::new();
        walk(self, self.root, 0, &mut s);
        s
    }

    /// What a screen reader user would trip over, as sentences; empty when the tree is fine.
    /// Every control has a name, toggles say whether they are on, dialogs are named and modal,
    /// tabs say whether they are selected, expandable items say whether they are open, list
    /// items say where they are in the list, and a live region is never also a control.
    pub fn audit(&self) -> Vec<String> {
        let mut problems = Vec::new();
        for n in self.all() {
            let role = n.role();
            let who = || format!("{:?} {:?}", role, n.label().or(n.value()).unwrap_or(""));
            let controls = matches!(
                role,
                Role::Button
                    | Role::Tab
                    | Role::TreeItem
                    | Role::ListItem
                    | Role::ListBoxOption
                    | Role::MenuItem
                    | Role::CheckBox
                    | Role::Switch
                    | Role::TextInput
                    | Role::MultilineTextInput
                    | Role::SearchInput
                    | Role::ComboBox
                    | Role::Link
                    | Role::Slider
                    | Role::Dialog
                    | Role::AlertDialog
                    | Role::Menu
                    | Role::ListBox
                    | Role::Tree
                    | Role::TabList
                    | Role::TabPanel
                    | Role::Region
                    | Role::Toolbar
                    | Role::Splitter
            );
            if controls && n.label().is_none_or(str::is_empty) {
                problems.push(format!("{} has no name", who()));
            }
            if matches!(role, Role::Switch | Role::CheckBox) && n.toggled().is_none() {
                problems.push(format!("{} does not say whether it is on", who()));
            }
            if matches!(role, Role::Dialog | Role::AlertDialog) && !n.is_modal() {
                problems.push(format!("{} is a dialog that is not modal", who()));
            }
            if role == Role::Tab && n.is_selected().is_none() {
                problems.push(format!("{} does not say whether it is selected", who()));
            }
            if matches!(role, Role::ListItem | Role::ListBoxOption | Role::MenuItem) && n.position_in_set().is_none() {
                problems.push(format!("{} does not say where it is in its list", who()));
            }
            if role != Role::TextRun
                && (n.can_click() || n.can_focus())
                && n.label().is_none_or(str::is_empty)
                && n.value().is_none()
                && n.text().is_none()
            {
                problems.push(format!("{} can be operated but has no name", who()));
            }
            if n.live().is_some() && (n.can_click() || n.can_focus()) {
                problems.push(format!("{} is a live region and a control", who()));
            }
        }
        problems.sort();
        problems.dedup();
        problems
    }

    /// Checks what an adapter relies on: every child exists, every node has one parent, ids are
    /// unique within the update, and every node is reachable from the root.
    pub fn validate(&self) -> Result<(), String> {
        let mut seen: HashMap<NodeId, NodeId> = HashMap::new();
        if self.update.nodes.len() != self.nodes.len() {
            return Err("two nodes share an id".into());
        }
        for (id, n) in &self.nodes {
            for c in n.children() {
                if !self.nodes.contains_key(c) {
                    return Err(format!("{id:?} has a child {c:?} that is not in the tree"));
                }
                if let Some(other) = seen.insert(*c, *id) {
                    return Err(format!("{c:?} is a child of both {other:?} and {id:?}"));
                }
            }
        }
        let reachable = self.all().len();
        if reachable != self.nodes.len() {
            return Err(format!("{} of {} nodes are reachable from the root", reachable, self.nodes.len()));
        }
        if !self.nodes.contains_key(&self.focus) {
            return Err("focus is on a node that is not in the tree".into());
        }
        Ok(())
    }
}

impl<'a> A11yNode<'a> {
    fn node(&self) -> &'a Node {
        &self.tree.nodes[&self.id]
    }

    pub fn role(&self) -> Role {
        self.node().role()
    }

    pub fn label(&self) -> Option<&'a str> {
        self.node().label()
    }

    pub fn value(&self) -> Option<&'a str> {
        self.node().value()
    }

    pub fn is_selected(&self) -> Option<bool> {
        self.node().is_selected()
    }

    pub fn is_expanded(&self) -> Option<bool> {
        self.node().is_expanded()
    }

    /// The node opens a menu (a menu item with a submenu).
    pub fn has_popup(&self) -> bool {
        self.node().has_popup().is_some()
    }

    pub fn toggled(&self) -> Option<Toggled> {
        self.node().toggled()
    }

    pub fn level(&self) -> Option<usize> {
        self.node().level()
    }

    pub fn position_in_set(&self) -> Option<usize> {
        self.node().position_in_set()
    }

    pub fn size_of_set(&self) -> Option<usize> {
        self.node().size_of_set()
    }

    pub fn numeric_value(&self) -> Option<f64> {
        self.node().numeric_value()
    }

    pub fn placeholder(&self) -> Option<&'a str> {
        self.node().placeholder()
    }

    pub fn can_click(&self) -> bool {
        self.node().supports_action(Action::Click)
    }

    pub fn can_focus(&self) -> bool {
        self.node().supports_action(Action::Focus)
    }

    pub fn is_focused(&self) -> bool {
        self.id == self.tree.focus
    }

    pub fn bounds(&self) -> Option<accesskit::Rect> {
        self.node().bounds()
    }

    /// The node `active_descendant` points at.
    pub fn active_descendant(&self) -> Option<A11yNode<'a>> {
        self.node().active_descendant().map(|id| A11yNode { tree: self.tree, id })
    }

    /// The selection of a text field as (anchor, focus) character indexes.
    pub fn text_selection(&self) -> Option<(usize, usize)> {
        self.node().text_selection().map(|s| (s.anchor.character_index, s.focus.character_index))
    }

    /// The AccessKit id of the node, for building a request to the application.
    pub fn id(&self) -> NodeId {
        self.id
    }

    /// The raw AccessKit node, for checks the helpers below do not cover.
    pub fn raw(&self) -> &'a Node {
        self.node()
    }

    pub fn description(&self) -> Option<&'a str> {
        self.node().description()
    }

    pub fn live(&self) -> Option<accesskit::Live> {
        self.node().live()
    }

    pub fn is_read_only(&self) -> bool {
        self.node().is_read_only()
    }

    pub fn is_disabled(&self) -> bool {
        self.node().is_disabled()
    }

    pub fn is_modal(&self) -> bool {
        self.node().is_modal()
    }

    pub fn is_hidden(&self) -> bool {
        self.node().is_hidden()
    }

    pub fn can_set_selection(&self) -> bool {
        self.node().supports_action(Action::SetTextSelection)
    }

    /// The text runs under this node: one per line of a text area, in reading order.
    pub fn text_runs(&self) -> Vec<A11yNode<'a>> {
        self.children().into_iter().filter(|c| c.role() == Role::TextRun).collect()
    }

    /// The text of the runs, joined: what a screen reader can read in this node.
    pub fn text(&self) -> Option<String> {
        let runs = self.text_runs();
        (!runs.is_empty()).then(|| runs.iter().filter_map(|r| r.value()).collect())
    }

    /// The selection as (anchor, focus) chars from the start of [`A11yNode::text`], with runs
    /// counted in order. `None` without text runs or selection.
    pub fn text_selection_offsets(&self) -> Option<(usize, usize)> {
        let s = self.node().text_selection()?;
        let runs = self.text_runs();
        let at = |p: &TextPosition| -> Option<usize> {
            let mut before = 0;
            for r in &runs {
                if r.id == p.node {
                    return Some(before + p.character_index);
                }
                before += r.value().map_or(0, |v| v.chars().count());
            }
            None
        };
        Some((at(&s.anchor)?, at(&s.focus)?))
    }

    /// The text of the line the selection ends in, without its line break: what a screen reader
    /// says when the caret arrives on a line.
    pub fn caret_line(&self) -> Option<String> {
        let s = self.node().text_selection()?;
        let run = self.text_runs().into_iter().find(|r| r.id == s.focus.node)?;
        Some(run.value()?.trim_end_matches(['\r', '\n']).to_owned())
    }

    /// The chars of the line the selection ends in, from its start to the caret.
    pub fn caret_column(&self) -> Option<usize> {
        self.node().text_selection().map(|s| s.focus.character_index)
    }

    /// Word starts of a text run, in chars from the start of the run.
    pub fn word_starts(&self) -> Vec<usize> {
        self.node().word_starts().iter().map(|&s| s as usize).collect()
    }
    pub fn children(&self) -> Vec<A11yNode<'a>> {
        self.node().children().iter().map(|&id| A11yNode { tree: self.tree, id }).collect()
    }
}
