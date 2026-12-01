//! The ARIA mirror: a description of the accessibility tree that a hidden DOM tree can follow.
//!
//! AccessKit has no web adapter (spec 5.1), so the page keeps a second tree of plain elements
//! with `role`, `aria-label` and the other attributes, positioned outside the view, which is what
//! a screen reader reads. This module is the part that needs no DOM: [`Mirror`] takes the
//! `TreeUpdate` of each frame and answers with the operations that bring the DOM in step
//! ([`Op`]), so the mapping is tested natively and `dom` only carries the operations out.

use std::collections::{BTreeMap, BTreeSet};

use accesskit::{Live, Node, Orientation, Role, Toggled, TreeUpdate};

/// What one element of the hidden tree looks like.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AriaSpec {
    /// The ARIA role; empty for a node that is only a container.
    pub role: &'static str,
    /// `aria-*` attributes and a few plain ones, by name.
    pub attrs: BTreeMap<&'static str, String>,
    /// The text of the element, for nodes that read as text.
    pub text: Option<String>,
    pub children: Vec<u64>,
    /// Whether the element can take focus from script (`tabindex="-1"`).
    pub focusable: bool,
}

/// What the DOM has to do after an update.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Creates the element if it is new, and sets everything on it.
    Upsert { id: u64, spec: AriaSpec },
    /// Removes the element and, with it, its descendants.
    Remove { id: u64 },
    /// The element that is the root of the tree.
    Root(u64),
    /// The element that has the focus of the application, `None` when nothing has.
    Focus(Option<u64>),
}

/// The ARIA role of an AccessKit role. Roles with no counterpart are containers.
pub fn aria_role(role: Role) -> &'static str {
    match role {
        Role::Button => "button",
        Role::CheckBox => "checkbox",
        Role::RadioButton => "radio",
        Role::Switch => "switch",
        Role::Link => "link",
        Role::Dialog | Role::AlertDialog => "dialog",
        Role::Alert => "alert",
        Role::Status => "status",
        Role::List => "list",
        Role::ListItem => "listitem",
        Role::ListBox => "listbox",
        Role::ListBoxOption => "option",
        Role::Menu => "menu",
        Role::MenuBar => "menubar",
        Role::MenuItem => "menuitem",
        Role::MenuItemCheckBox => "menuitemcheckbox",
        Role::MenuItemRadio => "menuitemradio",
        Role::Tab => "tab",
        Role::TabList => "tablist",
        Role::TabPanel => "tabpanel",
        Role::TextInput | Role::SearchInput | Role::MultilineTextInput => "textbox",
        Role::Tree => "tree",
        Role::TreeItem => "treeitem",
        Role::Table | Role::Grid => "table",
        Role::Row => "row",
        Role::Cell | Role::GridCell => "cell",
        Role::Heading => "heading",
        Role::Slider => "slider",
        Role::ProgressIndicator => "progressbar",
        Role::ScrollBar => "scrollbar",
        Role::Splitter => "separator",
        Role::Toolbar => "toolbar",
        Role::Group | Role::Pane => "group",
        Role::Tooltip => "tooltip",
        Role::Document | Role::Article => "document",
        Role::Image => "img",
        Role::Log => "log",
        Role::Navigation => "navigation",
        Role::Main => "main",
        Role::Banner => "banner",
        _ => "",
    }
}

/// Whether a role is text the page shows as itself, so its words become the element's text.
fn is_text(role: Role) -> bool {
    matches!(role, Role::Label | Role::TextRun | Role::Heading | Role::Status | Role::Alert | Role::Tooltip)
}

/// The element for one AccessKit node.
pub fn spec_of(node: &Node) -> AriaSpec {
    let role = node.role();
    let mut attrs: BTreeMap<&'static str, String> = BTreeMap::new();
    let text = is_text(role).then(|| node.label().or_else(|| node.value()).map(str::to_owned)).flatten();
    if text.is_none()
        && let Some(label) = node.label()
    {
        attrs.insert("aria-label", label.to_owned());
    }
    if let Some(v) = node.value()
        && text.is_none()
    {
        // A text input reads its value; a slider or a tree item its current text.
        attrs.insert("data-value", v.to_owned());
        if !matches!(role, Role::TextInput | Role::MultilineTextInput | Role::SearchInput) {
            attrs.insert("aria-valuetext", v.to_owned());
        }
    }
    if let Some(d) = node.description() {
        attrs.insert("aria-description", d.to_owned());
    }
    if let Some(p) = node.placeholder() {
        attrs.insert("aria-placeholder", p.to_owned());
    }
    if let Some(k) = node.keyboard_shortcut() {
        attrs.insert("aria-keyshortcuts", k.to_owned());
    }
    if let Some(on) = node.is_selected() {
        attrs.insert("aria-selected", on.to_string());
    }
    if let Some(on) = node.is_expanded() {
        attrs.insert("aria-expanded", on.to_string());
    }
    if let Some(t) = node.toggled() {
        let v = match t {
            Toggled::False => "false",
            Toggled::True => "true",
            Toggled::Mixed => "mixed",
        };
        let name = if role == Role::Button { "aria-pressed" } else { "aria-checked" };
        attrs.insert(name, v.to_owned());
    }
    if node.is_disabled() {
        attrs.insert("aria-disabled", "true".to_owned());
    }
    if node.is_read_only() {
        attrs.insert("aria-readonly", "true".to_owned());
    }
    if node.is_modal() {
        attrs.insert("aria-modal", "true".to_owned());
    }
    if node.is_hidden() {
        attrs.insert("aria-hidden", "true".to_owned());
    }
    if matches!(role, Role::MultilineTextInput) {
        attrs.insert("aria-multiline", "true".to_owned());
    }
    if let Some(l) = node.level() {
        attrs.insert("aria-level", l.to_string());
    }
    if let Some(p) = node.position_in_set() {
        attrs.insert("aria-posinset", p.to_string());
    }
    if let Some(n) = node.size_of_set() {
        attrs.insert("aria-setsize", n.to_string());
    }
    match node.live() {
        Some(Live::Polite) => {
            attrs.insert("aria-live", "polite".to_owned());
        }
        Some(Live::Assertive) => {
            attrs.insert("aria-live", "assertive".to_owned());
        }
        _ => {}
    }
    match node.orientation() {
        Some(Orientation::Horizontal) => {
            attrs.insert("aria-orientation", "horizontal".to_owned());
        }
        Some(Orientation::Vertical) => {
            attrs.insert("aria-orientation", "vertical".to_owned());
        }
        None => {}
    }
    if let Some(v) = node.numeric_value() {
        attrs.insert("aria-valuenow", v.to_string());
    }
    if let Some(v) = node.min_numeric_value() {
        attrs.insert("aria-valuemin", v.to_string());
    }
    if let Some(v) = node.max_numeric_value() {
        attrs.insert("aria-valuemax", v.to_string());
    }
    if let Some(d) = node.active_descendant() {
        attrs.insert("data-activedescendant", d.0.to_string());
    }
    // The AccessKit role under its own name and the box in physical pixels: what tests and tools that
    // know the tree of the other platforms read, and where a click lands.
    attrs.insert("data-role", format!("{role:?}"));
    if let Some(b) = node.bounds() {
        attrs.insert("data-bounds", format!("{},{},{},{}", b.x0, b.y0, b.x1, b.y1));
    }
    let focusable =
        !matches!(role, Role::Window | Role::Unknown | Role::TextRun | Role::Label | Role::GenericContainer);
    AriaSpec { role: aria_role(role), attrs, text, children: node.children().iter().map(|c| c.0).collect(), focusable }
}

/// The mirror of a tree as a page of plain elements, the same ones `dom` builds in the browser, as
/// text. It is what a browser test loads to read the tree with the accessibility tree of the
/// browser (Playwright's `ariaSnapshot`) without running the WebAssembly module: the roles, names,
/// states and text runs a browser screen reader would be given. Elements are `div`s with
/// `role`, `aria-*`, `data-*` and `tabindex`, like in `dom`.
pub fn html_of(update: &TreeUpdate) -> String {
    use std::fmt::Write;
    let specs: BTreeMap<u64, AriaSpec> = update.nodes.iter().map(|(id, n)| (id.0, spec_of(n))).collect();
    let escape = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
    fn node(out: &mut String, id: u64, specs: &BTreeMap<u64, AriaSpec>, escape: &dyn Fn(&str) -> String) {
        let Some(spec) = specs.get(&id) else { return };
        let _ = write!(out, "<div id=\"taco-a-{id}\"");
        if !spec.role.is_empty() {
            let _ = write!(out, " role=\"{}\"", spec.role);
        }
        for (name, value) in &spec.attrs {
            let _ = write!(out, " {name}=\"{}\"", escape(value));
        }
        if spec.focusable {
            out.push_str(" tabindex=\"-1\"");
        }
        out.push('>');
        match &spec.text {
            Some(text) => out.push_str(&escape(text)),
            None => {
                for child in &spec.children {
                    node(out, *child, specs, escape);
                }
            }
        }
        out.push_str("</div>");
    }
    let mut out =
        String::from("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Taco</title></head><body>");
    out.push_str("<div data-taco=\"a11y\" aria-label=\"Taco\"");
    if specs.contains_key(&update.focus.0) {
        let _ = write!(out, " aria-activedescendant=\"taco-a-{}\"", update.focus.0);
    }
    out.push('>');
    if let Some(info) = &update.tree {
        node(&mut out, info.root.0, &specs, &escape);
    }
    out.push_str("</div></body></html>");
    out
}

/// The mirrored tree as the DOM has it now.
#[derive(Default)]
pub struct Mirror {
    nodes: BTreeMap<u64, AriaSpec>,
    root: Option<u64>,
    focus: Option<u64>,
}

impl Mirror {
    pub fn new() -> Mirror {
        Mirror::default()
    }

    /// Takes in a tree update and returns what changed in the DOM, in an order that can be
    /// applied one after the other: elements first, then the root and the focus.
    pub fn apply(&mut self, update: &TreeUpdate) -> Vec<Op> {
        let mut ops = Vec::new();
        for (id, node) in &update.nodes {
            let spec = spec_of(node);
            if self.nodes.get(&id.0) != Some(&spec) {
                self.nodes.insert(id.0, spec.clone());
                ops.push(Op::Upsert { id: id.0, spec });
            }
        }
        if let Some(info) = &update.tree
            && self.root != Some(info.root.0)
        {
            self.root = Some(info.root.0);
            ops.push(Op::Root(info.root.0));
        }
        // What the root no longer reaches is gone. AccessKit removes a child by leaving it out of
        // its parent's children.
        if let Some(root) = self.root {
            let reachable = self.reachable(root);
            let gone: Vec<u64> = self.nodes.keys().copied().filter(|id| !reachable.contains(id)).collect();
            for id in gone {
                self.nodes.remove(&id);
                ops.push(Op::Remove { id });
            }
        }
        let focus = Some(update.focus.0).filter(|f| self.nodes.contains_key(f));
        if focus != self.focus {
            self.focus = focus;
            ops.push(Op::Focus(focus));
        }
        ops
    }

    fn reachable(&self, root: u64) -> BTreeSet<u64> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if !seen.insert(id) {
                continue;
            }
            if let Some(spec) = self.nodes.get(&id) {
                stack.extend(spec.children.iter().copied());
            }
        }
        seen
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn spec(&self, id: u64) -> Option<&AriaSpec> {
        self.nodes.get(&id)
    }

    /// The node the application has focused, if the mirror knows it.
    pub fn focus(&self) -> Option<u64> {
        self.focus
    }

    /// Whether the focused node takes typed text, so the page keeps the focus on its own input.
    pub fn focus_takes_text(&self) -> bool {
        self.focus.and_then(|f| self.nodes.get(&f)).is_some_and(|s| s.role == "textbox")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use accesskit::{NodeId, TreeId, TreeInfo};

    fn node(role: Role, label: Option<&str>, children: &[u64]) -> Node {
        let mut n = Node::new(role);
        if let Some(l) = label {
            n.set_label(l);
        }
        n.set_children(children.iter().map(|c| NodeId(*c)).collect::<Vec<_>>());
        n
    }

    fn update(nodes: Vec<(u64, Node)>, root: Option<u64>, focus: u64) -> TreeUpdate {
        TreeUpdate {
            nodes: nodes.into_iter().map(|(i, n)| (NodeId(i), n)).collect(),
            tree: root.map(|r| TreeInfo::new(NodeId(r))),
            tree_id: TreeId::ROOT,
            focus: NodeId(focus),
        }
    }

    #[test]
    fn roles_labels_and_states_become_aria() {
        let mut n = node(Role::ListBoxOption, Some("main.rs"), &[]);
        n.set_selected(true);
        n.set_position_in_set(2);
        n.set_size_of_set(5);
        let spec = spec_of(&n);
        assert_eq!(spec.role, "option");
        assert_eq!(spec.attrs["aria-label"], "main.rs");
        assert_eq!(spec.attrs["aria-selected"], "true");
        assert_eq!(spec.attrs["aria-posinset"], "2");
        assert_eq!(spec.attrs["aria-setsize"], "5");
        assert!(spec.focusable);
    }

    #[test]
    fn labels_read_as_text_and_toggles_name_their_attribute() {
        let spec = spec_of(&node(Role::Label, Some("1 problem"), &[]));
        assert_eq!(spec.text.as_deref(), Some("1 problem"));
        assert!(!spec.attrs.contains_key("aria-label"));
        let mut b = node(Role::Button, Some("Word wrap"), &[]);
        b.set_toggled(Toggled::True);
        assert_eq!(spec_of(&b).attrs["aria-pressed"], "true");
        let mut c = node(Role::CheckBox, Some("Hidden files"), &[]);
        c.set_toggled(Toggled::Mixed);
        assert_eq!(spec_of(&c).attrs["aria-checked"], "mixed");
    }

    #[test]
    fn the_first_update_creates_everything_and_a_repeat_changes_nothing() {
        let mut mirror = Mirror::new();
        let u = update(
            vec![
                (1, node(Role::Window, Some("Taco"), &[2, 3])),
                (2, node(Role::Button, Some("Save"), &[])),
                (3, node(Role::Label, Some("Ready"), &[])),
            ],
            Some(1),
            2,
        );
        let ops = mirror.apply(&u);
        assert_eq!(ops.iter().filter(|o| matches!(o, Op::Upsert { .. })).count(), 3);
        assert!(ops.contains(&Op::Root(1)));
        assert!(ops.contains(&Op::Focus(Some(2))));
        assert_eq!(mirror.apply(&u), Vec::new());
        assert_eq!(mirror.len(), 3);
    }

    #[test]
    fn a_changed_label_is_one_upsert_and_a_dropped_child_is_removed() {
        let mut mirror = Mirror::new();
        mirror.apply(&update(
            vec![
                (1, node(Role::Window, None, &[2, 3])),
                (2, node(Role::Button, Some("Save"), &[])),
                (3, node(Role::Button, Some("Run"), &[])),
            ],
            Some(1),
            1,
        ));
        let ops = mirror.apply(&update(
            vec![(1, node(Role::Window, None, &[2])), (2, node(Role::Button, Some("Save all"), &[]))],
            None,
            1,
        ));
        assert_eq!(ops.iter().filter(|o| matches!(o, Op::Upsert { .. })).count(), 2);
        assert!(ops.contains(&Op::Remove { id: 3 }));
        assert_eq!(mirror.spec(2).unwrap().attrs["aria-label"], "Save all");
        assert!(mirror.spec(3).is_none());
    }

    #[test]
    fn focus_on_a_text_input_is_reported_so_the_page_can_keep_its_own_input() {
        let mut mirror = Mirror::new();
        mirror.apply(&update(
            vec![
                (1, node(Role::Window, None, &[2, 3])),
                (2, node(Role::MultilineTextInput, Some("main.rs"), &[])),
                (3, node(Role::Button, Some("Run"), &[])),
            ],
            Some(1),
            2,
        ));
        assert!(mirror.focus_takes_text());
        mirror.apply(&update(vec![], None, 3));
        assert_eq!(mirror.focus(), Some(3));
        assert!(!mirror.focus_takes_text());
    }
}
