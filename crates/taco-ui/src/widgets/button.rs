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
    let (fg, bg, border, hover) = match kind {
        ButtonKind::Primary => {
            (t.on_accent, Some(t.accent), None, t.accent.mix(taco_render::Color::hex(0xffffff), 0.2))
        }
        ButtonKind::Secondary => (t.text, None, Some(t.line_strong), t.hover.over(t.paper)),
        ButtonKind::Ghost => (t.text, None, None, t.hover.over(t.paper)),
    };
    let on_click = press.clone();
    let mut e = div()
        .id(id)
        .focusable()
        .key_context("Button")
        .row()
        .items_center()
        .justify_center()
        .h(t.control_height())
        .px(12.0)
        .no_shrink()
        .hover_bg(hover)
        .focus_ring(t.focus)
        .child(text(label, t.ui_text().weight(500), fg))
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
