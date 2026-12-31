//! Headless UI tests for multi-folder workspaces, Explorer file/folder creation, rename, delete
//! (with fake trash and without trash), non-text image/binary views, touch/phone reachability,
//! and Android-style folder browsing.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use taco_app::fs::LocalWorkspace;
use taco_app::{App, HostPaths, WorkspaceSpec, ids, new_app};
use taco_node::Workspace;
use taco_platform::headless::{FolderDialogs, HeadlessPlatform};
use taco_platform::{FsEvent, FsEventKind, Platform};
use taco_ui::{A11yTree, Button, Id, Keystroke, Modifiers, Role, TextInput, Touch, TouchPhase, Ui};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-wsf-{tag}-{}-{n}-{k}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn write(&self, path: &str, contents: &[u8]) {
        let full = self.0.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, contents).unwrap();
    }

    fn write_str(&self, path: &str, contents: &str) {
        self.write(path, contents.as_bytes());
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn project(tag: &str) -> TempDir {
    let d = TempDir::new(tag);
    d.write_str("Cargo.toml", "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\n");
    d.write_str("README.md", "# Alpha\n\nPrimary project.\n");
    d.write_str("src/main.rs", "fn main() {\n    println!(\"needle_alpha\");\n}\n");
    d
}

fn second_project(tag: &str) -> TempDir {
    let d = TempDir::new(tag);
    d.write_str("notes.md", "# Beta\n\nMentions needle_beta.\n");
    d.write_str("lib/helper.rs", "pub fn help() -> &'static str {\n    \"needle_beta\"\n}\n");
    d
}

fn host_in(tag: &str) -> (HostPaths, TempDir) {
    let d = TempDir::new(tag);
    let machine = d.0.join("machine.toml");
    std::fs::write(&machine, "auto_save = false\n[lsp]\nrust = \"off\"\n").unwrap();
    (HostPaths { group: None, machine: Some(machine), identity: None }, d)
}

struct Harness {
    ui: Ui,
    app: App,
    now: f64,
    platform: Box<dyn Platform>,
}

impl Harness {
    fn build(
        specs: Vec<WorkspaceSpec>,
        host: HostPaths,
        platform: Box<dyn Platform>,
        size: (f32, f32),
        touch: bool,
    ) -> Harness {
        let (mut ui, app) = new_app(touch, specs, host);
        ui.set_viewport(size.0, size.1, 1.0);
        let mut h = Harness { ui, app, now: 0.0, platform };
        h.frames(4);
        h
    }

    fn desktop(dir: &TempDir, host: HostPaths, platform: Box<dyn Platform>) -> Harness {
        Harness::build(vec![WorkspaceSpec::local(&dir.0).unwrap()], host, platform, (1280.0, 800.0), false)
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.now += 0.05;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut *self.platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
        }
    }

    fn advance(&mut self, dt: f64) {
        self.now += dt;
        self.ui.set_time(self.now);
        self.app.service(&mut self.ui.cx, &mut *self.platform);
        let app = &mut self.app;
        self.ui.frame(self.now, &mut |cx| app.view(cx));
    }

    fn tree(&self) -> A11yTree {
        self.ui.accessibility()
    }

    fn status(&self) -> String {
        self.tree().expect(Role::Status, "Status").value().unwrap_or("").to_owned()
    }

    fn click(&mut self, id: Id) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.tree().dump()));
        self.ui.pointer_down(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Primary, Modifiers::NONE, false);
        self.ui.pointer_up(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Primary, Modifiers::NONE, false);
        self.frames(4);
    }

    fn right_click(&mut self, id: Id) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.tree().dump()));
        self.ui.pointer_down(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Secondary, Modifiers::NONE, false);
        self.ui.pointer_up(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Secondary, Modifiers::NONE, false);
        self.frames(4);
    }

    fn click_accessible(&mut self, role: Role, label: &str) {
        let t = self.tree();
        let node = t.expect(role, label);
        let b = node.bounds().unwrap_or_else(|| panic!("no bounds for {role:?} {label:?}\n{}", t.dump()));
        let (x, y) = (((b.x0 + b.x1) * 0.5) as f32, ((b.y0 + b.y1) * 0.5) as f32);
        self.ui.pointer_down(x, y, Button::Primary, Modifiers::NONE, false);
        self.ui.pointer_up(x, y, Button::Primary, Modifiers::NONE, false);
        self.frames(4);
    }

    fn key(&mut self, keys: &str) {
        self.ui.key_down(&Keystroke::parse(keys).unwrap(), None);
        self.frames(4);
    }

    fn type_text(&mut self, s: &str) {
        self.ui.text_input(&TextInput::Insert(s.into()));
        self.frames(4);
    }

    fn open_from_tree(&mut self, path: &str) {
        let parts: Vec<&str> = path.split('/').collect();
        let mut so_far = String::new();
        for (i, part) in parts.iter().enumerate() {
            if !so_far.is_empty() {
                so_far.push('/');
            }
            so_far.push_str(part);
            let open = self
                .tree()
                .by_role(Role::TreeItem)
                .iter()
                .any(|n| n.label() == Some(part) && n.is_expanded() == Some(true));
            if i + 1 < parts.len() && open {
                continue;
            }
            self.click(ids::tree().with(&so_far));
        }
    }
}

fn dialog_platform() -> (HeadlessPlatform, Rc<FolderDialogs>) {
    let p = HeadlessPlatform::default().with_folder_dialog();
    let d = p.folder_dialogs.clone();
    (p, d)
}

fn png_bytes(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_fn(w, h, |x, y| image::Rgba([(x * 20) as u8, (y * 30) as u8, 180, 255]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn jpeg_bytes(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbImage::from_pixel(w, h, image::Rgb([100, 140, 200]));
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Jpeg)
        .unwrap();
    out
}

fn gif_bytes(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba([200, 80, 40, 255]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Gif)
        .unwrap();
    out
}

fn webp_bytes(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::new();
    let img = image::RgbaImage::from_pixel(w, h, image::Rgba([40, 190, 120, 255]));
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::WebP)
        .unwrap();
    out
}

#[test]
fn add_and_remove_workspace_folder_persists_without_deleting_disk() {
    let a = project("multi-a");
    let b = second_project("multi-b");
    let a_name = a.0.file_name().unwrap().to_string_lossy().into_owned();
    let b_name = b.0.file_name().unwrap().to_string_lossy().into_owned();
    let (host, host_dir) = host_in("multi-host");
    let (platform, dialogs) = dialog_platform();
    let mut h = Harness::desktop(&a, host.clone(), Box::new(platform));

    // Single-folder workspace keeps the exact flat top-level Explorer tree.
    let single_rows: Vec<String> =
        h.tree().by_role(Role::TreeItem).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert_eq!(single_rows, ["src", "Cargo.toml", "README.md"]);

    // Open a file in the single-folder workspace before adding a second folder.
    h.open_from_tree("src/main.rs");
    h.tree().expect(Role::Tab, "main.rs");

    // Add folder B via the command (File menu / palette entry point).
    h.app.run_command(&mut h.ui.cx, "folder.add");
    h.frames(2);
    assert!(dialogs.is_open());
    assert!(dialogs.answer(Some(b.0.clone())));
    h.frames(4);

    // Explorer now lists both root folders, expanded, and the open tab stayed open under its prefixed id.
    let t = h.tree();
    t.expect(Role::TreeItem, &a_name);
    t.expect(Role::TreeItem, &b_name);
    t.expect(Role::TreeItem, "notes.md");
    t.expect(Role::Tab, "main.rs");
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some(format!("{a_name}/src/main.rs").as_str()));

    // Search in files searches across all roots.
    h.key("ctrl-shift-f");
    h.type_text("needle_");
    h.key("enter");
    let hits: Vec<String> =
        h.tree().by_role(Role::ListBoxOption).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert!(hits.iter().any(|l| l.contains(&format!("{a_name}/src/main.rs"))), "{hits:?}");
    assert!(hits.iter().any(|l| l.contains(&format!("{b_name}/notes.md"))), "{hits:?}");
    h.key("escape");
    h.key("escape");

    // Workspace folders were persisted in state.toml next to machine.toml.
    let machine = host_dir.0.join("machine.toml");
    let saved = taco_app::recent::Recents::load(&machine);
    assert_eq!(saved.workspace().len(), 2);
    assert_eq!(saved.workspace()[0], std::path::absolute(&a.0).unwrap());
    assert_eq!(saved.workspace()[1], std::path::absolute(&b.0).unwrap());

    // Restarting from state.toml restores both root folders in one workspace.
    let restored_spec = WorkspaceSpec::from_state(&machine).expect("restored multi-folder spec");
    let restarted = Harness::build(
        vec![restored_spec],
        host.clone(),
        Box::new(HeadlessPlatform::default()),
        (1280.0, 800.0),
        false,
    );
    restarted.tree().expect(Role::TreeItem, &a_name);
    restarted.tree().expect(Role::TreeItem, &b_name);
    restarted.tree().expect(Role::TreeItem, "notes.md");

    // Remove folder B from the Explorer root-folder context menu.
    h.right_click(ids::tree().with(&b_name));
    h.tree().expect(Role::MenuItem, "Remove folder from workspace");
    h.click_accessible(Role::MenuItem, "Remove folder from workspace");

    // Returns to exact single-folder layout and remaps open buffer back to unprefixed id.
    let after_rows: Vec<String> =
        h.tree().by_role(Role::TreeItem).iter().filter_map(|n| n.label().map(str::to_owned)).collect();
    assert_eq!(after_rows, ["src", "main.rs", "Cargo.toml", "README.md"]);
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("src/main.rs"));

    // Removing a folder from the workspace NEVER deletes anything on disk.
    assert!(b.0.join("notes.md").is_file());
    assert!(b.0.join("lib/helper.rs").is_file());

    // Persistence updated to the remaining folder only.
    let after_saved = taco_app::recent::Recents::load(&machine);
    assert_eq!(after_saved.workspace(), [std::path::absolute(&a.0).unwrap()]);
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

struct SharedPlatform(Rc<RefCell<HeadlessPlatform>>);

impl Platform for SharedPlatform {
    fn name(&self) -> &'static str {
        self.0.borrow().name()
    }
    fn clipboard(&mut self) -> &mut dyn taco_platform::Clipboard {
        unreachable!("not used in watcher test")
    }
    fn file_watcher(&mut self) -> Result<Box<dyn taco_platform::FileWatcher>, taco_platform::PlatformError> {
        self.0.borrow_mut().file_watcher()
    }
    fn spawn_pty(
        &mut self,
        spec: &taco_platform::PtySpec,
    ) -> Result<Box<dyn taco_platform::Pty>, taco_platform::PlatformError> {
        self.0.borrow_mut().spawn_pty(spec)
    }
}

#[test]
fn file_watcher_watches_all_roots_in_multi_folder_workspace() {
    let a = project("watch-a");
    let b = second_project("watch-b");
    let (host, _) = host_in("watch-host");
    let shared = Rc::new(RefCell::new(HeadlessPlatform::default()));
    let spec = WorkspaceSpec::local_folders(vec![a.0.clone(), b.0.clone()]).unwrap();
    let mut h = Harness::build(vec![spec], host, Box::new(SharedPlatform(shared.clone())), (1280.0, 800.0), false);

    // Create a new file in the second root on disk and emit a watcher event for it.
    let created = b.0.join("fresh.txt");
    std::fs::write(&created, "hello from b").unwrap();
    shared.borrow().emit(FsEvent { kind: FsEventKind::Created, path: created });
    h.frames(4);
    h.tree().expect(Role::TreeItem, "fresh.txt");
}

#[test]
fn new_file_with_extension_opens_with_detected_language_and_templates() {
    let a = project("new-file");
    let (host, _) = host_in("new-file-host");
    let mut h = Harness::desktop(&a, host, Box::new(HeadlessPlatform::default()));

    for (name, expected_lang) in
        [("notes.md", "Markdown"), ("data.json", "JSON"), ("style.css", "CSS"), ("helper.rs", "Rust")]
    {
        h.app.run_command(&mut h.ui.cx, "file.new");
        h.frames(3);
        h.tree().expect(Role::Dialog, "New file");
        h.type_text(name);
        h.key("enter");
        assert!(a.0.join(name).is_file(), "{name} should be created on disk");
        h.tree().expect(Role::TreeItem, name);
        h.tree().expect(Role::Tab, name);
        assert!(h.status().contains(expected_lang), "{name}: status was {}", h.status());
    }

    // Quick template: selecting JSON fills a starter template and suggested name.
    h.app.run_command(&mut h.ui.cx, "file.new");
    h.frames(3);
    h.click_accessible(Role::Button, "JSON");
    h.key("ctrl-a");
    h.type_text("settings.json");
    h.key("enter");
    assert_eq!(std::fs::read_to_string(a.0.join("settings.json")).unwrap(), "{\n  \n}\n");
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

/// A remote workspace that stands on a local folder; `broken` is a path whose reading fails.
struct Remote {
    disk: LocalWorkspace,
    broken: &'static str,
}

impl Workspace for Remote {
    fn list(&self, dir: &Path) -> std::io::Result<Vec<PathBuf>> {
        self.disk.list(dir)
    }

    fn read(&self, path: &Path) -> std::io::Result<Vec<u8>> {
        if path == Path::new(self.broken) {
            return Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the device does not answer"));
        }
        self.disk.read(path)
    }

    fn write(&self, path: &Path, contents: &[u8]) -> std::io::Result<()> {
        self.disk.write(path, contents)
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.disk.is_dir(path)
    }
}

#[test]
fn a_new_file_never_replaces_a_file_of_a_remote_workspace() {
    let a = project("new-file-remote");
    let (host, _host_dir) = host_in("new-file-remote-host");
    let remote = Remote { disk: LocalWorkspace::open(&a.0).unwrap(), broken: "Cargo.toml" };
    let spec = WorkspaceSpec::remote("laptop".into(), Rc::new(remote));
    let platform = Box::new(HeadlessPlatform::default());
    let mut h = Harness::build(vec![spec], host, platform, (1280.0, 800.0), false);
    let mut create = |name: &str| {
        h.app.run_command(&mut h.ui.cx, "file.new");
        h.frames(3);
        h.type_text(name);
        h.key("enter");
        let refused = h.app.file_dialog_open();
        h.key("escape");
        (refused, std::fs::read_to_string(a.0.join(name)).unwrap())
    };

    let (refused, text) = create("README.md");
    assert_eq!(text, "# Alpha\n\nPrimary project.\n", "the file that was there lost its text");
    assert!(refused);
    // Not knowing whether the file is there is no reason to write over it.
    let (refused, text) = create("Cargo.toml");
    assert!(text.contains("alpha"), "the file that could not be read lost its text");
    assert!(refused);
    let (refused, text) = create("notes/today.md");
    assert_eq!((refused, text.as_str()), (false, ""));
}

#[test]
fn new_folder_creates_directory_and_shows_it_in_explorer() {
    let a = project("new-folder");
    let (host, _) = host_in("new-folder-host");
    let mut h = Harness::desktop(&a, host, Box::new(HeadlessPlatform::default()));

    h.app.run_command(&mut h.ui.cx, "folder.new");
    h.frames(3);
    h.tree().expect(Role::Dialog, "New folder");
    h.type_text("docs/guides");
    h.key("enter");
    assert!(a.0.join("docs/guides").is_dir());
    h.tree().expect(Role::TreeItem, "docs");
    h.tree().expect(Role::TreeItem, "guides");
}

#[test]
fn rename_keeps_open_tab_under_new_path_and_updates_language() {
    let a = project("rename");
    let (host, _) = host_in("rename-host");
    let mut h = Harness::desktop(&a, host, Box::new(HeadlessPlatform::default()));

    h.open_from_tree("README.md");
    assert!(h.status().contains("Markdown"), "{}", h.status());

    // Rename README.md to guide.rs via right-click context menu.
    h.right_click(ids::tree().with("README.md"));
    h.click_accessible(Role::MenuItem, "Rename...");
    h.tree().expect(Role::Dialog, "Rename file");
    h.type_text("guide.rs");
    h.key("enter");

    assert!(!a.0.join("README.md").exists());
    assert!(a.0.join("guide.rs").is_file());
    h.tree().expect(Role::TreeItem, "guide.rs");
    h.tree().expect(Role::Tab, "guide.rs");
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("guide.rs"));
    assert!(h.status().contains("Rust"), "language should update after extension rename: {}", h.status());

    // Renaming a folder keeps open tabs inside it updated to the new folder prefix.
    h.open_from_tree("src/main.rs");
    h.right_click(ids::tree().with("src"));
    h.click_accessible(Role::MenuItem, "Rename...");
    h.tree().expect(Role::Dialog, "Rename folder");
    h.type_text("code");
    h.key("enter");
    assert!(a.0.join("code/main.rs").is_file());
    assert_eq!(h.app.active_buffer_id(&h.ui.cx).as_deref(), Some("code/main.rs"));
    h.tree().expect(Role::Tab, "main.rs");
}

#[test]
fn delete_with_fake_trash_confirms_and_marks_open_tab_deleted() {
    let a = project("delete-trash");
    let (host, _) = host_in("delete-trash-host");
    let platform = HeadlessPlatform::default().with_trash();
    let trashed: Rc<RefCell<Vec<PathBuf>>> = platform.trashed.clone();
    let mut h = Harness::desktop(&a, host, Box::new(platform));

    h.open_from_tree("README.md");
    h.right_click(ids::tree().with("README.md"));
    h.click_accessible(Role::MenuItem, "Delete...");
    h.tree().expect(Role::Dialog, "Delete file");
    h.tree().expect(Role::Button, "Move to trash");

    // Cancel keeps the file intact.
    h.click_accessible(Role::Button, "Cancel");
    assert!(a.0.join("README.md").is_file());
    assert!(trashed.borrow().is_empty());

    // Confirm moves to fake trash and marks the open tab as deleted.
    h.right_click(ids::tree().with("README.md"));
    h.click_accessible(Role::MenuItem, "Delete...");
    h.click_accessible(Role::Button, "Move to trash");
    assert!(!a.0.join("README.md").exists());
    assert_eq!(trashed.borrow().as_slice(), [a.0.join("README.md")]);
    h.tree().expect(Role::Tab, "README.md (deleted)");
    h.tree().expect(Role::Button, "Save to recreate");

    // Saving recreates the file and clears the deleted label.
    h.click_accessible(Role::Button, "Save to recreate");
    assert!(a.0.join("README.md").is_file());
    h.tree().expect(Role::Tab, "README.md");
}

#[test]
fn delete_without_trash_shows_permanent_warning_and_deletes() {
    let a = project("delete-perm");
    let (host, _) = host_in("delete-perm-host");
    let mut h = Harness::desktop(&a, host, Box::new(HeadlessPlatform::default()));

    h.open_from_tree("README.md");
    h.right_click(ids::tree().with("README.md"));
    h.click_accessible(Role::MenuItem, "Delete...");
    let t = h.tree();
    t.expect(Role::Dialog, "Delete file");
    t.expect(Role::Button, "Delete permanently");
    assert!(t.find(Role::Button, "Move to trash").is_none());

    h.click_accessible(Role::Button, "Delete permanently");
    assert!(!a.0.join("README.md").exists());
    h.tree().expect(Role::Tab, "README.md (deleted)");
}

#[test]
fn images_show_image_view_svg_is_text_and_binary_is_detected_by_content() {
    let a = project("media");
    a.write("logo.png", &png_bytes(32, 24));
    a.write("photo.jpg", &jpeg_bytes(40, 30));
    a.write("anim.gif", &gif_bytes(16, 16));
    a.write("hero.webp", &webp_bytes(20, 12));
    a.write_str("icon.svg", "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>\n");
    // A .txt extension whose content contains a NUL byte MUST be detected as binary by content.
    a.write("sneaky.txt", b"hello\0world!");

    let (host, _) = host_in("media-host");
    let platform = HeadlessPlatform::default();
    let opened_files = platform.opened_files.clone();
    let mut h = Harness::desktop(&a, host, Box::new(platform));

    for (file, expected_label) in [
        ("logo.png", "logo.png, PNG image, 32 by 24 pixels"),
        ("photo.jpg", "photo.jpg, JPEG image, 40 by 30 pixels"),
        ("anim.gif", "anim.gif, GIF image, 16 by 16 pixels"),
        ("hero.webp", "hero.webp, WebP image, 20 by 12 pixels"),
    ] {
        h.open_from_tree(file);
        let t = h.tree();
        t.expect(Role::Tab, file);
        t.expect(Role::Image, expected_label);
        assert!(t.find(Role::MultilineTextInput, file).is_none(), "{file} should not open as text");
    }

    // SVG stays as text in the code editor.
    h.open_from_tree("icon.svg");
    h.tree().expect(Role::MultilineTextInput, "icon.svg");

    // Binary file with .txt extension shows placeholder and Open with system app button.
    h.open_from_tree("sneaky.txt");
    let t = h.tree();
    t.expect(Role::Tab, "sneaky.txt");
    t.expect(Role::Label, "Binary file, 12 bytes");
    t.expect(Role::Button, "Open with system app");
    assert!(t.find(Role::MultilineTextInput, "sneaky.txt").is_none());

    h.click_accessible(Role::Button, "Open with system app");
    assert_eq!(opened_files.borrow().as_slice(), [a.0.join("sneaky.txt")]);
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn touch_and_phone_expose_explorer_actions_long_press_and_fitting_dialogs() {
    let a = project("phone-wsf");
    let (host, _) = host_in("phone-wsf-host");
    let (platform, _) = dialog_platform();
    let mut h =
        Harness::build(vec![WorkspaceSpec::local(&a.0).unwrap()], host, Box::new(platform), (412.0, 915.0), true);

    // Explorer header "..." button opens all file and workspace actions without a right click.
    h.click(ids::explorer_actions());
    let t = h.tree();
    for item in [
        "New file...",
        "New folder...",
        "Rename...",
        "Delete...",
        "Add folder to workspace...",
        "Remove folder from workspace",
    ] {
        t.expect(Role::MenuItem, item);
    }

    // Opening New file dialog on phone fits within the 412 px viewport.
    h.click_accessible(Role::MenuItem, "New file...");
    let dlg = h.ui.rect_of(ids::file_dialog()).expect("New file dialog");
    assert!(dlg.x >= 0.0 && dlg.right() <= 412.0, "dialog must fit phone width: {dlg:?}");
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
    h.click_accessible(Role::Button, "Cancel");

    // Long-pressing an Explorer row opens its context menu without a right click.
    let row = h.ui.rect_of(ids::tree().with("README.md")).expect("README.md row");
    let (x, y) = (row.x + row.w / 2.0, row.y + row.h / 2.0);
    h.ui.touch(Touch { id: 1, phase: TouchPhase::Start, x, y });
    h.advance(0.6);
    h.ui.touch(Touch { id: 1, phase: TouchPhase::End, x, y });
    h.frames(3);
    let t = h.tree();
    t.expect(Role::Menu, "Explorer item");
    t.expect(Role::MenuItem, "Rename...");
    t.expect(Role::MenuItem, "Delete...");
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn android_folder_browser_adds_folder_using_folder_roots() {
    let parent = TempDir::new("android-roots");
    let a = parent.0.join("alpha");
    let b = parent.0.join("beta");
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    std::fs::write(a.join("a.txt"), "alpha").unwrap();
    std::fs::write(b.join("b.txt"), "beta").unwrap();

    let (host, _) = host_in("android-host");
    let mut platform = HeadlessPlatform::default();
    // Android configuration: no native folder dialog, browseable roots exposed by Platform::folder_roots.
    platform.folder_dialog = false;
    platform.folder_roots = vec![parent.0.clone()];

    let mut h =
        Harness::build(vec![WorkspaceSpec::local(&a).unwrap()], host, Box::new(platform), (800.0, 1280.0), true);

    h.app.run_command(&mut h.ui.cx, "folder.add");
    h.frames(4);
    // Built-in folder browser opens in Add mode at parent.
    h.tree().expect(Role::Dialog, "Add folder to workspace");
    h.type_text("beta");
    h.key("enter");
    h.frames(3);
    // Inside beta/: first option adds this folder to the workspace.
    h.key("enter");
    h.frames(4);
    h.tree().expect(Role::TreeItem, "alpha");
    h.tree().expect(Role::TreeItem, "beta");
    h.tree().expect(Role::TreeItem, "b.txt");
}

#[test]
fn watcher_ignores_temporary_files_handles_save_renames_and_shows_leftover_temps_on_rescan() {
    let a = project("watch-atomic");
    let (host, _host_dir) = host_in("watch-atomic-host");
    let shared = Rc::new(RefCell::new(HeadlessPlatform::default()));
    let spec = WorkspaceSpec::local(&a.0).unwrap();
    let mut h = Harness::build(vec![spec], host, Box::new(SharedPlatform(shared.clone())), (1280.0, 800.0), false);

    // Open src/main.rs in a tab.
    h.click(ids::tree().with("src"));
    h.click(ids::tree().with("src/main.rs"));
    h.tree().expect(Role::Tab, "main.rs");

    // Put an unannounced file on disk: if a watcher event triggers a rescan, this file will show up.
    let quiet = a.0.join("unannounced.txt");
    std::fs::write(&quiet, "silent").unwrap();

    // Events for temporary save files must be ignored without rescanning the tree.
    let temp = a.0.join("src/.taco-save-42-0-999.tmp");
    assert!(taco_fs::is_temporary(".taco-save-42-0-999.tmp"));
    for kind in [FsEventKind::Created, FsEventKind::Modified, FsEventKind::Removed] {
        shared.borrow().emit(FsEvent { kind, path: temp.clone() });
    }
    h.frames(4);
    assert!(
        h.ui.rect_of(ids::tree().with("unannounced.txt")).is_none(),
        "temporary file events must not rescan the tree"
    );

    // Edit and save src/main.rs, then deliver the rename events a watcher emits (From on temp,
    // Renamed on the target, and even a transient Removed on the target before Renamed).
    h.click_accessible(Role::MultilineTextInput, "src/main.rs");
    h.key("ctrl-a");
    h.type_text("fn main() {}\n");
    h.app.run_command(&mut h.ui.cx, "file.save");
    h.frames(2);
    let main_path = a.0.join("src/main.rs");
    shared.borrow().emit(FsEvent { kind: FsEventKind::Created, path: temp.clone() });
    shared.borrow().emit(FsEvent { kind: FsEventKind::Removed, path: temp.clone() });
    shared.borrow().emit(FsEvent { kind: FsEventKind::Removed, path: main_path.clone() });
    shared.borrow().emit(FsEvent { kind: FsEventKind::Renamed, path: main_path.clone() });
    h.frames(4);
    assert!(
        h.ui.rect_of(ids::tree().with("unannounced.txt")).is_none(),
        "renaming a temp file onto an existing tracked file must not rescan the tree"
    );
    assert!(!h.status().contains("was deleted"), "status after own save: {}", h.status());
    h.tree().expect(Role::Tab, "main.rs");

    // An external atomic save onto the open clean file reaches check_buffer and reloads it.
    taco_fs::save(&main_path, b"fn main() {\n    // external\n}\n").unwrap();
    shared.borrow().emit(FsEvent { kind: FsEventKind::Removed, path: temp });
    shared.borrow().emit(FsEvent { kind: FsEventKind::Renamed, path: main_path });
    h.frames(4);
    assert!(h.status().contains("src/main.rs changed on disk and was reloaded"), "status: {}", h.status());

    // A left-over temporary file from an interrupted save is still shown on the next full scan.
    let leftover = a.0.join(".taco-save-77-1-12345.tmp");
    std::fs::write(&leftover, "recovered user text").unwrap();
    shared.borrow().emit(FsEvent { kind: FsEventKind::Created, path: quiet });
    h.frames(4);
    h.tree().expect(Role::TreeItem, ".taco-save-77-1-12345.tmp");
}
