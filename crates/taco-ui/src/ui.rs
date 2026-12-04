//! The UI driver: builds the element tree every frame, lays it out, paints it into a scene,
//! builds the accessibility tree, and routes input (focus, pointer capture, keys through the
//! keymap along the focus path).

use std::collections::{HashMap, HashSet};

use taco_render::{Color, Rect, Scene};

use crate::a11y::{self, A11yTree};
use crate::context::Cx;
use crate::element::{ActionFn, Cursor, Element, Id};
use crate::input::{Button, Keystroke, Modifiers, Pointer, PointerPhase, TextInput, Touch, TouchPhase};
use crate::keymap::Keymap;
use crate::layout::{self, Laid};
use crate::paint::Paint;

/// A pointer that went down on an element wanting the moves and the release that follow.
struct Capture {
    id: Id,
}

/// The element a press started on, to turn the release into a click.
struct Press {
    id: Option<Id>,
    index: usize,
}

/// A finger down: who gets its gesture, and where it started.
struct TouchGesture {
    id: u64,
    start: (f32, f32),
    last: (f32, f32),
    target: Option<Id>,
    moved: bool,
}

pub struct Ui {
    pub cx: Cx,
    pub keymap: Keymap,
    title: String,
    laid: Laid,
    scene: Scene,
    viewport: (f32, f32),
    scale: f32,
    focus: Option<Id>,
    pointer_at: Option<(f32, f32)>,
    /// Elements with `on_hover_enter` the pointer is on now.
    entered: HashSet<Id>,
    capture: Option<Capture>,
    press: Option<Press>,
    last_click: Option<(f64, (f32, f32), u32)>,
    touch: Option<TouchGesture>,
    insets: [f32; 4],
    seen_changes: u64,
    dirty: bool,
    next_frame: Option<f64>,
}

impl Ui {
    pub fn new(cx: Cx, keymap: Keymap, title: &str) -> Ui {
        Ui {
            cx,
            keymap,
            title: title.to_owned(),
            laid: Laid::default(),
            scene: Scene::new(),
            viewport: (800.0, 600.0),
            scale: 1.0,
            focus: None,
            pointer_at: None,
            entered: HashSet::new(),
            capture: None,
            press: None,
            last_click: None,
            touch: None,
            insets: [0.0; 4],
            seen_changes: u64::MAX,
            dirty: true,
            next_frame: None,
        }
    }

    /// The window size in logical pixels and the pixels per logical pixel.
    pub fn set_viewport(&mut self, width: f32, height: f32, scale: f32) {
        if self.viewport != (width, height) || self.scale != scale {
            self.viewport = (width, height);
            self.scale = scale;
            self.cx.scale = scale;
            self.dirty = true;
        }
    }

    pub fn viewport(&self) -> (f32, f32) {
        self.viewport
    }

    /// Sets the UI clock (seconds); the platform calls it before delivering events and frames.
    pub fn set_time(&mut self, now: f64) {
        self.cx.set_now(now);
    }

    /// True when something changed since the last frame, so a new one is due.
    pub fn needs_frame(&self) -> bool {
        self.dirty || self.cx.change_count() != self.seen_changes || self.next_frame.is_some_and(|t| t <= self.cx.now())
    }

    /// When a frame is due even if nothing changes (a blinking caret), in UI clock seconds.
    pub fn next_frame_at(&self) -> Option<f64> {
        self.next_frame
    }

    pub fn clear_color(&self) -> Color {
        self.cx.theme.canvas
    }

    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Builds, lays out and paints one frame. `build` is the application's view function.
    pub fn frame(&mut self, now: f64, build: &mut dyn FnMut(&mut Cx) -> Element) {
        self.cx.set_now(now);
        self.apply_focus_request();
        let mut previous_rects: Option<HashMap<Id, Rect>> = None;
        for pass in 0..3 {
            let built = build(&mut self.cx);
            let root = self.with_insets(built);
            self.laid = layout::layout(root, self.viewport, &mut self.cx);
            let rects: HashMap<Id, Rect> = self.laid.nodes.iter().filter_map(|n| n.id.map(|id| (id, n.rect))).collect();
            let rects_changed = self.cx.set_rects(rects.clone()) && previous_rects.as_ref() != Some(&rects);
            previous_rects = Some(rects);
            let before = self.cx.change_count();
            let callbacks: Vec<_> =
                self.laid.nodes.iter().filter_map(|n| n.behavior.on_layout.clone().map(|f| (f, n.rect))).collect();
            for (f, rect) in callbacks {
                f(&mut self.cx, rect);
            }
            if pass == 2 || (self.cx.change_count() == before && !rects_changed) {
                break;
            }
        }
        self.apply_focus_request();
        self.apply_focus_in_request();
        if let Some(id) = self.focus
            && self.laid.find(id).is_none()
        {
            self.focus = None;
        }
        self.sync_focus();
        let hover = self.hover_path();
        self.scene.clear();
        let focus_index = self.focus.and_then(|id| self.laid.find(id));
        Paint { laid: &mut self.laid, scene: &mut self.scene, cx: &mut self.cx, hover: &hover, focus: focus_index }
            .paint_all();
        self.seen_changes = self.cx.change_count();
        self.dirty = false;
        self.next_frame = self.cx.take_frame_request();
    }

    /// The mouse cursor for where the pointer is: the element holding the pointer while a press
    /// lasts (a grab shows as grabbing), otherwise the nearest element under the pointer that asks.
    pub fn cursor(&self) -> Cursor {
        if let Some(c) = &self.capture
            && let Some(i) = self.laid.find(c.id)
        {
            let held = self.laid.path(i).into_iter().find_map(|n| self.laid.nodes[n].look.cursor);
            return match held {
                Some(Cursor::Grab) => Cursor::Grabbing,
                Some(c) => c,
                None => Cursor::Default,
            };
        }
        self.pointer_at
            .and_then(|(x, y)| self.laid.hit(x, y))
            .and_then(|hit| self.laid.path(hit).into_iter().find_map(|n| self.laid.nodes[n].look.cursor))
            .unwrap_or_default()
    }

    fn hover_path(&self) -> HashSet<usize> {
        match self.pointer_at.and_then(|(x, y)| self.laid.hit(x, y)) {
            Some(i) => self.laid.path(i).into_iter().collect(),
            None => HashSet::new(),
        }
    }

    // ---- accessibility ----

    /// The accessibility tree of the last frame.
    pub fn accessibility(&self) -> A11yTree {
        A11yTree::new(self.accessibility_update())
    }

    /// The tree as an AccessKit update, for an adapter.
    pub fn accessibility_update(&self) -> accesskit::TreeUpdate {
        let focus = self.focus.and_then(|id| self.laid.find(id));
        a11y::build(&self.laid, focus, self.scale as f64, &self.title)
    }

    /// Carries out a request from an assistive technology: `Focus` focuses the element, `Click`
    /// presses it as a click at its centre. Returns whether the request named an element that
    /// does something with it.
    pub fn accessibility_action(&mut self, request: &accesskit::ActionRequest) -> bool {
        use accesskit::Action;
        let Some(index) = a11y::find_node(&self.laid, request.target_node) else { return false };
        let node = &self.laid.nodes[index];
        match request.action {
            Action::Focus if node.behavior.focusable && node.id.is_some() => {
                self.focus = node.id;
                self.after_event();
                true
            }
            Action::Click if node.behavior.on_click.is_some() => {
                let (x, y) = (node.rect.x + node.rect.w / 2.0, node.rect.y + node.rect.h / 2.0);
                self.pointer_down(x, y, Button::Primary, Modifiers::NONE, false);
                self.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
                true
            }
            // A double tap in TalkBack "clicks" a text field: it takes the focus.
            Action::Click if node.behavior.focusable && node.id.is_some() => {
                self.focus = node.id;
                self.after_event();
                true
            }
            Action::SetTextSelection if node.behavior.on_set_selection.is_some() => {
                let Some(accesskit::ActionData::SetTextSelection(selection)) = &request.data else { return false };
                let Some((anchor, focus)) = a11y::requested_selection(&self.laid, index, selection) else {
                    return false;
                };
                let f = node.behavior.on_set_selection.clone().expect("checked above");
                f(&mut self.cx, anchor, focus);
                self.after_event();
                true
            }
            _ => false,
        }
    }

    /// Elements that take focus, clicks or text but have no accessibility node. Empty when every
    /// interactive widget describes itself.
    pub fn audit_accessibility(&self) -> Vec<String> {
        self.laid
            .nodes
            .iter()
            .filter(|n| {
                (n.behavior.focusable || n.behavior.on_click.is_some() || n.behavior.on_text.is_some())
                    && n.access.is_none()
            })
            .map(|n| format!("interactive element {:?} at {:?} has no accessibility node", n.id, n.rect))
            .collect()
    }

    // ---- focus ----

    pub fn focused(&self) -> Option<Id> {
        self.focus
    }

    pub fn set_focus(&mut self, id: Option<Id>) {
        if self.focus != id {
            self.focus = id;
            self.dirty = true;
        }
    }

    /// True when the focused element takes typed text: the platform shows the soft keyboard.
    pub fn wants_text_input(&self) -> bool {
        self.focus.and_then(|id| self.laid.find(id)).is_some_and(|i| self.laid.nodes[i].behavior.on_text.is_some())
    }

    /// Where the text cursor of the focused element is (window pixels), for placing the IME.
    pub fn text_cursor_rect(&self) -> Option<Rect> {
        let id = self.focus?;
        self.cx.rect_of(id.with("caret")).or_else(|| self.cx.rect_of(id))
    }

    /// The rectangle of an element by id in the last frame.
    pub fn rect_of(&self, id: Id) -> Option<Rect> {
        self.laid.find(id).map(|i| self.laid.nodes[i].rect)
    }

    fn apply_focus_request(&mut self) {
        if let Some(id) = self.cx.take_focus_request() {
            self.focus = Some(id);
        }
    }

    /// The first element that takes focus inside a requested one gets it: in the last child (the
    /// body of a panel) when that has one, else anywhere inside (the buttons of its header).
    fn apply_focus_in_request(&mut self) {
        let Some(id) = self.cx.take_focus_in_request() else { return };
        let Some(root) = self.laid.find(id) else { return };
        let mut found = Vec::new();
        if let Some(&body) = self.laid.nodes[root].children.last() {
            self.laid.collect_focusable_in(body, &mut found);
        }
        if found.is_empty() {
            self.laid.collect_focusable_in(root, &mut found);
        }
        if let Some(&first) = found.first() {
            self.focus = self.laid.nodes[first].id;
        }
    }

    fn focus_path(&self) -> Vec<usize> {
        match self.focus.and_then(|id| self.laid.find(id)) {
            Some(i) => self.laid.path(i),
            None => self.laid.roots.last().map(|&r| vec![r]).unwrap_or_default(),
        }
    }

    fn move_focus(&mut self, backwards: bool) -> bool {
        let list = self.laid.focusables();
        if list.is_empty() {
            return false;
        }
        let current = self.focus.and_then(|id| list.iter().position(|&i| self.laid.nodes[i].id == Some(id)));
        let next = match (current, backwards) {
            (None, false) => 0,
            (None, true) => list.len() - 1,
            (Some(c), false) => (c + 1) % list.len(),
            (Some(c), true) => (c + list.len() - 1) % list.len(),
        };
        self.focus = self.laid.nodes[list[next]].id;
        self.dirty = true;
        true
    }

    // ---- keyboard ----

    /// A key went down; `text` is what it types, if anything. Returns whether something used it.
    /// Order: bound actions along the focus path (deepest context first), the raw key handlers,
    /// built-in focus movement and popup dismissal, then typed text.
    pub fn key_down(&mut self, keystroke: &Keystroke, text: Option<&str>) -> bool {
        // Escape while a pointer drag goes on belongs to what holds the pointer (a panel being dragged
        // cancels), whatever has the keyboard focus.
        if keystroke.key == "escape"
            && let Some(c) = &self.capture
            && let Some(i) = self.laid.find(c.id)
            && let Some(f) = self.laid.nodes[i].behavior.on_key.clone()
            && f(&mut self.cx, keystroke)
        {
            self.after_event();
            return true;
        }
        let path = self.focus_path();
        let contexts = self.laid.contexts(&path);
        for action in self.keymap.resolve(keystroke, &contexts) {
            for &i in &path {
                let handler =
                    self.laid.nodes[i].behavior.actions.iter().find(|(a, _)| *a == action).map(|(_, f)| f.clone());
                if let Some(f) = handler {
                    f(&mut self.cx);
                    self.after_event();
                    return true;
                }
            }
        }
        for &i in &path {
            if let Some(f) = self.laid.nodes[i].behavior.on_key.clone()
                && f(&mut self.cx, keystroke)
            {
                self.after_event();
                return true;
            }
        }
        let plain = !keystroke.mods.ctrl && !keystroke.mods.alt && !keystroke.mods.meta;
        if keystroke.key == "tab" && !keystroke.mods.ctrl && !keystroke.mods.alt && !keystroke.mods.meta {
            return self.move_focus(keystroke.mods.shift);
        }
        if keystroke.key == "escape" && self.dismiss_top_overlay() {
            return true;
        }
        if plain
            && let Some(t) = text
            && !t.is_empty()
            && !t.chars().any(char::is_control)
        {
            return self.text_input(&TextInput::Insert(t.to_owned()));
        }
        false
    }

    /// Text for the focused element: typed characters, soft keyboard edits, IME composition.
    pub fn text_input(&mut self, input: &TextInput) -> bool {
        let path = self.focus_path();
        for &i in &path {
            if let Some(f) = self.laid.nodes[i].behavior.on_text.clone() {
                f(&mut self.cx, input);
                self.after_event();
                return true;
            }
        }
        false
    }

    /// The topmost popup that a press outside must dismiss: the last overlay root that is not
    /// a floating card.
    fn top_modal(&self) -> Option<usize> {
        self.laid
            .roots
            .iter()
            .skip(1)
            .rev()
            .copied()
            .find(|&r| !self.laid.nodes[r].overlay.as_ref().is_some_and(|o| o.passive))
    }

    /// Whether a node path (node first) lies inside a floating card.
    fn in_floating(&self, path: &[usize]) -> bool {
        path.last().is_some_and(|&root| self.laid.nodes[root].overlay.as_ref().is_some_and(|o| o.passive))
    }

    fn dismiss_top_overlay(&mut self) -> bool {
        let Some(top) = self.top_modal() else { return false };
        if let Some(f) = self.laid.nodes[top].overlay.as_ref().and_then(|o| o.on_dismiss.clone()) {
            f(&mut self.cx);
            self.after_event();
            return true;
        }
        false
    }

    fn sync_focus(&mut self) {
        self.cx.set_focused(self.focus);
        let chain = match self.focus.and_then(|id| self.laid.find(id)) {
            Some(i) => self.laid.path(i).into_iter().filter_map(|n| self.laid.nodes[n].id).collect(),
            None => Vec::new(),
        };
        self.cx.set_focus_chain(chain);
    }

    fn after_event(&mut self) {
        self.sync_focus();
        self.apply_focus_request();
        self.dirty = true;
    }

    // ---- pointer ----

    #[allow(clippy::too_many_arguments, reason = "a pointer event is built from all of them")]
    fn pointer_event(
        &self,
        x: f32,
        y: f32,
        node: usize,
        phase: PointerPhase,
        button: Button,
        clicks: u32,
        mods: Modifiers,
        touch: bool,
    ) -> Pointer {
        let r = self.laid.nodes[node].rect;
        Pointer { x, y, local_x: x - r.x, local_y: y - r.y, phase, button, clicks, mods, touch }
    }

    pub fn pointer_down(&mut self, x: f32, y: f32, button: Button, mods: Modifiers, touch: bool) {
        self.pointer_at = Some((x, y));
        let hit = self.laid.hit(x, y);
        // A press outside the topmost popup dismisses it and does nothing else. Floating cards
        // (completion, hover) are not popups in this sense.
        if let Some(top) = self.top_modal() {
            let inside = hit.is_some_and(|h| self.laid.path(h).contains(&top));
            if !inside {
                self.dismiss_top_overlay();
                return;
            }
        }
        let Some(hit) = hit else {
            self.focus = None;
            self.dirty = true;
            return;
        };
        let now = self.cx.now();
        let clicks = match self.last_click {
            Some((t, p, n)) if now - t < 0.4 && (p.0 - x).hypot(p.1 - y) < 6.0 => n % 3 + 1,
            _ => 1,
        };
        self.last_click = Some((now, (x, y), clicks));
        let path = self.laid.path(hit);
        if !self.in_floating(&path) {
            self.focus = path.iter().find_map(|&i| {
                let n = &self.laid.nodes[i];
                (n.behavior.focusable && n.id.is_some()).then_some(n.id).flatten()
            });
        }
        self.press = path
            .iter()
            .find(|&&i| self.laid.nodes[i].behavior.on_click.is_some())
            .map(|&i| Press { id: self.laid.nodes[i].id, index: i });
        if let Some(&i) = path.iter().find(|&&i| self.laid.nodes[i].behavior.on_pointer.is_some()) {
            let e = self.pointer_event(x, y, i, PointerPhase::Down, button, clicks, mods, touch);
            self.capture = self.laid.nodes[i].id.map(|id| Capture { id });
            if let Some(f) = self.laid.nodes[i].behavior.on_pointer.clone() {
                f(&mut self.cx, &e);
            }
        }
        self.after_event();
    }

    pub fn pointer_move(&mut self, x: f32, y: f32, mods: Modifiers, touch: bool) {
        self.pointer_at = Some((x, y));
        if let Some(c) = &self.capture
            && let Some(i) = self.laid.find(c.id)
        {
            let e = self.pointer_event(x, y, i, PointerPhase::Move, Button::Primary, 1, mods, touch);
            if let Some(f) = self.laid.nodes[i].behavior.on_pointer.clone() {
                f(&mut self.cx, &e);
            }
        }
        if self.capture.is_none() {
            self.deliver_hover(x, y);
        }
        self.enter_hovered(x, y);
        self.dirty = true;
    }

    /// Hands a move without a button to the nearest element under the pointer that wants it.
    fn deliver_hover(&mut self, x: f32, y: f32) {
        let Some(hit) = self.laid.hit(x, y) else { return };
        for i in self.laid.path(hit) {
            if let Some(f) = self.laid.nodes[i].behavior.on_hover.clone() {
                let e = self.pointer_event(x, y, i, PointerPhase::Move, Button::Primary, 1, Modifiers::NONE, false);
                f(&mut self.cx, &e);
                self.after_event();
                return;
            }
        }
    }

    /// Runs `on_hover_enter` of the elements the pointer reached with this move.
    fn enter_hovered(&mut self, x: f32, y: f32) {
        let on: Vec<(Id, Option<ActionFn>)> = match self.laid.hit(x, y) {
            Some(hit) => self
                .laid
                .path(hit)
                .into_iter()
                .filter_map(|i| {
                    let n = &self.laid.nodes[i];
                    let id = n.id?;
                    (n.behavior.on_enter.is_some() || n.behavior.on_leave.is_some())
                        .then_some((id, n.behavior.on_enter.clone()))
                })
                .collect(),
            None => Vec::new(),
        };
        let now: HashSet<Id> = on.iter().map(|(id, _)| *id).collect();
        let fresh: Vec<ActionFn> =
            on.into_iter().filter(|(id, _)| !self.entered.contains(id)).filter_map(|(_, f)| f).collect();
        let gone: Vec<ActionFn> = self
            .entered
            .iter()
            .filter(|id| !now.contains(id))
            .filter_map(|id| self.laid.find(*id).and_then(|i| self.laid.nodes[i].behavior.on_leave.clone()))
            .collect();
        self.entered = now;
        if !fresh.is_empty() || !gone.is_empty() {
            for f in gone.into_iter().chain(fresh) {
                f(&mut self.cx);
            }
            self.after_event();
        }
    }

    pub fn pointer_up(&mut self, x: f32, y: f32, button: Button, mods: Modifiers, touch: bool) {
        self.pointer_at = Some((x, y));
        if let Some(c) = self.capture.take()
            && let Some(i) = self.laid.find(c.id)
        {
            let e = self.pointer_event(x, y, i, PointerPhase::Up, button, 1, mods, touch);
            if let Some(f) = self.laid.nodes[i].behavior.on_pointer.clone() {
                f(&mut self.cx, &e);
            }
        }
        if let Some(p) = self.press.take()
            && button == Button::Primary
        {
            let index = p.id.and_then(|id| self.laid.find(id)).unwrap_or(p.index);
            if index < self.laid.nodes.len()
                && let Some(hit) = self.laid.hit(x, y)
                && self.laid.path(hit).contains(&index)
                && let Some(f) = self.laid.nodes[index].behavior.on_click.clone()
            {
                let e = self.pointer_event(x, y, index, PointerPhase::Up, button, 1, mods, touch);
                f(&mut self.cx, &e);
            }
        }
        self.after_event();
    }

    /// Scrolling at a point: the nearest element under it that scrolls takes it.
    pub fn scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        let Some(hit) = self.laid.hit(x, y) else { return };
        for i in self.laid.path(hit) {
            if let Some(f) = self.laid.nodes[i].behavior.on_scroll.clone() {
                f(&mut self.cx, dx, dy);
                self.after_event();
                return;
            }
        }
    }

    /// A pointer position was lost (the pointer left the window).
    pub fn pointer_left(&mut self) {
        self.pointer_at = None;
        let gone: Vec<ActionFn> = self
            .entered
            .drain()
            .filter_map(|id| self.laid.find(id).and_then(|i| self.laid.nodes[i].behavior.on_leave.clone()))
            .collect();
        for f in gone {
            f(&mut self.cx);
        }
        self.dirty = true;
    }
}

const TOUCH_SLOP: f32 = 10.0;

impl Ui {
    /// A finger. An element with `on_touch` under the first contact gets the whole gesture;
    /// otherwise a tap becomes a click and a drag becomes scrolling. Other fingers are ignored.
    pub fn touch(&mut self, t: Touch) {
        match t.phase {
            TouchPhase::Start => {
                if self.touch.is_some() {
                    return;
                }
                let target = self.laid.hit(t.x, t.y).and_then(|h| {
                    self.laid.path(h).into_iter().find(|&i| self.laid.nodes[i].behavior.on_touch.is_some())
                });
                let target_id = target.and_then(|i| self.laid.nodes[i].id);
                // Focus follows the touch, as it follows a click (except onto a floating card).
                if let Some(h) = self.laid.hit(t.x, t.y) {
                    let path = self.laid.path(h);
                    if !self.in_floating(&path) {
                        self.focus = path.iter().find_map(|&i| {
                            let n = &self.laid.nodes[i];
                            (n.behavior.focusable && n.id.is_some()).then_some(n.id).flatten()
                        });
                    }
                }
                self.touch = Some(TouchGesture {
                    id: t.id,
                    start: (t.x, t.y),
                    last: (t.x, t.y),
                    target: target_id,
                    moved: false,
                });
                self.deliver_touch(t);
            }
            TouchPhase::Move => {
                let Some(g) = self.touch.as_mut().filter(|g| g.id == t.id) else { return };
                if (t.x - g.start.0).hypot(t.y - g.start.1) > TOUCH_SLOP {
                    g.moved = true;
                }
                let (moved, target, last) = (g.moved, g.target, g.last);
                g.last = (t.x, t.y);
                if target.is_some() {
                    self.deliver_touch(t);
                } else if moved {
                    self.scroll(t.x, t.y, last.0 - t.x, last.1 - t.y);
                }
            }
            TouchPhase::End | TouchPhase::Cancel => {
                let Some(g) = self.touch.take().filter(|g| g.id == t.id) else { return };
                if g.target.is_some() {
                    self.touch = Some(g);
                    self.deliver_touch(t);
                    self.touch = None;
                } else if !g.moved && t.phase == TouchPhase::End {
                    let (x, y) = g.start;
                    self.pointer_down(x, y, Button::Primary, Modifiers::NONE, true);
                    self.pointer_up(x, y, Button::Primary, Modifiers::NONE, true);
                }
            }
        }
        self.after_event();
    }

    fn deliver_touch(&mut self, t: Touch) {
        let Some(id) = self.touch.as_ref().and_then(|g| g.target) else { return };
        let Some(i) = self.laid.find(id) else { return };
        let r = self.laid.nodes[i].rect;
        if let Some(f) = self.laid.nodes[i].behavior.on_touch.clone() {
            f(&mut self.cx, &Touch { x: t.x - r.x, y: t.y - r.y, ..t });
        }
    }
}

impl Ui {
    /// Space the window must leave free on each side (system bars, a keyboard), in logical
    /// pixels, as top, right, bottom, left.
    pub fn set_insets(&mut self, top: f32, right: f32, bottom: f32, left: f32) {
        let insets = [top, right, bottom, left];
        if self.insets != insets {
            self.insets = insets;
            self.dirty = true;
        }
    }

    /// Puts the content inside the insets, on the canvas colour.
    fn with_insets(&self, root: Element) -> Element {
        let [top, right, bottom, left] = self.insets;
        if self.insets == [0.0; 4] {
            return root;
        }
        crate::element::div().col().bg(self.cx.theme.canvas).pt(top).pr(right).pb(bottom).pl(left).child(root.grow(1.0))
    }
}
