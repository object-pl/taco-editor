use crate::context::{Cx, Entity};
use crate::element::{Element, Id, div};

/// A scroll offset and the height of the viewport it scrolls in.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Scroll {
    pub offset: f32,
    pub viewport: f32,
}

impl Scroll {
    pub fn max(&self, content: f32) -> f32 {
        (content - self.viewport).max(0.0)
    }

    pub fn scroll_by(&mut self, dy: f32, content: f32) {
        self.offset = (self.offset + dy).clamp(0.0, self.max(content));
    }

    /// Scrolls just far enough to show the row at `index` of height `row_h`.
    pub fn reveal(&mut self, index: usize, row_h: f32) {
        let top = index as f32 * row_h;
        if top < self.offset {
            self.offset = top;
        } else if top + row_h > self.offset + self.viewport {
            self.offset = top + row_h - self.viewport;
        }
    }
}

/// State that holds a [`Scroll`]: lists and trees.
pub trait HasScroll {
    fn scroll(&self) -> &Scroll;
    fn scroll_mut(&mut self) -> &mut Scroll;
}

/// The viewport of a virtualized list: builds only the rows that are visible, scrolls with the
/// wheel and the finger, learns its own height from layout and draws a scroll thumb.
/// `row` builds the row at an index; every row is `row_h` pixels high.
pub(crate) fn rows<S: HasScroll + 'static>(
    cx: &Cx,
    id: Id,
    state: &Entity<S>,
    count: usize,
    row_h: f32,
    inset: f32,
    mut row: impl FnMut(usize) -> Element,
) -> Element {
    let scroll = cx.read(state, |s| *s.scroll());
    let content = count as f32 * row_h;
    let offset = scroll.offset.clamp(0.0, scroll.max(content));
    let first = (offset / row_h).floor() as usize;
    let visible = (scroll.viewport / row_h).ceil() as usize + 2;
    let end = (first + visible).min(count);
    let wrapper = div()
        .col()
        .w_full()
        .px(inset)
        .no_shrink()
        .mt(first as f32 * row_h - offset)
        .children((first.min(count)..end).map(&mut row));

    let st_scroll = *state;
    let st_layout = *state;
    let mut e = div()
        .id(id)
        .col()
        .clip()
        .child(wrapper)
        .on_scroll(move |cx, _dx, dy| {
            cx.update(&st_scroll, |s, _| {
                s.scroll_mut().scroll_by(dy, count as f32 * row_h);
            });
        })
        .on_layout(move |cx, rect| {
            let known = cx.read(&st_layout, |s| s.scroll().viewport);
            if (known - rect.h).abs() > 0.5 {
                cx.update(&st_layout, |s, _| s.scroll_mut().viewport = rect.h);
            }
        });
    if content > scroll.viewport && scroll.viewport > 0.0 {
        let thumb = (scroll.viewport * scroll.viewport / content).max(24.0);
        let top = offset / scroll.max(content) * (scroll.viewport - thumb);
        e = e.child(div().absolute_right(1.0, top).w(4.0).h(thumb).bg(cx.theme.scroll_thumb).hit_transparent());
    }
    e
}
