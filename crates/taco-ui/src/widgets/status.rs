use accesskit::{Live, Role};

use crate::a11y::Access;
use crate::context::Cx;
use crate::element::{Element, Id, div, text};

/// The status bar. `left` holds what is true now (the caret position, the language, the unsaved
/// count) and is never announced: a screen reader would speak at every key press. `messages` are
/// the things that happen (a task finished, a session changed state, an agent asks for approval,
/// a message of the editor) and form one polite live region that is spoken when its text
/// changes. `right` is static (workspace, theme).
pub fn status_bar(cx: &Cx, id: Id, left: &[String], messages: &[String], right: &[String]) -> Element {
    let t = &cx.theme;
    let group = |items: &[String]| {
        div().row().items_center().gap(16.0).children(items.iter().map(|s| text(s, t.ui_text(), t.text_muted)))
    };
    let all: Vec<&str> = left.iter().chain(messages).chain(right).map(String::as_str).collect();
    let announced = div()
        .row()
        .items_center()
        .gap(16.0)
        .children(messages.iter().map(|s| text(s, t.ui_text(), t.text_muted)))
        .access(live_region(messages));
    div()
        .id(id)
        .row()
        .items_center()
        .justify_between()
        .h(t.row_height())
        .px(12.0)
        .no_shrink()
        .bg(t.paper)
        .border(t.line)
        .child(group(left))
        .child(div().row().items_center().gap(16.0).child(announced).child(group(right)))
        .access(Access::new(Role::Status).label("Status").value(all.join(", ")))
}

/// The live region of the messages. Its name is the text itself, because a screen reader says the
/// name of a live region when it changes (UI Automation raises the event on a change of the name),
/// and it has no name while there is nothing to say.
fn live_region(messages: &[String]) -> Access {
    let text = messages.join(", ");
    let access = Access::new(Role::Status).live(Live::Polite);
    if text.is_empty() { access } else { access.label(text) }
}

/// The status of the application without a bar of its own: the messages (what happens) as one
/// line of muted mono text in a polite live region, to put in a header; `left` and `right` are
/// what is merely true and only part of the accessible value, which is the same as the one of
/// [`status_bar`]. A line longer than the room is cut.
pub fn status_region(cx: &Cx, id: Id, left: &[String], messages: &[String], right: &[String]) -> Element {
    let t = &cx.theme;
    let all: Vec<&str> = left.iter().chain(messages).chain(right).map(String::as_str).collect();
    div()
        .id(id)
        .row()
        .items_center()
        .clip()
        .child(
            div()
                .row()
                .items_center()
                .gap(16.0)
                .children(messages.iter().map(|s| text(s, t.small_mono(), t.text_muted)))
                .access(live_region(messages)),
        )
        .access(Access::new(Role::Status).label("Status").value(all.join(", ")))
}
