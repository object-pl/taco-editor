//! The second implementation of the ports: no window, no GPU, no operating system. Tests drive
//! an [`crate::App`] with it and look at what the app asked of the platform.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use taco_render::Rect;

use crate::{
    Clipboard, CursorIcon, FileWatcher, FsEvent, Insets, Platform, PlatformError, Pty, PtyEvent, PtySpec, ResizeEdge,
    WebViewCommand, WebViewEvent, WebViewSync, Window, validate_http_url,
};

/// A clipboard that keeps its text in memory.
#[derive(Default)]
pub struct MemoryClipboard(String);

impl Clipboard for MemoryClipboard {
    fn get_text(&mut self) -> Result<String, PlatformError> {
        Ok(self.0.clone())
    }

    fn set_text(&mut self, text: &str) -> Result<(), PlatformError> {
        self.0 = text.to_owned();
        Ok(())
    }
}

/// A watcher whose events a test pushes with [`HeadlessPlatform::emit`].
struct QueueWatcher {
    queue: Rc<RefCell<Vec<FsEvent>>>,
    watched: Vec<std::path::PathBuf>,
}

impl FileWatcher for QueueWatcher {
    fn watch(&mut self, path: &Path, _recursive: bool) -> Result<(), PlatformError> {
        self.watched.push(path.to_owned());
        Ok(())
    }

    fn unwatch(&mut self, path: &Path) -> Result<(), PlatformError> {
        self.watched.retain(|p| p != path);
        Ok(())
    }

    fn drain(&mut self) -> Vec<FsEvent> {
        // Only events under a watched path reach the app, as with a real watcher.
        let all = std::mem::take(&mut *self.queue.borrow_mut());
        all.into_iter().filter(|e| self.watched.iter().any(|w| e.path.starts_with(w))).collect()
    }
}

/// A program that echoes what is written to it and exits with code 0 when killed.
struct EchoPty {
    events: VecDeque<PtyEvent>,
    ended: bool,
    /// The last size the app gave it, readable through [`HeadlessPlatform::pty_size`].
    size: Rc<Cell<(u16, u16)>>,
}

impl Pty for EchoPty {
    fn write(&mut self, bytes: &[u8]) -> Result<(), PlatformError> {
        if self.ended {
            return Err(PlatformError("the program has ended".into()));
        }
        self.events.push_back(PtyEvent::Output(bytes.to_vec()));
        Ok(())
    }

    fn poll(&mut self, _timeout: Duration) -> Option<PtyEvent> {
        self.events.pop_front()
    }

    fn resize(&mut self, rows: u16, cols: u16) -> Result<(), PlatformError> {
        self.size.set((rows, cols));
        Ok(())
    }

    fn kill(&mut self) -> Result<(), PlatformError> {
        if !self.ended {
            self.ended = true;
            self.events.push_back(PtyEvent::Exit(0));
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct HeadlessPlatform {
    clipboard: MemoryClipboard,
    /// What `insets()` answers.
    pub insets: Insets,
    fs: Rc<RefCell<Vec<FsEvent>>>,
    pty_size: Rc<Cell<(u16, u16)>>,
    /// Programs started so far, as `(program, rows, cols)`.
    pub spawned: Vec<(String, u16, u16)>,
    /// Whether this platform has a folder dialog; tests switch it on.
    pub folder_dialog: bool,
    /// Whether starting a program fails as it does on Android and in the browser, which have no PTY.
    pub no_pty: bool,
    /// The folders the editor browses itself where the platform has no dialog (what Android gives).
    pub folder_roots: Vec<PathBuf>,
    /// The dialogs the app opened; a test keeps a clone to answer them after the platform moved.
    pub folder_dialogs: Rc<FolderDialogs>,
    /// Whether this platform has a camera scanner; tests switch it on.
    pub qr_scanner: bool,
    /// The scans the app opened; a test keeps a clone to answer them.
    pub qr_scans: Rc<QrScans>,
    /// Whether this platform hands packages to a system installer (Android); tests switch it on.
    pub package_installer: bool,
    /// The packages the app handed over and the state of the network and of the permission; a test keeps a clone.
    pub installs: Rc<PackageInstalls>,
    /// Whether this platform hosts an embedded webview; tests switch it on with [`Self::with_webview`].
    pub webview: bool,
    /// Recorded webview syncs, commands, external URL opens, and injected events for tests.
    pub webviews: Rc<FakeWebView>,
    /// Whether this platform moves deleted paths to a fake trash; tests switch it on with [`Self::with_trash`].
    pub trash_enabled: bool,
    /// Paths moved to the fake trash, in order.
    pub trashed: Rc<RefCell<Vec<PathBuf>>>,
    /// Paths handed to `open_with_system_app`, in order.
    pub opened_files: Rc<RefCell<Vec<PathBuf>>>,
}

/// Recorded embedded webview activity and external browser opens on a [`HeadlessPlatform`].
#[derive(Default)]
pub struct FakeWebView {
    /// Every `webview_sync` call received, in order.
    pub syncs: RefCell<Vec<WebViewSync>>,
    /// Every `webview_command` call received, in order.
    pub commands: RefCell<Vec<WebViewCommand>>,
    /// Every URL passed to `open_external_url`, in order.
    pub external_urls: RefCell<Vec<String>>,
    /// Synthetic events queued by tests to be returned by `webview_poll`.
    events: RefCell<Vec<WebViewEvent>>,
}

impl FakeWebView {
    /// Queues a synthetic webview event (such as a redirect or blocked popup) for the next poll.
    pub fn push_event(&self, event: WebViewEvent) {
        self.events.borrow_mut().push(event);
    }

    /// The most recent sync state reported by the app.
    pub fn last_sync(&self) -> Option<WebViewSync> {
        self.syncs.borrow().last().copied()
    }

    /// Whether the most recent sync asked for the webview to be visible.
    pub fn is_visible(&self) -> bool {
        self.last_sync().is_some_and(|s| s.visible)
    }

    /// The most recent URL passed to `WebViewCommand::Navigate`.
    pub fn last_navigated_url(&self) -> Option<String> {
        self.commands.borrow().iter().rev().find_map(|c| match c {
            WebViewCommand::Navigate(u) => Some(u.clone()),
            _ => None,
        })
    }
}

/// The camera scans of a [`HeadlessPlatform`]: how many were opened and the answer to the open one.
#[derive(Default)]
pub struct QrScans {
    pub opened: Cell<u32>,
    open: RefCell<Option<Sender<crate::QrScan>>>,
}

impl QrScans {
    /// Answers the scan that is open. Returns whether one was open.
    pub fn answer(&self, answer: crate::QrScan) -> bool {
        match self.open.borrow_mut().take() {
            Some(tx) => tx.send(answer).is_ok(),
            None => false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.borrow().is_some()
    }
}

/// The package installer of a [`HeadlessPlatform`]: what the app handed over, and the conditions a test sets.
#[derive(Default)]
pub struct PackageInstalls {
    /// The files the app handed to the installer, in order.
    pub files: RefCell<Vec<PathBuf>>,
    /// How often the permission screen was opened.
    pub settings_opened: Cell<u32>,
    /// The person has not allowed installs (the default is that they have).
    pub denied: Cell<bool>,
    /// The network is a metered one.
    pub metered: Cell<bool>,
    open: RefCell<Option<Sender<crate::InstallOutcome>>>,
}

impl PackageInstalls {
    /// Sends what the system reports for the package that was handed over; it may report more than once (confirming,
    /// then cancelled). Returns whether the app is still listening.
    pub fn answer(&self, answer: crate::InstallOutcome) -> bool {
        self.open.borrow().as_ref().is_some_and(|tx| tx.send(answer).is_ok())
    }
}

/// The folder dialogs of a [`HeadlessPlatform`]: what the app asked for and the answer to the open one.
#[derive(Default)]
pub struct FolderDialogs {
    /// The start folder the app gave each dialog it opened.
    pub asked: RefCell<Vec<Option<PathBuf>>>,
    open: RefCell<Option<Sender<Option<PathBuf>>>>,
}

impl FolderDialogs {
    /// Answers the dialog that is open: the chosen folder, or `None` for a cancel. Returns whether
    /// one was open.
    pub fn answer(&self, answer: Option<PathBuf>) -> bool {
        match self.open.borrow_mut().take() {
            Some(tx) => tx.send(answer).is_ok(),
            None => false,
        }
    }

    pub fn is_open(&self) -> bool {
        self.open.borrow().is_some()
    }
}

impl HeadlessPlatform {
    /// A platform that has a folder dialog; the test answers it through [`HeadlessPlatform::folder_dialogs`].
    pub fn with_folder_dialog(mut self) -> HeadlessPlatform {
        self.folder_dialog = true;
        self
    }

    /// A platform with a camera scanner; the test answers it through [`HeadlessPlatform::qr_scans`].
    pub fn with_qr_scanner(mut self) -> HeadlessPlatform {
        self.qr_scanner = true;
        self
    }

    /// A platform with a system package installer; the test answers it through [`HeadlessPlatform::installs`].
    pub fn with_package_installer(mut self) -> HeadlessPlatform {
        self.package_installer = true;
        self
    }

    /// A platform that hosts an embedded webview; inspect recorded calls through [`HeadlessPlatform::webviews`].
    pub fn with_webview(mut self) -> HeadlessPlatform {
        self.webview = true;
        self
    }

    /// A platform with a fake system trash; inspect moved paths through [`HeadlessPlatform::trashed`].
    pub fn with_trash(mut self) -> HeadlessPlatform {
        self.trash_enabled = true;
        self
    }

    /// The last terminal size (rows, columns) given to a program of this platform.
    pub fn pty_size(&self) -> (u16, u16) {
        self.pty_size.get()
    }

    /// A file change, as a real watcher would report it, for every watcher watching its path.
    pub fn emit(&self, event: FsEvent) {
        self.fs.borrow_mut().push(event);
    }
}

impl Platform for HeadlessPlatform {
    fn name(&self) -> &'static str {
        "headless"
    }

    fn clipboard(&mut self) -> &mut dyn Clipboard {
        &mut self.clipboard
    }

    fn file_watcher(&mut self) -> Result<Box<dyn FileWatcher>, PlatformError> {
        Ok(Box::new(QueueWatcher { queue: self.fs.clone(), watched: Vec::new() }))
    }

    fn has_pty(&self) -> bool {
        !self.no_pty
    }

    fn folder_roots(&self) -> Vec<PathBuf> {
        self.folder_roots.clone()
    }

    fn spawn_pty(&mut self, spec: &PtySpec) -> Result<Box<dyn Pty>, PlatformError> {
        if self.no_pty {
            return Err(PlatformError::unsupported("a PTY", "this platform"));
        }
        self.pty_size.set((spec.rows, spec.cols));
        self.spawned.push((spec.program.clone(), spec.rows, spec.cols));
        Ok(Box::new(EchoPty { events: VecDeque::new(), ended: false, size: self.pty_size.clone() }))
    }

    fn insets(&mut self, _scale: f32) -> Insets {
        self.insets
    }

    fn can_scan_qr(&self) -> bool {
        self.qr_scanner
    }

    fn scan_qr(&mut self) -> Result<Receiver<crate::QrScan>, PlatformError> {
        if !self.qr_scanner {
            return Err(PlatformError::unsupported("a QR scanner", "headless"));
        }
        let (tx, rx) = channel();
        self.qr_scans.opened.set(self.qr_scans.opened.get() + 1);
        *self.qr_scans.open.borrow_mut() = Some(tx);
        Ok(rx)
    }

    fn network_is_metered(&mut self) -> bool {
        self.installs.metered.get()
    }

    fn can_install_packages(&self) -> bool {
        self.package_installer
    }

    fn install_permitted(&mut self) -> bool {
        !self.installs.denied.get()
    }

    fn open_install_settings(&mut self) -> Result<(), PlatformError> {
        if !self.package_installer {
            return Err(PlatformError::unsupported("the install permission screen", "headless"));
        }
        self.installs.settings_opened.set(self.installs.settings_opened.get() + 1);
        Ok(())
    }

    fn install_package(&mut self, file: &Path) -> Result<Receiver<crate::InstallOutcome>, PlatformError> {
        if !self.package_installer {
            return Err(PlatformError::unsupported("installing packages", "headless"));
        }
        let (tx, rx) = channel();
        self.installs.files.borrow_mut().push(file.to_owned());
        *self.installs.open.borrow_mut() = Some(tx);
        Ok(rx)
    }

    fn can_pick_folder(&self) -> bool {
        self.folder_dialog
    }

    fn pick_folder(&mut self, start: Option<&Path>) -> Result<Receiver<Option<PathBuf>>, PlatformError> {
        if !self.folder_dialog {
            return Err(PlatformError::unsupported("the folder dialog", "headless"));
        }
        let (tx, rx) = channel();
        self.folder_dialogs.asked.borrow_mut().push(start.map(Path::to_owned));
        *self.folder_dialogs.open.borrow_mut() = Some(tx);
        Ok(rx)
    }

    fn has_webview(&self) -> bool {
        self.webview
    }

    fn webview_sync(&mut self, state: WebViewSync) {
        if self.webview {
            self.webviews.syncs.borrow_mut().push(state);
        }
    }

    fn webview_command(&mut self, cmd: WebViewCommand) -> Result<(), PlatformError> {
        if !self.webview {
            return Err(PlatformError::unsupported("an embedded web view", "headless"));
        }
        if let WebViewCommand::Navigate(ref url) = cmd {
            validate_http_url(url).map_err(PlatformError)?;
        }
        self.webviews.commands.borrow_mut().push(cmd);
        Ok(())
    }

    fn webview_poll(&mut self) -> Vec<WebViewEvent> {
        std::mem::take(&mut *self.webviews.events.borrow_mut())
    }

    fn open_external_url(&mut self, url: &str) -> Result<(), PlatformError> {
        let valid = validate_http_url(url).map_err(PlatformError)?;
        self.webviews.external_urls.borrow_mut().push(valid);
        Ok(())
    }

    fn has_trash(&self) -> bool {
        self.trash_enabled
    }

    fn trash(&mut self, path: &Path) -> Result<(), PlatformError> {
        if !self.trash_enabled {
            return Err(PlatformError::unsupported("the system trash", "headless"));
        }
        if !path.exists() {
            return Err(PlatformError(format!("{} does not exist", path.display())));
        }
        if path.is_dir() {
            std::fs::remove_dir_all(path)?;
        } else {
            std::fs::remove_file(path)?;
        }
        self.trashed.borrow_mut().push(path.to_owned());
        Ok(())
    }

    fn open_with_system_app(&mut self, path: &Path) -> Result<(), PlatformError> {
        self.opened_files.borrow_mut().push(path.to_owned());
        Ok(())
    }
}

/// A window that records what the app asked of it.
pub struct HeadlessWindow {
    pub size: (u32, u32),
    pub scale: f32,
    pub title: String,
    pub redraws: u32,
    pub text_input: Option<Rect>,
    pub exited: bool,
    pub accessibility_updates: u32,
    /// Whether this window has no system frame; tests set it to drive the app's own title bar.
    pub client_decorations: bool,
    pub maximized: bool,
    /// What the window reports as the radius of its rounded corners (logical px).
    pub corner_radius: f32,
    pub minimized: bool,
    pub drags: u32,
    pub resizes: Vec<ResizeEdge>,
    pub cursor: CursorIcon,
}

impl Default for HeadlessWindow {
    fn default() -> Self {
        HeadlessWindow {
            size: (1280, 800),
            scale: 1.0,
            title: String::new(),
            redraws: 0,
            text_input: None,
            exited: false,
            accessibility_updates: 0,
            client_decorations: false,
            maximized: false,
            corner_radius: 0.0,
            minimized: false,
            drags: 0,
            resizes: Vec::new(),
            cursor: CursorIcon::Default,
        }
    }
}

impl Window for HeadlessWindow {
    fn size(&self) -> (u32, u32) {
        self.size
    }

    fn scale(&self) -> f32 {
        self.scale
    }

    fn set_title(&mut self, title: &str) {
        self.title = title.to_owned();
    }

    fn request_redraw(&mut self) {
        self.redraws += 1;
    }

    fn set_text_input(&mut self, area: Option<Rect>) {
        self.text_input = area;
    }

    fn exit(&mut self) {
        self.exited = true;
    }

    fn client_decorations(&self) -> bool {
        self.client_decorations
    }

    fn is_maximized(&self) -> bool {
        self.maximized
    }

    fn corner_radius(&self) -> f32 {
        self.corner_radius
    }

    fn drag_window(&mut self) {
        self.drags += 1;
    }

    fn drag_resize(&mut self, edge: ResizeEdge) {
        self.resizes.push(edge);
    }

    fn minimize(&mut self) {
        self.minimized = true;
    }

    fn toggle_maximize(&mut self) {
        self.maximized = !self.maximized;
    }

    fn set_cursor(&mut self, cursor: CursorIcon) {
        self.cursor = cursor;
    }

    fn update_accessibility(&mut self, build: &mut dyn FnMut() -> accesskit::TreeUpdate) {
        build();
        self.accessibility_updates += 1;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::path::PathBuf;

    use taco_ui::widgets::{ButtonKind, button};
    use taco_ui::{Button, Cx, Id, Modifiers, Role, Theme, ThemeExt, Ui, WindowRequest, div};

    use super::*;
    use crate::{App, Context, Event, FsEventKind, ImeTarget, Lifecycle, UiShell};

    fn shell(pressed: Rc<Cell<u32>>) -> UiShell {
        let cx = Cx::new(Theme::dark());
        let ui = Ui::new(cx, taco_ui::Keymap::default(), "Test");
        UiShell::new(ui, move |cx| {
            let pressed = pressed.clone();
            div()
                .col()
                .p(8.0)
                .child(button(cx, Id::new("go"), "Go", ButtonKind::Primary, move |_| pressed.set(pressed.get() + 1)))
        })
    }

    /// One turn of a host: an event, then a frame.
    fn turn(app: &mut UiShell, p: &mut HeadlessPlatform, w: &mut HeadlessWindow, now: f64, e: Option<Event>) {
        let mut cx = Context { platform: p, window: w, now };
        if let Some(e) = e {
            app.event(&mut cx, e);
        }
        app.frame(&mut cx);
    }

    #[test]
    fn a_click_reaches_the_button_and_the_tree_has_it() {
        let pressed = Rc::new(Cell::new(0));
        let mut app = shell(pressed.clone());
        let (mut p, mut w) = (HeadlessPlatform::default(), HeadlessWindow::default());
        turn(&mut app, &mut p, &mut w, 0.0, None);
        let r = app.ui.rect_of(Id::new("go")).expect("the button");
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        turn(
            &mut app,
            &mut p,
            &mut w,
            0.1,
            Some(Event::PointerDown { x, y, button: Button::Primary, mods: Modifiers::NONE }),
        );
        turn(
            &mut app,
            &mut p,
            &mut w,
            0.2,
            Some(Event::PointerUp { x, y, button: Button::Primary, mods: Modifiers::NONE }),
        );
        assert_eq!(pressed.get(), 1);
        assert_eq!(app.ui.accessibility().by_role(Role::Button).len(), 1);
    }

    #[test]
    fn an_accessibility_click_presses_the_button() {
        let pressed = Rc::new(Cell::new(0));
        let mut app = shell(pressed.clone());
        let (mut p, mut w) = (HeadlessPlatform::default(), HeadlessWindow::default());
        turn(&mut app, &mut p, &mut w, 0.0, None);
        let update = app.accessibility();
        let (id, _) = update
            .nodes
            .iter()
            .find(|(_, n)| n.role() == Role::Button)
            .map(|(id, n)| (*id, n.clone()))
            .expect("a button node");
        let request = accesskit::ActionRequest {
            action: accesskit::Action::Click,
            target_tree: accesskit::TreeId::ROOT,
            target_node: id,
            data: None,
        };
        turn(&mut app, &mut p, &mut w, 0.1, Some(Event::Accessibility(request)));
        assert_eq!(pressed.get(), 1);
    }

    #[test]
    fn a_press_on_the_border_of_a_frameless_window_resizes_it_and_the_cursor_follows() {
        let mut app = shell(Rc::new(Cell::new(0)));
        let (mut p, mut w) =
            (HeadlessPlatform::default(), HeadlessWindow { client_decorations: true, ..Default::default() });
        turn(&mut app, &mut p, &mut w, 0.0, None);
        let move_to = |x, y| Event::PointerMove { x, y, mods: Modifiers::NONE };
        turn(&mut app, &mut p, &mut w, 0.1, Some(move_to(1279.0, 400.0)));
        assert_eq!(w.cursor, CursorIcon::ResizeHorizontal);
        turn(&mut app, &mut p, &mut w, 0.2, Some(move_to(1279.0, 799.0)));
        assert_eq!(w.cursor, CursorIcon::ResizeNwSe);
        turn(&mut app, &mut p, &mut w, 0.3, Some(move_to(640.0, 400.0)));
        assert_eq!(w.cursor, CursorIcon::Default);
        let down = |x, y| Event::PointerDown { x, y, button: Button::Primary, mods: Modifiers::NONE };
        turn(&mut app, &mut p, &mut w, 0.4, Some(down(0.0, 0.0)));
        turn(&mut app, &mut p, &mut w, 0.5, Some(down(640.0, 799.0)));
        assert_eq!(w.resizes, [ResizeEdge::NorthWest, ResizeEdge::South]);
        // A press in the middle is the UI's.
        turn(&mut app, &mut p, &mut w, 0.6, Some(down(640.0, 400.0)));
        assert_eq!(w.resizes.len(), 2);
    }

    #[test]
    fn a_maximized_or_framed_window_has_no_resize_border() {
        let mut app = shell(Rc::new(Cell::new(0)));
        let down = Event::PointerDown { x: 1.0, y: 1.0, button: Button::Primary, mods: Modifiers::NONE };
        let (mut p, mut w) = (
            HeadlessPlatform::default(),
            HeadlessWindow { client_decorations: true, maximized: true, ..Default::default() },
        );
        turn(&mut app, &mut p, &mut w, 0.0, Some(down.clone()));
        let mut framed = HeadlessWindow::default();
        turn(&mut app, &mut p, &mut framed, 0.1, Some(down));
        assert!(w.resizes.is_empty() && framed.resizes.is_empty());
    }

    #[test]
    fn what_the_ui_asks_of_the_window_is_carried_out_after_the_event() {
        let mut app = shell(Rc::new(Cell::new(0)));
        let (mut p, mut w) = (HeadlessPlatform::default(), HeadlessWindow::default());
        turn(&mut app, &mut p, &mut w, 0.0, None);
        app.ui.cx.request_window(WindowRequest::Minimize);
        app.ui.cx.request_window(WindowRequest::ToggleMaximize);
        app.ui.cx.request_window(WindowRequest::Drag);
        turn(&mut app, &mut p, &mut w, 0.1, Some(Event::PointerLeft));
        assert!(w.minimized && w.maximized);
        assert_eq!(w.drags, 1);
        app.ui.cx.request_window(WindowRequest::Close);
        turn(&mut app, &mut p, &mut w, 0.2, Some(Event::PointerLeft));
        assert!(w.exited);
    }

    #[test]
    fn the_ui_learns_how_the_window_is_framed() {
        let mut app = shell(Rc::new(Cell::new(0)));
        let (mut p, mut w) =
            (HeadlessPlatform::default(), HeadlessWindow { client_decorations: true, ..Default::default() });
        turn(&mut app, &mut p, &mut w, 0.0, None);
        assert!(app.ui.cx.chrome().client_decorations && !app.ui.cx.chrome().maximized);
        w.maximized = true;
        turn(&mut app, &mut p, &mut w, 0.1, Some(Event::Resized { width: 1920, height: 1080, scale: 1.0 }));
        assert!(app.ui.cx.chrome().maximized);
    }

    #[test]
    fn the_ui_learns_the_corner_radius_of_the_window_and_none_when_it_is_maximized() {
        let mut app = shell(Rc::new(Cell::new(0)));
        let (mut p, mut w) = (
            HeadlessPlatform::default(),
            HeadlessWindow { client_decorations: true, corner_radius: 8.0, ..Default::default() },
        );
        turn(&mut app, &mut p, &mut w, 0.0, None);
        assert_eq!(app.ui.cx.chrome().corner_radius, 8.0);
        assert_eq!(app.ui.cx.chrome().outer_radius(), 6.0, "the content is 2 px inside the window");
        // The window reports 0 once it is maximized, and a window the system frames has no outer corners of ours.
        w.maximized = true;
        w.corner_radius = 0.0;
        turn(&mut app, &mut p, &mut w, 0.1, Some(Event::Resized { width: 1920, height: 1080, scale: 1.0 }));
        assert_eq!(app.ui.cx.chrome().outer_radius(), 0.0);
        w.maximized = false;
        w.corner_radius = 8.0;
        w.client_decorations = false;
        turn(&mut app, &mut p, &mut w, 0.2, Some(Event::Resized { width: 1280, height: 800, scale: 1.0 }));
        assert_eq!(app.ui.cx.chrome().outer_radius(), 0.0);
    }

    #[test]
    fn insets_move_the_content() {
        let mut app = shell(Rc::new(Cell::new(0)));
        let (mut p, mut w) = (HeadlessPlatform::default(), HeadlessWindow::default());
        turn(&mut app, &mut p, &mut w, 0.0, None);
        let before = app.ui.rect_of(Id::new("go")).expect("the button");
        let insets = Insets { top: 40.0, right: 0.0, bottom: 20.0, left: 0.0 };
        turn(&mut app, &mut p, &mut w, 0.1, Some(Event::Insets(insets)));
        let after = app.ui.rect_of(Id::new("go")).expect("the button");
        assert_eq!(after.y - before.y, 40.0);
    }

    #[test]
    fn lifecycle_reaches_the_hook() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = seen.clone();
        let mut app = shell(Rc::new(Cell::new(0))).with_lifecycle_hook(move |l| log.borrow_mut().push(l));
        let (mut p, mut w) = (HeadlessPlatform::default(), HeadlessWindow::default());
        turn(&mut app, &mut p, &mut w, 0.0, Some(Event::Lifecycle(Lifecycle::Paused)));
        assert_eq!(*seen.borrow(), vec![Lifecycle::Paused]);
    }

    #[test]
    fn a_shell_without_a_field_wants_no_keyboard() {
        let mut app = shell(Rc::new(Cell::new(0)));
        let (mut p, mut w) = (HeadlessPlatform::default(), HeadlessWindow::default());
        turn(&mut app, &mut p, &mut w, 0.0, None);
        assert_eq!(app.ime().ime_target(), ImeTarget::None);
        assert!(app.text_input_area().is_none());
    }

    #[test]
    fn copy_reaches_the_system_clipboard_and_paste_reads_it() {
        use taco_ui::Keystroke;
        use taco_ui::widgets::{InputState, input};

        let state = RefCell::new(None);
        let mut app = {
            let cx = Cx::new(Theme::dark());
            let ui = Ui::new(cx, taco_ui::widgets::default_keymap(), "Test");
            UiShell::new(ui, move |cx| {
                let st = *state.borrow_mut().get_or_insert_with(|| cx.new_entity(InputState::new("abc")));
                div().col().p(8.0).child(input(cx, Id::new("field"), "Field", "", &st, Default::default()))
            })
        };
        let (mut p, mut w) = (HeadlessPlatform::default(), HeadlessWindow::default());
        turn(&mut app, &mut p, &mut w, 0.0, None);
        app.ui.cx.request_focus(Id::new("field"));
        turn(&mut app, &mut p, &mut w, 0.1, None);
        let key = |k: &str| Event::Key { keystroke: Keystroke::parse(k).unwrap(), text: None };
        turn(&mut app, &mut p, &mut w, 0.2, Some(key("ctrl-a")));
        turn(&mut app, &mut p, &mut w, 0.3, Some(key("ctrl-c")));
        assert_eq!(p.clipboard().get_text().unwrap(), "abc");
        // Something else puts text on the system clipboard; Ctrl+V takes it.
        p.clipboard().set_text("xyz").unwrap();
        turn(&mut app, &mut p, &mut w, 0.4, Some(key("ctrl-v")));
        let tree = app.ui.accessibility();
        let value = tree.expect(Role::TextInput, "Field").value().map(str::to_owned);
        assert_eq!(value.as_deref(), Some("xyz"), "{}", tree.dump());
    }

    #[test]
    fn clipboard_round_trip() {
        let mut p = HeadlessPlatform::default();
        p.clipboard().set_text("zażółć").unwrap();
        assert_eq!(p.clipboard().get_text().unwrap(), "zażółć");
    }

    #[test]
    fn a_watcher_reports_only_watched_paths() {
        let mut p = HeadlessPlatform::default();
        let mut watcher = p.file_watcher().unwrap();
        watcher.watch(Path::new("/project"), true).unwrap();
        p.emit(FsEvent { kind: FsEventKind::Modified, path: PathBuf::from("/project/a.rs") });
        p.emit(FsEvent { kind: FsEventKind::Modified, path: PathBuf::from("/elsewhere/b.rs") });
        let events = watcher.drain();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].path, PathBuf::from("/project/a.rs"));
        assert!(watcher.drain().is_empty());
    }

    #[test]
    fn a_pty_echoes_and_ends() {
        let mut p = HeadlessPlatform::default();
        let mut pty = p.spawn_pty(&PtySpec::default()).unwrap();
        pty.write(b"hi\r\n").unwrap();
        assert_eq!(pty.poll(Duration::ZERO), Some(PtyEvent::Output(b"hi\r\n".to_vec())));
        pty.kill().unwrap();
        assert_eq!(pty.poll(Duration::ZERO), Some(PtyEvent::Exit(0)));
        assert!(pty.write(b"x").is_err());
    }

    // ---- the edit menu of a long press ----

    fn field_shell() -> (UiShell, taco_ui::Entity<taco_ui::widgets::InputState>) {
        use taco_ui::widgets::{InputHooks, InputState, input};
        let cx = Cx::new(Theme::dark());
        let mut ui = Ui::new(cx, taco_ui::widgets::default_keymap(), "Test");
        let state = ui.cx.new_entity(InputState::new(""));
        let for_view = state;
        let shell = UiShell::new(ui, move |cx| {
            div()
                .col()
                .p(8.0)
                .child(input(cx, Id::new("field"), "Field", "", &for_view, InputHooks::default()))
                .child(button(cx, Id::new("go"), "Go", ButtonKind::Primary, |_| {}))
        });
        (shell, state)
    }

    fn touch(id: u64, phase: taco_ui::TouchPhase, x: f32, y: f32) -> Event {
        Event::Touch(taco_ui::Touch { id, phase, x, y })
    }

    fn centre(app: &UiShell, id: &str) -> (f32, f32) {
        let r = app.ui.rect_of(Id::new(id)).unwrap_or_else(|| panic!("no element {id}"));
        (r.x + r.w / 2.0, r.y + r.h / 2.0)
    }

    #[test]
    fn a_long_press_in_a_text_field_offers_paste_and_pastes_from_the_system_clipboard() {
        use taco_ui::TouchPhase::{End, Start};
        let (mut app, state) = field_shell();
        let (mut p, mut w) = (HeadlessPlatform::default(), HeadlessWindow::default());
        p.clipboard().set_text("taco-pair:1:from-another-app").unwrap();
        turn(&mut app, &mut p, &mut w, 0.0, None);
        let (x, y) = centre(&app, "field");
        // The finger goes down on the field (which takes the focus) and stays.
        turn(&mut app, &mut p, &mut w, 0.1, Some(touch(1, Start, x, y)));
        assert!(app.next_frame_at().is_some_and(|t| t <= 0.6 + 1e-9), "a frame is due when the press is long");
        turn(&mut app, &mut p, &mut w, 0.4, None);
        assert!(app.ui.rect_of(Id::new("edit-menu")).is_none(), "not long enough yet");
        turn(&mut app, &mut p, &mut w, 0.7, None);
        let tree = app.ui.accessibility();
        for label in ["Paste", "Select all", "Copy", "Cut"] {
            tree.expect(Role::MenuItem, label);
        }
        // Lifting the finger that opened the menu does not choose anything.
        turn(&mut app, &mut p, &mut w, 0.8, Some(touch(1, End, x, y)));
        assert!(app.ui.rect_of(Id::new("edit-menu")).is_some(), "the menu stays after the finger lifts");
        assert_eq!(app.ui.cx.read(&state, |s| s.text.clone()), "");
        // A tap on Paste puts the clipboard into the field that had the focus.
        let r = app.ui.rect_of(Id::new("edit-menu").with(0)).expect("the Paste item");
        let (px, py) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        turn(&mut app, &mut p, &mut w, 0.9, Some(touch(2, Start, px, py)));
        turn(&mut app, &mut p, &mut w, 0.95, Some(touch(2, End, px, py)));
        turn(&mut app, &mut p, &mut w, 1.0, None);
        assert_eq!(app.ui.cx.read(&state, |s| s.text.clone()), "taco-pair:1:from-another-app");
        assert!(app.ui.rect_of(Id::new("edit-menu")).is_none(), "the menu is gone");
        assert_eq!(app.ui.focused(), Some(Id::new("field")), "the field has the focus again");
    }

    #[test]
    fn select_all_and_copy_from_the_edit_menu_reach_the_system_clipboard() {
        use taco_ui::TouchPhase::{End, Start};
        let (mut app, state) = field_shell();
        let (mut p, mut w) = (HeadlessPlatform::default(), HeadlessWindow::default());
        turn(&mut app, &mut p, &mut w, 0.0, None);
        app.ui.cx.update(&state, |s, _| s.insert("abc def", 0.0));
        let (x, y) = centre(&app, "field");
        let choose = |app: &mut UiShell, p: &mut HeadlessPlatform, w: &mut HeadlessWindow, at: f64, label: &str| {
            let index = ["Paste", "Select all", "Copy", "Cut"].iter().position(|l| *l == label).unwrap();
            turn(app, p, w, at, Some(touch(1, Start, x, y)));
            turn(app, p, w, at + 0.6, None);
            turn(app, p, w, at + 0.65, Some(touch(1, End, x, y)));
            let r = app.ui.rect_of(Id::new("edit-menu").with(index)).expect("the item");
            let (px, py) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
            turn(app, p, w, at + 0.7, Some(touch(2, Start, px, py)));
            turn(app, p, w, at + 0.75, Some(touch(2, End, px, py)));
            turn(app, p, w, at + 0.8, None);
        };
        choose(&mut app, &mut p, &mut w, 1.0, "Select all");
        choose(&mut app, &mut p, &mut w, 3.0, "Copy");
        assert_eq!(p.clipboard().get_text().unwrap(), "abc def");
        choose(&mut app, &mut p, &mut w, 5.0, "Cut");
        assert_eq!(app.ui.cx.read(&state, |s| s.text.clone()), "");
    }

    #[test]
    fn a_finger_that_moves_or_a_press_that_is_not_on_text_opens_no_menu() {
        use taco_ui::TouchPhase::{End, Move, Start};
        let (mut app, _state) = field_shell();
        let (mut p, mut w) = (HeadlessPlatform::default(), HeadlessWindow::default());
        turn(&mut app, &mut p, &mut w, 0.0, None);
        let (x, y) = centre(&app, "field");
        // A drag is a scroll, not a long press.
        turn(&mut app, &mut p, &mut w, 0.1, Some(touch(1, Start, x, y)));
        turn(&mut app, &mut p, &mut w, 0.2, Some(touch(1, Move, x + 40.0, y)));
        turn(&mut app, &mut p, &mut w, 0.9, None);
        turn(&mut app, &mut p, &mut w, 1.0, Some(touch(1, End, x + 40.0, y)));
        assert!(app.ui.rect_of(Id::new("edit-menu")).is_none());
        // A quick tap is a tap.
        turn(&mut app, &mut p, &mut w, 2.0, Some(touch(1, Start, x, y)));
        turn(&mut app, &mut p, &mut w, 2.1, Some(touch(1, End, x, y)));
        turn(&mut app, &mut p, &mut w, 3.0, None);
        assert!(app.ui.rect_of(Id::new("edit-menu")).is_none());
        // A long press on a button (nothing that takes text has the focus) opens nothing.
        let (bx, by) = centre(&app, "go");
        turn(&mut app, &mut p, &mut w, 4.0, Some(touch(1, Start, bx, by)));
        turn(&mut app, &mut p, &mut w, 4.8, None);
        assert!(app.ui.rect_of(Id::new("edit-menu")).is_none());
        turn(&mut app, &mut p, &mut w, 4.9, Some(touch(1, End, bx, by)));
    }
}
