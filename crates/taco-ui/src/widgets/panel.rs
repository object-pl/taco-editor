use accesskit::Role;

use crate::a11y::Access;
use crate::context::Cx;
use crate::element::{Element, Id, div, text};

/// A card with a title bar: the title in small mono capitals on the left, `actions` on the right,
/// a 1 px line under the bar. `body` fills the rest and is clipped.
pub fn panel(cx: &Cx, id: Id, title: &str, actions: Vec<Element>, body: Element) -> Element {
    let t = &cx.theme;
    let header = div()
        .row()
        .items_center()
        .justify_between()
        .h(t.bar_height())
        .px(12.0)
        .no_shrink()
        .child(text(title.to_uppercase(), t.label_text(), t.text))
        .child(div().row().items_center().gap(4.0).children(actions));
    div()
        .id(id)
        .col()
        .bg(t.panel)
        .border(t.line)
        .child(header)
        .child(div().h(1.0).bg(t.line).no_shrink())
        .child(body.grow(1.0))
        .clip()
        .access(Access::new(Role::Region).label(title))
}
