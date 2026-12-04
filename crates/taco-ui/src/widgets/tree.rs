use std::collections::HashSet;
use std::rc::Rc;

use accesskit::Role;
use taco_render::{Color, Rect};

use super::scroll::{HasScroll, Scroll, rows};
use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::element::{Element, Id, canvas, div, text};
use crate::icons::{Icon, SIZE_SMALL, icon_sized};
use crate::input::{Button, PointerPhase};

/// A node of the data shown in a tree. `id` identifies it across frames (a path for files).
#[derive(Clone, Debug)]
pub struct TreeNode {
    pub id: String,
    pub label: String,
    pub folder: bool,
    pub children: Vec<TreeNode>,
    /// A 12 px icon before the label, for trees whose rows are of different kinds (devices).
    pub icon: Option<Icon>,
}

impl TreeNode {
    pub fn file(id: &str, label: &str) -> TreeNode {
        TreeNode { id: id.into(), label: label.into(), folder: false, children: Vec::new(), icon: None }
    }

    pub fn folder(id: &str, label: &str, children: Vec<TreeNode>) -> TreeNode {
        TreeNode { id: id.into(), label: label.into(), folder: true, children, icon: None }
    }

    /// The node with an icon before its label.
    pub fn with_icon(mut self, icon: Icon) -> TreeNode {
        self.icon = Some(icon);
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct TreeState {
    pub expanded: HashSet<String>,
    pub selected: Option<String>,
    pub scroll: Scroll,
}

impl HasScroll for TreeState {
    fn scroll(&self) -> &Scroll {
        &self.scroll
    }

    fn scroll_mut(&mut self) -> &mut Scroll {
        &mut self.scroll
    }
}

/// What the tree tells its owner.
#[derive(Default, Clone)]
pub struct TreeCallbacks {
    /// A file was opened (Enter, a click, a tap).
    pub on_open: Option<Rc<dyn Fn(&mut Cx, &str)>>,
    /// A context menu was asked for on a node: its id and the row's rectangle to anchor to.
    pub on_menu: Option<Rc<dyn Fn(&mut Cx, &str, Rect)>>,
}

#[derive(Clone)]
struct Row {
    id: String,
    label: String,
    icon: Option<Icon>,
    depth: usize,
    folder: bool,
    expanded: bool,
    parent: Option<usize>,
    /// 1-based position among the siblings, and how many siblings there are.
    position: (usize, usize),
}

fn flatten(nodes: &[TreeNode], expanded: &HashSet<String>) -> Vec<Row> {
    fn walk(nodes: &[TreeNode], depth: usize, parent: Option<usize>, expanded: &HashSet<String>, out: &mut Vec<Row>) {
        for (i, n) in nodes.iter().enumerate() {
            let open = n.folder && expanded.contains(&n.id);
            let index = out.len();
            out.push(Row {
                id: n.id.clone(),
                label: n.label.clone(),
                icon: n.icon,
                depth,
                folder: n.folder,
                expanded: open,
                parent,
                position: (i + 1, nodes.len()),
            });
            if open {
                walk(&n.children, depth + 1, Some(index), expanded, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, 0, None, expanded, &mut out);
    out
}

impl TreeState {
    fn index_of(&self, rows: &[Row]) -> Option<usize> {
        self.selected.as_ref().and_then(|s| rows.iter().position(|r| &r.id == s))
    }

    fn select_index(&mut self, rows: &[Row], i: usize, row_h: f32) {
        if let Some(r) = rows.get(i) {
            self.selected = Some(r.id.clone());
            self.scroll.reveal(i, row_h);
        }
    }

    fn move_by(&mut self, rows: &[Row], delta: isize, row_h: f32) {
        if rows.is_empty() {
            return;
        }
        let at = self.index_of(rows).map_or(if delta >= 0 { -1 } else { rows.len() as isize }, |i| i as isize);
        let next = (at + delta).clamp(0, rows.len() as isize - 1) as usize;
        self.select_index(rows, next, row_h);
    }
}

/// A tree: folders open and close, only the rows that are visible are built. Right opens a
/// folder or steps into it, Left closes it or steps out to the parent, Enter opens a file,
/// Shift+F10 asks for the context menu.
pub fn tree(
    cx: &Cx,
    id: Id,
    label: &str,
    state: &Entity<TreeState>,
    roots: &[TreeNode],
    callbacks: TreeCallbacks,
    row_h: f32,
) -> Element {
    let focused = cx.is_focused(id);
    let t = &cx.theme;
    let (expanded, selected, viewport) =
        cx.read(state, |s| (s.expanded.clone(), s.selected.clone(), s.scroll.viewport));
    let all = Rc::new(flatten(roots, &expanded));
    let count = all.len();
    let page = ((viewport / row_h).floor() as isize - 1).max(1);

    let build_row = |i: usize| {
        let r = &all[i];
        let is_selected = selected.as_deref() == Some(r.id.as_str());
        let st = *state;
        let st_menu = *state;
        let (node_id, folder) = (r.id.clone(), r.folder);
        let open = callbacks.on_open.clone();
        let menu = callbacks.on_menu.clone();
        let menu_id = r.id.clone();
        let row_id = id.with(&r.id);
        let (folder_row, expanded_row, muted) = (r.folder, r.expanded, t.text_muted);
        let chevron = canvas(move |rect, scene, _| {
            if folder_row {
                draw_chevron(scene, rect, expanded_row, muted);
            }
        })
        .size(12.0, 12.0);
        let mut access = Access::new(Role::TreeItem)
            .label(&r.label)
            .level(r.depth + 1)
            .selected(is_selected)
            .position(r.position.0, r.position.1);
        if r.folder {
            access = access.expanded(r.expanded);
        }
        let mut e = div()
            .id(row_id)
            .row()
            .items_center()
            .w_full()
            .h(row_h)
            .no_shrink()
            .pl(8.0 + 14.0 * r.depth as f32)
            .gap(4.0)
            .bg(if is_selected { t.selection } else { Color::TRANSPARENT })
            .hover_bg(t.hover)
            .child(div().w(12.0).h(12.0).no_shrink().child(chevron))
            .children(r.icon.map(|i| icon_sized(i, t.text, SIZE_SMALL)))
            .child(text(&r.label, t.ui_text(), t.text).grow(1.0))
            .on_click(move |cx, _| {
                cx.update(&st, |s, _| {
                    s.selected = Some(node_id.clone());
                    if folder && !s.expanded.remove(&node_id) {
                        s.expanded.insert(node_id.clone());
                    }
                });
                if !folder && let Some(o) = &open {
                    o(cx, &node_id);
                }
            })
            .on_pointer(move |cx, p| {
                if p.phase == PointerPhase::Down
                    && p.button == Button::Secondary
                    && let Some(m) = &menu
                {
                    cx.update(&st_menu, |s, _| s.selected = Some(menu_id.clone()));
                    m(cx, &menu_id, Rect::new(p.x, p.y, 1.0, 1.0));
                }
            })
            .access(access);
        // The focus is the outline of the current row, not a frame around the whole tree.
        if is_selected && focused {
            e = e.border(t.focus);
        }
        e
    };
    let viewport_el = rows(cx, id.with("rows"), state, count, row_h, t.row_inset(), build_row).grow(1.0).h_full();

    let nav = |delta: isize| {
        let st = *state;
        let all = all.clone();
        move |cx: &mut Cx| cx.update(&st, |s, _| s.move_by(&all, delta, row_h))
    };
    let (st_first, all_first) = (*state, all.clone());
    let (st_last, all_last) = (*state, all.clone());
    let (st_exp, all_exp) = (*state, all.clone());
    let (st_col, all_col) = (*state, all.clone());
    let (st_act, all_act) = (*state, all.clone());
    let (st_menu, all_menu) = (*state, all.clone());
    let open_key = callbacks.on_open.clone();
    let menu_key = callbacks.on_menu.clone();
    let tree_id = id;

    let mut access = Access::new(Role::Tree).label(label).size_of_set(count);
    if let Some(s) = &selected {
        access = access.active_descendant(id.with(s));
    }
    div()
        .id(id)
        .focusable()
        .key_context("Tree")
        .col()
        .focus_ring(Color::TRANSPARENT)
        .child(viewport_el)
        .on_action("list::prev", nav(-1))
        .on_action("list::next", nav(1))
        .on_action("list::page_up", nav(-page))
        .on_action("list::page_down", nav(page))
        .on_action("list::first", move |cx| cx.update(&st_first, |s, _| s.select_index(&all_first, 0, row_h)))
        .on_action("list::last", move |cx| {
            cx.update(&st_last, |s, _| s.select_index(&all_last, all_last.len().saturating_sub(1), row_h))
        })
        .on_action("tree::expand", move |cx| {
            cx.update(&st_exp, |s, _| {
                let Some(i) = s.index_of(&all_exp) else { return };
                let r = &all_exp[i];
                if r.folder && !r.expanded {
                    s.expanded.insert(r.id.clone());
                } else if r.folder && r.expanded && i + 1 < all_exp.len() {
                    s.select_index(&all_exp, i + 1, row_h);
                }
            })
        })
        .on_action("tree::collapse", move |cx| {
            cx.update(&st_col, |s, _| {
                let Some(i) = s.index_of(&all_col) else { return };
                let r = &all_col[i];
                if r.folder && r.expanded {
                    s.expanded.remove(&r.id);
                } else if let Some(p) = r.parent {
                    s.select_index(&all_col, p, row_h);
                }
            })
        })
        .on_action("list::activate", move |cx| {
            let (i, rows) = (cx.read(&st_act, |s| s.index_of(&all_act)), &all_act);
            let Some(i) = i else { return };
            let r = &rows[i];
            if r.folder {
                cx.update(&st_act, |s, _| {
                    if !s.expanded.remove(&r.id) {
                        s.expanded.insert(r.id.clone());
                    }
                });
            } else if let Some(o) = &open_key {
                o(cx, &r.id);
            }
        })
        .on_action("tree::menu", move |cx| {
            let Some(i) = cx.read(&st_menu, |s| s.index_of(&all_menu)) else { return };
            if let (Some(m), Some(rect)) = (&menu_key, cx.rect_of(tree_id.with(&all_menu[i].id))) {
                m(cx, &all_menu[i].id, Rect::new(rect.x + 24.0, rect.bottom(), 0.0, 0.0));
            }
        })
        .access(access)
}

/// A triangle pointing right (closed) or down (open), built from 1 px strips: the fonts in use
/// have no triangle glyph and the design system draws none.
fn draw_chevron(scene: &mut taco_render::Scene, rect: Rect, open: bool, color: Color) {
    let (cx, cy) = (rect.x + 3.0, rect.y + 3.0);
    for i in 0..4 {
        let k = i as f32;
        if open {
            scene.quad(Rect::new(cx + k, cy + k + 1.0, 7.0 - 2.0 * k, 1.0), color);
        } else {
            scene.quad(Rect::new(cx + k + 1.0, cy + k, 1.0, 7.0 - 2.0 * k), color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<TreeNode> {
        vec![
            TreeNode::folder("src", "src", vec![TreeNode::file("src/a", "a.phl"), TreeNode::file("src/b", "b.phl")]),
            TreeNode::file("readme", "README.md"),
        ]
    }

    #[test]
    fn only_expanded_folders_show_their_children() {
        let mut open = HashSet::new();
        assert_eq!(flatten(&sample(), &open).len(), 2);
        open.insert("src".to_owned());
        let rows = flatten(&sample(), &open);
        assert_eq!(rows.iter().map(|r| r.label.as_str()).collect::<Vec<_>>(), ["src", "a.phl", "b.phl", "README.md"]);
        assert_eq!(rows[1].depth, 1);
        assert_eq!(rows[1].parent, Some(0));
        assert_eq!(rows[2].position, (2, 2));
    }
}
