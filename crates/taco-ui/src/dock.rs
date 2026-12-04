//! The docking model of the window: a tree of splits and panels, and what a person can do to it.
//!
//! The behaviour is that of the shell of Phenome Volumetric (`docs/look.md`): a split tree only,
//! no tabs between panels, no floating windows. The tree holds every panel, shown or hidden.
//! A split has a direction (`Row`: children side by side, `Col`: stacked) and every child has a
//! weight; the children of a split share its room in proportion to their weights. A hidden panel
//! keeps its place and its weight, so showing it again gives the old layout back. Everything here
//! is a pure function of the layout and numbers, so the rules are tested without a window.

use taco_render::Rect;

/// The least a panel keeps when a splitter is dragged, in px, along x and along y.
pub const MIN_X: f32 = 160.0;
pub const MIN_Y: f32 = 96.0;
/// Width of the bands along the four edges of the work area that dock a panel as a new column or row.
pub const EDGE_BAND: f32 = 24.0;
/// How far a press on a panel header moves before it becomes a drag, in px.
pub const DRAG_START: f32 = 4.0;
/// The outer part of a panel, as a fraction of its width or height, that is a drop zone on each side.
pub const ZONE: f32 = 0.3;
/// The step of one arrow key on a splitter, and of one with Shift, in px.
pub const KEY_STEP: f32 = 8.0;
pub const KEY_STEP_LARGE: f32 = 32.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    /// Children side by side.
    Row,
    /// Children stacked.
    Col,
}

/// A side of a panel or of the work area.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockSide {
    Left,
    Right,
    Top,
    Bottom,
}

impl DockSide {
    pub const ALL: [DockSide; 4] = [DockSide::Left, DockSide::Right, DockSide::Top, DockSide::Bottom];

    /// The direction of the split that puts something on this side.
    pub fn dir(self) -> Dir {
        match self {
            DockSide::Left | DockSide::Right => Dir::Row,
            DockSide::Top | DockSide::Bottom => Dir::Col,
        }
    }

    /// Whether the new neighbour comes before the old one in the split.
    fn before(self) -> bool {
        matches!(self, DockSide::Left | DockSide::Top)
    }

    /// The menu item that docks a panel on this edge of the window.
    pub fn menu_label(self) -> &'static str {
        match self {
            DockSide::Left => "Move to the left edge",
            DockSide::Right => "Move to the right edge",
            DockSide::Top => "Move to the top edge",
            DockSide::Bottom => "Move to the bottom edge",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    Panel { id: String, weight: f32 },
    Split { id: String, dir: Dir, weight: f32, children: Vec<Node> },
}

impl Node {
    pub fn panel(id: &str, weight: f32) -> Node {
        Node::Panel { id: id.to_owned(), weight }
    }

    pub fn split(id: &str, dir: Dir, weight: f32, children: Vec<Node>) -> Node {
        Node::Split { id: id.to_owned(), dir, weight, children }
    }

    pub fn id(&self) -> &str {
        match self {
            Node::Panel { id, .. } | Node::Split { id, .. } => id,
        }
    }

    pub fn weight(&self) -> f32 {
        match self {
            Node::Panel { weight, .. } | Node::Split { weight, .. } => *weight,
        }
    }

    fn with_weight(mut self, w: f32) -> Node {
        match &mut self {
            Node::Panel { weight, .. } | Node::Split { weight, .. } => *weight = w,
        }
        self
    }

    /// The ids of the panels in this subtree, in order.
    pub fn panel_ids(&self) -> Vec<String> {
        match self {
            Node::Panel { id, .. } => vec![id.clone()],
            Node::Split { children, .. } => children.iter().flat_map(Node::panel_ids).collect(),
        }
    }

    pub fn has_panel(&self, panel: &str) -> bool {
        match self {
            Node::Panel { id, .. } => id == panel,
            Node::Split { children, .. } => children.iter().any(|c| c.has_panel(panel)),
        }
    }

    fn all_ids(&self, out: &mut Vec<String>) {
        out.push(self.id().to_owned());
        if let Node::Split { children, .. } = self {
            for c in children {
                c.all_ids(out);
            }
        }
    }
}

/// The tree and the panels that are shown at the moment.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Layout {
    pub root: Option<Node>,
    /// The panels shown. The others keep their place in the tree.
    pub open: Vec<String>,
}

/// Where a dragged panel would land.
#[derive(Clone, Debug, PartialEq)]
pub enum DropTarget {
    /// A new column or row along an edge of the work area.
    Edge(DockSide),
    /// Beside another panel.
    Panel { id: String, side: DockSide },
}

impl Layout {
    pub fn panel_ids(&self) -> Vec<String> {
        self.root.as_ref().map(Node::panel_ids).unwrap_or_default()
    }

    pub fn is_open(&self, id: &str) -> bool {
        self.open.iter().any(|o| o == id)
    }

    /// The tree without the hidden panels, and without splits left empty. A split with one shown
    /// child gives way to the child, which takes the split's weight. Weights are kept.
    pub fn visible_tree(&self) -> Option<Node> {
        fn prune(n: &Node, open: &[String]) -> Option<Node> {
            match n {
                Node::Panel { id, .. } => open.contains(id).then(|| n.clone()),
                Node::Split { id, dir, weight, children } => {
                    let mut kept: Vec<Node> = children.iter().filter_map(|c| prune(c, open)).collect();
                    match kept.len() {
                        0 => None,
                        1 => Some(kept.remove(0).with_weight(*weight)),
                        _ => Some(Node::Split { id: id.clone(), dir: *dir, weight: *weight, children: kept }),
                    }
                }
            }
        }
        self.root.as_ref().and_then(|r| prune(r, &self.open))
    }

    /// One click on a rail button: shows the panel, or hides it. Returns whether the panel is shown now.
    pub fn toggle(&mut self, id: &str) -> bool {
        if !self.panel_ids().iter().any(|p| p == id) {
            return false;
        }
        if self.is_open(id) {
            self.open.retain(|o| o != id);
            false
        } else {
            self.open.push(id.to_owned());
            true
        }
    }

    pub fn show(&mut self, id: &str) {
        if !self.is_open(id) {
            self.toggle(id);
        }
    }

    pub fn hide(&mut self, id: &str) {
        self.open.retain(|o| o != id);
    }

    /// Puts panel `id` beside panel `target`, on `side` of it. The moved panel takes half of the
    /// room of the target; the panel that leaves its old place gives its room to its neighbour.
    /// The panel is shown afterwards.
    pub fn move_panel(&mut self, id: &str, target: &str, side: DockSide) {
        let Some(root) = &self.root else { return };
        let ids = root.panel_ids();
        if id == target || !ids.iter().any(|p| p == id) || !ids.iter().any(|p| p == target) {
            return;
        }
        let Some(rest) = normalize(remove_from(root.clone(), id)) else { return };
        self.root = normalize(Some(insert_beside(rest, target, id, side)));
        self.show(id);
    }

    /// Docks panel `id` on an edge of the whole work area, as a new column or row. It takes a
    /// quarter of what the others have together (a weight, not px).
    pub fn dock_panel(&mut self, id: &str, side: DockSide) {
        let Some(root) = &self.root else { return };
        if !root.has_panel(id) {
            return;
        }
        let rest = normalize(remove_from(root.clone(), id));
        self.show(id);
        let Some(rest) = rest else { return };
        let dir = side.dir();
        let merges = matches!(&rest, Node::Split { dir: d, .. } if *d == dir);
        let total = match &rest {
            Node::Split { children, dir: d, .. } if *d == dir => children.iter().map(Node::weight).sum(),
            other => other.weight(),
        };
        let moved = Node::panel(id, (total * 0.25).max(f32::EPSILON));
        let root = match rest {
            Node::Split { id: sid, dir: d, weight, mut children } if merges => {
                if side.before() {
                    children.insert(0, moved);
                } else {
                    children.push(moved);
                }
                Node::Split { id: sid, dir: d, weight, children }
            }
            other => {
                let fresh = next_id(Some(&other));
                let children = if side.before() { vec![moved, other] } else { vec![other, moved] };
                Node::split(&fresh, dir, 1.0, children)
            }
        };
        self.root = normalize(Some(root));
    }

    /// Sets the weights of some children of one split; `weights` name a child by its id or by a
    /// panel inside it (a split with one shown panel stands in the visible tree under that
    /// panel's id). The splitter between two panels changes two.
    pub fn set_weights(&mut self, split: &str, weights: &[(&str, f32)]) {
        fn walk(n: &mut Node, split: &str, weights: &[(&str, f32)]) {
            let Node::Split { id, children, .. } = n else { return };
            if id == split {
                for c in children.iter_mut() {
                    let hit = weights.iter().find(|(k, _)| *k == c.id() || c.has_panel(k));
                    if let Some((_, w)) = hit
                        && *w > 0.0
                        && w.is_finite()
                    {
                        match c {
                            Node::Panel { weight, .. } | Node::Split { weight, .. } => *weight = *w,
                        }
                    }
                }
            } else {
                for c in children.iter_mut() {
                    walk(c, split, weights);
                }
            }
        }
        if let Some(root) = &mut self.root {
            walk(root, split, weights);
        }
    }

    /// Adds a new panel `id` beside panel `target`, on `side` of it, taking half of its room, and
    /// shows it. Does nothing when the tree has `id` already or lacks `target`.
    pub fn add_panel(&mut self, id: &str, target: &str, side: DockSide) {
        let Some(root) = &self.root else { return };
        if root.has_panel(id) || !root.has_panel(target) {
            return;
        }
        self.root = normalize(Some(insert_beside(root.clone(), target, id, side)));
        self.show(id);
    }

    /// Takes panel `id` out of the tree for good (not a hide); its room goes to its neighbour.
    pub fn remove_panel(&mut self, id: &str) {
        if let Some(root) = self.root.take() {
            self.root = normalize(remove_from(root, id));
        }
        self.open.retain(|o| o != id);
    }

    pub fn apply_drop(&mut self, id: &str, target: &DropTarget) {
        match target {
            DropTarget::Edge(side) => self.dock_panel(id, *side),
            DropTarget::Panel { id: other, side } => self.move_panel(id, other, *side),
        }
    }

    /// Whether the tree is well formed and holds exactly `ids` as panels: ids are unique, weights
    /// are positive and finite, a split has children.
    pub fn is_valid_for(&self, ids: &[&str]) -> bool {
        let Some(root) = &self.root else { return ids.is_empty() };
        fn ok(n: &Node) -> bool {
            let w = n.weight();
            if !(w.is_finite() && w > 0.0) {
                return false;
            }
            match n {
                Node::Panel { .. } => true,
                Node::Split { children, .. } => !children.is_empty() && children.iter().all(ok),
            }
        }
        let mut all = Vec::new();
        root.all_ids(&mut all);
        let unique = {
            let mut sorted = all.clone();
            sorted.sort();
            sorted.windows(2).all(|w| w[0] != w[1])
        };
        let panels = root.panel_ids();
        ok(root) && unique && panels.len() == ids.len() && ids.iter().all(|i| panels.iter().any(|p| p == i))
    }

    /// A stored layout made to fit the panels of the program. A panel the program no longer has
    /// is removed (its room goes to its neighbour). A panel the stored layout lacks is put back
    /// where `defaults` has it, next to the panel that is its neighbour there and is in the
    /// stored layout; it is shown when `defaults` shows it. Panels already in the stored layout
    /// keep their place, weight and state, so a new version of the program does not undo a
    /// person's layout. Without a usable tree the defaults are returned.
    pub fn reconciled(stored: Layout, defaults: &Layout) -> Layout {
        Layout::reconciled_keeping(stored, defaults, |_| false)
    }

    /// [`Layout::reconciled`] that also keeps the panels of `stored` that `keep` accepts, though
    /// `defaults` does not have them: the instances of a panel the person made (a second editor).
    pub fn reconciled_keeping(stored: Layout, defaults: &Layout, keep: impl Fn(&str) -> bool) -> Layout {
        let mut want = defaults.panel_ids();
        let extra: Vec<String> = stored.panel_ids().into_iter().filter(|id| keep(id) && !want.contains(id)).collect();
        want.extend(extra);
        let mut layout = stored;
        let usable = layout.root.as_ref().is_some_and(|root| {
            let mut all = Vec::new();
            root.all_ids(&mut all);
            all.sort();
            let unique = all.windows(2).all(|w| w[0] != w[1]);
            fn finite(n: &Node) -> bool {
                n.weight().is_finite()
                    && n.weight() > 0.0
                    && match n {
                        Node::Panel { .. } => true,
                        Node::Split { children, .. } => !children.is_empty() && children.iter().all(finite),
                    }
            }
            unique && finite(root)
        });
        if !usable {
            return defaults.clone();
        }
        for id in layout.panel_ids() {
            if !want.contains(&id) {
                layout.root = normalize(layout.root.take().and_then(|r| remove_from(r, &id)));
            }
        }
        layout.open.retain(|o| want.contains(o));
        layout.open.dedup();
        for id in &want {
            if layout.panel_ids().contains(id) {
                continue;
            }
            let weight = defaults.root.as_ref().and_then(|r| find_weight(r, id)).unwrap_or(1.0);
            match (&layout.root, default_neighbour(defaults, id)) {
                (None, _) => layout.root = Some(Node::panel(id, weight)),
                (Some(root), Some((near, side))) if root.has_panel(&near) => {
                    let rest = root.clone();
                    layout.root = normalize(Some(insert_beside(rest, &near, id, side)));
                    set_panel_weight(layout.root.as_mut(), id, weight);
                }
                _ => {
                    layout.root = normalize(Some(Node::split(
                        &next_id(layout.root.as_ref()),
                        Dir::Col,
                        1.0,
                        vec![layout.root.take().expect("a root"), Node::panel(id, weight)],
                    )));
                }
            }
            if defaults.is_open(id) {
                layout.open.push(id.clone());
            }
        }
        layout
    }
}

fn find_weight(n: &Node, id: &str) -> Option<f32> {
    match n {
        Node::Panel { id: p, weight } => (p == id).then_some(*weight),
        Node::Split { children, .. } => children.iter().find_map(|c| find_weight(c, id)),
    }
}

fn set_panel_weight(n: Option<&mut Node>, id: &str, w: f32) {
    match n {
        Some(Node::Panel { id: p, weight }) if p == id => *weight = w,
        Some(Node::Split { children, .. }) => {
            for c in children {
                set_panel_weight(Some(c), id, w);
            }
        }
        _ => {}
    }
}

/// The panel next to `id` in `layout` and the side of it that `id` is on: the previous sibling's
/// last panel (`id` after it) or, for the first child, the next sibling's first panel.
fn default_neighbour(layout: &Layout, id: &str) -> Option<(String, DockSide)> {
    fn walk(n: &Node, id: &str) -> Option<(String, DockSide)> {
        let Node::Split { dir, children, .. } = n else { return None };
        if let Some(at) = children.iter().position(|c| matches!(c, Node::Panel { id: p, .. } if p == id)) {
            let (after, before) = match dir {
                Dir::Row => (DockSide::Right, DockSide::Left),
                Dir::Col => (DockSide::Bottom, DockSide::Top),
            };
            if at > 0 {
                return children[at - 1].panel_ids().last().map(|p| (p.clone(), after));
            }
            return children.get(1).and_then(|c| c.panel_ids().first().map(|p| (p.clone(), before)));
        }
        children.iter().find_map(|c| walk(c, id))
    }
    layout.root.as_ref().and_then(|r| walk(r, id))
}

/// Drops empty splits, lets a split with one child give way to the child (which takes the
/// split's weight), and merges a split into a parent with the same direction (its children
/// share the weight of the split in their old proportions).
pub fn normalize(node: Option<Node>) -> Option<Node> {
    let node = node?;
    let Node::Split { id, dir, weight, children } = node else { return Some(node) };
    let mut flat: Vec<Node> = Vec::new();
    for raw in children {
        let Some(c) = normalize(Some(raw)) else { continue };
        match c {
            Node::Split { dir: d, weight: w, children: inner, .. } if d == dir => {
                let sum: f32 = inner.iter().map(Node::weight).sum::<f32>().max(f32::EPSILON);
                for k in inner {
                    let share = k.weight() / sum * w;
                    flat.push(k.with_weight(share));
                }
            }
            other => flat.push(other),
        }
    }
    match flat.len() {
        0 => None,
        1 => Some(flat.remove(0).with_weight(weight)),
        _ => Some(Node::Split { id, dir, weight, children: flat }),
    }
}

/// The tree without panel `id`. The room it had goes to its neighbour (the one before it, or the
/// first one), so the other panels keep their size.
fn remove_from(node: Node, id: &str) -> Option<Node> {
    match node {
        Node::Panel { id: p, .. } if p == id => None,
        Node::Panel { .. } => Some(node),
        Node::Split { id: sid, dir, weight, mut children } => {
            let Some(at) = children.iter().position(|c| c.has_panel(id)) else {
                return Some(Node::Split { id: sid, dir, weight, children });
            };
            let gone = children.remove(at);
            let gone_weight = gone.weight();
            match remove_from(gone, id) {
                Some(next) => children.insert(at, next),
                None => {
                    let heir = at.saturating_sub(1);
                    if let Some(h) = children.get_mut(heir) {
                        let w = h.weight() + gone_weight;
                        *h = std::mem::replace(h, Node::panel("", 1.0)).with_weight(w);
                    }
                }
            }
            if children.is_empty() { None } else { Some(Node::Split { id: sid, dir, weight, children }) }
        }
    }
}

/// An id for a new split: `s1`, `s2`, ... the first that no node of the tree has.
fn next_id(root: Option<&Node>) -> String {
    let mut ids = Vec::new();
    if let Some(r) = root {
        r.all_ids(&mut ids);
    }
    (1..).map(|n| format!("s{n}")).find(|c| !ids.contains(c)).expect("an unused id")
}

fn insert_beside(root: Node, target: &str, moved: &str, side: DockSide) -> Node {
    let dir = side.dir();
    let fresh = next_id(Some(&root));
    fn walk(node: Node, target: &str, moved: &str, side: DockSide, dir: Dir, fresh: &str) -> Node {
        match node {
            Node::Panel { id, weight } => {
                if id != target {
                    return Node::Panel { id, weight };
                }
                let (a, b) = (Node::panel(&id, 1.0), Node::panel(moved, 1.0));
                Node::split(fresh, dir, weight, if side.before() { vec![b, a] } else { vec![a, b] })
            }
            Node::Split { id, dir: d, weight, mut children } => {
                let at = children.iter().position(|c| matches!(c, Node::Panel { id, .. } if id == target));
                if let Some(at) = at
                    && d == dir
                {
                    let half = children[at].weight() / 2.0;
                    let old = children.remove(at).with_weight(half);
                    let new = Node::panel(moved, half);
                    if side.before() {
                        children.splice(at..at, [new, old]);
                    } else {
                        children.splice(at..at, [old, new]);
                    }
                    return Node::Split { id, dir: d, weight, children };
                }
                let children = children.into_iter().map(|c| walk(c, target, moved, side, dir, fresh)).collect();
                Node::Split { id, dir: d, weight, children }
            }
        }
    }
    walk(root, target, moved, side, dir, &fresh)
}

// ---- pointer geometry ----

/// The side zone of `panel` that the point is in: the outer 30% on the left and right over the
/// full height, the outer 30% at the top and bottom between them. None in the middle or outside.
pub fn zone_at(x: f32, y: f32, panel: Rect) -> Option<DockSide> {
    if panel.w <= 0.0 || panel.h <= 0.0 {
        return None;
    }
    let (fx, fy) = ((x - panel.x) / panel.w, (y - panel.y) / panel.h);
    if !(0.0..=1.0).contains(&fx) || !(0.0..=1.0).contains(&fy) {
        return None;
    }
    if fx < ZONE {
        Some(DockSide::Left)
    } else if fx > 1.0 - ZONE {
        Some(DockSide::Right)
    } else if fy < ZONE {
        Some(DockSide::Top)
    } else if fy > 1.0 - ZONE {
        Some(DockSide::Bottom)
    } else {
        None
    }
}

fn within(x: f32, y: f32, r: Rect) -> bool {
    x >= r.x && x <= r.right() && y >= r.y && y <= r.bottom()
}

/// The drop target under the pointer: the four edge bands of the work area win over panels; the
/// dragged panel is not a target; the middle of a panel is none.
pub fn drop_target_at(x: f32, y: f32, area: Rect, panels: &[(String, Rect)], dragged: &str) -> Option<DropTarget> {
    if !within(x, y, area) {
        return None;
    }
    let distances = [
        (DockSide::Left, x - area.x),
        (DockSide::Right, area.right() - x),
        (DockSide::Top, y - area.y),
        (DockSide::Bottom, area.bottom() - y),
    ];
    let (side, distance) = distances.into_iter().fold(distances[0], |a, b| if b.1 < a.1 { b } else { a });
    if distance <= EDGE_BAND {
        return Some(DropTarget::Edge(side));
    }
    for (id, rect) in panels {
        if id == dragged || !within(x, y, *rect) {
            continue;
        }
        return zone_at(x, y, *rect).map(|side| DropTarget::Panel { id: id.clone(), side });
    }
    None
}

/// A slice of `r` along `side`: `fraction` of its width or height, at most `max` px.
fn slice(r: Rect, side: DockSide, fraction: f32, max: f32) -> Rect {
    let (w, h) = ((r.w * fraction).min(max), (r.h * fraction).min(max));
    match side {
        DockSide::Left => Rect::new(r.x, r.y, w, r.h),
        DockSide::Right => Rect::new(r.right() - w, r.y, w, r.h),
        DockSide::Top => Rect::new(r.x, r.y, r.w, h),
        DockSide::Bottom => Rect::new(r.x, r.bottom() - h, r.w, h),
    }
}

/// The rectangle the dragged panel takes if it is dropped on `target`: for an edge, a slice of
/// 22% of the work area at most 360 px wide or high; for a panel, half of that panel.
pub fn preview_box(target: &DropTarget, area: Rect, panels: &[(String, Rect)]) -> Option<Rect> {
    match target {
        DropTarget::Edge(side) => Some(slice(area, *side, 0.22, 360.0)),
        DropTarget::Panel { id, side } => {
            panels.iter().find(|(p, _)| p == id).map(|(_, r)| slice(*r, *side, 0.5, f32::INFINITY))
        }
    }
}

/// What a drop dot stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dot {
    /// A new column or row along an edge of the work area.
    Edge(DockSide),
    /// A side zone of the panel under the pointer.
    Zone(DockSide),
}

/// The places where the drop dots are: the centres of the four edge bands, and the centres of the
/// four zones of the panel under the pointer (the top and bottom zones stop where the left and
/// right ones begin, so the four do not overlap). The dot of the target under the pointer is
/// the one that is drawn larger.
pub fn drop_dots(area: Rect, hover: Option<Rect>) -> Vec<(Dot, (f32, f32))> {
    let centre = |r: Rect| (r.x + r.w / 2.0, r.y + r.h / 2.0);
    let mut dots = Vec::new();
    for side in DockSide::ALL {
        let band = match side {
            DockSide::Left => Rect::new(area.x, area.y, EDGE_BAND, area.h),
            DockSide::Right => Rect::new(area.right() - EDGE_BAND, area.y, EDGE_BAND, area.h),
            DockSide::Top => Rect::new(area.x, area.y, area.w, EDGE_BAND),
            DockSide::Bottom => Rect::new(area.x, area.bottom() - EDGE_BAND, area.w, EDGE_BAND),
        };
        dots.push((Dot::Edge(side), centre(band)));
    }
    if let Some(h) = hover {
        for side in DockSide::ALL {
            let b = slice(h, side, ZONE, f32::INFINITY);
            let zone = match side {
                DockSide::Top | DockSide::Bottom => Rect::new(h.x + h.w * ZONE, b.y, h.w * (1.0 - 2.0 * ZONE), b.h),
                _ => b,
            };
            dots.push((Dot::Zone(side), centre(zone)));
        }
    }
    dots
}

// ---- splitters ----

/// The splitter between two neighbours moves `delta` px. Both keep at least `min` px (or half of
/// what they have together, when that is less); together they keep their weight and their room.
/// `px` are the sizes now, `weights` the weights now; the result is the new weights.
pub fn resize_pair(weights: (f32, f32), px: (f32, f32), delta: f32, min: f32) -> (f32, f32) {
    let total = px.0 + px.1;
    if total <= 0.0 {
        return weights;
    }
    let low = min.min(total / 2.0);
    let a = (px.0 + delta).clamp(low, total - low);
    let sum = weights.0 + weights.1;
    (sum * a / total, sum * (total - a) / total)
}

/// What an arrow key, Home or End does to a splitter: a number of px, or the whole room (`None`
/// when the key does nothing). `along_x` is whether the splitter is vertical (panels side by side).
pub fn splitter_key(key: &str, along_x: bool, shift: bool) -> Option<SplitterMove> {
    let step = if shift { KEY_STEP_LARGE } else { KEY_STEP };
    match (key, along_x) {
        ("home", _) => Some(SplitterMove::Start),
        ("end", _) => Some(SplitterMove::End),
        ("right", true) | ("down", false) => Some(SplitterMove::By(step)),
        ("left", true) | ("up", false) => Some(SplitterMove::By(-step)),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SplitterMove {
    By(f32),
    Start,
    End,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(id: &str, w: f32) -> Node {
        Node::panel(id, w)
    }

    /// Left column, the middle (editor over a row of bottom panels), as the editor starts.
    fn sample() -> Layout {
        let bottom = Node::split("bottom", Dir::Row, 240.0, vec![p("term", 1.0), p("probs", 1.0), p("tasks", 1.0)]);
        let mid = Node::split("mid", Dir::Col, 1000.0, vec![p("editor", 520.0), bottom]);
        Layout {
            root: Some(Node::split("root", Dir::Row, 1.0, vec![p("files", 260.0), mid])),
            open: vec!["files".into(), "editor".into()],
        }
    }

    fn ids(l: &Layout) -> Vec<String> {
        l.panel_ids()
    }

    #[test]
    fn hidden_panels_keep_their_place_and_weight() {
        let mut l = sample();
        l.toggle("term");
        l.toggle("tasks");
        let visible = l.visible_tree().unwrap();
        assert_eq!(visible.panel_ids(), ["files", "editor", "term", "tasks"]);
        l.toggle("term");
        l.toggle("tasks");
        // Hiding and showing changed nothing in the tree itself.
        assert_eq!(l.root, sample().root);
    }

    #[test]
    fn a_split_with_one_shown_child_gives_way_to_it_and_keeps_its_weight() {
        let mut l = sample();
        l.toggle("term");
        let Node::Split { children, .. } = l.visible_tree().unwrap() else { panic!() };
        let Node::Split { children: mid, .. } = &children[1] else { panic!() };
        // The bottom row has one shown panel: it stands in the middle column with the weight of the row.
        assert_eq!(mid[1], p("term", 240.0));
    }

    #[test]
    fn nothing_shown_gives_no_tree() {
        let l = Layout { open: vec![], ..sample() };
        assert_eq!(l.visible_tree(), None);
    }

    #[test]
    fn normalize_merges_a_split_into_a_parent_with_the_same_direction() {
        let inner = Node::split("in", Dir::Row, 300.0, vec![p("a", 1.0), p("b", 3.0)]);
        let outer = Node::split("out", Dir::Row, 1.0, vec![p("x", 100.0), inner]);
        let Some(Node::Split { children, .. }) = normalize(Some(outer)) else { panic!() };
        assert_eq!(children, vec![p("x", 100.0), p("a", 75.0), p("b", 225.0)]);
    }

    #[test]
    fn normalize_drops_empty_splits_and_unwraps_single_children() {
        let n = Node::split("a", Dir::Row, 5.0, vec![Node::split("b", Dir::Col, 1.0, vec![]), p("only", 2.0)]);
        assert_eq!(normalize(Some(n)), Some(p("only", 5.0)));
        assert_eq!(normalize(Some(Node::split("a", Dir::Row, 1.0, vec![]))), None);
    }

    #[test]
    fn the_room_of_a_removed_panel_goes_to_its_neighbour() {
        let n = Node::split("s", Dir::Row, 1.0, vec![p("a", 100.0), p("b", 200.0), p("c", 300.0)]);
        let Some(Node::Split { children, .. }) = remove_from(n.clone(), "b") else { panic!() };
        assert_eq!(children, vec![p("a", 300.0), p("c", 300.0)]);
        let Some(Node::Split { children, .. }) = remove_from(n, "a") else { panic!() };
        assert_eq!(children, vec![p("b", 300.0), p("c", 300.0)]);
    }

    #[test]
    fn moving_beside_a_panel_halves_the_room_of_the_target() {
        let mut l = sample();
        l.move_panel("files", "editor", DockSide::Bottom);
        assert!(l.is_open("files"));
        let ids = ids(&l);
        assert_eq!(ids.len(), 5);
        let root = l.root.unwrap();
        // The files panel left the left column, the root row had one child left and gave way to it:
        // the middle column now holds the editor, the files panel under it, and the bottom row.
        let Node::Split { dir, children, .. } = &root else { panic!("{root:?}") };
        assert_eq!(*dir, Dir::Col);
        assert_eq!(children.iter().map(Node::id).collect::<Vec<_>>(), ["editor", "files", "bottom"]);
        assert_eq!((children[0].weight(), children[1].weight()), (260.0, 260.0), "half of the 520 of the editor each");
    }

    #[test]
    fn moving_onto_itself_or_an_unknown_panel_changes_nothing() {
        let mut l = sample();
        let before = l.clone();
        l.move_panel("files", "files", DockSide::Left);
        l.move_panel("files", "nowhere", DockSide::Left);
        l.move_panel("nowhere", "files", DockSide::Left);
        assert_eq!(l, before);
    }

    #[test]
    fn docking_on_an_edge_makes_a_new_column_of_a_quarter_of_the_others() {
        let mut l = sample();
        l.dock_panel("term", DockSide::Left);
        let Some(Node::Split { dir, children, .. }) = &l.root else { panic!() };
        assert_eq!(*dir, Dir::Row);
        assert_eq!(children[0].id(), "term");
        let others: f32 = children[1..].iter().map(Node::weight).sum();
        assert!((children[0].weight() - others * 0.25).abs() < 0.01, "{} of {others}", children[0].weight());
        assert!(l.is_open("term"));
        assert_eq!(ids(&l).len(), 5);
    }

    #[test]
    fn docking_on_the_bottom_edge_puts_a_row_under_everything() {
        let mut l = sample();
        l.dock_panel("files", DockSide::Bottom);
        let Some(Node::Split { dir, children, .. }) = &l.root else { panic!() };
        assert_eq!(*dir, Dir::Col);
        assert_eq!(children.last().unwrap().id(), "files");
        assert!(children[0].weight() > 0.0);
    }

    #[test]
    fn set_weights_names_a_child_or_a_panel_inside_it() {
        let mut l = sample();
        l.set_weights("root", &[("files", 300.0), ("editor", 900.0)]);
        let Some(Node::Split { children, .. }) = &l.root else { panic!() };
        assert_eq!(children[0].weight(), 300.0);
        // "editor" is inside the middle column, which is the child of the root.
        assert_eq!(children[1].weight(), 900.0);
        l.set_weights("root", &[("files", -1.0), ("editor", f32::NAN)]);
        let Some(Node::Split { children, .. }) = &l.root else { panic!() };
        assert_eq!((children[0].weight(), children[1].weight()), (300.0, 900.0), "bad weights are ignored");
    }

    #[test]
    fn a_layout_with_a_panel_too_few_or_too_many_is_not_valid_for_the_panels_of_the_program() {
        let l = sample();
        assert!(l.is_valid_for(&["files", "editor", "term", "probs", "tasks"]));
        assert!(!l.is_valid_for(&["files", "editor", "term", "probs"]));
        assert!(!l.is_valid_for(&["files", "editor", "term", "probs", "tasks", "extra"]));
        let mut bad = sample();
        bad.set_weights("root", &[("files", 1.0)]);
        if let Some(Node::Split { children, .. }) = &mut bad.root {
            children[0] = p("files", 0.0);
        }
        assert!(!bad.is_valid_for(&["files", "editor", "term", "probs", "tasks"]));
    }

    #[test]
    fn a_stored_layout_falls_back_to_the_defaults_panel_by_panel() {
        let defaults = sample();
        // The person moved "files" to the right edge and hid the editor.
        let mut stored = sample();
        stored.dock_panel("files", DockSide::Right);
        stored.hide("editor");
        // A new version has a panel "refs" next to "tasks" and no panel "probs".
        let mut newer = sample();
        if let Some(Node::Split { children, .. }) = &mut newer.root {
            let Node::Split { children: mid, .. } = &mut children[1] else { panic!() };
            let Node::Split { children: row, .. } = &mut mid[1] else { panic!() };
            row.retain(|c| c.id() != "probs");
            row.push(p("refs", 1.0));
        }
        let fitted = Layout::reconciled(stored.clone(), &newer);
        let got = fitted.panel_ids();
        assert!(got.contains(&"refs".to_owned()) && !got.contains(&"probs".to_owned()), "{got:?}");
        assert_eq!(got.len(), 5);
        // What the person did stays: "files" is at the right edge, the editor is hidden.
        let Some(Node::Split { children, .. }) = &fitted.root else { panic!() };
        assert_eq!(children.last().unwrap().id(), "files");
        assert!(!fitted.is_open("editor"));
        // "refs" sits next to "tasks", as in the defaults, and is hidden as there.
        let visible_all = Layout { open: fitted.panel_ids(), ..fitted.clone() };
        let order = visible_all.visible_tree().unwrap().panel_ids();
        let (t, r) = (order.iter().position(|i| i == "tasks"), order.iter().position(|i| i == "refs"));
        assert_eq!(r.unwrap(), t.unwrap() + 1, "{order:?}");
        assert!(!fitted.is_open("refs"));
        // Nothing usable stored: the defaults.
        assert_eq!(Layout::reconciled(Layout::default(), &defaults), defaults);
    }

    #[test]
    fn a_panel_is_added_beside_another_and_removed_again() {
        let mut l = sample();
        l.add_panel("editor-2", "editor", DockSide::Right);
        assert!(l.is_open("editor-2"));
        assert_eq!(l.visible_tree().unwrap().panel_ids(), ["files", "editor", "editor-2"]);
        // The two share the room the editor had.
        let Some(Node::Split { children, .. }) = &l.root else { panic!() };
        let Node::Split { children: mid, .. } = &children[1] else { panic!() };
        let Node::Split { dir, children: pair, .. } = &mid[0] else { panic!("{mid:?}") };
        assert_eq!(*dir, Dir::Row);
        assert_eq!(pair[0].weight(), pair[1].weight());
        // A second add of the same id, or beside a panel that is not there, does nothing.
        let before = l.clone();
        l.add_panel("editor-2", "editor", DockSide::Left);
        l.add_panel("editor-3", "nowhere", DockSide::Left);
        assert_eq!(l, before);
        l.remove_panel("editor-2");
        assert!(!l.panel_ids().contains(&"editor-2".to_owned()) && !l.is_open("editor-2"));
        assert_eq!(l.root, sample().root, "the editor has its old room back");
    }

    #[test]
    fn a_stored_layout_keeps_the_panels_the_program_accepts_without_the_defaults_having_them() {
        let mut stored = sample();
        stored.add_panel("editor-2", "editor", DockSide::Bottom);
        stored.add_panel("other", "editor", DockSide::Left);
        let got = Layout::reconciled_keeping(stored.clone(), &sample(), |id| id.starts_with("editor-"));
        assert!(got.panel_ids().contains(&"editor-2".to_owned()) && got.is_open("editor-2"));
        assert!(!got.panel_ids().contains(&"other".to_owned()), "what is not accepted goes");
        assert!(!Layout::reconciled(stored, &sample()).panel_ids().contains(&"editor-2".to_owned()));
    }

    #[test]
    fn the_four_edge_bands_win_over_panels_and_the_middle_of_a_panel_is_no_target() {
        let area = Rect::new(0.0, 0.0, 1000.0, 600.0);
        let panels = vec![
            ("a".to_owned(), Rect::new(0.0, 0.0, 500.0, 600.0)),
            ("b".to_owned(), Rect::new(500.0, 0.0, 500.0, 600.0)),
        ];
        assert_eq!(drop_target_at(10.0, 300.0, area, &panels, "b"), Some(DropTarget::Edge(DockSide::Left)));
        assert_eq!(drop_target_at(995.0, 300.0, area, &panels, "a"), Some(DropTarget::Edge(DockSide::Right)));
        assert_eq!(drop_target_at(300.0, 5.0, area, &panels, "b"), Some(DropTarget::Edge(DockSide::Top)));
        assert_eq!(drop_target_at(300.0, 595.0, area, &panels, "b"), Some(DropTarget::Edge(DockSide::Bottom)));
        // The outer 30% of "a" (x < 150 after the band) is its left zone, the middle nothing.
        assert_eq!(
            drop_target_at(100.0, 300.0, area, &panels, "b"),
            Some(DropTarget::Panel { id: "a".into(), side: DockSide::Left })
        );
        assert_eq!(drop_target_at(250.0, 300.0, area, &panels, "b"), None);
        assert_eq!(
            drop_target_at(250.0, 100.0, area, &panels, "b"),
            Some(DropTarget::Panel { id: "a".into(), side: DockSide::Top })
        );
        // The dragged panel is not a target.
        assert_eq!(drop_target_at(750.0, 300.0, area, &panels, "b"), None);
        assert_eq!(drop_target_at(-5.0, 300.0, area, &panels, "b"), None);
    }

    #[test]
    fn the_preview_of_an_edge_is_22_percent_at_most_360_px() {
        let area = Rect::new(0.0, 0.0, 1000.0, 600.0);
        let left = preview_box(&DropTarget::Edge(DockSide::Left), area, &[]).unwrap();
        assert_eq!((left.x, left.w, left.h), (0.0, 220.0, 600.0));
        let wide = Rect::new(0.0, 0.0, 3000.0, 2000.0);
        let right = preview_box(&DropTarget::Edge(DockSide::Right), wide, &[]).unwrap();
        assert_eq!((right.w, right.x), (360.0, 2640.0));
        let bottom = preview_box(&DropTarget::Edge(DockSide::Bottom), wide, &[]).unwrap();
        assert_eq!((bottom.h, bottom.y), (360.0, 1640.0));
        let panels = vec![("a".to_owned(), Rect::new(100.0, 100.0, 400.0, 200.0))];
        let half = preview_box(&DropTarget::Panel { id: "a".into(), side: DockSide::Top }, area, &panels).unwrap();
        assert_eq!((half.x, half.y, half.w, half.h), (100.0, 100.0, 400.0, 100.0));
    }

    #[test]
    fn there_are_four_edge_dots_and_four_more_over_a_panel() {
        let area = Rect::new(0.0, 0.0, 1000.0, 600.0);
        assert_eq!(drop_dots(area, None).len(), 4);
        let dots = drop_dots(area, Some(Rect::new(100.0, 100.0, 400.0, 200.0)));
        assert_eq!(dots.len(), 8);
        // The dot of the left edge is in the middle of its band.
        assert_eq!(dots[0], (Dot::Edge(DockSide::Left), (12.0, 300.0)));
        // The top zone of the panel stops where the left and right zones begin: x from 220 to 380.
        let top = dots.iter().find(|(d, _)| *d == Dot::Zone(DockSide::Top)).unwrap();
        assert_eq!(top.1, (300.0, 130.0));
    }

    #[test]
    fn a_splitter_keeps_both_neighbours_at_the_minimum_and_the_total() {
        // 300 px and 500 px with weights 3 and 5: 100 px to the right gives 400 and 400.
        let (a, b) = resize_pair((3.0, 5.0), (300.0, 500.0), 100.0, 160.0);
        assert!((a - 4.0).abs() < 1e-4 && (b - 4.0).abs() < 1e-4);
        // Far to the left: the first stops at 160 px of 800.
        let (a, b) = resize_pair((3.0, 5.0), (300.0, 500.0), -900.0, 160.0);
        assert!((a - 8.0 * 160.0 / 800.0).abs() < 1e-4 && (a + b - 8.0).abs() < 1e-4);
        // Two neighbours that are small together: the minimum is half of their room.
        let (a, _) = resize_pair((1.0, 1.0), (100.0, 100.0), 90.0, 160.0);
        assert!((a - 1.0).abs() < 1e-4);
        assert_eq!(resize_pair((1.0, 2.0), (0.0, 0.0), 10.0, 160.0), (1.0, 2.0));
    }

    #[test]
    fn splitter_keys_move_8_px_32_with_shift_and_home_end_go_to_the_limits() {
        assert_eq!(splitter_key("right", true, false), Some(SplitterMove::By(8.0)));
        assert_eq!(splitter_key("left", true, true), Some(SplitterMove::By(-32.0)));
        assert_eq!(splitter_key("down", false, false), Some(SplitterMove::By(8.0)));
        assert_eq!(splitter_key("up", false, true), Some(SplitterMove::By(-32.0)));
        assert_eq!(splitter_key("up", true, false), None);
        assert_eq!(splitter_key("home", false, false), Some(SplitterMove::Start));
        assert_eq!(splitter_key("end", true, false), Some(SplitterMove::End));
    }
}
