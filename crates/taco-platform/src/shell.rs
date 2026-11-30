use taco_render::{Color, Rect, Scene};
use taco_ui::{Cx, Element, Entity, ImeState, ImeWindow, RustacoEditor, TextInput, Ui};

use crate::{App, Context, Event, ImeClient, ImeTarget, Lifecycle};

type View = Box<dyn FnMut(&mut Cx) -> Element>;
type EditorFinder = Box<dyn FnMut(&mut Cx) -> Option<Entity<RustacoEditor>>>;
type LifecycleHook = Box<dyn FnMut(Lifecycle)>;

/// The [`App`] that feeds a `taco_ui::Ui`: it turns normalized events into calls on the UI and
/// builds a frame from the view function. It has no window and no GPU, so tests drive it with
/// synthetic events against [`crate::headless`].
pub struct UiShell {
    pub ui: Ui,
    view: View,
    editor: Option<EditorFinder>,
    on_lifecycle: Option<LifecycleHook>,
}

impl UiShell {
    pub fn new(ui: Ui, view: impl FnMut(&mut Cx) -> Element + 'static) -> UiShell {
        UiShell { ui, view: Box::new(view), editor: None, on_lifecycle: None }
    }

    /// How to find the Rustaco text area that has keyboard focus, so a soft keyboard that keeps
    /// its own copy of the text can be kept in step with it.
    pub fn with_editor_finder(
        mut self,
        finder: impl FnMut(&mut Cx) -> Option<Entity<RustacoEditor>> + 'static,
    ) -> UiShell {
        self.editor = Some(Box::new(finder));
        self
    }

    /// Called for every lifecycle change. `Lifecycle::Paused` is the moment to ask the session
    /// for a snapshot.
    pub fn with_lifecycle_hook(mut self, hook: impl FnMut(Lifecycle) + 'static) -> UiShell {
        self.on_lifecycle = Some(Box::new(hook));
        self
    }

    fn focused_editor(&mut self) -> Option<Entity<RustacoEditor>> {
        let finder = self.editor.as_mut()?;
        finder(&mut self.ui.cx)
    }
}

impl App for UiShell {
    fn event(&mut self, cx: &mut Context<'_>, event: Event) {
        self.ui.set_time(cx.now);
        match event {
            Event::Resized { .. } => cx.window.request_redraw(),
            Event::CloseRequested => cx.window.exit(),
            Event::Key { keystroke, text } => {
                self.ui.key_down(&keystroke, text.as_deref());
            }
            Event::Text(input) => {
                self.ui.text_input(&input);
            }
            Event::PointerMove { x, y, mods } => self.ui.pointer_move(x, y, mods, false),
            Event::PointerDown { x, y, button, mods } => self.ui.pointer_down(x, y, button, mods, false),
            Event::PointerUp { x, y, button, mods } => self.ui.pointer_up(x, y, button, mods, false),
            Event::PointerLeft => self.ui.pointer_left(),
            Event::Scroll { x, y, dx, dy } => self.ui.scroll(x, y, dx, dy),
            Event::Touch(t) => self.ui.touch(t),
            Event::FocusChanged(_) => {}
            Event::Insets(i) => self.ui.set_insets(i.top, i.right, i.bottom, i.left),
            Event::Lifecycle(l) => {
                if let Some(hook) = &mut self.on_lifecycle {
                    hook(l);
                }
            }
            Event::Accessibility(request) => {
                self.ui.accessibility_action(&request);
            }
        }
        if self.ui.needs_frame() {
            cx.window.request_redraw();
        }
    }

    fn frame(&mut self, cx: &mut Context<'_>) {
        let (w, h) = cx.window.size();
        let scale = cx.window.scale();
        self.ui.set_viewport(w as f32 / scale, h as f32 / scale, scale);
        let view = &mut self.view;
        self.ui.frame(cx.now, &mut |c| view(c));
    }

    fn scene(&self) -> (&Scene, Color) {
        (self.ui.scene(), self.ui.clear_color())
    }

    fn needs_frame(&self, now: f64) -> bool {
        // `set_time` needs `&mut`, and the answer depends on the clock, so compare it here.
        self.ui.needs_frame() || self.ui.next_frame_at().is_some_and(|t| t <= now)
    }

    fn next_frame_at(&self) -> Option<f64> {
        self.ui.next_frame_at()
    }

    fn text_input_area(&self) -> Option<Rect> {
        if !self.ui.wants_text_input() {
            return None;
        }
        Some(self.ui.text_cursor_rect().unwrap_or(Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0 }))
    }

    fn accessibility(&self) -> accesskit::TreeUpdate {
        self.ui.accessibility_update()
    }

    fn ime(&mut self) -> &mut dyn ImeClient {
        self
    }
}

impl ImeClient for UiShell {
    fn ime_target(&mut self) -> ImeTarget {
        if self.focused_editor().is_some() {
            ImeTarget::Editor
        } else if self.ui.wants_text_input() {
            ImeTarget::Field
        } else {
            ImeTarget::None
        }
    }

    fn ime_window(&mut self) -> Option<ImeWindow> {
        let editor = self.focused_editor()?;
        Some(self.ui.cx.read(&editor, |e| e.ime_window()))
    }

    fn ime_apply(&mut self, window: &ImeWindow, read: &ImeState) {
        if let Some(editor) = self.focused_editor() {
            self.ui.cx.update(&editor, |e, _| {
                e.ime_apply(window, read);
            });
        }
    }

    fn text_input(&mut self, input: TextInput) {
        self.ui.text_input(&input);
    }
}
