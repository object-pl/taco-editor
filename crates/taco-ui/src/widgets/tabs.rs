use std::rc::Rc;

use accesskit::Role;
use taco_render::Color;

use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::element::{Element, Id, div, text};

#[derive(Clone, Debug)]
pub struct Tab {
    pub id: String,
    pub label: String,
    /// Unsaved changes: a dot before the label.
    pub modified: bool,
}

impl Tab {
    pub fn new(id: &str, label: &str) -> Tab {
        Tab { id: id.into(), label: label.into(), modified: false }
    }

    pub fn modified(mut self) -> Tab {
        self.modified = true;
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct TabsState {
    /// The id of the active tab; the first tab when it names none.
    pub active: String,
}

impl TabsState {
    fn index(&self, tabs: &[Tab]) -> usize {
        tabs.iter().position(|t| t.id == self.active).unwrap_or(0)
    }

    fn select(&mut self, tabs: &[Tab], index: usize) {
        if let Some(t) = tabs.get(index) {
            self.active = t.id.clone();
        }
    }
}

/// A tab strip with its content. The strip is one focus stop: Left, Right, Home and End move
/// between tabs. `on_close` shows a close button on every tab.
pub fn tabs(
    cx: &Cx,
    id: Id,
    state: &Entity<TabsState>,
    items: &[Tab],
    on_close: Option<Rc<dyn Fn(&mut Cx, &str)>>,
    content: Element,
) -> Element {
    let t = &cx.theme;
    let active = cx.read(state, |s| s.index(items));
    let items: Rc<Vec<Tab>> = Rc::new(items.to_vec());
    let strip_id = id.with("strip");

    let mut strip = div().row().h(t.bar_height()).no_shrink().bg(t.paper).clip();
    for (i, tab) in items.iter().enumerate() {
        let is_active = i == active;
        let st = *state;
        let items_click = items.clone();
        let tab_id = strip_id.with(&tab.id);
        let mut label = String::new();
        if tab.modified {
            label.push_str("\u{25CF} ");
        }
        label.push_str(&tab.label);
        let mut e = div()
            .id(tab_id)
            .row()
            .items_center()
            .gap(8.0)
            .px(12.0)
            .no_shrink()
            .bg(if is_active { t.paper } else { Color::TRANSPARENT })
            .hover_bg(if is_active { t.paper } else { t.hover.over(t.paper) })
            .child(text(label, t.ui_text(), if is_active { t.text } else { t.text_muted }))
            .on_click(move |cx, _| cx.update(&st, |s, _| s.select(&items_click, i)))
            .access(
                Access::new(Role::Tab)
                    .label(&tab.label)
                    .selected(is_active)
                    .position(i + 1, items.len())
                    .description(if tab.modified { "unsaved changes" } else { "" }),
            );
        if let Some(close) = &on_close {
            let close = close.clone();
            let tab_key = tab.id.clone();
            e = e.child(
                div()
                    .id(tab_id.with("close"))
                    .w(18.0)
                    .h(18.0)
                    .row()
                    .items_center()
                    .justify_center()
                    .hover_bg(t.line)
                    .child(text("\u{00D7}", t.ui_text(), t.text_muted))
                    .on_click(move |cx, _| close(cx, &tab_key))
                    .access(Access::new(Role::Button).label(format!("Close {}", tab.label))),
            );
        }
        if is_active {
            e = e.child(div().absolute(0.0, 0.0).w_full().h(2.0).bg(t.focus).hit_transparent());
        }
        strip = strip.child(e);
    }

    let (st_prev, st_next, st_first, st_last) = (*state, *state, *state, *state);
    let (i_prev, i_next, i_first, i_last) = (items.clone(), items.clone(), items.clone(), items.clone());
    let strip = div()
        .id(strip_id)
        .focusable()
        .key_context("TabList")
        .focus_ring(t.focus)
        .col()
        .child(strip)
        .child(div().h(1.0).bg(t.line).no_shrink())
        .on_action("tabs::prev", move |cx| {
            cx.update(&st_prev, |s, _| {
                let i = s.index(&i_prev);
                s.select(&i_prev, i.saturating_sub(1))
            })
        })
        .on_action("tabs::next", move |cx| {
            cx.update(&st_next, |s, _| {
                let i = s.index(&i_next);
                s.select(&i_next, (i + 1).min(i_next.len() - 1))
            })
        })
        .on_action("tabs::first", move |cx| cx.update(&st_first, |s, _| s.select(&i_first, 0)))
        .on_action("tabs::last", move |cx| cx.update(&st_last, |s, _| s.select(&i_last, i_last.len() - 1)))
        .no_shrink()
        .access(Access::new(Role::TabList).label("Open files").active_descendant(strip_id.with(&items[active].id)));

    let panel = div()
        .id(id.with("panel"))
        .col()
        .grow(1.0)
        .child(content.grow(1.0))
        .access(Access::new(Role::TabPanel).label(&items[active].label));
    div().id(id).col().child(strip).child(panel)
}
