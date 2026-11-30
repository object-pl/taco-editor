use accesskit::{Live, Role};

use crate::a11y::Access;
use crate::context::Cx;
use crate::element::{Element, Id, div, text};

/// The status bar: items on the left and on the right, announced politely when they change.
pub fn status_bar(cx: &Cx, id: Id, left: &[String], right: &[String]) -> Element {
    let t = &cx.theme;
    let group = |items: &[String]| {
        div().row().items_center().gap(16.0).children(items.iter().map(|s| text(s, t.ui_text(), t.text_muted)))
    };
    let all: Vec<&str> = left.iter().chain(right).map(String::as_str).collect();
    div()
        .id(id)
        .row()
        .items_center()
        .justify_between()
        .h(t.row_height())
        .px(12.0)
        .no_shrink()
        .bg(t.panel)
        .border(t.line)
        .child(group(left))
        .child(group(right))
        .access(Access::new(Role::Status).label("Status").value(all.join(", ")).live(Live::Polite))
}
