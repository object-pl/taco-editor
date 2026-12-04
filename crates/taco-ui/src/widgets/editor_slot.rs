use std::rc::Rc;

use accesskit::Role;
use rustaco_input::Response;
use rustaco_input::TouchPhase as RTouchPhase;

use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::editor::{PointerPhaseKind, RustacoEditor, ViewState};
use crate::element::{Element, Id, canvas, div};
use crate::input::{Keystroke, Pointer, PointerPhase, TouchPhase};

/// Carries out what the editor asked of its host: the clipboard.
pub(crate) fn finish(cx: &mut Cx, editor: &Entity<RustacoEditor>, response: &Response) {
    if let Some(text) = &response.copy {
        cx.set_clipboard(text.clone());
    }
    if response.paste {
        let text = cx.clipboard().to_owned();
        cx.update(editor, |e, _| e.paste(&text));
    }
    if response.redraw {
        cx.notify();
    }
}

/// What the application hangs on a text area without the widget knowing about it: a completion
/// list that takes the arrow keys, a hover card that follows the pointer.
#[derive(Clone, Default)]
pub struct EditorHooks {
    /// Runs before the editor sees a key; true consumes it.
    pub before_key: Option<Rc<dyn Fn(&mut Cx, &Keystroke) -> bool>>,
    /// Runs before the editor sees a mouse event on the text (position relative to the text area);
    /// true consumes it.
    pub before_pointer: Option<Rc<dyn Fn(&mut Cx, &Pointer) -> bool>>,
    /// The pointer moved over the text without a button.
    pub on_hover: Option<Rc<dyn Fn(&mut Cx, &Pointer)>>,
    pub on_hover_leave: Option<Rc<dyn Fn(&mut Cx)>>,
    /// A finger rested on the text long enough to select a word.
    pub on_long_press: Option<Rc<dyn Fn(&mut Cx)>>,
    /// The element of the list option the text area is currently "on" (assistive technology
    /// reads it as the selected option while the list is open).
    pub active_descendant: Option<Id>,
    /// Set when the document is shown in more than one text area: where this one's carets and
    /// scroll are kept while another area has the editor.
    pub mirror: Option<Entity<ViewSlot>>,
}

/// One view of a document that other text areas show too. The editor holds the carets and scroll
/// of one view at a time (`live`); the text area of every other view swaps its own state in for
/// each paint and each event and puts the editor's back after, so that two panels show the same
/// text and have their own carets and scroll.
pub struct ViewSlot {
    pub state: ViewState,
    pub live: bool,
}

/// Runs `f` with the editor holding this view's state.
fn swapped<R>(
    cx: &mut Cx,
    editor: &Entity<RustacoEditor>,
    mirror: Option<Entity<ViewSlot>>,
    f: impl FnOnce(&mut Cx) -> R,
) -> R {
    let Some(slot) = mirror else { return f(cx) };
    if cx.read(&slot, |m| m.live) {
        return f(cx);
    }
    let mine = cx.read(&slot, |m| m.state.clone());
    let theirs = cx.update(editor, |e, _| e.swap_view_state(mine));
    let result = f(cx);
    let mine = cx.update(editor, |e, _| e.swap_view_state(theirs));
    cx.update(&slot, |m, _| m.state = mine);
    result
}

/// The Rustaco text area as an element. The editor is an entity so the application can open a
/// document in it, read its text and place it in several views. Keys not taken by the UI keymap,
/// typed text, IME, mouse, wheel and touch all go to Rustaco's input controller.
pub fn editor_slot(cx: &mut Cx, id: Id, editor: &Entity<RustacoEditor>) -> Element {
    editor_slot_with(cx, id, editor, &EditorHooks::default())
}

/// [`editor_slot`] with hooks of the application.
pub fn editor_slot_with(cx: &mut Cx, id: Id, editor: &Entity<RustacoEditor>, hooks: &EditorHooks) -> Element {
    let reader = cx.settings.reader;
    let mirror = hooks.mirror;
    let (label, snapshot, lines, read_only) = swapped(cx, editor, mirror, |cx| {
        cx.read(editor, |e| (e.label.clone(), e.accessibility(), e.access_lines(&reader), e.read_only))
    });
    // A multi-line text area has no value of its own: its text is the runs, one per line, so a
    // screen reader reads and moves through lines, words and characters. The description says
    // where the caret is and what is under it.
    let mut access = Access::new(Role::MultilineTextInput)
        .label(label)
        .description(snapshot.announcement())
        .read_only(read_only)
        .text_lines(lines);
    if let Some(option) = hooks.active_descendant {
        access = access.active_descendant(option).expanded(true);
    }

    let paint_editor = *editor;
    let on_long_press = hooks.on_long_press.clone();
    let surface = canvas(move |rect, scene, cx| {
        let focused = cx.is_focused(id);
        let now = cx.now();
        let reduced = cx.settings.reduced_motion;
        let ed = paint_editor;
        let (next, animating, long_press) = swapped(cx, &ed, mirror, |cx| {
            cx.update(&ed, |e, cx| {
                if e.animating {
                    e.tick(now);
                }
                let long_press = std::mem::take(&mut e.long_pressed);
                let next = e.paint(scene, &mut cx.text, rect, focused, now, reduced);
                (next, e.animating, long_press)
            })
        });
        if long_press && let Some(hook) = &on_long_press {
            hook(cx);
        }
        if let Some(t) = next {
            cx.request_frame_at(t);
        }
        if animating {
            cx.request_frame_at(now + 1.0 / 60.0);
        }
    })
    .w_full()
    .h_full();

    let (ed_key, ed_text, ed_ptr, ed_scroll, ed_touch, ed_select) =
        (*editor, *editor, *editor, *editor, *editor, *editor);
    let (before_key, before_pointer) = (hooks.before_key.clone(), hooks.before_pointer.clone());
    let mut slot = div()
        .id(id)
        .focusable()
        .key_context("Editor")
        // The caret shows where the focus is.
        .focus_ring(taco_render::Color::TRANSPARENT)
        .clip()
        .child(surface)
        .on_key(move |cx, key| {
            swapped(cx, &ed_key, mirror, |cx| {
                if let Some(hook) = &before_key
                    && hook(cx, key)
                {
                    return true;
                }
                let text = (key.key.chars().count() == 1 && !key.mods.ctrl && !key.mods.alt && !key.mods.meta)
                    .then(|| key.key.clone());
                let now = cx.now();
                // A plain character is typed through `on_text`; everything else is a command.
                if text.is_some() {
                    return false;
                }
                let r = cx.update(&ed_key, |e, _| {
                    e.touch_caret(now);
                    e.key(key, None)
                });
                finish(cx, &ed_key, &r);
                r.handled
            })
        })
        .on_text(move |cx, input| {
            swapped(cx, &ed_text, mirror, |cx| {
                let now = cx.now();
                let r = cx.update(&ed_text, |e, _| {
                    e.touch_caret(now);
                    e.text(input)
                });
                finish(cx, &ed_text, &r);
            })
        })
        .on_pointer(move |cx, p| {
            swapped(cx, &ed_ptr, mirror, |cx| {
                if let Some(hook) = &before_pointer
                    && hook(cx, p)
                {
                    return;
                }
                let now = cx.now();
                let kind = match p.phase {
                    PointerPhase::Down => PointerPhaseKind::Down(p.button),
                    PointerPhase::Move => PointerPhaseKind::Move,
                    PointerPhase::Up => PointerPhaseKind::Up(p.button),
                };
                let r = cx.update(&ed_ptr, |e, _| {
                    e.touch_caret(now);
                    e.pointer(kind, p.local_x, p.local_y, p.mods, now)
                });
                finish(cx, &ed_ptr, &r);
            })
        })
        .on_set_selection(move |cx, anchor, focus| {
            swapped(cx, &ed_select, mirror, |cx| {
                let now = cx.now();
                cx.update(&ed_select, |e, _| {
                    e.touch_caret(now);
                    e.select(anchor, focus);
                });
            });
            cx.notify();
        })
        .on_scroll(move |cx, dx, dy| {
            swapped(cx, &ed_scroll, mirror, |cx| {
                let r = cx.update(&ed_scroll, |e, _| e.wheel(dx, dy));
                finish(cx, &ed_scroll, &r);
            })
        })
        .on_touch(move |cx, t| {
            let now = cx.now();
            let phase = match t.phase {
                TouchPhase::Start => RTouchPhase::Start,
                TouchPhase::Move => RTouchPhase::Move,
                TouchPhase::End => RTouchPhase::End,
                TouchPhase::Cancel => RTouchPhase::Cancel,
            };
            swapped(cx, &ed_touch, mirror, |cx| {
                let r = cx.update(&ed_touch, |e, _| {
                    e.touch_caret(now);
                    e.touch(t.id, phase, t.x, t.y, now)
                });
                finish(cx, &ed_touch, &r);
            })
        });
    if let Some(f) = hooks.on_hover.clone() {
        slot = slot.on_hover(move |cx, p| f(cx, p));
    }
    if let Some(f) = hooks.on_hover_leave.clone() {
        slot = slot.on_hover_leave(move |cx| f(cx));
    }
    slot.access(access)
}
