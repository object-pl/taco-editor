use std::rc::Rc;

use accesskit::Role;

use crate::a11y::Access;
use crate::context::Cx;
use crate::element::{Element, Id, div, text};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonKind {
    /// The one action the screen is for. The only widget drawn in the accent colour.
    Primary,
    Secondary,
    /// No outline: toolbar and panel header actions.
    Ghost,
}

/// A push button. Enter and Space press it when it has focus.
pub fn button(cx: &Cx, id: Id, label: &str, kind: ButtonKind, on_press: impl Fn(&mut Cx) + 'static) -> Element {
    let t = &cx.theme;
    let press: Rc<dyn Fn(&mut Cx)> = Rc::new(on_press);
    // As the kit draws them: 24 px, a 1 px frame in the ink, the label in the ink on the card;
    // the primary button is the action colour with a semibold label; a ghost button has no frame.
    let (fg, bg, border, hover) = match kind {
        ButtonKind::Primary => (t.on_accent, Some(t.accent), Some(t.text), t.accent_hover),
        ButtonKind::Secondary => (t.text, None, Some(t.text), t.hover),
        ButtonKind::Ghost => (t.text, None, None, t.hover),
    };
    let weight = if kind == ButtonKind::Primary { 600 } else { 400 };
    let on_click = press.clone();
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
        .hover_bg(hover)
        .focus_ring(t.focus)
        .child(text(label, t.ui_text().weight(weight), fg))
        .on_click(move |cx, _| on_click(cx))
        .on_action("button::press", move |cx| press(cx))
        .access(Access::new(Role::Button).label(label));
    if let Some(bg) = bg {
        e = e.bg(bg);
    }
    if let Some(b) = border {
        e = e.border(b);
    }
    e
}
