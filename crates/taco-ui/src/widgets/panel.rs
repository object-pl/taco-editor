use accesskit::Role;

use crate::a11y::Access;
use crate::context::Cx;
use crate::element::{Element, Id, div, text};

/// The header of a panel, 32 px high, from left to right: an optional icon, the title in mono
/// 11 px semibold capitals, `options` (a segmented control), a gap that takes the rest, a counter
/// in muted mono, a status slot and the actions (icon buttons, the "..." menu). The padding is
/// 12 px on the left and 8 px on the right, the gap between parts 8 px.
#[derive(Default)]
pub struct PanelHeader {
    icon: Option<Element>,
    title: String,
    options: Vec<Element>,
    counter: Option<String>,
    status: Option<Element>,
    actions: Vec<Element>,
}

impl PanelHeader {
    pub fn new(title: &str) -> PanelHeader {
        PanelHeader { title: title.to_owned(), ..PanelHeader::default() }
    }

    /// A 12 px icon before the title.
    pub fn icon(mut self, icon: Element) -> PanelHeader {
        self.icon = Some(icon);
        self
    }

    pub fn options(mut self, options: Vec<Element>) -> PanelHeader {
        self.options = options;
        self
    }

    /// A count or a short name in muted mono, such as the workspace of the explorer.
    pub fn counter(mut self, counter: impl Into<String>) -> PanelHeader {
        self.counter = Some(counter.into());
        self
    }

    /// What is going on in the panel: a line of muted mono text (the caret position, a message).
    pub fn status(mut self, status: Element) -> PanelHeader {
        self.status = Some(status);
        self
    }

    pub fn actions(mut self, actions: Vec<Element>) -> PanelHeader {
        self.actions = actions;
        self
    }

    /// The header as an element, with the 1 px line under it.
    pub fn build(self, cx: &Cx, id: Id) -> Element {
        let t = &cx.theme;
        let mut row = div()
            .id(id)
            .row()
            .items_center()
            .gap(8.0)
            .h(t.bar_height())
            .pl(12.0)
            .pr(8.0)
            .no_shrink()
            .clip();
        if let Some(icon) = self.icon {
            row = row.child(icon);
        }
        row = row.child(text(self.title.to_uppercase(), t.label_text(), t.text).no_shrink());
        if !self.options.is_empty() {
            row = row.child(div().row().items_center().gap(2.0).ml(8.0).clip().children(self.options));
        }
        row = row.child(div().grow(1.0));
        if let Some(counter) = self.counter {
            row = row.child(text(counter, t.small_mono(), t.text_muted));
        }
        if let Some(status) = self.status {
            row = row.child(div().row().items_center().ml(0.0).clip().child(status));
        }
        if !self.actions.is_empty() {
            row = row.child(div().row().items_center().no_shrink().children(self.actions));
        }
        div().col().no_shrink().child(row).child(div().h(1.0).bg(t.line).no_shrink())
    }
}

/// A card with a header: the title in small mono capitals on the left, `actions` on the right, a
/// 1 px line under the header. `body` fills the rest and is clipped. Every card has the same
/// 1 px frame in the line colour whether it has the focus or not; the focus shows on the element
/// inside it.
pub fn panel(cx: &Cx, id: Id, title: &str, actions: Vec<Element>, body: Element) -> Element {
    panel_with(cx, id, PanelHeader::new(title).actions(actions), body)
}

/// A card with the header `header` (see [`PanelHeader`]) and a body.
pub fn panel_with(cx: &Cx, id: Id, header: PanelHeader, body: Element) -> Element {
    let t = &cx.theme;
    let title = header.title.clone();
    div()
        .id(id)
        .col()
        .bg(t.paper)
        .border(t.line)
        .child(header.build(cx, id.with("header")))
        .child(body.grow(1.0))
        .clip()
        .access(Access::new(Role::Region).label(title))
}
