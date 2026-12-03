use std::rc::Rc;

use accesskit::Role;

use super::scroll::{HasScroll, Scroll, rows};
use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::element::{Element, Id, div};

#[derive(Clone, Debug, Default)]
pub struct ListState {
    pub selected: Option<usize>,
    pub scroll: Scroll,
}

impl HasScroll for ListState {
    fn scroll(&self) -> &Scroll {
        &self.scroll
    }

    fn scroll_mut(&mut self) -> &mut Scroll {
        &mut self.scroll
    }
}

impl ListState {
    fn move_by(&mut self, delta: isize, count: usize, row_h: f32) {
        if count == 0 {
            return;
        }
        let at = self.selected.map_or(if delta >= 0 { -1 } else { count as isize }, |s| s as isize);
        let next = (at + delta).clamp(0, count as isize - 1) as usize;
        self.selected = Some(next);
        self.scroll.reveal(next, row_h);
    }
}

/// What a row shows and what assistive technology reads for it.
pub struct RowContent {
    pub element: Element,
    pub label: String,
}

/// A virtualized, selectable list: only the visible rows are built, however many there are.
/// Up, Down, Home, End, PageUp and PageDown move the selection, Enter or a double click (a tap
/// on a touch screen) activates the row.
#[allow(clippy::too_many_arguments, reason = "a list needs its state, its data source and both callbacks")]
pub fn list(
    cx: &Cx,
    id: Id,
    label: &str,
    state: &Entity<ListState>,
    count: usize,
    row_h: f32,
    row: impl Fn(&Cx, usize, bool) -> RowContent,
    on_activate: Option<Rc<dyn Fn(&mut Cx, usize)>>,
) -> Element {
    let focused = cx.is_focused(id);
    let t = &cx.theme;
    let (selected, viewport) = cx.read(state, |s| (s.selected, s.scroll.viewport));
    let page = ((viewport / row_h).floor() as isize - 1).max(1);
    let build_row = |i: usize| {
        let is_selected = selected == Some(i);
        let content = row(cx, i, is_selected);
        let ring = is_selected && focused;
        let st = *state;
        let activate = on_activate.clone();
        let mut e = div()
            .id(id.with(i))
            .row()
            .items_center()
            .w_full()
            .h(row_h)
            .no_shrink()
            .bg(if is_selected { t.selection } else { taco_render::Color::TRANSPARENT })
            .hover_bg(t.hover)
            .child(content.element)
            .on_click(move |cx, p| {
                cx.update(&st, |s, _| s.selected = Some(i));
                if let Some(a) = &activate
                    && (p.clicks >= 2 || p.touch)
                {
                    a(cx, i);
                }
            })
            .access(Access::new(Role::ListBoxOption).label(content.label).selected(is_selected).position(i + 1, count))
;
        // The focus is the outline of the current row, not a frame around the whole list.
        if ring {
            e = e.border(t.focus);
        }
        e
    };
    let mut viewport_el = rows(cx, id.with("rows"), state, count, row_h, t.row_inset(), build_row).grow(1.0);
    viewport_el = viewport_el.h_full();

    let nav = |cx_state: &Entity<ListState>, delta: isize| {
        let st = *cx_state;
        move |cx: &mut Cx| cx.update(&st, |s, _| s.move_by(delta, count, row_h))
    };
    let first = *state;
    let last = *state;
    let activate_key = on_activate.clone();
    let activate_state = *state;
    let mut access = Access::new(Role::ListBox).label(label).size_of_set(count);
    if let Some(s) = selected {
        access = access.active_descendant(id.with(s));
    }
    div()
        .id(id)
        .focusable()
        .key_context("List")
        .col()
        .focus_ring(taco_render::Color::TRANSPARENT)
        .child(viewport_el)
        .on_action("list::prev", nav(state, -1))
        .on_action("list::next", nav(state, 1))
        .on_action("list::page_up", nav(state, -page))
        .on_action("list::page_down", nav(state, page))
        .on_action("list::first", move |cx| {
            cx.update(&first, |s, _| {
                s.selected = (count > 0).then_some(0);
                s.scroll.offset = 0.0;
            })
        })
        .on_action("list::last", move |cx| {
            cx.update(&last, |s, _| {
                if count > 0 {
                    s.selected = Some(count - 1);
                    s.scroll.reveal(count - 1, row_h);
                }
            })
        })
        .on_action("list::activate", move |cx| {
            let selected = cx.read(&activate_state, |s| s.selected);
            if let (Some(a), Some(i)) = (&activate_key, selected) {
                a(cx, i);
            }
        })
        .access(access)
}
