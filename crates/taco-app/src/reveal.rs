//! Where the editor puts a line it was asked to show: an agent's `taco_open_file`, a search hit,
//! a problem, a reference, a highlight or a mark the person clicks.
//!
//! `View::reveal` scrolls the least distance, so a line below the window lands on its bottom edge
//! and the range under it stays hidden. Here the first line of the target goes to the top third of
//! the window, and a range that fits is shown whole. A target already on screen is left where it is.

use rustaco_core::Rope;
use rustaco_view::View;
use taco_ui::{Cx, Entity, Id, RustacoEditor};

use crate::app::App;

/// How many frames a reveal waits for its editor to be laid out before it gives up.
const PENDING_FRAMES: u8 = 3;

/// A reveal made before the editor had its real size; it is placed again once it has one.
pub(crate) struct PendingReveal {
    editor: Entity<RustacoEditor>,
    element: Id,
    target: Target,
    frames: u8,
}

/// The lines to show, zero-based and inclusive, and the caret's char offset.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub first: usize,
    pub last: usize,
    pub caret: usize,
}

/// Scrolls `view` so the lines `first..=last` are on screen: the first line in the top third, the
/// whole range when it fits, the first line at the top when it does not. Nothing moves vertically
/// when the range is on screen already. The caret's column is brought into view after that.
pub(crate) fn place_lines(view: &mut View, rope: &Rope, target: Target) {
    let lines = rope.len_lines().max(1);
    let first = view.shown_line_for(target.first.min(lines - 1));
    let last = view.shown_line_for(target.last.clamp(target.first, lines - 1)).max(first);
    let top = view.line_top(first);
    let bottom = view.line_top(last) + view.line_height(last) as f64;
    let height = view.height as f64;
    let scroll = view.scroll_top();
    if top < scroll || bottom > scroll + height {
        let mut to = top - height / 3.0;
        if bottom > to + height {
            to = bottom - height;
        }
        view.scroll_to(rope, to.min(top), view.scroll_left());
    }
    // The line is on screen now, so this only moves sideways (or to a wrapped row of the line).
    view.reveal(rope, target.caret.min(rope.len_chars()));
}

impl App {
    /// Puts the caret at `caret` in the editor of `path` and shows the lines `first..=last` with
    /// [`place_lines`]. A tab that was just opened has not been laid out, so its size is taken
    /// from the editor the pane showed in the last frame, and the placement is done again in the
    /// next frame when the tab's own size was not known.
    pub(crate) fn reveal_in(
        &mut self,
        cx: &mut Cx,
        path: &str,
        target: Target,
        shown_before: Option<taco_render::Rect>,
    ) {
        let Some(editor) = self.live().and_then(|l| l.buffer(path)).map(|b| b.editor) else { return };
        let shown = self.active_buffer_id(cx).as_deref() == Some(path);
        let Some(element) = self.active_editor_element(cx).filter(|_| shown) else {
            cx.update(&editor, |e, _| place_in(e, target, None));
            return;
        };
        let own = cx.rect_of(element);
        cx.update(&editor, |e, _| place_in(e, target, own.or(shown_before)));
        self.pending_reveal =
            own.is_none().then_some(PendingReveal { editor, element, target, frames: PENDING_FRAMES });
    }

    /// Places a reveal again once its tab has been laid out. Called every frame.
    pub(crate) fn finish_pending_reveal(&mut self, cx: &mut Cx) {
        let Some(mut pending) = self.pending_reveal.take() else { return };
        match cx.rect_of(pending.element) {
            Some(rect) => cx.update(&pending.editor, |e, _| place_in(e, pending.target, Some(rect))),
            None if pending.frames > 0 => {
                pending.frames -= 1;
                self.pending_reveal = Some(pending);
                cx.request_frame_at(cx.now());
            }
            // The tab is not on screen (its panel is closed): the next reveal places it.
            None => {}
        }
    }
}

fn place_in(e: &mut RustacoEditor, target: Target, area: Option<taco_render::Rect>) {
    if let Some(r) = area {
        e.set_viewport(r.w, r.h);
    }
    let selections = rustaco_core::Selections::single(rustaco_core::Selection::cursor(target.caret));
    e.doc.set_selections(selections);
    e.view.sync(e.doc.model());
    let rope = e.doc.rope().clone();
    place_lines(&mut e.view, &rope, target);
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustaco_view::Metrics;

    const LH: f32 = 20.0;

    /// A view 300 px high (15 lines) over a text of `n` lines, synced so line tops are exact.
    fn view_over(n: usize) -> (View, Rope) {
        let text: String = (0..n).map(|i| format!("line {i}\n")).collect();
        let model = rustaco_core::TextModel::new(&text);
        let mut view = View::new(Metrics::new(8.0, LH), 600.0, 300.0);
        view.sync(&model);
        (view, model.rope().clone())
    }

    fn first_line_on_screen(view: &View) -> f64 {
        view.scroll_top() / LH as f64
    }

    fn at(rope: &Rope, first: usize, last: usize) -> Target {
        Target { first, last, caret: rope.line_to_char(first) }
    }

    #[test]
    fn a_line_below_the_window_goes_to_the_top_third() {
        let (mut view, rope) = view_over(200);
        place_lines(&mut view, &rope, at(&rope, 100, 100));
        // 300 px / 3 = 100 px = 5 lines above the target.
        assert_eq!(first_line_on_screen(&view), 95.0);
    }

    #[test]
    fn a_line_above_the_window_goes_to_the_top_third_too() {
        let (mut view, rope) = view_over(200);
        view.scroll_to(&rope, 150.0 * LH as f64, 0.0);
        place_lines(&mut view, &rope, at(&rope, 40, 40));
        assert_eq!(first_line_on_screen(&view), 35.0);
    }

    #[test]
    fn a_range_that_fits_is_shown_whole() {
        let (mut view, rope) = view_over(200);
        // 13 lines: in the top third its end (line 112) would be below the window.
        place_lines(&mut view, &rope, at(&rope, 100, 112));
        let first = first_line_on_screen(&view);
        assert_eq!(first, 98.0, "the range's last line ends at the window's bottom");
        assert!(first <= 100.0);
    }

    #[test]
    fn a_range_taller_than_the_window_starts_at_its_top() {
        let (mut view, rope) = view_over(200);
        place_lines(&mut view, &rope, at(&rope, 100, 140));
        assert_eq!(first_line_on_screen(&view), 100.0);
    }

    #[test]
    fn a_line_on_screen_does_not_scroll() {
        let (mut view, rope) = view_over(200);
        view.scroll_to(&rope, 50.0 * LH as f64, 0.0);
        // Line 63 is the window's last line (50..=64 are shown).
        place_lines(&mut view, &rope, at(&rope, 63, 63));
        assert_eq!(first_line_on_screen(&view), 50.0);
        place_lines(&mut view, &rope, at(&rope, 52, 60));
        assert_eq!(first_line_on_screen(&view), 50.0);
    }

    #[test]
    fn a_range_cut_by_the_bottom_edge_is_brought_in() {
        let (mut view, rope) = view_over(200);
        view.scroll_to(&rope, 50.0 * LH as f64, 0.0);
        place_lines(&mut view, &rope, at(&rope, 62, 68));
        assert_eq!(first_line_on_screen(&view), 57.0);
    }

    #[test]
    fn near_the_start_and_the_end_the_scroll_stays_in_the_document() {
        let (mut view, rope) = view_over(200);
        place_lines(&mut view, &rope, at(&rope, 2, 2));
        assert_eq!(view.scroll_top(), 0.0);
        let (mut view, rope) = view_over(30);
        place_lines(&mut view, &rope, at(&rope, 29, 29));
        assert!(view.visible_lines(&rope).contains(&29));
    }
}
