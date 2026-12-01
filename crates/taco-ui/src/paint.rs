//! Painting: the laid out tree into a [`Scene`]. Popups go into layers of their own.

use std::collections::HashSet;

use taco_render::Scene;

use crate::context::Cx;
use crate::layout::{Laid, NodeKind};

pub(crate) struct Paint<'a> {
    pub laid: &'a mut Laid,
    pub scene: &'a mut Scene,
    pub cx: &'a mut Cx,
    /// Nodes on the path from the pointer's node up to the root.
    pub hover: &'a HashSet<usize>,
    pub focus: Option<usize>,
}

impl Paint<'_> {
    pub fn paint_all(&mut self) {
        let roots = self.laid.roots.clone();
        for (n, root) in roots.into_iter().enumerate() {
            if n > 0 {
                self.scene.push_layer();
            }
            self.node(root);
            if n > 0 {
                self.scene.pop_layer();
            }
        }
    }

    fn node(&mut self, index: usize) {
        let (rect, clip) = {
            let n = &self.laid.nodes[index];
            (n.rect, n.clip)
        };
        if let Some(c) = clip {
            self.scene.push_clip(c);
        }
        {
            let hovered = self.hover.contains(&index);
            let node = &mut self.laid.nodes[index];
            let bg = if hovered { node.look.hover_bg.or(node.look.bg) } else { node.look.bg };
            if let Some(bg) = bg {
                self.scene.quad(rect, bg);
            }
            if let Some((color, width)) = node.look.border {
                self.scene.border(rect, color, width);
            }
            match &mut node.kind {
                NodeKind::Div => {}
                NodeKind::Text { shaped, color } => {
                    // A line longer than its box is cut at the box.
                    self.scene.push_clip(rect);
                    self.scene.text(shaped, (rect.x, rect.y), *color);
                    self.scene.pop_clip();
                }
                NodeKind::Canvas(f) => {
                    self.scene.push_clip(rect);
                    f(rect, self.scene, self.cx);
                    self.scene.pop_clip();
                }
            }
        }
        if clip.is_some() {
            self.scene.pop_clip();
        }
        let children = self.laid.nodes[index].children.clone();
        for c in children {
            if self.laid.nodes[c].overlay.is_none() {
                self.node(c);
            }
        }
        // Every focused element shows where the focus is; the text area and the terminal opt out
        // with a transparent ring because their caret says it.
        let ring = self.laid.nodes[index].look.focus_ring.unwrap_or(self.cx.theme.focus);
        if self.focus == Some(index) && ring.a > 0 {
            if let Some(c) = clip {
                self.scene.push_clip(c);
            }
            self.scene.border(rect, ring, 1.0);
            if clip.is_some() {
                self.scene.pop_clip();
            }
        }
    }
}
