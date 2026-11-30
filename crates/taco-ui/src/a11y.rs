//! Accessibility: every widget describes itself with an [`Access`], the UI turns the laid out tree
//! into an AccessKit `TreeUpdate`, and [`A11yTree`] lets tests ask that tree questions (spec 5.1:
//! a widget without a node fails review and tests).

use std::collections::HashMap;

use accesskit::{
    Action, Live, Node, NodeId, Orientation, Role, TextPosition, TextSelection, Toggled, TreeId, TreeInfo, TreeUpdate,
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
    pub shortcut: Option<String>,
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
            n.set_label(s.as_str());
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
        let mut child_ids: Vec<NodeId> =
            children.get(&Some(i)).map(|v| v.iter().map(|&c| NodeId(ids[c])).collect()).unwrap_or_default();
        if let Some((text, (anchor, focus_at))) = &access.text_run {
            let run_id = NodeId(mix(ids[i], 0x7e47));
            let mut run = Node::new(Role::TextRun);
            run.set_value(text.as_str());
            let lengths: Vec<u8> = text.chars().map(|c| c.len_utf8() as u8).collect();
            run.set_character_lengths(lengths);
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

    pub fn children(&self) -> Vec<A11yNode<'a>> {
        self.node().children().iter().map(|&id| A11yNode { tree: self.tree, id }).collect()
    }
}
