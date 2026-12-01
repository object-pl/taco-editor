use std::rc::Rc;

use accesskit::Role;
use taco_render::{Color, Rect};

use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::element::{Element, Id, Side, div, text};

#[derive(Clone)]
pub struct MenuItem {
    pub label: String,
    /// Shortcut shown on the right.
    pub keys: Option<String>,
    pub enabled: bool,
    pub on_select: Rc<dyn Fn(&mut Cx)>,
}

impl MenuItem {
    pub fn new(label: &str, keys: Option<&str>, on_select: impl Fn(&mut Cx) + 'static) -> MenuItem {
        MenuItem { label: label.into(), keys: keys.map(str::to_owned), enabled: true, on_select: Rc::new(on_select) }
    }
}

#[derive(Clone, Debug, Default)]
pub struct MenuState {
    pub active: usize,
    /// UI clock time when the menu opened, for the fade-in.
    pub opened_at: f64,
}

/// Seconds a popup takes to fade in; zero under reduced motion.
const FADE: f64 = 0.12;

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
    let (bg, line) = (t.raised.faded(alpha), t.line_strong.faded(alpha));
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
/// closes. Give it focus when it opens (`Cx::request_focus`) so the keys reach it.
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
    let (active, opened_at) = cx.read(state, |s| (s.active.min(items.len().saturating_sub(1)), s.opened_at));
    let alpha = fade(cx.now(), opened_at, cx.settings.reduced_motion);
    let row_h = cx.theme.row_height();
    let t = cx.theme.clone();
    let count = items.len();
    let items = Rc::new(items);

    let mut column = div().col().min_w(220.0).py(4.0);
    for (i, item) in items.iter().enumerate() {
        let is_active = i == active;
        let fg = if item.enabled { t.text } else { t.text_muted }.faded(alpha);
        let select = item.on_select.clone();
        let dismiss = on_dismiss.clone();
        let st = *state;
        let enabled = item.enabled;
        let mut row = div()
            .id(id.with(i))
            .row()
            .items_center()
            .justify_between()
            .gap(24.0)
            .h(row_h)
            .px(12.0)
            .bg(if is_active { t.selection.faded(alpha) } else { Color::TRANSPARENT })
            .hover_bg(t.hover)
            .child(text(&item.label, t.ui_text(), fg))
            .on_click(move |cx, _| {
                cx.update(&st, |s, _| s.active = i);
                if enabled {
                    select(cx);
                    dismiss(cx);
                }
            });
        if let Some(k) = &item.keys {
            row = row.child(text(k, t.code_text().line_height(16.0), t.text_muted.faded(alpha)));
        }
        let mut access = Access::new(Role::MenuItem).label(&item.label).position(i + 1, count);
        if let Some(k) = &item.keys {
            access = access.shortcut(k);
        }
        if !item.enabled {
            access = access.disabled();
        }
        column = column.child(row.access(access));
    }

    let navigate = |delta: isize| {
        let st = *state;
        move |cx: &mut Cx| {
            cx.update(&st, |s, _| s.active = (s.active as isize + delta).clamp(0, count as isize - 1) as usize)
        }
    };
    let (st_first, st_last, st_act) = (*state, *state, *state);
    let (items_act, dismiss_act) = (items.clone(), on_dismiss.clone());
    let column = column
        .id(id)
        .focusable()
        .key_context("Menu")
        .on_action("list::prev", navigate(-1))
        .on_action("list::next", navigate(1))
        .on_action("list::page_up", navigate(-1))
        .on_action("list::page_down", navigate(1))
        .on_action("list::first", move |cx| cx.update(&st_first, |s, _| s.active = 0))
        .on_action("list::last", move |cx| cx.update(&st_last, |s, _| s.active = count.saturating_sub(1)))
        .on_action("list::activate", move |cx| {
            let i = cx.read(&st_act, |s| s.active);
            if let Some(item) = items_act.get(i)
                && item.enabled
            {
                (item.on_select)(cx);
                dismiss_act(cx);
            }
        });
    let mut access = Access::new(Role::Menu).label(label).size_of_set(count);
    if count > 0 {
        access = access.active_descendant(id.with(active));
    }
    let mut e = column.access(access).bg(t.raised.faded(alpha)).border(t.line_strong.faded(alpha));
    if alpha < 1.0 {
        let next = cx.now() + 1.0 / 60.0;
        cx.request_frame_at(next);
    }
    e = e.overlay(anchor, side, Some(on_dismiss));
    e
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
}
