//! Layout: an element tree becomes an arena of laid out nodes with absolute rectangles.
//!
//! Each root (the window content, then every popup) is laid out by taffy as its own tree. Text
//! is measured with the text system while taffy lays out, so wrapped text takes the height its
//! width needs.

use std::collections::VecDeque;
use std::sync::Arc;

use taco_render::{Color, Rect, ShapedText, TextStyle};
use taffy::prelude::{AvailableSpace, NodeId, Size, TaffyTree};
use taffy::style::Dimension;

use crate::a11y::Access;
use crate::context::Cx;
use crate::element::{Behavior, CanvasFn, Element, Id, Kind, Look, Overlay, Side};

pub(crate) enum NodeKind {
    Div,
    Text { shaped: Arc<ShapedText>, color: Color },
    Canvas(CanvasFn),
}

pub(crate) struct Node {
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub id: Option<Id>,
    pub rect: Rect,
    /// What limits this node's own painting and hit testing (the clips of its ancestors).
    pub clip: Option<Rect>,
    pub kind: NodeKind,
    pub look: Look,
    pub behavior: Behavior,
    pub access: Option<Access>,
    pub overlay: Option<Overlay>,
    /// What a text node shapes; taken when the node is shaped at its final width.
    pub text_source: Option<(Arc<str>, TextStyle, bool)>,
}

impl Node {
    /// The clip children of this node are subject to.
    pub fn child_clip(&self) -> Option<Rect> {
        if self.look.clip {
            Some(match self.clip {
                Some(c) => c.intersect(&self.rect),
                None => self.rect,
            })
        } else {
            self.clip
        }
    }
}

#[derive(Default)]
pub(crate) struct Laid {
    pub nodes: Vec<Node>,
    /// The window content first, then the popups in the order they were declared.
    pub roots: Vec<usize>,
}

enum Measure {
    Text { text: Arc<str>, style: TextStyle, wrap: bool },
}

struct Job {
    element: Element,
    parent: Option<usize>,
}

pub(crate) fn layout(root: Element, viewport: (f32, f32), cx: &mut Cx) -> Laid {
    let mut laid = Laid::default();
    let mut queue = VecDeque::new();
    let mut root = root;
    root.style.size =
        taffy::geometry::Size { width: Dimension::length(viewport.0), height: Dimension::length(viewport.1) };
    queue.push_back(Job { element: root, parent: None });
    while let Some(job) = queue.pop_front() {
        lay_out_tree(job, viewport, cx, &mut laid, &mut queue);
    }
    laid
}

fn lay_out_tree(job: Job, viewport: (f32, f32), cx: &mut Cx, laid: &mut Laid, queue: &mut VecDeque<Job>) {
    let mut tree: TaffyTree<Measure> = TaffyTree::new();
    let mut ids: Vec<(usize, NodeId)> = Vec::new();
    let is_overlay = job.element.overlay.is_some();
    let root_index = flatten(job.element, job.parent, &mut tree, &mut ids, laid, queue);
    let root_taffy = ids[0].1;
    let space = if is_overlay {
        Size { width: AvailableSpace::MaxContent, height: AvailableSpace::MaxContent }
    } else {
        Size { width: AvailableSpace::Definite(viewport.0), height: AvailableSpace::Definite(viewport.1) }
    };
    let text = &mut cx.text;
    tree.compute_layout_with_measure(root_taffy, space, |input, _node, context, style| {
        taffy::compute_leaf_layout(
            input,
            style,
            |_, _| 0.0,
            |known, available| match context {
                Some(Measure::Text { text: s, style: ts, wrap }) => {
                    let max = if *wrap {
                        known.width.or(match available.width {
                            AvailableSpace::Definite(w) => Some(w),
                            AvailableSpace::MinContent => Some(0.0),
                            AvailableSpace::MaxContent => None,
                        })
                    } else {
                        None
                    };
                    let shaped = text.shape(s, ts, max);
                    Size {
                        width: known.width.unwrap_or_else(|| shaped.width.ceil()),
                        height: known.height.unwrap_or_else(|| shaped.height.ceil()),
                    }
                }
                None => Size::ZERO,
            },
        )
    })
    .expect("layout");

    // Absolute rectangles: parents come before children in `ids`.
    let root_layout = tree.layout(root_taffy).expect("layout");
    let origin = match &laid.nodes[root_index].overlay {
        Some(o) => place(o.anchor, o.side, (root_layout.size.width, root_layout.size.height), viewport),
        None => (0.0, 0.0),
    };
    for &(index, taffy_id) in &ids {
        let l = tree.layout(taffy_id).expect("layout");
        let base = match laid.nodes[index].parent {
            Some(p) if index != root_index => (laid.nodes[p].rect.x, laid.nodes[p].rect.y),
            _ => origin,
        };
        laid.nodes[index].rect = Rect::new(base.0 + l.location.x, base.1 + l.location.y, l.size.width, l.size.height);
    }
    // Clips, and text shaped at the width it ended up with.
    for &(index, _) in &ids {
        let clip = match laid.nodes[index].parent {
            Some(p) if index != root_index => laid.nodes[p].child_clip(),
            _ => None,
        };
        let node = &mut laid.nodes[index];
        node.clip = clip;
        if let (NodeKind::Text { shaped, .. }, Some((s, ts, wrap))) = (&mut node.kind, node.text_source.take()) {
            *shaped = cx.text.shape(&s, &ts, if wrap { Some(node.rect.w) } else { None });
        }
    }
    laid.roots.push(root_index);
}

/// Moves `element` and its descendants into the arena and a taffy tree. Overlays below it are
/// queued as jobs. Returns the arena index of `element`.
fn flatten(
    element: Element,
    parent: Option<usize>,
    tree: &mut TaffyTree<Measure>,
    ids: &mut Vec<(usize, NodeId)>,
    laid: &mut Laid,
    queue: &mut VecDeque<Job>,
) -> usize {
    let Element { id, style, kind, children, look, behavior, access, overlay } = element;
    let index = laid.nodes.len();
    let (node_kind, context, text_source) = match kind {
        Kind::Div => (NodeKind::Div, None, None),
        Kind::Canvas(f) => (NodeKind::Canvas(f), None, None),
        Kind::Text(t) => {
            let ctx = Measure::Text { text: t.text.clone(), style: t.style.clone(), wrap: t.wrap };
            (
                NodeKind::Text { shaped: Arc::new(ShapedText::empty()), color: t.color },
                Some(ctx),
                Some((t.text, t.style, t.wrap)),
            )
        }
    };
    laid.nodes.push(Node {
        parent,
        children: Vec::new(),
        id,
        rect: Rect::default(),
        clip: None,
        kind: node_kind,
        look,
        behavior,
        access,
        overlay,
        text_source,
    });
    if let Some(p) = parent {
        laid.nodes[p].children.push(index);
    }
    let taffy_id = match context {
        Some(c) => tree.new_leaf_with_context(style, c).expect("taffy"),
        None => tree.new_leaf(style).expect("taffy"),
    };
    ids.push((index, taffy_id));
    let mut child_ids = Vec::new();
    for child in children {
        if child.overlay.is_some() {
            queue.push_back(Job { element: child, parent: Some(index) });
            continue;
        }
        let before = ids.len();
        flatten(child, Some(index), tree, ids, laid, queue);
        child_ids.push(ids[before].1);
    }
    if !child_ids.is_empty() {
        tree.set_children(taffy_id, &child_ids).expect("taffy");
    }
    index
}

/// Where a popup of `size` goes next to `anchor`: on `side` when it fits, on the opposite side
/// when only that fits, and always inside the window.
pub(crate) fn place(anchor: Rect, side: Side, size: (f32, f32), viewport: (f32, f32)) -> (f32, f32) {
    let (w, h) = size;
    let at = |s: Side| match s {
        Side::Below => (anchor.x, anchor.bottom()),
        Side::Above => (anchor.x, anchor.y - h),
        Side::Right => (anchor.right(), anchor.y),
        Side::Left => (anchor.x - w, anchor.y),
    };
    let fits = |p: (f32, f32)| p.0 >= 0.0 && p.1 >= 0.0 && p.0 + w <= viewport.0 && p.1 + h <= viewport.1;
    let opposite = match side {
        Side::Below => Side::Above,
        Side::Above => Side::Below,
        Side::Right => Side::Left,
        Side::Left => Side::Right,
    };
    let mut p = at(side);
    if !fits(p) && fits(at(opposite)) {
        p = at(opposite);
    }
    (p.0.clamp(0.0, (viewport.0 - w).max(0.0)), p.1.clamp(0.0, (viewport.1 - h).max(0.0)))
}

impl Laid {
    pub fn find(&self, id: Id) -> Option<usize> {
        self.nodes.iter().position(|n| n.id == Some(id))
    }

    /// The node and its ancestors, the node first.
    pub fn path(&self, mut index: usize) -> Vec<usize> {
        let mut path = vec![index];
        while let Some(p) = self.nodes[index].parent {
            path.push(p);
            index = p;
        }
        path
    }

    /// The deepest node at a point; popups are tried before the window content, the last
    /// declared first.
    pub fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let window = self.roots.first().copied();
        for &root in self.roots.iter().rev() {
            if Some(root) == window
                && let Some(i) = self.hit_slop(x, y)
            {
                return Some(i);
            }
            if let Some(i) = self.hit_in(root, x, y) {
                return Some(i);
            }
        }
        None
    }

    /// A node with a grab area wider than itself, when the point is in that area.
    fn hit_slop(&self, x: f32, y: f32) -> Option<usize> {
        self.nodes.iter().position(|n| {
            let s = n.behavior.hit_slop;
            s > 0.0 && Rect::new(n.rect.x - s, n.rect.y - s, n.rect.w + 2.0 * s, n.rect.h + 2.0 * s).contains(x, y)
        })
    }

    fn hit_in(&self, index: usize, x: f32, y: f32) -> Option<usize> {
        let node = &self.nodes[index];
        if node.clip.is_some_and(|c| !c.contains(x, y)) {
            return None;
        }
        if node.look.clip && !node.rect.contains(x, y) {
            return None;
        }
        for &child in node.children.iter().rev() {
            if self.nodes[child].overlay.is_some() {
                continue;
            }
            if let Some(i) = self.hit_in(child, x, y) {
                return Some(i);
            }
        }
        if !node.behavior.hit_transparent && node.rect.contains(x, y) { Some(index) } else { None }
    }

    /// Nodes that can take focus, in tree order, within the topmost popup if there is one.
    pub fn focusables(&self) -> Vec<usize> {
        let root = *self.roots.last().unwrap_or(&0);
        let mut out = Vec::new();
        self.collect_focusable(root, &mut out);
        out
    }

    /// The focusable elements inside `index` (itself included), in tree order.
    pub fn collect_focusable_in(&self, index: usize, out: &mut Vec<usize>) {
        self.collect_focusable(index, out);
    }

    fn collect_focusable(&self, index: usize, out: &mut Vec<usize>) {
        let node = &self.nodes[index];
        if node.behavior.focusable && node.id.is_some() {
            out.push(index);
        }
        for &c in &node.children {
            if self.nodes[c].overlay.is_none() {
                self.collect_focusable(c, out);
            }
        }
    }

    /// Key contexts along a path (node first), root first.
    pub fn contexts(&self, path: &[usize]) -> Vec<&'static str> {
        path.iter().rev().filter_map(|&i| self.nodes[i].behavior.key_context).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_popup_flips_above_when_it_does_not_fit_below() {
        let anchor = Rect::new(100.0, 560.0, 50.0, 20.0);
        let p = place(anchor, Side::Below, (80.0, 100.0), (800.0, 600.0));
        assert_eq!(p, (100.0, 460.0));
    }

    #[test]
    fn a_popup_is_kept_inside_the_window() {
        let anchor = Rect::new(780.0, 10.0, 10.0, 10.0);
        let p = place(anchor, Side::Below, (80.0, 50.0), (800.0, 600.0));
        assert_eq!(p, (720.0, 20.0));
    }
}
