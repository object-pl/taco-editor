use accesskit::{Orientation, Role};
use taco_render::Color;

use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::element::{Cursor, Element, Id, div};
use crate::input::PointerPhase;

/// The gap between two cards and the width of the divider between two panes.
pub const GAP: f32 = 4.0;

/// How far outside the gap the divider takes the pointer: a few px over the edges of the panes,
/// more for a finger.
const GRAB: f32 = 3.0;
const GRAB_TOUCH: f32 = 10.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Panes side by side, divider vertical.
    Columns,
    /// Panes stacked, divider horizontal.
    Rows,
}

/// Which pane has the size that is stored; the other takes what is left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fixed {
    First,
    Second,
}

#[derive(Clone, Debug)]
pub struct SplitState {
    /// Size in pixels of the fixed pane along the split.
    pub size: f32,
    pub min: f32,
    pub max: f32,
    /// Width of the divider: the gap between the two panes, 4 px like every gap between cards.
    pub divider: f32,
    /// While the divider is dragged: the pointer position and the size at the start.
    drag: Option<(f32, f32)>,
}

impl SplitState {
    pub fn new(size: f32, min: f32, max: f32) -> SplitState {
        SplitState { size, min, max, divider: GAP, drag: None }
    }

    /// A divider of `px` instead of the default [`GAP`].
    pub fn with_divider(mut self, px: f32) -> SplitState {
        self.divider = px;
        self
    }

    fn set(&mut self, size: f32) {
        self.size = size.clamp(self.min, self.max);
    }
}

/// Two panes with a divider that is dragged with the pointer or moved with the arrow keys
/// (along the split) when it has focus: 8 px a press, 32 px with Shift, Home and End to the
/// ends. The divider is the 4 px gap between the cards and draws nothing; a 1 px line in the
/// middle shows while the pointer is over it, while it is dragged and while it has keyboard
/// focus. Its grab area reaches a few px over the edges of the panes.
pub fn split(
    cx: &Cx,
    id: Id,
    state: &Entity<SplitState>,
    direction: Direction,
    fixed: Fixed,
    first: Element,
    second: Element,
) -> Element {
    let t = &cx.theme;
    let (size, min, max, gap, dragging) = cx.read(state, |s| (s.size, s.min, s.max, s.divider, s.drag.is_some()));
    let columns = direction == Direction::Columns;
    let sign = if fixed == Fixed::First { 1.0 } else { -1.0 };

    let pane = |content: Element, fixed_pane: bool| {
        let mut p = div().col().clip().child(content.grow(1.0));
        if fixed_pane {
            p = if columns { p.w(size) } else { p.h(size) }.no_shrink();
        } else {
            p = p.grow(1.0);
        }
        p
    };

    // One state handle per action: each closure owns its own copy.
    let [st_drag, st_grow, st_shrink, st_grow_big, st_shrink_big, st_smallest, st_largest] = [*state; 7];
    let mut divider = div()
        .id(id)
        .focusable()
        .key_context(if columns { "SplitterColumns" } else { "SplitterRows" })
        .no_shrink()
        .center_line(t.on_canvas, dragging)
        .cursor(if columns { Cursor::ResizeHorizontal } else { Cursor::ResizeVertical })
        .hit_slop(if t.touch { GRAB_TOUCH } else { GRAB })
        .focus_ring(Color::TRANSPARENT)
        .on_pointer(move |cx, p| {
            let along = if columns { p.x } else { p.y };
            cx.update(&st_drag, |s, _| match p.phase {
                PointerPhase::Down => s.drag = Some((along, s.size)),
                PointerPhase::Move => {
                    if let Some((start, start_size)) = s.drag {
                        s.set(start_size + sign * (along - start));
                    }
                }
                PointerPhase::Up => s.drag = None,
            });
        })
        .on_action("split::grow", move |cx| cx.update(&st_grow, |s, _| s.set(s.size + 8.0 * sign)))
        .on_action("split::shrink", move |cx| cx.update(&st_shrink, |s, _| s.set(s.size - 8.0 * sign)))
        .on_action("split::grow_big", move |cx| cx.update(&st_grow_big, |s, _| s.set(s.size + 32.0 * sign)))
        .on_action("split::shrink_big", move |cx| cx.update(&st_shrink_big, |s, _| s.set(s.size - 32.0 * sign)))
        // Home and End move the divider to the start and to the end of the split.
        .on_action("split::smallest", move |cx| {
            cx.update(&st_smallest, |s, _| s.set(if sign > 0.0 { s.min } else { s.max }))
        })
        .on_action("split::largest", move |cx| {
            cx.update(&st_largest, |s, _| s.set(if sign > 0.0 { s.max } else { s.min }))
        })
        .access(
            Access::new(Role::Splitter)
                .label("Resize")
                .orientation(if columns { Orientation::Vertical } else { Orientation::Horizontal })
                .numeric(size as f64, min as f64, max as f64),
        );
    divider = if columns { divider.w(gap).h_full() } else { divider.h(gap).w_full() };

    let mut e = div().id(id.with("split")).grow(1.0);
    e = if columns { e.row() } else { e.col() };
    e.child(pane(first, fixed == Fixed::First)).child(divider).child(pane(second, fixed == Fixed::Second))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_is_clamped() {
        let mut s = SplitState::new(200.0, 100.0, 400.0);
        s.set(50.0);
        assert_eq!(s.size, 100.0);
        s.set(900.0);
        assert_eq!(s.size, 400.0);
    }

    #[test]
    fn the_divider_is_the_gap_between_cards() {
        assert_eq!(SplitState::new(200.0, 100.0, 400.0).divider, 4.0);
    }
}
