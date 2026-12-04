use std::rc::Rc;

use accesskit::Role;
use taco_render::{Color, Rect};

use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::element::{Element, Id, Side, div, text};
use crate::icons::{Icon, SIZE_SMALL, icon_sized};

#[derive(Clone)]
pub struct MenuItem {
    pub label: String,
    /// Shortcut shown on the right.
    pub keys: Option<String>,
    pub enabled: bool,
    pub on_select: Rc<dyn Fn(&mut Cx)>,
    /// The items of a submenu. An item that has some opens them (to the right of the menu) and
    /// does nothing else; `on_select` and `keys` are not used then. A submenu has no submenus.
    pub submenu: Vec<MenuItem>,
    /// A check mark before the label when `Some(true)`; `Some` makes the item a check box (a panel that is shown).
    pub checked: Option<bool>,
}

impl MenuItem {
    pub fn new(label: &str, keys: Option<&str>, on_select: impl Fn(&mut Cx) + 'static) -> MenuItem {
        MenuItem {
            label: label.into(),
            keys: keys.map(str::to_owned),
            enabled: true,
            on_select: Rc::new(on_select),
            submenu: Vec::new(),
            checked: None,
        }
    }

    /// Makes the item a check box that is on or off.
    pub fn checked(mut self, on: bool) -> MenuItem {
        self.checked = Some(on);
        self
    }

    /// An item that opens a submenu of `items`.
    pub fn submenu(label: &str, items: Vec<MenuItem>) -> MenuItem {
        MenuItem {
            label: label.into(),
            keys: None,
            enabled: true,
            on_select: Rc::new(|_| {}),
            submenu: items,
            checked: None,
        }
    }

    fn is_submenu(&self) -> bool {
        !self.submenu.is_empty()
    }
}

#[derive(Clone, Debug, Default)]
pub struct MenuState {
    pub active: usize,
    /// UI clock time when the menu opened, for the fade-in.
    pub opened_at: f64,
    /// The item whose submenu is open.
    pub open: Option<usize>,
    /// The keyboard is in the open submenu: Up, Down and Enter work there.
    pub inside: bool,
    /// The highlighted item of the open submenu.
    pub sub_active: usize,
    /// The pointer came onto this item at this time. After [`SUBMENU_DELAY`] the item decides:
    /// its submenu opens, or the open one closes. A pointer that crosses other items on its way
    /// to a submenu has not stayed on any of them and finds the submenu still there.
    pub pending: Option<(usize, f64)>,
}

impl MenuState {
    /// The state of a menu that has just opened.
    pub fn opened(now: f64) -> MenuState {
        MenuState { opened_at: now, ..MenuState::default() }
    }
}

/// What Left and Right do in the top level of a menu that belongs to a menu bar: go to the
/// neighbouring menu. Right opens a submenu first when the highlighted item has one, and Left
/// closes an open submenu first.
#[derive(Clone, Default)]
pub struct MenuEdges {
    pub previous: Option<Rc<dyn Fn(&mut Cx)>>,
    pub next: Option<Rc<dyn Fn(&mut Cx)>>,
}

/// Seconds a popup takes to fade in; zero under reduced motion.
const FADE: f64 = 0.12;

/// Seconds the pointer stays on an item before its submenu opens, or the open one closes.
pub const SUBMENU_DELAY: f64 = 0.2;

/// A popup panel anchored to a rectangle: content on a raised card, above everything else. A
/// press outside it or Escape calls `on_dismiss`. Fades in unless motion is reduced.
#[allow(clippy::too_many_arguments, reason = "a popup needs its anchor, side, timing and dismissal")]
pub fn popup(
    cx: &mut Cx,
    id: Id,
    label: &str,
    anchor: Rect,
    side: Side,
    opened_at: f64,
    on_dismiss: Rc<dyn Fn(&mut Cx)>,
    content: Element,
) -> Element {
    let t = &cx.theme;
    let alpha = fade(cx.now(), opened_at, cx.settings.reduced_motion);
    let (bg, line) = (t.paper.faded(alpha), t.line_strong.faded(alpha));
    if alpha < 1.0 {
        let next = cx.now() + 1.0 / 60.0;
        cx.request_frame_at(next);
    }
    content
        .id(id)
        .bg(bg)
        .border(line)
        .overlay(anchor, side, Some(on_dismiss))
        .access(Access::new(Role::Dialog).label(label).modal())
}

fn fade(now: f64, opened_at: f64, reduced_motion: bool) -> f32 {
    if reduced_motion { 1.0 } else { (((now - opened_at) / FADE).clamp(0.0, 1.0)) as f32 }
}

/// A menu popup: items with optional shortcuts. Up and Down move, Enter or a click selects and
/// closes. Give it focus when it opens (`Cx::request_focus`) so the keys reach it. See
/// [`menu_with`] for submenus and the neighbouring menus of a menu bar.
#[allow(clippy::too_many_arguments, reason = "a menu needs its anchor, its items and what to do on dismissal")]
pub fn menu(
    cx: &mut Cx,
    id: Id,
    label: &str,
    state: &Entity<MenuState>,
    anchor: Rect,
    side: Side,
    items: Vec<MenuItem>,
    on_dismiss: Rc<dyn Fn(&mut Cx)>,
) -> Element {
    menu_with(cx, id, label, state, anchor, side, items, on_dismiss, MenuEdges::default())
}

/// A menu with submenus. A chosen item closes the menu first and then runs, so a command that moves the focus keeps it. An item with a submenu shows a caret at the right. Right or Enter
/// opens it and puts the keyboard in it, Left or Escape closes it; the pointer opens it after
/// [`SUBMENU_DELAY`] on the item, a click or a tap at once. The submenu is a second card to the
/// right of the item (to the left when it does not fit). The accessibility node of the item is
/// a menu item with a popup and an expanded state, and the submenu is a menu inside it.
#[allow(clippy::too_many_arguments, reason = "a menu needs its anchor, its items and what to do on dismissal")]
pub fn menu_with(
    cx: &mut Cx,
    id: Id,
    label: &str,
    state: &Entity<MenuState>,
    anchor: Rect,
    side: Side,
    items: Vec<MenuItem>,
    on_dismiss: Rc<dyn Fn(&mut Cx)>,
    edges: MenuEdges,
) -> Element {
    let now = cx.now();
    // The pointer has stayed on an item long enough: its submenu opens, or the open one closes.
    if let Some((at, since)) = cx.read(state, |s| s.pending) {
        if now - since >= SUBMENU_DELAY {
            let opens = items.get(at).is_some_and(|i| i.is_submenu() && i.enabled);
            cx.update(state, |s, _| {
                s.pending = None;
                s.active = at;
                s.open = opens.then_some(at);
                s.inside = false;
                s.sub_active = 0;
            });
        } else {
            cx.request_frame_at(since + SUBMENU_DELAY);
        }
    }
    let (active, opened_at, open, inside, sub_active) = cx.read(state, |s| {
        let open = s.open.filter(|&i| items.get(i).is_some_and(MenuItem::is_submenu));
        (s.active.min(items.len().saturating_sub(1)), s.opened_at, open, s.inside && open.is_some(), s.sub_active)
    });
    let alpha = fade(now, opened_at, cx.settings.reduced_motion);
    let row_h = cx.theme.row_height();
    let t = cx.theme.clone();
    let count = items.len();
    let items = Rc::new(items);

    let any_checked = items.iter().any(|i| i.checked.is_some());
    let mut column = div().col().min_w(220.0).py(4.0);
    for (i, item) in items.iter().enumerate() {
        let highlighted = if open.is_some() { open == Some(i) } else { i == active };
        let fg = if item.enabled { t.text } else { t.text_muted }.faded(alpha);
        let row_id = id.with(i);
        let (select, dismiss, st, enabled, is_sub) =
            (item.on_select.clone(), on_dismiss.clone(), *state, item.enabled, item.is_submenu());
        let enter = *state;
        let mut row = div()
            .id(row_id)
            .row()
            .items_center()
            .justify_between()
            .gap(24.0)
            .h(row_h)
            .px(8.0)
            .bg(if highlighted { t.selection.faded(alpha) } else { Color::TRANSPARENT })
            .hover_bg(t.hover)
            .child(label_cell(&t, item, fg, alpha, any_checked))
            .on_hover_enter(move |cx| {
                let now = cx.now();
                cx.update(&enter, |s, _| s.pending = Some((i, now)));
                cx.request_frame_at(now + SUBMENU_DELAY);
            })
            .on_click(move |cx, _| {
                cx.update(&st, |s, _| {
                    s.active = i;
                    s.pending = None;
                    if is_sub && enabled {
                        s.open = Some(i);
                        s.inside = false;
                        s.sub_active = 0;
                    } else {
                        s.open = None;
                    }
                });
                if enabled && !is_sub {
                    dismiss(cx);
                    select(cx);
                }
            });
        if is_sub {
            row = row.child(icon_sized(Icon::CaretRight, t.text_muted.faded(alpha), SIZE_SMALL));
        } else if let Some(k) = &item.keys {
            row = row.child(text(k, t.small_mono(), t.text_muted.faded(alpha)));
        }
        let role = if item.checked.is_some() { Role::MenuItemCheckBox } else { Role::MenuItem };
        let mut access = Access::new(role).label(&item.label).position(i + 1, count);
        if let Some(on) = item.checked {
            access = access.toggled(on);
        }
        if let Some(k) = &item.keys {
            access = access.shortcut(k);
        }
        if is_sub {
            access = access.has_popup().expanded(open == Some(i));
        }
        if !item.enabled {
            access = access.disabled();
        }
        if open == Some(i) {
            // The submenu is a card to the right of this item, a child of it for the accessibility
            // tree and for the pointer, so that the item stays under the pointer while it is in the submenu.
            match cx.rect_of(row_id) {
                Some(r) => {
                    let anchor = Rect::new(r.x, r.y - 4.0, r.w, r.h);
                    row = row.child(submenu(
                        cx,
                        id,
                        i,
                        item,
                        anchor,
                        alpha,
                        inside.then_some(sub_active),
                        state,
                        on_dismiss.clone(),
                    ));
                }
                None => cx.request_frame_at(now + 1.0 / 60.0),
            }
        }
        column = column.child(row.access(access));
    }

    // Up, Down, Home, End and the page keys move in the submenu when the keyboard is in it.
    let step = |delta: isize| {
        let st = *state;
        let sub_len = open.and_then(|i| items.get(i)).map_or(0, |i| i.submenu.len());
        move |cx: &mut Cx| {
            cx.update(&st, |s, _| {
                if s.inside && sub_len > 0 {
                    s.sub_active = (s.sub_active as isize + delta).clamp(0, sub_len as isize - 1) as usize;
                } else {
                    s.active = (s.active as isize + delta).clamp(0, count as isize - 1) as usize;
                    s.open = None;
                    s.pending = None;
                }
            })
        }
    };
    let jump = |last: bool| {
        let st = *state;
        let sub_len = open.and_then(|i| items.get(i)).map_or(0, |i| i.submenu.len());
        move |cx: &mut Cx| {
            cx.update(&st, |s, _| {
                if s.inside && sub_len > 0 {
                    s.sub_active = if last { sub_len - 1 } else { 0 };
                } else {
                    s.active = if last { count.saturating_sub(1) } else { 0 };
                    s.open = None;
                    s.pending = None;
                }
            })
        }
    };
    let (st_act, st_right, st_left, st_key) = (*state, *state, *state, *state);
    let (items_act, dismiss_act, items_right) = (items.clone(), on_dismiss.clone(), items.clone());
    let (next_menu, previous_menu) = (edges.next, edges.previous);
    let column = column
        .id(id)
        .focusable()
        .key_context("Menu")
        .on_action("list::prev", step(-1))
        .on_action("list::next", step(1))
        .on_action("list::page_up", step(-1))
        .on_action("list::page_down", step(1))
        .on_action("list::first", jump(false))
        .on_action("list::last", jump(true))
        .on_action("list::activate", move |cx| {
            let (i, open, inside, j) = cx.read(&st_act, |s| (s.active, s.open, s.inside, s.sub_active));
            let Some(item) = items_act.get(i) else { return };
            if inside && let Some(sub) = open.and_then(|o| items_act.get(o)).and_then(|o| o.submenu.get(j)) {
                if sub.enabled {
                    dismiss_act(cx);
                    (sub.on_select)(cx);
                }
            } else if item.is_submenu() && item.enabled {
                cx.update(&st_act, |s, _| (s.open, s.inside, s.sub_active) = (Some(i), true, 0));
            } else if item.enabled {
                dismiss_act(cx);
                (item.on_select)(cx);
            }
        })
        // Right opens the submenu of the highlighted item; without one it goes to the next menu.
        .on_action("menu::right", move |cx| {
            let (i, inside) = cx.read(&st_right, |s| (s.active, s.inside));
            if inside {
                return;
            }
            if items_right.get(i).is_some_and(|it| it.is_submenu() && it.enabled) {
                cx.update(&st_right, |s, _| (s.open, s.inside, s.sub_active) = (Some(i), true, 0));
            } else if let Some(next) = &next_menu {
                next(cx);
            }
        })
        // Left closes the open submenu; without one it goes to the previous menu.
        .on_action("menu::left", move |cx| {
            if cx.read(&st_left, |s| s.open.is_some()) {
                cx.update(&st_left, |s, _| (s.open, s.inside) = (None, false));
            } else if let Some(previous) = &previous_menu {
                previous(cx);
            }
        })
        // Escape closes the open submenu first, and the menu when there is none.
        .on_key(move |cx, key| {
            let plain = !key.mods.ctrl && !key.mods.alt && !key.mods.shift && !key.mods.meta;
            if key.key == "escape" && plain && cx.read(&st_key, |s| s.open.is_some()) {
                cx.update(&st_key, |s, _| (s.open, s.inside) = (None, false));
                return true;
            }
            false
        });
    let mut access = Access::new(Role::Menu).label(label).size_of_set(count);
    if count > 0 {
        access = access.active_descendant(match open {
            Some(o) if inside => id.with(format!("{o}.{sub_active}")),
            _ => id.with(active),
        });
    }
    let mut e = column.access(access).bg(t.paper.faded(alpha)).border(t.line_strong.faded(alpha));
    if alpha < 1.0 {
        let next = cx.now() + 1.0 / 60.0;
        cx.request_frame_at(next);
    }
    e = e.overlay(anchor, side, Some(on_dismiss));
    e
}

/// The label of an item; in a menu with check boxes it has a 12 px slot before it that holds the mark.
fn label_cell(t: &crate::theme::Theme, item: &MenuItem, fg: Color, alpha: f32, any_checked: bool) -> Element {
    let label = text(&item.label, t.ui_text(), fg);
    if !any_checked {
        return label;
    }
    let mark = if item.checked == Some(true) {
        icon_sized(Icon::Check, t.text.faded(alpha), SIZE_SMALL)
    } else {
        div().size(SIZE_SMALL, SIZE_SMALL).no_shrink()
    };
    div().row().items_center().gap(8.0).child(mark).child(label)
}

/// The card of the submenu of item `parent`, to the right of `anchor` (the item). `active` is
/// the highlighted item while the keyboard is in the submenu.
#[allow(clippy::too_many_arguments, reason = "a submenu needs its parent, its anchor and the state it shares")]
fn submenu(
    cx: &Cx,
    id: Id,
    parent: usize,
    item: &MenuItem,
    anchor: Rect,
    alpha: f32,
    active: Option<usize>,
    state: &Entity<MenuState>,
    on_dismiss: Rc<dyn Fn(&mut Cx)>,
) -> Element {
    let t = &cx.theme;
    let row_h = t.row_height();
    let count = item.submenu.len();
    let any_checked = item.submenu.iter().any(|i| i.checked.is_some());
    let mut column = div().col().min_w(220.0).py(4.0);
    for (j, sub) in item.submenu.iter().enumerate() {
        let fg = if sub.enabled { t.text } else { t.text_muted }.faded(alpha);
        let (select, dismiss, enabled) = (sub.on_select.clone(), on_dismiss.clone(), sub.enabled);
        let enter = *state;
        let mut row = div()
            .id(id.with(format!("{parent}.{j}")))
            .row()
            .items_center()
            .justify_between()
            .gap(24.0)
            .h(row_h)
            .px(8.0)
            .bg(if active == Some(j) { t.selection.faded(alpha) } else { Color::TRANSPARENT })
            .hover_bg(t.hover)
            // A submenu of check boxes (View > Panels) shows the marks as the menu does.
            .child(label_cell(t, sub, fg, alpha, any_checked))
            .on_hover_enter(move |cx| cx.update(&enter, |s, _| (s.sub_active, s.pending) = (j, None)))
            .on_click(move |cx, _| {
                if enabled {
                    dismiss(cx);
                    select(cx);
                }
            });
        if let Some(k) = &sub.keys {
            row = row.child(text(k, t.small_mono(), t.text_muted.faded(alpha)));
        }
        let role = if sub.checked.is_some() { Role::MenuItemCheckBox } else { Role::MenuItem };
        let mut access = Access::new(role).label(&sub.label).position(j + 1, count);
        if let Some(on) = sub.checked {
            access = access.toggled(on);
        }
        if let Some(k) = &sub.keys {
            access = access.shortcut(k);
        }
        if !sub.enabled {
            access = access.disabled();
        }
        column = column.child(row.access(access));
    }
    column
        .id(id.with(format!("{parent}.menu")))
        .bg(t.paper.faded(alpha))
        .border(t.line_strong.faded(alpha))
        .floating(anchor, Side::Right)
        .access(Access::new(Role::Menu).label(&item.label).size_of_set(count))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_runs_over_the_fade_time_and_is_instant_when_motion_is_reduced() {
        assert_eq!(fade(1.0, 1.0, false), 0.0);
        assert!((fade(1.06, 1.0, false) - 0.5).abs() < 0.01);
        assert_eq!(fade(2.0, 1.0, false), 1.0);
        assert_eq!(fade(1.0, 1.0, true), 1.0);
    }

    #[test]
    fn an_item_with_a_submenu_is_not_a_command() {
        let leaf = MenuItem::new("Find in files", Some("Ctrl+Shift+F"), |_| {});
        let parent = MenuItem::submenu("Search", vec![leaf.clone()]);
        assert!(parent.is_submenu() && !leaf.is_submenu());
        assert!(parent.keys.is_none());
    }
}
