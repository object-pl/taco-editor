use accesskit::{Orientation, Role};

use crate::a11y::Access;
use crate::context::{Cx, Entity};
use crate::element::{Element, Id, div};
use crate::input::PointerPhase;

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
    /// Width of the divider, the gap between the two panes.
    pub divider: f32,
    /// While the divider is dragged: the pointer position and the size at the start.
    drag: Option<(f32, f32)>,
}

impl SplitState {
    pub fn new(size: f32, min: f32, max: f32) -> SplitState {
        SplitState { size, min, max, divider: 8.0, drag: None }
    }

    /// A divider of `px` instead of the default 8.
    pub fn with_divider(mut self, px: f32) -> SplitState {
        self.divider = px;
        self
    }

    fn set(&mut self, size: f32) {
        self.size = size.clamp(self.min, self.max);
    }
}

/// Two panes with a divider that is dragged with the pointer or moved with the arrow keys
/// (along the split) when it has focus. The divider is 8 px wide: the gap between cards.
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
    let (size, min, max, gap) = cx.read(state, |s| (s.size, s.min, s.max, s.divider));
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

    let st_drag = *state;
    let st_grow = *state;
    let st_shrink = *state;
    let mut divider = div()
        .id(id)
        .focusable()
        .key_context(if columns { "SplitterColumns" } else { "SplitterRows" })
        .no_shrink()
        .hover_bg(t.line)
        .focus_ring(t.focus)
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
        .on_action("split::grow", move |cx| cx.update(&st_grow, |s, _| s.set(s.size + 16.0 * sign)))
        .on_action("split::shrink", move |cx| cx.update(&st_shrink, |s, _| s.set(s.size - 16.0 * sign)))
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
}
