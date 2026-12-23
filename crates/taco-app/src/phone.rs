//! The phone layout: one panel at a time, a burger button for the menus and a button that names the
//! panel and lists all of them. Tablets and desktops keep the dock.
//!
//! When it is on. The window is a phone when its short side is under 600 logical px, the split
//! Android uses between phones and tablets (`sw600dp`). The rule looks at the window, not at the
//! platform: a phone in landscape (915 x 412) and a desktop window dragged narrow get the layout
//! as well, and a tablet (800 x 1280, or 1280 x 800) does not. The height used is the greatest the
//! window has had at its present width, so the soft keyboard, which takes half of a tablet's height,
//! cannot turn a tablet into a phone. The layout of the dock is not touched: when the window grows
//! again, the panels are where the person left them.
//!
//! What it shows. The panels are the ones of the rail, in the order of the rail, and one of them
//! fills the window under the top bar. The Editor panel is the editor with its tabs and the open
//! file; an editor made by splitting (View > Editor) is a panel of its own after it in the list.
//!
//! How to change panel. The panel button in the top bar names the panel on the screen and opens a
//! list of all of them (a menu, so a screen reader finds menu items and a check mark on the one
//! shown). A swipe does the same: left to the next panel, right to the previous one, and it stops
//! at the ends. The swipe starts in a strip [`SWIPE_EDGE`] px wide along either edge of the panel,
//! or on the status line of the top bar: the text area, the terminal and the lists keep every touch
//! in the middle of the panel, for selecting text and for scrolling, and a gesture that starts
//! there is never taken for a swipe. A swipe is a horizontal move of [`SWIPE_DISTANCE`] px that is
//! at least [`SWIPE_SLOPE`] times as long as its vertical part. The button is the way to do it
//! without the gesture.

use std::cell::RefCell;
use std::rc::Rc;

use taco_render::Color;
use taco_ui::widgets::{MenuItem, icon_button, panel_with};
use taco_ui::{Access, Cx, Element, Id, Role, Touch, TouchPhase, div, text};

use crate::app::{App, MenuKind, Msg, ids, send};
use crate::editors::pane_title;
use crate::icons::{Icon, SIZE, SIZE_SMALL, icon, icon_sized};
use crate::panels::Panel;
use crate::view::{MENUS, TOP_BAR_INNER, drag_region, window_button};

/// A window with a short side under this many logical px is a phone.
pub const PHONE_SHORT_SIDE: f32 = 600.0;

/// The width of the strips along the edges of the panel where a swipe starts, in logical px.
pub const SWIPE_EDGE: f32 = 28.0;

/// How far a finger moves sideways before the swipe counts, in logical px.
pub const SWIPE_DISTANCE: f32 = 48.0;

/// The sideways move must be at least this many times the vertical one.
pub const SWIPE_SLOPE: f32 = 2.0;

/// Whether a window of this size (logical px) gets the phone layout.
pub fn is_phone(width: f32, height: f32) -> bool {
    width.min(height) < PHONE_SHORT_SIDE
}

/// Recognizes a swipe in the touches of one finger. Positions may be relative to any element that
/// does not move during the gesture.
#[derive(Default)]
pub struct SwipeTracker {
    finger: Option<u64>,
    start: (f32, f32),
    done: bool,
}

impl SwipeTracker {
    /// Takes the next touch. Gives the step of the swipe once, as soon as the finger has moved far
    /// enough and sideways enough: 1 when the finger moves left (the next panel), -1 when it moves right.
    pub fn feed(&mut self, t: &Touch) -> Option<isize> {
        match t.phase {
            TouchPhase::Start => {
                self.finger = Some(t.id);
                self.start = (t.x, t.y);
                self.done = false;
                None
            }
            TouchPhase::Move => {
                if self.finger != Some(t.id) || self.done {
                    return None;
                }
                let (dx, dy) = (t.x - self.start.0, t.y - self.start.1);
                if dx.abs() >= SWIPE_DISTANCE && dx.abs() >= SWIPE_SLOPE * dy.abs() {
                    self.done = true;
                    return Some(if dx < 0.0 { 1 } else { -1 });
                }
                None
            }
            TouchPhase::End | TouchPhase::Cancel => {
                if self.finger == Some(t.id) {
                    self.finger = None;
                }
                None
            }
        }
    }
}

/// What the app keeps for the phone layout.
pub struct Phone {
    /// The layout is on: the window is a phone (see [`is_phone`]).
    pub on: bool,
    /// The id of the panel on the screen: a panel of the rail, or `editor-2` and so on.
    pub panel: String,
    /// The width of the window and the greatest height it has had at that width.
    pub width: f32,
    pub full_height: f32,
    /// The swipe in progress.
    pub swipe: Rc<RefCell<SwipeTracker>>,
}

impl Default for Phone {
    fn default() -> Phone {
        Phone { on: false, panel: Panel::Explorer.id().to_owned(), width: 0.0, full_height: 0.0, swipe: Rc::default() }
    }
}

/// Three lines, the sign of the menu.
fn burger(color: taco_render::Color) -> Element {
    let line = || div().h(1.0).bg(color);
    div().col().justify_between().w(16.0).h(11.0).no_shrink().child(line()).child(line()).child(line())
}

impl App {
    /// Whether the phone layout is on.
    pub fn phone_mode(&self) -> bool {
        self.phone.on
    }

    /// The panel the phone layout shows (a panel id), when it is on.
    pub fn phone_panel(&self) -> &str {
        &self.phone.panel
    }

    /// Looks at the size of the window and turns the layout on or off. The size is the one of the
    /// last layout, so the first frame is a desktop frame and the next one is the phone.
    pub(crate) fn update_phone_mode(&mut self, cx: &Cx) -> bool {
        let Some(window) = cx.rect_of(Id::new("app")) else { return self.phone.on };
        let ph = &mut self.phone;
        if (window.w - ph.width).abs() > 0.5 {
            ph.width = window.w;
            ph.full_height = window.h;
        } else {
            ph.full_height = ph.full_height.max(window.h);
        }
        let on = is_phone(ph.width, ph.full_height);
        if on && !ph.on {
            self.phone.panel = self.phone_start_panel(cx);
        }
        self.phone.on = on;
        on
    }

    /// The panel a window that has just become a phone shows: the one with the focus, else the
    /// editor when a file is open, else the explorer.
    fn phone_start_panel(&self, cx: &Cx) -> String {
        for id in self.phone_panels() {
            if cx.focus_within(taco_ui::widgets::dock_panel_id(App::dock_id(), &id)) {
                return id;
            }
        }
        match self.active_buffer_id(cx) {
            Some(_) => Panel::Editor.id().to_owned(),
            None => Panel::Explorer.id().to_owned(),
        }
    }

    /// The ids of the panels the phone layout lists, in the order of the rail with the editors made by
    /// splitting after the first editor.
    pub(crate) fn phone_panels(&self) -> Vec<String> {
        let mut out = Vec::new();
        for p in Panel::ALL {
            out.push(p.id().to_owned());
            if p == Panel::Editor
                && let Some(live) = self.live()
            {
                out.extend(live.panes.iter().filter(|pane| pane.id != Panel::Editor.id()).map(|pane| pane.id.clone()));
            }
        }
        out
    }

    fn phone_title(id: &str) -> String {
        Panel::from_id(id).map_or_else(|| pane_title(id), |p| p.title().to_owned())
    }

    /// The panel on the screen, falling back to the editor when it is gone (an editor that was closed).
    fn phone_current(&self) -> String {
        if self.phone_panels().contains(&self.phone.panel) {
            self.phone.panel.clone()
        } else {
            Panel::Editor.id().to_owned()
        }
    }

    /// The editor panel that shows a file is the one on the screen (a file was opened, a pane was made active).
    pub(crate) fn phone_follow(&mut self, pane: &str) {
        if self.phone.on {
            self.phone.panel = pane.to_owned();
        }
    }

    /// Shows the panel `id`. The panels that read a list when they are shown do that (see
    /// `prepare_panel`). `focus` moves the keyboard focus into the panel, as opening a panel does on a
    /// desktop; on a touch screen it does not move into the text area or the terminal, because that
    /// would raise the soft keyboard on the way past.
    pub(crate) fn phone_show(&mut self, cx: &mut Cx, id: &str, focus: bool) {
        if !self.phone_panels().iter().any(|p| p == id) {
            return;
        }
        let panel = Panel::from_id(id);
        let text_surface = panel.is_none_or(|p| matches!(p, Panel::Editor | Panel::Terminal));
        let focus = focus && !(self.touch && text_surface);
        match panel {
            Some(p) if p != Panel::Editor => {
                if self.prepare_panel(cx, p) {
                    return;
                }
                self.phone.panel = id.to_owned();
                cx.notify();
                if p == Panel::Terminal {
                    self.ensure_terminal(cx);
                }
                if focus {
                    self.focus_panel(cx, p);
                }
            }
            _ => {
                self.phone.panel = id.to_owned();
                cx.notify();
                if focus {
                    self.activate_pane(cx, id);
                } else if let Some(live) = self.live_mut()
                    && live.pane(id).is_some()
                {
                    live.active_pane = id.to_owned();
                }
            }
        }
    }

    /// The next (`step` 1) or previous (-1) panel. At an end a swipe stops; with `wrap` the step goes round (F6).
    pub(crate) fn phone_step(&mut self, cx: &mut Cx, step: isize, wrap: bool) {
        let panels = self.phone_panels();
        let at = panels.iter().position(|p| *p == self.phone_current()).unwrap_or(0) as isize;
        let next = at + step;
        let next = if wrap { next.rem_euclid(panels.len() as isize) } else { next };
        if let Some(id) = usize::try_from(next).ok().and_then(|i| panels.get(i)) {
            let id = id.clone();
            self.phone_show(cx, &id, wrap);
        }
    }

    /// The items of the menu under the burger: the four menus, each opening its own list.
    pub(crate) fn phone_menu_items(&self, anchor: taco_render::Rect) -> Vec<MenuItem> {
        let q = self.queue;
        MENUS.map(|kind| MenuItem::new(kind.name(), None, move |cx| send(cx, q, Msg::ShowMenu(kind, anchor)))).to_vec()
    }

    /// The items of the list under the panel button: every panel, the one on the screen checked.
    pub(crate) fn phone_panel_items(&self) -> Vec<MenuItem> {
        let q = self.queue;
        let current = self.phone_current();
        self.phone_panels()
            .into_iter()
            .map(|id| {
                let label = match Panel::from_id(&id) {
                    Some(p) => self.panel_label(p),
                    None => App::phone_title(&id),
                };
                let on = id == current;
                MenuItem::new(&label, None, move |cx| send(cx, q, Msg::PhonePanel(id.clone()))).checked(on)
            })
            .collect()
    }

    /// The handler of the touches of a swipe strip: a swipe sends the step to the app.
    fn swipe_handler(&self) -> Rc<dyn Fn(&mut Cx, &Touch)> {
        let tracker = self.phone.swipe.clone();
        let q = self.queue;
        Rc::new(move |cx, t| {
            let step = tracker.borrow_mut().feed(t);
            if let Some(step) = step {
                send(cx, q, Msg::PhoneStep(step));
            }
        })
    }

    /// The top bar of the phone layout: the burger, the button with the name of the panel, the
    /// status line, and compact badges for pending agent approvals and the device group.
    pub(crate) fn phone_top_bar(&self, cx: &mut Cx) -> Element {
        let t = cx.theme.clone();
        let q = self.queue;
        let chrome = cx.chrome();
        let burger_open = self.menu.is_some_and(|(k, _)| k != MenuKind::Panels);
        let menu_id = ids::phone_menu_button();
        let mut menu = icon_button(cx, menu_id, "Menu", TOP_BAR_INNER, None, burger(t.text), move |cx| {
            let anchor = cx.rect_of(menu_id).unwrap_or_default();
            send(cx, q, Msg::ShowMenu(MenuKind::Menu, anchor));
        });
        if burger_open {
            menu = menu.bg(t.selection);
        }

        let current = self.phone_current();
        let title = App::phone_title(&current);
        let glyph = Panel::from_id(&current).map_or_else(|| icon(Icon::Code, t.text), |p| p.icon_element(t.text, SIZE));
        let open = self.menu.is_some_and(|(k, _)| k == MenuKind::Panels);
        let panel_id = ids::phone_panel_button();
        let press = move |cx: &mut Cx| {
            let anchor = cx.rect_of(panel_id).unwrap_or_default();
            send(cx, q, Msg::ShowMenu(MenuKind::Panels, anchor));
        };
        let panels = div()
            .id(panel_id)
            .focusable()
            .key_context("Button")
            .row()
            .items_center()
            .gap(8.0)
            .h(TOP_BAR_INNER)
            .px(10.0)
            .no_shrink()
            .bg(if open { t.selection } else { Color::TRANSPARENT })
            .hover_bg(if open { t.selection } else { t.hover })
            .focus_ring(t.focus)
            .child(glyph)
            .child(text(&title, t.ui_text().weight(500), t.text))
            .child(icon_sized(Icon::CaretDown, t.text_muted, SIZE_SMALL))
            .on_click(move |cx, _| press(cx))
            .on_action("button::press", move |cx| press(cx))
            .access(Access::new(Role::Button).label(format!("Panel: {title}")).has_popup().expanded(open));

        let badges = self.phone_badges(cx);

        // The status line is where a swipe on the bar is caught; on a window with its own frame it also moves the window.
        let swipe = self.swipe_handler();
        let status = self.status_line(cx).grow(1.0).on_touch(move |cx, touch| swipe(cx, touch));
        let mut bar = div()
            .id(Id::new("top-bar"))
            .row()
            .items_center()
            .gap(4.0)
            .h(TOP_BAR_INNER + 2.0)
            .p(1.0)
            .pr(if chrome.client_decorations { 1.0 } else { 8.0 })
            .no_shrink()
            .bg(t.paper)
            .border(t.line)
            .rounded([chrome.outer_radius(), chrome.outer_radius(), 0.0, 0.0], t.canvas)
            .child(menu)
            .child(div().w(1.0).h(20.0).bg(t.line).no_shrink())
            .child(panels)
            .child(drag_region("space", status).grow(1.0).h(TOP_BAR_INNER))
            .child(badges);
        if chrome.client_decorations {
            let (label, kind) =
                if chrome.maximized { ("Restore", Icon::Restore) } else { ("Maximize", Icon::Maximize) };
            bar = bar.child(div().w(4.0).no_shrink()).child(
                div()
                    .row()
                    .no_shrink()
                    .child(window_button(
                        cx,
                        "minimize",
                        "Minimize",
                        Icon::Minimize,
                        false,
                        taco_ui::WindowRequest::Minimize,
                    ))
                    .child(window_button(cx, "maximize", label, kind, false, taco_ui::WindowRequest::ToggleMaximize))
                    .child(window_button(cx, "close", "Close", Icon::Close, true, taco_ui::WindowRequest::Close)),
            );
        }
        bar.access(Access::new(Role::Toolbar).label("Application bar"))
    }

    fn phone_badges(&self, cx: &Cx) -> Element {
        let t = &cx.theme;
        let q = self.queue;
        let mut row = div().row().items_center().gap(4.0).no_shrink();
        let waiting = self.pending_approvals_count();
        if waiting > 0 {
            let word = if waiting == 1 { "approval" } else { "approvals" };
            row = row.child(
                div()
                    .id(Id::new("top-approvals"))
                    .focusable()
                    .key_context("Button")
                    .row()
                    .items_center()
                    .gap(4.0)
                    .h(26.0)
                    .px(6.0)
                    .no_shrink()
                    .bg(t.accent)
                    .hover_bg(t.accent_hover)
                    .active_bg(t.accent_active)
                    .focus_ring(t.focus)
                    .focus_outside()
                    .child(icon_sized(Icon::Agents, t.on_accent, SIZE_SMALL))
                    .child(text(waiting.to_string(), t.small_mono(), t.on_accent))
                    .on_click(move |cx, _| send(cx, q, Msg::Agents(crate::agents_panel::AgentsMsg::OpenPending)))
                    .on_action("button::press", move |cx| {
                        send(cx, q, Msg::Agents(crate::agents_panel::AgentsMsg::OpenPending))
                    })
                    .access(Access::new(Role::Button).label(format!("{waiting} pending agent {word}"))),
            );
        }
        if let Some((online, total)) = self.group_counts() {
            row = row.child(
                div()
                    .id(Id::new("top-group"))
                    .focusable()
                    .key_context("Button")
                    .row()
                    .items_center()
                    .gap(4.0)
                    .h(26.0)
                    .px(6.0)
                    .no_shrink()
                    .bg(t.control)
                    .hover_bg(t.hover)
                    .active_bg(t.control_active())
                    .focus_ring(t.focus)
                    .focus_outside()
                    .child(icon_sized(Icon::Group, t.text_muted, SIZE_SMALL))
                    .child(text(format!("{online}/{total}"), t.small_mono(), t.text))
                    .on_click(move |cx, _| send(cx, q, Msg::ShowPanel(Panel::Group)))
                    .on_action("button::press", move |cx| send(cx, q, Msg::ShowPanel(Panel::Group)))
                    .access(Access::new(Role::Button).label(format!("Devices: {online} of {total} online"))),
            );
        }
        row
    }

    /// The panel on the screen: a card with the header and the body of the panel, and the two swipe strips over the body.
    pub(crate) fn phone_body(&self, cx: &mut Cx) -> Element {
        let id = self.phone_current();
        let (header, body, on_key) = match Panel::from_id(&id) {
            Some(p) => {
                let (header, body) = self.panel_parts(cx, p);
                // As in the dock: Escape hands the focus back to the file; the terminal keeps the key.
                let on_key = match p {
                    Panel::Terminal | Panel::Editor => None,
                    Panel::Explorer => Some(self.escape_sends(Msg::SearchEscape)),
                    _ => Some(self.escape_sends(Msg::FocusEditor)),
                };
                (header, body, on_key)
            }
            None => {
                let (header, body) = self.editor_parts(cx, &id);
                (header, body, None)
            }
        };
        let swipe = self.swipe_handler();
        let strip = |right: bool| {
            let swipe = swipe.clone();
            let strip = div().id(ids::phone_swipe_edge(right)).w(SWIPE_EDGE).h_full().no_shrink();
            let strip = if right { strip.absolute_right(0.0, 0.0) } else { strip.absolute(0.0, 0.0) };
            strip.on_touch(move |cx, touch| swipe(cx, touch))
        };
        let body = div().col().child(body.grow(1.0)).child(strip(false)).child(strip(true));
        let outer = cx.chrome().outer_radius();
        let card = panel_with(cx, taco_ui::widgets::dock_panel_id(App::dock_id(), &id), header, body)
            .rounded([0.0, 0.0, outer, outer], cx.theme.canvas);
        match on_key {
            Some(on_key) => card.on_key(move |cx, key| on_key(cx, key)),
            None => card,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(phase: TouchPhase, x: f32, y: f32) -> Touch {
        Touch { id: 1, phase, x, y }
    }

    fn swipe(moves: &[(f32, f32)]) -> Vec<isize> {
        let mut tracker = SwipeTracker::default();
        let mut out = Vec::new();
        out.extend(tracker.feed(&touch(TouchPhase::Start, 10.0, 100.0)));
        for (dx, dy) in moves {
            out.extend(tracker.feed(&touch(TouchPhase::Move, 10.0 + dx, 100.0 + dy)));
        }
        out.extend(tracker.feed(&touch(TouchPhase::End, 10.0, 100.0)));
        out
    }

    #[test]
    fn a_phone_is_a_window_with_a_short_side_under_600() {
        assert!(is_phone(412.0, 915.0));
        assert!(is_phone(915.0, 412.0));
        assert!(is_phone(599.0, 2000.0));
        assert!(!is_phone(600.0, 960.0));
        assert!(!is_phone(800.0, 1280.0));
        assert!(!is_phone(1280.0, 800.0));
    }

    #[test]
    fn a_swipe_to_the_left_is_the_next_panel_and_to_the_right_the_previous() {
        assert_eq!(swipe(&[(-20.0, 2.0), (-60.0, 4.0)]), [1]);
        assert_eq!(swipe(&[(20.0, 2.0), (70.0, 4.0)]), [-1]);
    }

    #[test]
    fn a_swipe_is_given_once() {
        assert_eq!(swipe(&[(-60.0, 0.0), (-120.0, 0.0), (-200.0, 0.0)]), [1]);
    }

    #[test]
    fn a_short_or_slanting_move_is_no_swipe() {
        assert!(swipe(&[(-30.0, 0.0), (-40.0, 0.0)]).is_empty());
        // Far enough, but less than twice as long sideways as up: a scroll.
        assert!(swipe(&[(-60.0, 40.0)]).is_empty());
        assert!(swipe(&[(-10.0, 80.0)]).is_empty());
    }

    #[test]
    fn the_distance_counts_from_exactly_48_px_and_another_finger_lifting_ends_nothing() {
        assert_eq!(swipe(&[(-SWIPE_DISTANCE, 0.0)]), [1]);
        assert_eq!(swipe(&[(-SWIPE_DISTANCE, SWIPE_DISTANCE / 2.0)]), [1]);
        let mut tracker = SwipeTracker::default();
        tracker.feed(&touch(TouchPhase::Start, 10.0, 100.0));
        tracker.feed(&Touch { id: 2, phase: TouchPhase::End, x: 0.0, y: 0.0 });
        assert_eq!(tracker.feed(&touch(TouchPhase::Move, 10.0 - SWIPE_DISTANCE, 100.0)), Some(1));
    }

    #[test]
    fn a_second_finger_is_ignored() {
        let mut tracker = SwipeTracker::default();
        tracker.feed(&touch(TouchPhase::Start, 10.0, 100.0));
        let other = Touch { id: 2, phase: TouchPhase::Move, x: -200.0, y: 100.0 };
        assert_eq!(tracker.feed(&other), None);
    }
}
