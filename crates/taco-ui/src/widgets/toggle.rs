use std::rc::Rc;

use accesskit::Role;

use crate::a11y::Access;
use crate::context::Cx;
use crate::element::{Element, Id, div, text};

/// A switch with a label. `on` is the current value; `on_change` gets the new one when it is
/// clicked or Space or Enter is pressed.
pub fn toggle(cx: &Cx, id: Id, label: &str, on: bool, on_change: impl Fn(&mut Cx, bool) + 'static) -> Element {
    let t = &cx.theme;
    let change: Rc<dyn Fn(&mut Cx, bool)> = Rc::new(on_change);
    let click = change.clone();
    let track = div()
        .w(28.0)
        .h(14.0)
        .no_shrink()
        .border(if on { t.focus } else { t.line_strong })
        .bg(if on { t.focus.faded(0.35) } else { t.panel })
        .row()
        .items_center()
        .px(2.0)
        .child(div().w(8.0).h(8.0).ml(if on { 14.0 } else { 0.0 }).bg(if on { t.focus } else { t.text_muted }));
    div()
        .id(id)
        .focusable()
        .key_context("Switch")
        .row()
        .items_center()
        .gap(8.0)
        .h(t.control_height())
        .hover_bg(t.hover)
        .focus_ring(t.focus)
        .child(track)
        .child(text(label, t.ui_text(), t.text))
        .on_click(move |cx, _| click(cx, !on))
        .on_action("switch::toggle", move |cx| change(cx, !on))
        .access(Access::new(Role::Switch).label(label).toggled(on))
}
