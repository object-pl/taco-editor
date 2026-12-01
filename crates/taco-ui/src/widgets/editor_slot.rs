use accesskit::Role;
use rustaco_input::Response;
use rustaco_input::TouchPhase as RTouchPhase;

use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::editor::{PointerPhaseKind, RustacoEditor};
use crate::element::{Element, Id, canvas, div};
use crate::input::{PointerPhase, TouchPhase};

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

/// The Rustaco text area as an element. The editor is an entity so the application can open a
/// document in it, read its text and place it in several views. Keys not taken by the UI keymap,
/// typed text, IME, mouse, wheel and touch all go to Rustaco's input controller.
pub fn editor_slot(cx: &mut Cx, id: Id, editor: &Entity<RustacoEditor>) -> Element {
    let (label, snapshot) = cx.read(editor, |e| (e.label.clone(), e.accessibility()));
    let line = snapshot.line.text.clone();
    let column = snapshot.caret.column;
    let (anchor, focus) = match &snapshot.selection {
        Some(s) if s.start.line == snapshot.caret.line && s.end.line == snapshot.caret.line => {
            let (a, b) = (s.start.column, s.end.column);
            if column == b { (a, b) } else { (b, a) }
        }
        _ => (column, column),
    };
    let access = Access::new(Role::MultilineTextInput)
        .label(label)
        .description(snapshot.announcement())
        .value(line.clone())
        .text_run(line, anchor.min(snapshot.line.text.chars().count()), focus.min(snapshot.line.text.chars().count()));

    let paint_editor = *editor;
    let surface = canvas(move |rect, scene, cx| {
        let focused = cx.is_focused(id);
        let now = cx.now();
        let reduced = cx.settings.reduced_motion;
        let ed = paint_editor;
        let (next, animating) = cx.update(&ed, |e, cx| {
            if e.animating {
                e.tick(now);
            }
            let next = e.paint(scene, &mut cx.text, rect, focused, now, reduced);
            (next, e.animating)
        });
        if let Some(t) = next {
            cx.request_frame_at(t);
        }
        if animating {
            cx.request_frame_at(now + 1.0 / 60.0);
        }
    })
    .w_full()
    .h_full();

    let (ed_key, ed_text, ed_ptr, ed_scroll, ed_touch) = (*editor, *editor, *editor, *editor, *editor);
    div()
        .id(id)
        .focusable()
        .key_context("Editor")
        .clip()
        .child(surface)
        .on_key(move |cx, key| {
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
        .on_text(move |cx, input| {
            let now = cx.now();
            let r = cx.update(&ed_text, |e, _| {
                e.touch_caret(now);
                e.text(input)
            });
            finish(cx, &ed_text, &r);
        })
        .on_pointer(move |cx, p| {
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
        .on_scroll(move |cx, dx, dy| {
            let r = cx.update(&ed_scroll, |e, _| e.wheel(dx, dy));
            finish(cx, &ed_scroll, &r);
        })
        .on_touch(move |cx, t| {
            let now = cx.now();
            let phase = match t.phase {
                TouchPhase::Start => RTouchPhase::Start,
                TouchPhase::Move => RTouchPhase::Move,
                TouchPhase::End => RTouchPhase::End,
                TouchPhase::Cancel => RTouchPhase::Cancel,
            };
            let r = cx.update(&ed_touch, |e, _| {
                e.touch_caret(now);
                e.touch(t.id, phase, t.x, t.y, now)
            });
            finish(cx, &ed_touch, &r);
        })
        .access(access)
}
