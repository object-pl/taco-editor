use std::rc::Rc;

use accesskit::Role;
use taco_render::Color;

use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::element::{Element, Id, div, text};
use crate::icons::{Icon, SIZE_SMALL, icon_sized};

#[derive(Clone, Debug)]
pub struct Tab {
    pub id: String,
    pub label: String,
    /// Unsaved changes: a dot where the close button is.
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
    /// The tab the pointer is over, for its close button.
    hover: Option<String>,
}

impl TabsState {
    /// A strip whose open tab is `active`.
    pub fn new(active: &str) -> TabsState {
        TabsState { active: active.into(), hover: None }
    }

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
/// between tabs. `on_close` gives every tab a close button.
pub fn tabs(
    cx: &Cx,
    id: Id,
    state: &Entity<TabsState>,
    items: &[Tab],
    on_close: Option<Rc<dyn Fn(&mut Cx, &str)>>,
    content: Element,
) -> Element {
    tabs_with(cx, id, state, items, on_close, None, content)
}

/// [`tabs`] with a status slot at the right end of the strip: a line of muted mono text, such as
/// the caret position of the open file.
///
/// The strip has the tabs colour, a step off the sheet; the open tab has the sheet colour, so it
/// joins the editor under it, and the ink where the others have the muted ink. There is no line
/// under the strip and no frame around it. The close button shows on the open tab and on the
/// tab under the pointer (on every tab on a touch screen); an unsaved tab shows a dot in its
/// place until the pointer is over it.
pub fn tabs_with(
    cx: &Cx,
    id: Id,
    state: &Entity<TabsState>,
    items: &[Tab],
    on_close: Option<Rc<dyn Fn(&mut Cx, &str)>>,
    status: Option<Element>,
    content: Element,
) -> Element {
    tabs_in(cx, id, state, items, on_close, status, content, &TabsLook::default())
}

/// How a strip looks and is named when the window has more than one of them.
#[derive(Clone, Debug)]
pub struct TabsLook {
    /// The strip is not where the focus is working: its open tab has the muted ink and the muted
    /// close button instead of the ink, a step down in luminance, so that the strip of the active
    /// editor is the one that stands out without colour telling it.
    pub quiet: bool,
    /// The name of the tab list for assistive technology.
    pub label: String,
}

impl Default for TabsLook {
    fn default() -> TabsLook {
        TabsLook { quiet: false, label: "Open files".into() }
    }
}

/// [`tabs_with`] with a [`TabsLook`].
#[allow(clippy::too_many_arguments, reason = "a strip is made of all of them")]
pub fn tabs_in(
    cx: &Cx,
    id: Id,
    state: &Entity<TabsState>,
    items: &[Tab],
    on_close: Option<Rc<dyn Fn(&mut Cx, &str)>>,
    status: Option<Element>,
    content: Element,
    look: &TabsLook,
) -> Element {
    let t = &cx.theme;
    let (active, hovered) = cx.read(state, |s| (s.index(items), s.hover.clone()));
    let items: Rc<Vec<Tab>> = Rc::new(items.to_vec());
    let strip_id = id.with("strip");
    let strip_focused = cx.is_focused(strip_id);

    let mut strip = div().row().items_center().h(t.bar_height()).no_shrink().bg(t.tabs).clip();
    let mut tab_row = div().row().h(t.bar_height()).no_shrink().clip();
    for (i, tab) in items.iter().enumerate() {
        let is_active = i == active;
        let is_hovered = hovered.as_deref() == Some(tab.id.as_str());
        let st = *state;
        let (st_enter, st_leave) = (*state, *state);
        let items_click = items.clone();
        let tab_id = strip_id.with(&tab.id);
        let (enter_id, leave_id) = (tab.id.clone(), tab.id.clone());
        let mut e = div()
            .id(tab_id)
            .row()
            .items_center()
            .gap(8.0)
            .pl(12.0)
            .pr(8.0)
            .h(t.bar_height())
            .no_shrink()
            .bg(if is_active { t.tab_active } else { Color::TRANSPARENT })
            .hover_bg(if is_active { t.tab_active } else { t.raised_hover })
            .child(text(&tab.label, t.ui_text(), if is_active && !look.quiet { t.text } else { t.text_muted }))
            .on_click(move |cx, _| cx.update(&st, |s, _| s.select(&items_click, i)))
            .on_hover_enter(move |cx| cx.update(&st_enter, |s, _| s.hover = Some(enter_id.clone())))
            .on_hover_leave(move |cx| {
                cx.update(&st_leave, |s, _| {
                    if s.hover.as_deref() == Some(leave_id.as_str()) {
                        s.hover = None;
                    }
                })
            })
            .access(
                Access::new(Role::Tab)
                    .label(&tab.label)
                    .selected(is_active)
                    .position(i + 1, items.len())
                    .description(if tab.modified { "unsaved changes" } else { "" }),
            );
        // The tab strip is one focus stop: while it has the focus, the open tab has the outline.
        if is_active && strip_focused {
            e = e.border(t.focus);
        }
        if let Some(close) = &on_close {
            let close = close.clone();
            let tab_key = tab.id.clone();
            let show_x = is_active || is_hovered || t.touch;
            let glyph = if tab.modified && !is_hovered && !t.touch {
                text("\u{25CF}", t.ui_text(), if look.quiet { t.text_muted } else { t.text })
            } else if show_x || tab.modified {
                icon_sized(Icon::Close, if is_active && !look.quiet { t.text } else { t.text_muted }, SIZE_SMALL)
            } else {
                div().w(SIZE_SMALL).h(SIZE_SMALL)
            };
            e = e.child(
                div()
                    .id(tab_id.with("close"))
                    .w(18.0)
                    .h(18.0)
                    .no_shrink()
                    .row()
                    .items_center()
                    .justify_center()
                    .hover_bg(t.line)
                    .child(glyph)
                    .on_click(move |cx, _| close(cx, &tab_key))
                    .access(Access::new(Role::Button).label(format!("Close {}", tab.label))),
            );
        }
        tab_row = tab_row.child(e);
    }
    strip = strip.child(tab_row).child(div().grow(1.0));
    if let Some(status) = status {
        strip = strip.child(div().row().items_center().pr(12.0).clip().child(status));
    }

    let (st_prev, st_next, st_first, st_last) = (*state, *state, *state, *state);
    let (i_prev, i_next, i_first, i_last) = (items.clone(), items.clone(), items.clone(), items.clone());
    let strip = div()
        .id(strip_id)
        .focusable()
        .key_context("TabList")
        .focus_ring(Color::TRANSPARENT)
        .col()
        .child(strip)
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
        .access(Access::new(Role::TabList).label(&look.label).active_descendant(strip_id.with(&items[active].id)));

    let panel = div()
        .id(id.with("panel"))
        .col()
        .grow(1.0)
        .child(content.grow(1.0))
        .access(Access::new(Role::TabPanel).label(&items[active].label));
    div().id(id).col().child(strip).child(panel)
}
