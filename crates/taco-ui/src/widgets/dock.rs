//! The dock: the panels of the window in the layout of [`crate::dock`], with splitters, drag
//! and drop of panels by their headers, a "..." menu in every header and a maximized view.
//!
//! The widget is a function of an [`Entity<DockState>`] and the panels the program built for this
//! frame. A hidden panel is simply not built: whatever it holds (a terminal, a list state, an
//! editor) lives in the program's own entities, so it stays alive, and nothing is ever laid out
//! at a size of 0 and then resized. The layout is state; the program saves it when
//! [`DockState::revision`] changes and no pointer is held.

use std::collections::HashMap;
use std::rc::Rc;

use accesskit::{Orientation, Role};
use taco_render::{Color, Rect};

use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::dock::{
    DRAG_START, Dir, DockSide, Dot, DropTarget, Layout, MIN_X, MIN_Y, Node, SplitterMove, drop_dots, drop_target_at,
    preview_box, resize_pair,
};
use crate::element::{Cursor, Element, Id, Side, div, text};
use crate::icons::{Icon, SIZE_SMALL, icon, icon_sized};
use crate::input::{Keystroke, Pointer, PointerPhase};
use crate::widgets::icon_button::icon_button;
use crate::widgets::menu::{MenuEdges, MenuItem, MenuState, menu_with};
use crate::widgets::panel::{Grip, PanelHeader, panel_with};
use crate::widgets::split::GAP;

/// A panel the program built for this frame.
pub struct DockPanel {
    pub id: String,
    pub title: String,
    pub icon: Icon,
    /// The header with the panel's own options, counter and actions; the dock adds the handle and the "..." menu.
    pub header: PanelHeader,
    pub body: Element,
    /// What a key does that nothing inside the card took (Escape hands the focus back to the file).
    pub on_key: Option<Rc<dyn Fn(&mut Cx, &Keystroke) -> bool>>,
    /// An instance the person made (a second editor): its menu has "Close panel" in place of
    /// "Hide panel", and the program is told with [`DockEvent::CloseRequested`].
    pub closable: bool,
    /// An editor: its menu has "Split right" and "Split down", and the program is told with
    /// [`DockEvent::SplitRequested`].
    pub splittable: bool,
}

/// What the program may want to announce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockEvent {
    Maximized(String),
    Restored(String),
    /// "Close panel" in the menu of a closable panel.
    CloseRequested(String),
    /// "Split right" or "Split down" in the menu of a splittable panel: a new panel on that side of it.
    SplitRequested(String, DockSide),
}

struct Drag {
    panel: String,
    start: (f32, f32),
    pos: (f32, f32),
    active: bool,
    target: Option<DropTarget>,
    /// The panel under the pointer other than the dragged one, whose four zones are shown.
    hover: Option<String>,
}

struct Resize {
    split: String,
    prev: String,
    next: String,
    start: f32,
    px: (f32, f32),
    weights: (f32, f32),
    along_x: bool,
}

pub struct DockState {
    pub layout: Layout,
    maximized: Option<String>,
    drag: Option<Drag>,
    resize: Option<Resize>,
    /// The panel whose "..." menu is open and the button it hangs from.
    menu: Option<(String, Rect)>,
    menu_state: Entity<MenuState>,
    restore_focus: Option<Id>,
    /// Counts what changed in the layout: the program saves it when this moves and no pointer is held.
    pub revision: u64,
    /// The last thing worth announcing; the program takes it.
    pub event: Option<DockEvent>,
}

impl DockState {
    pub fn new(cx: &mut Cx, layout: Layout) -> Entity<DockState> {
        let menu_state = cx.new_entity(MenuState::default());
        cx.new_entity(DockState {
            layout,
            maximized: None,
            drag: None,
            resize: None,
            menu: None,
            menu_state,
            restore_focus: None,
            revision: 0,
            event: None,
        })
    }

    fn changed(&mut self) {
        self.revision += 1;
    }

    /// Whether a drag of a panel or of a splitter is going on (the pointer is held).
    pub fn busy(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.active) || self.resize.is_some()
    }

    pub fn maximized(&self) -> Option<&str> {
        self.maximized.as_deref().filter(|m| self.layout.is_open(m))
    }

    /// The rail button: shows the panel or hides it. Ends the maximized view. Returns whether it is shown now.
    pub fn toggle(&mut self, id: &str) -> bool {
        self.maximized = None;
        let shown = self.layout.toggle(id);
        self.changed();
        shown
    }

    pub fn show(&mut self, id: &str) {
        if !self.layout.is_open(id) {
            self.toggle(id);
        }
    }

    pub fn hide(&mut self, id: &str) {
        if self.layout.is_open(id) {
            self.toggle(id);
        }
    }

    pub fn dock(&mut self, id: &str, side: DockSide) {
        self.maximized = None;
        self.layout.dock_panel(id, side);
        self.changed();
    }

    /// A new panel beside `target` (see [`Layout::add_panel`]); it is shown.
    pub fn add_panel(&mut self, id: &str, target: &str, side: DockSide) {
        self.maximized = None;
        self.layout.add_panel(id, target, side);
        self.changed();
    }

    /// Takes a panel out of the layout for good.
    pub fn remove_panel(&mut self, id: &str) {
        if self.maximized.as_deref() == Some(id) {
            self.maximized = None;
        }
        self.layout.remove_panel(id);
        self.changed();
    }

    /// Puts the layout of the program's defaults back.
    pub fn reset(&mut self, layout: Layout) {
        self.maximized = None;
        self.drag = None;
        self.resize = None;
        self.layout = layout;
        self.changed();
    }

    pub fn toggle_maximize(&mut self, id: &str) {
        if self.maximized.as_deref() == Some(id) {
            self.maximized = None;
            self.event = Some(DockEvent::Restored(id.to_owned()));
        } else if self.layout.is_open(id) {
            self.maximized = Some(id.to_owned());
            self.event = Some(DockEvent::Maximized(id.to_owned()));
        }
    }

    /// Escape: ends a drag, else restores a maximized panel. Returns whether it did anything.
    pub fn escape(&mut self) -> bool {
        if self.cancel_drag() {
            return true;
        }
        if let Some(id) = self.maximized().map(str::to_owned) {
            self.maximized = None;
            self.event = Some(DockEvent::Restored(id));
            return true;
        }
        false
    }

    pub fn cancel_drag(&mut self) -> bool {
        self.drag.take().is_some_and(|d| d.active)
    }
}

/// The id of the element of a panel in the dock `dock`.
pub fn panel_id(dock: Id, panel: &str) -> Id {
    dock.with("panel").with(panel)
}

fn split_id(dock: Id, split: &str) -> Id {
    dock.with("split").with(split)
}

fn node_id(dock: Id, node: &Node) -> Id {
    match node {
        Node::Panel { id, .. } => panel_id(dock, id),
        Node::Split { id, .. } => split_id(dock, id),
    }
}

/// The 10 px dot of a drop target, and the 20 px dot of the one under the pointer.
const DOT: f32 = 10.0;
const DOT_OVER: f32 = 20.0;
/// The size of the card that follows the pointer while a panel is dragged.
const GHOST: (f32, f32) = (220.0, 120.0);

/// The dock. `id` is the element of the work area; the panels are inside it, side by side or
/// stacked as the layout says, with a 4 px splitter between neighbours.
pub fn dock(cx: &mut Cx, id: Id, state: &Entity<DockState>, panels: Vec<DockPanel>) -> Element {
    dock_rounded(cx, id, state, panels, 0.0)
}

/// The dock in a window whose bottom right corner is the bottom right corner of the dock: the card in
/// that corner (the maximized one, else the last of the last, down the layout) gets a radius of `radius`
/// px on that one corner, the colour behind it being the page of the theme. 0 leaves every corner square.
pub fn dock_rounded(cx: &mut Cx, id: Id, state: &Entity<DockState>, panels: Vec<DockPanel>, radius: f32) -> Element {
    let t = cx.theme.clone();
    let (layout, max, drag, menu) = cx.read(state, |d| {
        let drag =
            d.drag.as_ref().filter(|g| g.active).map(|g| (g.panel.clone(), g.pos, g.target.clone(), g.hover.clone()));
        (d.layout.clone(), d.maximized().map(str::to_owned), drag, d.menu.clone())
    });
    let titles: HashMap<String, (String, Icon)> =
        panels.iter().map(|p| (p.id.clone(), (p.title.clone(), p.icon))).collect();
    let closable: Vec<String> = panels.iter().filter(|p| p.closable).map(|p| p.id.clone()).collect();
    let splittable: Vec<String> = panels.iter().filter(|p| p.splittable).map(|p| p.id.clone()).collect();
    let mut by_id: HashMap<String, DockPanel> = panels.into_iter().map(|p| (p.id.clone(), p)).collect();
    let tree = layout.visible_tree();

    let mut root = div().id(id).col().grow(1.0).clip();
    let corner_id = match (&max, &tree) {
        (Some(m), _) => Some(m.clone()),
        (None, Some(node)) => Some(corner_panel(node).to_owned()),
        (None, None) => None,
    };
    let corner = Corner { panel: corner_id.as_deref().unwrap_or(""), radius, outside: t.canvas };
    let content = match (&max, &tree) {
        (Some(m), _) => by_id.remove(m).map(|p| card(cx, id, state, p, 1.0, true, corner)),
        (None, Some(node)) => Some(build_node(cx, id, state, node, 1.0, corner, &mut by_id)),
        (None, None) => None,
    };
    root = match content {
        Some(c) => root.child(c.grow(1.0)),
        None => {
            let note = "All panels are hidden. Use the buttons on the left to show them.";
            root.child(
                div()
                    .grow(1.0)
                    .items_center()
                    .justify_center()
                    .bg(t.paper)
                    .border(t.line)
                    .rounded([0.0, 0.0, radius, 0.0], t.canvas)
                    .child(text(note, t.ui_text(), t.text_muted).access(Access::new(Role::Label).label(note))),
            )
        }
    };

    if let Some((dragged, pos, target, hover)) = drag {
        let area = cx.rect_of(id).unwrap_or_default();
        root = draw_drag(cx, root, area, &layout, &dragged, pos, target.as_ref(), hover.as_deref(), &titles, id);
    }
    if let Some((panel, anchor)) = menu {
        let title = titles.get(&panel).map(|t| t.0.clone()).unwrap_or_default();
        let of = MenuOf { closable: closable.contains(&panel), splittable: splittable.contains(&panel) };
        root = root.child(panel_menu(cx, id, state, &panel, &title, anchor, max.as_deref() == Some(&panel), of));
    }
    root
}

/// The card in the bottom right corner of the dock: what rounds when the window does.
#[derive(Clone, Copy)]
struct Corner<'a> {
    panel: &'a str,
    radius: f32,
    outside: Color,
}

/// The panel in the bottom right corner of a tree: the last child of every split on the way down.
fn corner_panel(node: &Node) -> &str {
    match node {
        Node::Panel { id, .. } => id,
        Node::Split { children, .. } => children.last().map_or("", corner_panel),
    }
}

/// The element of one node of the visible tree, with `grow` set to `grow`: its weight, scaled so that the
/// weights of the shown children of a split add up to at least their count. A flex container that is given
/// less than 1 in all hands only gives out that fraction of its free room, and the weights of the shown
/// panels add up to less than 1 when the panels beside them are hidden or the layout was stored small.
fn build_node(
    cx: &mut Cx,
    dock_id: Id,
    state: &Entity<DockState>,
    node: &Node,
    grow: f32,
    corner: Corner,
    by_id: &mut HashMap<String, DockPanel>,
) -> Element {
    match node {
        Node::Panel { id, .. } => match by_id.remove(id) {
            Some(p) => card(cx, dock_id, state, p, grow, false, corner),
            None => div().grow(grow),
        },
        Node::Split { id, dir, children, .. } => {
            let mut e = div().id(split_id(dock_id, id)).grow(grow);
            let sum: f32 = children.iter().map(Node::weight).sum();
            let scale = if sum.is_finite() && sum > 0.0 { children.len() as f32 / sum } else { 1.0 };
            e = if *dir == Dir::Row { e.row() } else { e.col() };
            for (i, child) in children.iter().enumerate() {
                if i > 0 {
                    e = e.child(splitter(cx, dock_id, state, id, &children[i - 1], child, *dir == Dir::Row));
                }
                e = e.child(build_node(cx, dock_id, state, child, child.weight() * scale, corner, by_id));
            }
            e
        }
    }
}

/// A panel as a card: its header (with the handle and the "..." menu) and its body.
fn card(
    cx: &mut Cx,
    dock_id: Id,
    state: &Entity<DockState>,
    panel: DockPanel,
    weight: f32,
    maximized: bool,
    corner: Corner,
) -> Element {
    let pid = panel.id.clone();
    let in_corner = corner.panel == pid;
    let st = *state;
    let (pointer_state, pointer_panel) = (st, pid.clone());
    let pointer: Rc<dyn Fn(&mut Cx, &Pointer)> = Rc::new(move |cx, p| {
        header_pointer(cx, &pointer_state, dock_id, &pointer_panel, p);
    });
    let key_state = st;
    let key: Rc<dyn Fn(&mut Cx, &Keystroke) -> bool> = Rc::new(move |cx, k| {
        let plain = !k.mods.ctrl && !k.mods.alt && !k.mods.shift && !k.mods.meta;
        k.key == "escape" && plain && cx.update(&key_state, |d, _| d.cancel_drag())
    });
    let open = cx.read(state, |d| d.menu.as_ref().is_some_and(|(p, _)| *p == pid));
    let button_id = dock_id.with("menu-button").with(&pid);
    let menu_panel = pid.clone();
    let button = icon_button(
        cx,
        button_id,
        &format!("{} panel menu", panel.title),
        cx.theme.control_height(),
        None,
        icon(Icon::Dots, cx.theme.text),
        move |cx| open_menu(cx, &st, dock_id, &menu_panel, button_id),
    )
    .access(Access::new(Role::Button).label(format!("{} panel menu", panel.title)).has_popup().expanded(open));
    let header = panel.header.grip(Grip { pointer, key }).action(button);
    let mut card = panel_with(cx, panel_id(dock_id, &pid), header, panel.body).grow(weight);
    if let Some(key) = panel.on_key {
        card = card.on_key(move |cx, k| key(cx, k));
    }
    if in_corner {
        card = card.rounded([0.0, 0.0, corner.radius, 0.0], corner.outside);
    }
    if maximized {
        // The maximized panel says so for screen readers through the program's status line.
        card = card.grow(1.0);
    }
    card
}

/// The press, move and release on the handle of a header: a double press maximizes, a press that
/// moves 4 px starts a drag, a release on a target drops.
fn header_pointer(cx: &mut Cx, state: &Entity<DockState>, dock_id: Id, panel: &str, p: &Pointer) {
    let area = cx.rect_of(dock_id).unwrap_or_default();
    let boxes: Vec<(String, Rect)> = cx.read(state, |d| d.layout.visible_tree()).map_or_else(Vec::new, |tree| {
        tree.panel_ids().into_iter().filter_map(|id| cx.rect_of(panel_id(dock_id, &id)).map(|r| (id, r))).collect()
    });
    cx.update(state, |d, _| match p.phase {
        PointerPhase::Down => {
            if p.button != crate::input::Button::Primary {
                return;
            }
            if p.clicks == 2 {
                d.drag = None;
                d.toggle_maximize(panel);
            } else if d.maximized.is_none() {
                d.drag = Some(Drag {
                    panel: panel.to_owned(),
                    start: (p.x, p.y),
                    pos: (p.x, p.y),
                    active: false,
                    target: None,
                    hover: None,
                });
            }
        }
        PointerPhase::Move => {
            let Some(g) = &mut d.drag else { return };
            g.pos = (p.x, p.y);
            if !g.active && (p.x - g.start.0).hypot(p.y - g.start.1) >= DRAG_START {
                g.active = true;
            }
            if g.active {
                g.target = drop_target_at(p.x, p.y, area, &boxes, &g.panel);
                g.hover = boxes.iter().find(|(id, r)| *id != g.panel && r.contains(p.x, p.y)).map(|(id, _)| id.clone());
            }
        }
        PointerPhase::Up => {
            if let Some(g) = d.drag.take()
                && g.active
                && let Some(target) = g.target
            {
                d.maximized = None;
                d.layout.apply_drop(&g.panel, &target);
                d.changed();
            }
        }
    });
}

fn open_menu(cx: &mut Cx, state: &Entity<DockState>, dock_id: Id, panel: &str, button: Id) {
    let anchor = cx.rect_of(button).unwrap_or_default();
    let previous = cx.focused_id();
    let ms = cx.read(state, |d| d.menu_state);
    let now = cx.now();
    cx.update(&ms, |m, _| *m = MenuState::opened(now));
    cx.update(state, |d, _| {
        d.restore_focus = previous;
        d.menu = Some((panel.to_owned(), anchor));
    });
    cx.request_focus(dock_id.with("menu"));
}

fn close_menu(cx: &mut Cx, state: &Entity<DockState>) {
    let restore = cx.update(state, |d, _| {
        d.menu = None;
        d.restore_focus.take()
    });
    if let Some(id) = restore {
        cx.request_focus(id);
    }
}

/// What the menu of a panel has beyond maximize and hide.
#[derive(Clone, Copy)]
struct MenuOf {
    /// "Close panel" in place of "Hide panel".
    closable: bool,
    /// "Split right" and "Split down" first.
    splittable: bool,
}

/// The "..." menu of a panel: split right and down (an editor), maximize or restore, hide (close, for a
/// panel the person made). A panel is moved by dragging its header.
#[allow(clippy::too_many_arguments, reason = "the menu of a panel is made of all of them")]
fn panel_menu(
    cx: &mut Cx,
    dock_id: Id,
    state: &Entity<DockState>,
    panel: &str,
    title: &str,
    anchor: Rect,
    maximized: bool,
    of: MenuOf,
) -> Element {
    let st = *state;
    let mut items = Vec::new();
    if of.splittable {
        for (label, side) in [("Split right", DockSide::Right), ("Split down", DockSide::Bottom)] {
            let (p, s) = (panel.to_owned(), st);
            items.push(MenuItem::new(label, None, move |cx| {
                cx.update(&s, |d, _| d.event = Some(DockEvent::SplitRequested(p.clone(), side)))
            }));
        }
    }
    let (p, s) = (panel.to_owned(), st);
    items.push(MenuItem::new(if maximized { "Restore panel" } else { "Maximize panel" }, None, move |cx| {
        cx.update(&s, |d, _| d.toggle_maximize(&p))
    }));
    let (p, s) = (panel.to_owned(), st);
    if of.closable {
        items.push(MenuItem::new("Close panel", None, move |cx| {
            cx.update(&s, |d, _| d.event = Some(DockEvent::CloseRequested(p.clone())))
        }));
    } else {
        items.push(MenuItem::new("Hide panel", None, move |cx| cx.update(&s, |d, _| d.hide(&p))));
    }
    let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| close_menu(cx, &st));
    let ms = cx.read(state, |d| d.menu_state);
    menu_with(
        cx,
        dock_id.with("menu"),
        &format!("{title} panel menu"),
        &ms,
        anchor,
        Side::Below,
        items,
        dismiss,
        MenuEdges::default(),
    )
}

/// The splitter between two neighbours of a split: the 4 px gap between their cards. A 1 px line
/// shows while the pointer is over it, while it is dragged and while it has the focus.
fn splitter(
    cx: &mut Cx,
    dock_id: Id,
    state: &Entity<DockState>,
    split: &str,
    prev: &Node,
    next: &Node,
    along_x: bool,
) -> Element {
    let t = cx.theme.clone();
    let id = dock_id.with("splitter").with(next.id());
    let (prev_el, next_el) = (node_id(dock_id, prev), node_id(dock_id, next));
    let (prev_id, next_id) = (prev.id().to_owned(), next.id().to_owned());
    let split = split.to_owned();
    let dragging = cx.read(state, |d| d.resize.as_ref().is_some_and(|r| r.next == next_id && r.split == split));
    let size_of = move |cx: &Cx| -> Option<(f32, f32)> {
        let (a, b) = (cx.rect_of(prev_el)?, cx.rect_of(next_el)?);
        Some(if along_x { (a.w, b.w) } else { (a.h, b.h) })
    };
    let min = if along_x { MIN_X } else { MIN_Y };
    let (weights, px_now) = ((prev.weight(), next.weight()), cx.rect_of(prev_el).zip(cx.rect_of(next_el)));

    let (pointer_state, pointer_split, pa, pb) = (*state, split.clone(), prev_id.clone(), next_id.clone());
    let pointer_size = size_of;
    let key_state = *state;
    let nudge = {
        let (split, pa, pb, size_of) = (split.clone(), prev_id.clone(), next_id.clone(), size_of);
        move |cx: &mut Cx, mv: SplitterMove| {
            let Some(px) = size_of(cx) else { return };
            let total = px.0 + px.1;
            let delta = match mv {
                SplitterMove::By(d) => d,
                SplitterMove::Start => -total,
                SplitterMove::End => total,
            };
            cx.update(&key_state, |d, _| {
                // The weights now are the ones in the layout; read them from there.
                let w = pair_weights(&d.layout, &split, &pa, &pb).unwrap_or(weights);
                let (a, b) = resize_pair(w, px, delta, min);
                d.layout.set_weights(&split, &[(&pa, a), (&pb, b)]);
                d.changed();
            });
        }
    };
    let nudge = Rc::new(nudge);
    let (n1, n2, n3, n4, n5, n6) = (nudge.clone(), nudge.clone(), nudge.clone(), nudge.clone(), nudge.clone(), nudge);
    let mut e = div()
        .id(id)
        .focusable()
        .key_context(if along_x { "SplitterColumns" } else { "SplitterRows" })
        .no_shrink()
        .center_line(t.on_canvas, dragging)
        .cursor(if along_x { Cursor::ResizeHorizontal } else { Cursor::ResizeVertical })
        .hit_slop(if t.touch { 10.0 } else { 3.0 })
        .focus_ring(Color::TRANSPARENT)
        .on_pointer(move |cx, p| {
            let along = if along_x { p.x } else { p.y };
            match p.phase {
                PointerPhase::Down => {
                    let Some(px) = pointer_size(cx) else { return };
                    let w = cx
                        .read(&pointer_state, |d| pair_weights(&d.layout, &pointer_split, &pa, &pb))
                        .unwrap_or(weights);
                    cx.update(&pointer_state, |d, _| {
                        d.resize = Some(Resize {
                            split: pointer_split.clone(),
                            prev: pa.clone(),
                            next: pb.clone(),
                            start: along,
                            px,
                            weights: w,
                            along_x,
                        })
                    });
                }
                PointerPhase::Move => cx.update(&pointer_state, |d, _| {
                    let Some(r) = &d.resize else { return };
                    let (a, b) = resize_pair(r.weights, r.px, along - r.start, if r.along_x { MIN_X } else { MIN_Y });
                    let (split, prev, next) = (r.split.clone(), r.prev.clone(), r.next.clone());
                    d.layout.set_weights(&split, &[(&prev, a), (&next, b)]);
                }),
                PointerPhase::Up => cx.update(&pointer_state, |d, _| {
                    if d.resize.take().is_some() {
                        d.changed();
                    }
                }),
            }
        })
        .on_action("split::grow", move |cx| n1(cx, SplitterMove::By(crate::dock::KEY_STEP)))
        .on_action("split::shrink", move |cx| n2(cx, SplitterMove::By(-crate::dock::KEY_STEP)))
        .on_action("split::grow_big", move |cx| n3(cx, SplitterMove::By(crate::dock::KEY_STEP_LARGE)))
        .on_action("split::shrink_big", move |cx| n4(cx, SplitterMove::By(-crate::dock::KEY_STEP_LARGE)))
        .on_action("split::smallest", move |cx| n5(cx, SplitterMove::Start))
        .on_action("split::largest", move |cx| n6(cx, SplitterMove::End))
        .access({
            let mut a = Access::new(Role::Splitter).label("Resize panels").orientation(if along_x {
                Orientation::Vertical
            } else {
                Orientation::Horizontal
            });
            if let Some((ra, rb)) = px_now {
                let (first, total) = if along_x { (ra.w, ra.w + rb.w) } else { (ra.h, ra.h + rb.h) };
                a = a.numeric(first as f64, min as f64, (total - min).max(min) as f64);
            }
            a
        });
    e = if along_x { e.w(GAP).h_full() } else { e.h(GAP).w_full() };
    e
}

/// The weights of two children of a split now, by the ids the visible tree names them with.
fn pair_weights(layout: &Layout, split: &str, a: &str, b: &str) -> Option<(f32, f32)> {
    fn find<'n>(n: &'n Node, split: &str) -> Option<&'n [Node]> {
        match n {
            Node::Split { id, children, .. } if id == split => Some(children),
            Node::Split { children, .. } => children.iter().find_map(|c| find(c, split)),
            Node::Panel { .. } => None,
        }
    }
    let children = find(layout.root.as_ref()?, split)?;
    let by = |k: &str| children.iter().find(|c| c.id() == k || c.has_panel(k)).map(Node::weight);
    Some((by(a)?, by(b)?))
}

/// The drop dots, the preview of where the panel would land and the card that follows the pointer.
#[allow(clippy::too_many_arguments, reason = "the picture of a drag is made of all of them")]
fn draw_drag(
    cx: &Cx,
    root: Element,
    area: Rect,
    layout: &Layout,
    dragged: &str,
    pos: (f32, f32),
    target: Option<&DropTarget>,
    hover: Option<&str>,
    titles: &HashMap<String, (String, Icon)>,
    dock_id: Id,
) -> Element {
    let t = &cx.theme;
    let boxes: Vec<(String, Rect)> = layout.visible_tree().map_or_else(Vec::new, |tree| {
        tree.panel_ids().into_iter().filter_map(|id| cx.rect_of(panel_id(dock_id, &id)).map(|r| (id, r))).collect()
    });
    let rel = |x: f32, y: f32| (x - area.x, y - area.y);
    let hover_box = hover.and_then(|h| boxes.iter().find(|(id, _)| id == h).map(|(_, r)| *r));
    let mut root = root;
    // The preview first, so the dots are on it.
    if let Some(r) = target.and_then(|tg| preview_box(tg, area, &boxes)) {
        let (x, y) = rel(r.x, r.y);
        root = root.child(div().absolute(x, y).size(r.w, r.h).bg(t.cue.faded(0.14)).border(t.cue).hit_transparent());
    }
    for (dot, (cx_, cy_)) in drop_dots(area, hover_box) {
        let over = match (&dot, target) {
            (Dot::Edge(s), Some(DropTarget::Edge(o))) => s == o,
            (Dot::Zone(s), Some(DropTarget::Panel { id, side })) => s == side && Some(id.as_str()) == hover,
            _ => false,
        };
        // The target under the pointer is larger and in the cue colour with an ink frame: size, colour and frame.
        let (size, fill) = if over { (DOT_OVER, t.cue) } else { (DOT, t.text_muted) };
        let (x, y) = rel(cx_ - size / 2.0, cy_ - size / 2.0);
        let mut d = div().absolute(x, y).size(size, size).bg(fill).hit_transparent();
        d = d.border(if over { t.text } else { t.paper });
        root = root.child(d);
    }
    // The card that follows the pointer: 220 x 120, the title and the icon of the panel, grey lines for a body.
    let (title, glyph) = titles.get(dragged).cloned().unwrap_or_else(|| (String::new(), Icon::Files));
    let (x, y) = rel((pos.0 + 8.0).min(area.right() - GHOST.0), (pos.1 + 8.0).min(area.bottom() - GHOST.1));
    let ghost = div()
        .absolute(x.max(0.0), y.max(0.0))
        .size(GHOST.0, GHOST.1)
        .col()
        .bg(t.paper)
        .border(t.line_strong)
        .hit_transparent()
        .child(
            div()
                .row()
                .items_center()
                .gap(8.0)
                .h(24.0)
                .px(8.0)
                .no_shrink()
                .child(icon_sized(glyph, t.text, SIZE_SMALL))
                .child(text(title.to_uppercase(), t.label_text(), t.text)),
        )
        .child(div().h(1.0).bg(t.line).no_shrink())
        .child(
            div()
                .col()
                .gap(8.0)
                .p(8.0)
                .child(div().h(6.0).bg(t.line))
                .child(div().h(6.0).bg(t.line).w(150.0))
                .child(div().h(6.0).bg(t.line).w(100.0)),
        );
    root.child(ghost)
}
