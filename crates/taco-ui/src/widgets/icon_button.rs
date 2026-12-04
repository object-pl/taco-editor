use std::rc::Rc;

use accesskit::Role;
use taco_render::Color;

use crate::a11y::Access;
use crate::context::Cx;
use crate::element::{Element, Id, div, text};

/// A square button with an icon in it (`content`): 24 px in panel headers, 32 px in the rail.
/// `active` is `Some` for a button that is on or off (a panel toggle in the rail): the on state
/// has the selected fill and a 1 px frame in the cue colour, and the icon should be drawn in the
/// cue colour by the caller. Hover has the hover fill; the focus is a 1 px outline in the ink.
pub fn icon_button(
    cx: &Cx,
    id: Id,
    label: &str,
    size: f32,
    active: Option<bool>,
    content: Element,
    on_press: impl Fn(&mut Cx) + 'static,
) -> Element {
    let t = &cx.theme;
    let press: Rc<dyn Fn(&mut Cx)> = Rc::new(on_press);
    let click = press.clone();
    let on = active == Some(true);
    let mut access = Access::new(Role::Button).label(label);
    if let Some(on) = active {
        access = access.toggled(on);
    }
    let mut e = div()
        .id(id)
        .focusable()
        .key_context("Button")
        .row()
        .items_center()
        .justify_center()
        .size(size, size)
        .no_shrink()
        .bg(if on { t.selection } else { Color::TRANSPARENT })
        .hover_bg(if on { t.selection } else { t.hover })
        .child(content)
        .on_click(move |cx, _| click(cx))
        .on_action("button::press", move |cx| press(cx))
        .access(access);
    // A button that is on shows it by its fill and the icon colour; the 1 px frame only in the
    // contrast themes, where a fill alone may not be enough.
    if on && t.high_contrast {
        e = e.border(t.cue);
    }
    e
}

/// One option of a segmented control, as the kit draws it: unframed, 24 px high, the label in
/// the ink; the chosen option has the selected fill, a 1 px line in the cue colour under it and a
/// semibold label, so it does not depend on colour.
pub fn segment(cx: &Cx, id: Id, label: &str, chosen: bool, on_press: impl Fn(&mut Cx) + 'static) -> Element {
    let t = &cx.theme;
    let press: Rc<dyn Fn(&mut Cx)> = Rc::new(on_press);
    let click = press.clone();
    let style = if chosen { t.ui_text().weight(600) } else { t.ui_text() };
    let mut e = div()
        .id(id)
        .focusable()
        .key_context("Button")
        .row()
        .items_center()
        .justify_center()
        .h(t.control_height())
        .px(8.0)
        .no_shrink()
        .bg(if chosen { t.selection } else { Color::TRANSPARENT })
        .hover_bg(if chosen { t.selection } else { t.hover })
        .child(text(label, style, t.text))
        .on_click(move |cx, _| click(cx))
        .on_action("button::press", move |cx| press(cx))
        .access(Access::new(Role::Button).label(label).toggled(chosen));
    if chosen {
        e = e.child(div().absolute(0.0, t.control_height() - 1.0).w_full().h(1.0).bg(t.cue).hit_transparent());
    }
    e
}
