//! Elements: what a view function returns each frame. A tree of boxes with a taffy style, a look,
//! behaviour (handlers, focus, actions) and an optional accessibility node (Composite: the widget
//! tree and the accessibility tree are one tree).
//!
//! Elements are rebuilt every frame from entity state, laid out, painted and then dropped; the
//! handlers they carry are cloned out of the laid out tree when an event arrives.

use std::rc::Rc;
use std::sync::Arc;

use taco_render::{Color, Rect, Scene, TextStyle};
use taffy::style::{
    AlignItems, AlignSelf, Dimension, Display, FlexDirection, FlexWrap, JustifyContent, LengthPercentage,
    LengthPercentageAuto, Overflow, Position, Style,
};

use crate::a11y::Access;
use crate::context::Cx;
use crate::input::{Keystroke, Pointer, TextInput, Touch};

/// A stable identity for an element across frames: focus, a11y node ids and widget state follow
/// it. Build one from a name, and derive row ids from it with [`Id::with`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Id(pub u64);

impl Id {
    pub fn new(name: &str) -> Id {
        Id(fnv(0xcbf29ce484222325, name.as_bytes()))
    }

    /// An id derived from this one: for the parts and the rows of a widget.
    pub fn with(self, part: impl std::fmt::Display) -> Id {
        Id(fnv(self.0 ^ 0x9e3779b97f4a7c15, part.to_string().as_bytes()))
    }
}

fn fnv(mut hash: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

pub type ClickFn = Rc<dyn Fn(&mut Cx, &Pointer)>;
pub type PointerFn = Rc<dyn Fn(&mut Cx, &Pointer)>;
pub type ScrollFn = Rc<dyn Fn(&mut Cx, f32, f32)>;
pub type TouchFn = Rc<dyn Fn(&mut Cx, &Touch)>;
pub type TextFn = Rc<dyn Fn(&mut Cx, &TextInput)>;
pub type SelectionFn = Rc<dyn Fn(&mut Cx, usize, usize)>;
pub type KeyFn = Rc<dyn Fn(&mut Cx, &Keystroke) -> bool>;
pub type ActionFn = Rc<dyn Fn(&mut Cx)>;
pub type LayoutFn = Rc<dyn Fn(&mut Cx, Rect)>;
/// Paints into the scene inside `rect`. Used for content the element tree does not describe: the
/// text area.
pub type CanvasFn = Box<dyn FnMut(Rect, &mut Scene, &mut Cx)>;

/// Where an overlay sits relative to its anchor rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Below,
    Above,
    Right,
    Left,
}

pub struct Overlay {
    pub anchor: Rect,
    pub side: Side,
    pub on_dismiss: Option<ActionFn>,
    /// A floating card (completion list, hover): a press outside it does not dismiss it, and
    /// pressing or touching it leaves the keyboard focus where it is.
    pub passive: bool,
}

/// The mouse cursors an element can ask for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Cursor {
    #[default]
    Default,
    /// Something that can be picked up and moved (a panel header); it turns into
    /// [`Cursor::Grabbing`] while the element holds the pointer.
    Grab,
    Grabbing,
    ResizeHorizontal,
    ResizeVertical,
}

#[derive(Clone, Default)]
pub struct Look {
    /// The mouse cursor while the pointer is over the element (the nearest element that sets one wins).
    pub cursor: Option<Cursor>,
    pub bg: Option<Color>,
    pub border: Option<(Color, f32)>,
    pub hover_bg: Option<Color>,
    pub focus_ring: Option<Color>,
    /// Children are clipped to this element's rectangle.
    pub clip: bool,
    /// A 1 px line through the middle of the element along its long side (a splitter): always
    /// when the flag is set, otherwise while the pointer is over the element or it has focus.
    pub center_line: Option<(Color, bool)>,
    /// A radius for each corner (top left, top right, bottom right, bottom left) and the colour outside the
    /// curve: the background, the frame and the corner mask follow the radii. See [`Element::rounded`].
    pub rounded: Option<([f32; 4], Color)>,
}

#[derive(Clone, Default)]
pub struct Behavior {
    pub focusable: bool,
    pub key_context: Option<&'static str>,
    pub actions: Vec<(&'static str, ActionFn)>,
    pub on_click: Option<ClickFn>,
    pub on_pointer: Option<PointerFn>,
    pub on_scroll: Option<ScrollFn>,
    pub on_touch: Option<TouchFn>,
    pub on_text: Option<TextFn>,
    pub on_key: Option<KeyFn>,
    pub on_layout: Option<LayoutFn>,
    /// The pointer came onto this element (or one of its children) from outside it.
    pub on_enter: Option<ActionFn>,
    /// The pointer left this element (and its children).
    pub on_leave: Option<ActionFn>,
    /// The pointer moved over this element without a button held.
    pub on_hover: Option<PointerFn>,
    /// An assistive technology moved the selection: (anchor, focus) in chars of the element's text.
    pub on_set_selection: Option<SelectionFn>,
    /// Pointer events pass through to what is below.
    pub hit_transparent: bool,
    /// The element also takes pointer events this many px outside its rectangle, over what lies
    /// there (the grab area of a splitter that is only as wide as the gap between two cards).
    pub hit_slop: f32,
}

pub(crate) struct TextSpec {
    pub text: Arc<str>,
    pub style: TextStyle,
    pub color: Color,
    pub wrap: bool,
}

pub(crate) enum Kind {
    Div,
    Text(TextSpec),
    Canvas(CanvasFn),
}

pub struct Element {
    pub(crate) id: Option<Id>,
    pub(crate) style: Style,
    pub(crate) kind: Kind,
    pub(crate) children: Vec<Element>,
    pub(crate) look: Look,
    pub(crate) behavior: Behavior,
    pub(crate) access: Option<Access>,
    pub(crate) overlay: Option<Overlay>,
}

/// An empty box. Lay it out with the builder methods.
pub fn div() -> Element {
    Element::new(Kind::Div)
}

/// A run of text. `wrap` breaks it into lines at the width its parent gives; otherwise it stays
/// on one line and is clipped.
pub fn text(s: impl AsRef<str>, style: TextStyle, color: Color) -> Element {
    let mut e = Element::new(Kind::Text(TextSpec { text: Arc::from(s.as_ref()), style, color, wrap: false }));
    e.style.min_size.width = LengthPercentageAuto::length(0.0);
    e
}

/// Content painted by a closure.
pub fn canvas(f: impl FnMut(Rect, &mut Scene, &mut Cx) + 'static) -> Element {
    Element::new(Kind::Canvas(Box::new(f)))
}

impl Element {
    fn new(kind: Kind) -> Element {
        Element {
            id: None,
            style: Style { display: Display::Flex, flex_direction: FlexDirection::Row, ..Style::default() },
            kind,
            children: Vec::new(),
            look: Look::default(),
            behavior: Behavior::default(),
            access: None,
            overlay: None,
        }
    }

    // ---- identity and children ----

    pub fn id(mut self, id: Id) -> Self {
        self.id = Some(id);
        self
    }

    pub fn child(mut self, child: Element) -> Self {
        self.children.push(child);
        self
    }

    pub fn children(mut self, children: impl IntoIterator<Item = Element>) -> Self {
        self.children.extend(children);
        self
    }

    // ---- layout ----

    pub fn row(mut self) -> Self {
        self.style.flex_direction = FlexDirection::Row;
        self
    }

    pub fn col(mut self) -> Self {
        self.style.flex_direction = FlexDirection::Column;
        self
    }

    pub fn wrap_children(mut self) -> Self {
        self.style.flex_wrap = FlexWrap::Wrap;
        self
    }

    pub fn w(mut self, px: f32) -> Self {
        self.style.size.width = Dimension::length(px);
        self
    }

    pub fn h(mut self, px: f32) -> Self {
        self.style.size.height = Dimension::length(px);
        self
    }

    pub fn size(self, w: f32, h: f32) -> Self {
        self.w(w).h(h)
    }

    pub fn w_full(mut self) -> Self {
        self.style.size.width = Dimension::percent(1.0);
        self
    }

    pub fn h_full(mut self) -> Self {
        self.style.size.height = Dimension::percent(1.0);
        self
    }

    pub fn min_w(mut self, px: f32) -> Self {
        self.style.min_size.width = LengthPercentageAuto::length(px);
        self
    }

    pub fn min_h(mut self, px: f32) -> Self {
        self.style.min_size.height = LengthPercentageAuto::length(px);
        self
    }

    pub fn max_w(mut self, px: f32) -> Self {
        self.style.max_size.width = LengthPercentageAuto::length(px);
        self
    }

    pub fn max_h(mut self, px: f32) -> Self {
        self.style.max_size.height = LengthPercentageAuto::length(px);
        self
    }

    /// Takes the space left in the parent, with a basis of zero, so siblings share it by weight.
    pub fn grow(mut self, weight: f32) -> Self {
        self.style.flex_grow = weight;
        self.style.flex_basis = Dimension::length(0.0);
        self.style.min_size.width = LengthPercentageAuto::length(0.0);
        self.style.min_size.height = LengthPercentageAuto::length(0.0);
        self
    }

    pub fn no_shrink(mut self) -> Self {
        self.style.flex_shrink = 0.0;
        self
    }

    pub fn gap(mut self, px: f32) -> Self {
        self.style.gap =
            taffy::geometry::Size { width: LengthPercentage::length(px), height: LengthPercentage::length(px) };
        self
    }

    pub fn p(self, px: f32) -> Self {
        self.px(px).py(px)
    }

    pub fn px(mut self, px: f32) -> Self {
        self.style.padding.left = LengthPercentage::length(px);
        self.style.padding.right = LengthPercentage::length(px);
        self
    }

    pub fn py(mut self, px: f32) -> Self {
        self.style.padding.top = LengthPercentage::length(px);
        self.style.padding.bottom = LengthPercentage::length(px);
        self
    }

    pub fn pl(mut self, px: f32) -> Self {
        self.style.padding.left = LengthPercentage::length(px);
        self
    }

    pub fn pr(mut self, px: f32) -> Self {
        self.style.padding.right = LengthPercentage::length(px);
        self
    }

    pub fn pt(mut self, px: f32) -> Self {
        self.style.padding.top = LengthPercentage::length(px);
        self
    }

    pub fn pb(mut self, px: f32) -> Self {
        self.style.padding.bottom = LengthPercentage::length(px);
        self
    }

    /// Margin above; may be negative.
    pub fn mt(mut self, px: f32) -> Self {
        self.style.margin.top = LengthPercentageAuto::length(px);
        self
    }

    pub fn ml(mut self, px: f32) -> Self {
        self.style.margin.left = LengthPercentageAuto::length(px);
        self
    }

    pub fn items_center(mut self) -> Self {
        self.style.align_items = AlignItems::CENTER;
        self
    }

    pub fn items_start(mut self) -> Self {
        self.style.align_items = AlignItems::FLEX_START;
        self
    }

    pub fn items_end(mut self) -> Self {
        self.style.align_items = AlignItems::FLEX_END;
        self
    }

    pub fn justify_center(mut self) -> Self {
        self.style.justify_content = JustifyContent::CENTER;
        self
    }

    pub fn justify_between(mut self) -> Self {
        self.style.justify_content = JustifyContent::SPACE_BETWEEN;
        self
    }

    pub fn justify_end(mut self) -> Self {
        self.style.justify_content = JustifyContent::FLEX_END;
        self
    }

    pub fn self_center(mut self) -> Self {
        self.style.align_self = Some(AlignSelf::CENTER);
        self
    }

    /// Positioned against the parent's padding box instead of taking part in the flow.
    pub fn absolute(mut self, left: f32, top: f32) -> Self {
        self.style.position = Position::Absolute;
        self.style.inset.left = LengthPercentageAuto::length(left);
        self.style.inset.top = LengthPercentageAuto::length(top);
        self
    }

    /// Absolute, stuck to the right edge of the parent.
    pub fn absolute_right(mut self, right: f32, top: f32) -> Self {
        self.style.position = Position::Absolute;
        self.style.inset.right = LengthPercentageAuto::length(right);
        self.style.inset.top = LengthPercentageAuto::length(top);
        self
    }

    /// Hides overflow: children are clipped and the element may shrink below its content.
    pub fn clip(mut self) -> Self {
        self.look.clip = true;
        self.style.overflow = taffy::geometry::Point { x: Overflow::Hidden, y: Overflow::Hidden };
        self
    }

    // ---- look ----

    pub fn bg(mut self, color: Color) -> Self {
        self.look.bg = Some(color);
        self
    }

    pub fn border(mut self, color: Color) -> Self {
        self.look.border = Some((color, 1.0));
        self
    }

    /// Rounds the corners with a radius each (top left, top right, bottom right, bottom left; 0 is
    /// square, and all 0 leaves the element as it was). The fill and the 1 px frame follow the curve, and
    /// after the children and before the frame, `outside` is painted over what the curve leaves out of each
    /// rounded corner, so a child that squares the corner (a header, a text area) does not show there.
    /// `outside` is the colour of what lies behind the corner.
    pub fn rounded(mut self, radii: [f32; 4], outside: Color) -> Self {
        self.look.rounded = radii.iter().any(|r| *r > 0.0).then_some((radii, outside));
        self
    }

    pub fn hover_bg(mut self, color: Color) -> Self {
        self.look.hover_bg = Some(color);
        self
    }

    /// A 1 px line through the middle along the long side: while hovered or focused, or always
    /// when `always` is set (a splitter being dragged).
    pub fn center_line(mut self, color: Color, always: bool) -> Self {
        self.look.center_line = Some((color, always));
        self
    }

    /// The mouse cursor over this element and its children (a child can set its own).
    pub fn cursor(mut self, cursor: Cursor) -> Self {
        self.look.cursor = Some(cursor);
        self
    }

    /// A 1 px ring in `color` inside the element while it has keyboard focus.
    pub fn focus_ring(mut self, color: Color) -> Self {
        self.look.focus_ring = Some(color);
        self
    }

    /// Wraps text at the width available.
    pub fn wrapped(mut self) -> Self {
        if let Kind::Text(t) = &mut self.kind {
            t.wrap = true;
        }
        self
    }

    // ---- behaviour ----

    /// Can take keyboard focus (needs an id).
    pub fn focusable(mut self) -> Self {
        self.behavior.focusable = true;
        self
    }

    /// Names the key context of this element for keymap bindings.
    pub fn key_context(mut self, context: &'static str) -> Self {
        self.behavior.key_context = Some(context);
        self
    }

    pub fn on_action(mut self, action: &'static str, f: impl Fn(&mut Cx) + 'static) -> Self {
        self.behavior.actions.push((action, Rc::new(f)));
        self
    }

    /// A press and release on this element (a tap, a click with the primary button).
    pub fn on_click(mut self, f: impl Fn(&mut Cx, &Pointer) + 'static) -> Self {
        self.behavior.on_click = Some(Rc::new(f));
        self
    }

    /// Raw pointer events. After a `Down` on this element it also gets the `Move`s and the `Up`
    /// that follow, wherever the pointer is.
    pub fn on_pointer(mut self, f: impl Fn(&mut Cx, &Pointer) + 'static) -> Self {
        self.behavior.on_pointer = Some(Rc::new(f));
        self
    }

    /// Scrolling over this element: `dx`, `dy` in pixels, positive moving the content up and left.
    pub fn on_scroll(mut self, f: impl Fn(&mut Cx, f32, f32) + 'static) -> Self {
        self.behavior.on_scroll = Some(Rc::new(f));
        self
    }

    /// A finger on this element, with its whole gesture: the element gets every phase of a touch
    /// that started on it. Without this the UI turns a tap into a click and a drag into scrolling.
    pub fn on_touch(mut self, f: impl Fn(&mut Cx, &Touch) + 'static) -> Self {
        self.behavior.on_touch = Some(Rc::new(f));
        self
    }

    /// An assistive technology (a screen reader moving its cursor, TalkBack reading by word) asks
    /// to select from `anchor` to `focus`, in chars of the element's text.
    pub fn on_set_selection(mut self, f: impl Fn(&mut Cx, usize, usize) + 'static) -> Self {
        self.behavior.on_set_selection = Some(Rc::new(f));
        self
    }

    pub fn on_text(mut self, f: impl Fn(&mut Cx, &TextInput) + 'static) -> Self {
        self.behavior.on_text = Some(Rc::new(f));
        self
    }

    /// A key no binding took; return true to consume it.
    pub fn on_key(mut self, f: impl Fn(&mut Cx, &Keystroke) -> bool + 'static) -> Self {
        self.behavior.on_key = Some(Rc::new(f));
        self
    }

    /// Called with the laid out rectangle after every layout; for widgets that must know their
    /// size (a virtualized list needs its height to know which rows to build).
    pub fn on_layout(mut self, f: impl Fn(&mut Cx, Rect) + 'static) -> Self {
        self.behavior.on_layout = Some(Rc::new(f));
        self
    }

    /// Called when the pointer comes onto this element from outside it (not on every move). The
    /// element needs an id.
    pub fn on_hover_enter(mut self, f: impl Fn(&mut Cx) + 'static) -> Self {
        self.behavior.on_enter = Some(Rc::new(f));
        self
    }

    /// Called when the pointer leaves this element and its children. The element needs an id.
    pub fn on_hover_leave(mut self, f: impl Fn(&mut Cx) + 'static) -> Self {
        self.behavior.on_leave = Some(Rc::new(f));
        self
    }

    /// Called on every pointer move over this element while no button is held, with the position
    /// relative to the element. The element needs an id for `on_hover_leave`, not for this.
    pub fn on_hover(mut self, f: impl Fn(&mut Cx, &Pointer) + 'static) -> Self {
        self.behavior.on_hover = Some(Rc::new(f));
        self
    }

    pub fn hit_transparent(mut self) -> Self {
        self.behavior.hit_transparent = true;
        self
    }

    /// Takes pointer events `px` outside its rectangle too, and wins there over what is below.
    pub fn hit_slop(mut self, px: f32) -> Self {
        self.behavior.hit_slop = px;
        self
    }

    // ---- accessibility ----

    pub fn access(mut self, access: Access) -> Self {
        self.access = Some(access);
        self
    }

    // ---- overlays ----

    /// Makes this element a popup: it is laid out on its own at its natural size, placed next
    /// to `anchor` on `side` (flipped when it does not fit, kept inside the window) and painted
    /// above everything else. `on_dismiss` runs on a press outside it and on Escape.
    pub fn overlay(mut self, anchor: Rect, side: Side, on_dismiss: Option<ActionFn>) -> Self {
        self.overlay = Some(Overlay { anchor, side, on_dismiss, passive: false });
        self
    }

    /// Like [`Element::overlay`] for a card that floats next to the text being edited: it is
    /// laid out and painted as a popup, but it neither takes focus nor dismisses on an outside
    /// press, so the editor under it keeps its keys and its soft keyboard.
    pub fn floating(mut self, anchor: Rect, side: Side) -> Self {
        self.overlay = Some(Overlay { anchor, side, on_dismiss: None, passive: true });
        self
    }
}
