use accesskit::Role;

use std::rc::Rc;

use crate::a11y::Access;
use crate::context::Cx;
use crate::element::{Cursor, Element, Id, div, text};
use crate::input::{Keystroke, Pointer};

/// What the parts of a header that are not controls do: they are the handle that a panel is
/// dragged by (the dock). `pointer` gets the presses and moves, `key` the keys while a drag holds the pointer.
#[derive(Clone)]
pub struct Grip {
    pub pointer: Rc<dyn Fn(&mut Cx, &Pointer)>,
    pub key: Rc<dyn Fn(&mut Cx, &Keystroke) -> bool>,
}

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
    grip: Option<Grip>,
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

    /// One more action after the others (the dock adds its "..." menu this way).
    pub fn action(mut self, action: Element) -> PanelHeader {
        self.actions.push(action);
        self
    }

    /// Makes the icon, the title, the free space and the counter a handle (a press there is not
    /// a press on a control). The options and the actions are not part of it.
    pub fn grip(mut self, grip: Grip) -> PanelHeader {
        self.grip = Some(grip);
        self
    }

    /// The header as an element, with the 1 px line under it.
    pub fn build(self, cx: &Cx, id: Id) -> Element {
        let t = &cx.theme;
        let grip = self.grip.clone();
        // A part of the header that is a handle: it needs an id, so that the pointer stays with it while a drag goes on.
        let handle = move |part: Element, name: &str| match &grip {
            Some(g) => {
                let (pointer, key) = (g.pointer.clone(), g.key.clone());
                part.id(id.with(name))
                    .cursor(Cursor::Grab)
                    .on_pointer(move |cx, p| pointer(cx, p))
                    .on_key(move |cx, k| key(cx, k))
            }
            None => part,
        };
        let mut row = div().id(id).row().items_center().gap(8.0).h(t.bar_height()).pl(12.0).pr(8.0).no_shrink().clip();
        if let Some(icon) = self.icon {
            row = row.child(handle(div().row().items_center().child(icon), "grip-icon"));
        }
        row = row.child(handle(text(self.title.to_uppercase(), t.label_text(), t.text).no_shrink(), "grip-title"));
        if !self.options.is_empty() {
            row = row.child(div().row().items_center().gap(2.0).ml(8.0).clip().children(self.options));
        }
        row = row.child(handle(div().grow(1.0).h_full(), "grip-space"));
        if let Some(counter) = self.counter {
            // The counter is read by a screen reader as a label, and by the tests.
            let note =
                text(&counter, t.small_mono(), t.text_muted).access(Access::new(Role::Label).label(counter.clone()));
            row = row.child(handle(note, "grip-counter"));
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
        // The content sits inside the 1 px frame, so an outline at its edge (the open tab of a
        // focused strip) does not fall on the frame.
        .p(1.0)
        .child(header.build(cx, id.with("header")))
        .child(body.grow(1.0))
        .clip()
        .access(Access::new(Role::Region).label(title))
}
