//! Updates inside the editor, driven like `ui.rs` does it: a fake feed, a fake desktop launcher and the headless
//! platform standing in for Android's package installer. What is checked is what the person sees and what the editor
//! asked of the platform; the feed, the signature and the download have their tests in `taco-update`.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};

use taco_app::{App, HostPaths, Msg, UpdateLauncher, WorkspaceSpec, new_app};
use taco_platform::headless::{HeadlessPlatform, PackageInstalls};
use taco_platform::{InstallOutcome, Platform};
use taco_ui::{A11yTree, Button, Id, Keystroke, Modifiers, Role, TextInput, Toggled, Ui, WindowRequest};
use taco_update::{Channel, CheckResult, Current, Download, DownloadEvent, Update, UpdateSource, Version};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> TempDir {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let k = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-upd-{tag}-{}-{n}-{k}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }

    fn read(&self, path: &str) -> String {
        std::fs::read_to_string(self.0.join(path)).unwrap()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn project(tag: &str) -> TempDir {
    let d = TempDir::new(tag);
    std::fs::write(d.0.join("README.md"), "# Demo\n").unwrap();
    d
}

/// The machine settings of one window: no language server, saving by itself as asked, and what `extra` adds.
fn host(auto_save: bool, extra: &str) -> HostPaths {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("taco-upd-host-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let machine = dir.join("machine.toml");
    std::fs::write(&machine, format!("auto_save = {auto_save}\n[lsp]\nrust = \"off\"\n{extra}")).unwrap();
    HostPaths { group: None, machine: Some(machine), identity: None }
}

fn update(version: &str) -> Update {
    Update {
        version: Version::parse(version).unwrap(),
        channel: Channel::Preview,
        notes: "https://example.test/notes".into(),
        url: format!("https://github.com/object-pl/taco-editor/releases/download/preview/taco-android-{version}.apk"),
        sha256: "0".repeat(64),
        size: 1000,
    }
}

/// A feed that answers as told, counts the questions and hands out a file for a download.
struct FakeSource {
    current: Option<Current>,
    answer: Mutex<CheckResult>,
    checks: AtomicUsize,
    downloads: AtomicUsize,
    file: PathBuf,
}

impl FakeSource {
    fn new(running: &str, offered: Option<&str>, dir: &Path) -> Arc<FakeSource> {
        let file = dir.join("taco-android-fake.apk");
        std::fs::write(&file, b"apk").unwrap();
        Arc::new(FakeSource {
            current: Some(Current::new(Version::parse(running).unwrap())),
            answer: Mutex::new(Ok(offered.map(update))),
            checks: AtomicUsize::new(0),
            downloads: AtomicUsize::new(0),
            file,
        })
    }

    fn checks(&self) -> usize {
        self.checks.load(Ordering::Relaxed)
    }

    fn downloads(&self) -> usize {
        self.downloads.load(Ordering::Relaxed)
    }
}

impl UpdateSource for FakeSource {
    fn current(&self) -> Option<Current> {
        self.current.clone()
    }

    fn check(&self) -> Receiver<CheckResult> {
        self.checks.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        tx.send(self.answer.lock().unwrap().clone()).unwrap();
        rx
    }

    fn download(&self, update: &Update) -> Download {
        self.downloads.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = channel();
        tx.send(DownloadEvent::Progress { done: update.size / 2, total: update.size }).unwrap();
        tx.send(DownloadEvent::Done(self.file.clone())).unwrap();
        Download::new(rx, Arc::new(AtomicBool::new(false)))
    }
}

/// What a desktop's installer would be asked.
#[derive(Default)]
struct LauncherState {
    installer: Option<PathBuf>,
    started: Mutex<Vec<(PathBuf, Channel, PathBuf)>>,
    fail: bool,
}

struct FakeLauncher(Arc<LauncherState>);

impl UpdateLauncher for FakeLauncher {
    fn installer(&self) -> Option<PathBuf> {
        self.0.installer.clone()
    }

    fn start(&self, installer: &Path, channel: Channel, log: &Path) -> std::io::Result<()> {
        if self.0.fail {
            return Err(std::io::Error::other("no such program"));
        }
        self.0.started.lock().unwrap().push((installer.to_owned(), channel, log.to_owned()));
        Ok(())
    }

    fn hint(&self, channel: Channel) -> String {
        format!("Install Taco with the installer, channel {}.", channel.name())
    }
}

fn launcher(installed: bool) -> Arc<LauncherState> {
    Arc::new(LauncherState { installer: installed.then(|| PathBuf::from("taco-installer")), ..Default::default() })
}

struct H {
    ui: Ui,
    app: App,
    now: f64,
    platform: HeadlessPlatform,
    installs: Rc<PackageInstalls>,
}

impl H {
    fn build(dir: &TempDir, host: HostPaths, platform: HeadlessPlatform, source: Option<Arc<FakeSource>>) -> H {
        H::build_with_touch(dir, host, platform, source, false)
    }

    fn build_with_touch(
        dir: &TempDir,
        host: HostPaths,
        platform: HeadlessPlatform,
        source: Option<Arc<FakeSource>>,
        touch: bool,
    ) -> H {
        let installs = platform.installs.clone();
        let (mut ui, mut app) = new_app(touch, vec![WorkspaceSpec::local(&dir.0).unwrap()], host);
        ui.set_viewport(1280.0, 800.0, 1.0);
        if let Some(source) = source {
            app.set_update_source(source);
        }
        let mut h = H { ui, app, now: 0.0, platform, installs };
        h.frames(4);
        h
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.now += 0.05;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut self.platform as &mut dyn Platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
        }
    }

    /// Lets `seconds` pass, in steps of half a second, with the frames the app asked for.
    fn wait(&mut self, seconds: f64) {
        let end = self.now + seconds;
        // Long waits (hours) in coarse steps, short ones as the frames come.
        let step = if seconds > 120.0 { 30.0 } else { 0.5 };
        while self.now < end {
            self.now += step;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut self.platform as &mut dyn Platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
        }
    }

    fn tree(&self) -> A11yTree {
        self.ui.accessibility()
    }

    fn click(&mut self, id: Id) {
        let r = self.ui.rect_of(id).unwrap_or_else(|| panic!("no element {id:?}\n{}", self.tree().dump()));
        self.ui.pointer_down(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Primary, Modifiers::NONE, false);
        self.ui.pointer_up(r.x + r.w / 2.0, r.y + r.h / 2.0, Button::Primary, Modifiers::NONE, false);
        self.frames(4);
    }

    fn key(&mut self, keys: &str) {
        self.ui.key_down(&Keystroke::parse(keys).unwrap(), None);
        self.frames(4);
    }

    fn status(&self) -> String {
        self.tree().expect(Role::Status, "Status").value().unwrap().to_owned()
    }

    fn notice(&self) -> Option<String> {
        self.tree().find(Role::Group, "Update").map(|_| {
            self.tree()
                .by_role(Role::Status)
                .iter()
                .filter_map(|n| n.label().map(str::to_owned))
                .collect::<Vec<_>>()
                .join(" | ")
        })
    }

    fn has_button(&self, label: &str) -> bool {
        self.tree().find(Role::Button, label).is_some()
    }

    /// Makes `README.md` have unsaved changes.
    fn dirty(&mut self) {
        self.app.handle(&mut self.ui.cx, Msg::Open("README.md".into()));
        self.frames(4);
        self.ui.text_input(&TextInput::Insert("edit ".into()));
        self.frames(4);
        assert_eq!(self.app.dirty_count(&self.ui.cx), 1);
    }

    fn closed(&mut self) -> bool {
        self.ui.cx.take_window_requests().contains(&WindowRequest::Close)
    }

    fn command(&mut self, id: &'static str) {
        self.app.handle(&mut self.ui.cx, Msg::Command(id));
        self.frames(4);
    }
}

const RUNNING: &str = "0.1.1-preview.20261203.19";
const OFFERED: &str = "0.1.1-preview.20261204.2";

fn desktop(dir: &TempDir, host: HostPaths, installed: bool) -> (H, Arc<FakeSource>, Arc<LauncherState>) {
    let source = FakeSource::new(RUNNING, Some(OFFERED), &dir.0);
    let state = launcher(installed);
    let mut h = H::build(dir, host, HeadlessPlatform::default(), Some(source.clone()));
    h.app.set_update_launcher(Box::new(FakeLauncher(state.clone())));
    (h, source, state)
}

fn android(dir: &TempDir, host: HostPaths) -> (H, Arc<FakeSource>) {
    let source = FakeSource::new(RUNNING, Some(OFFERED), &dir.0);
    let h = H::build(dir, host, HeadlessPlatform::default().with_package_installer(), Some(source.clone()));
    (h, source)
}

// ---- the check and the notice ----

#[test]
fn a_newer_version_shows_a_notice_with_update_now_and_later() {
    let dir = project("notice");
    let (h, source, state) = desktop(&dir, host(false, ""), true);
    assert_eq!(source.checks(), 1, "one look at the feed at the start");
    let notice = h.notice().expect("a notice");
    assert!(notice.contains(&format!("Taco {OFFERED} is available")), "{notice}");
    assert!(h.has_button("Update now") && h.has_button("Later"));
    assert!(h.status().contains(&format!("Taco {OFFERED} is available")), "{}", h.status());
    // Seeing it starts nothing: the standing consent is off by default.
    assert!(state.started.lock().unwrap().is_empty());
    assert_eq!(source.downloads(), 0);
    let t = h.tree();
    t.validate().unwrap_or_else(|e| panic!("{e}\n{}", t.dump()));
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}

#[test]
fn the_buttons_of_the_update_notice_lie_inside_its_frame_with_a_mouse_and_with_a_finger() {
    // Controls are 24 px with a mouse and 40 px with a finger. The notice grows to fit them inside its 1 px frame
    // instead of shrinking the touch target or letting the button frames cross the notice border.
    for touch in [false, true] {
        let dir = project(&format!("notice-frame-{touch}"));
        let source = FakeSource::new(RUNNING, Some(OFFERED), &dir.0);
        let h = H::build_with_touch(&dir, host(false, ""), HeadlessPlatform::default(), Some(source), touch);
        let notice = h.ui.rect_of(Id::new("update-notice")).expect("the update notice");
        let expected_h = h.ui.cx.theme.control_height();
        for id in ["update-now", "update-later"] {
            let r = h.ui.rect_of(Id::new(id)).expect("a notice button");
            assert_eq!(r.h, expected_h, "{id} (touch {touch}): {r:?}");
            assert!(
                r.y >= notice.y + 1.0 && r.y + r.h <= notice.y + notice.h - 1.0,
                "{id} (touch {touch}): {r:?} in {notice:?}"
            );
            assert!(
                r.x >= notice.x + 1.0 && r.x + r.w <= notice.x + notice.w - 1.0,
                "{id} (touch {touch}): {r:?} in {notice:?}"
            );
        }
    }
}

#[test]
fn later_puts_the_notice_away_and_nothing_starts() {
    let dir = project("later");
    let (mut h, source, state) = desktop(&dir, host(false, ""), true);
    h.click(Id::new("update-later"));
    assert!(h.notice().is_none(), "{}", h.tree().dump());
    h.wait(60.0);
    assert!(state.started.lock().unwrap().is_empty());
    assert_eq!(source.downloads(), 0);
    // A manual check brings the notice back.
    h.command("updates.check");
    assert!(h.notice().is_some());
}

#[test]
fn no_newer_version_means_no_notice() {
    let dir = project("none");
    let source = FakeSource::new(RUNNING, None, &dir.0);
    let h = H::build(&dir, host(false, ""), HeadlessPlatform::default(), Some(source.clone()));
    assert_eq!(source.checks(), 1);
    assert!(h.notice().is_none());
}

#[test]
fn the_feed_is_looked_at_again_after_a_few_hours() {
    let dir = project("every");
    let (mut h, source, _) = desktop(&dir, host(false, ""), true);
    assert_eq!(source.checks(), 1);
    h.wait(3600.0);
    assert_eq!(source.checks(), 1, "not within the hour");
    h.wait(6.0 * 3600.0);
    assert_eq!(source.checks(), 2, "after six hours");
}

#[test]
fn with_the_automatic_check_off_only_the_command_looks() {
    let dir = project("off");
    let source = FakeSource::new(RUNNING, Some(OFFERED), &dir.0);
    let mut h =
        H::build(&dir, host(false, "[updates]\ncheck = false\n"), HeadlessPlatform::default(), Some(source.clone()));
    h.wait(7.0 * 3600.0);
    assert_eq!(source.checks(), 0);
    assert!(h.notice().is_none());
    h.command("updates.check");
    assert_eq!(source.checks(), 1);
    assert!(h.notice().is_some());
}

#[test]
fn a_metered_network_gets_no_automatic_check_until_it_is_not_metered() {
    let dir = project("metered");
    let source = FakeSource::new(RUNNING, Some(OFFERED), &dir.0);
    let platform = HeadlessPlatform::default();
    platform.installs.metered.set(true);
    let mut h = H::build(&dir, host(false, ""), platform, Some(source.clone()));
    h.wait(600.0);
    assert_eq!(source.checks(), 0, "nothing on a metered network");
    // The person asking is a different matter.
    h.command("updates.check");
    assert_eq!(source.checks(), 1);
    h.installs.metered.set(false);
    h.wait(7.0 * 3600.0);
    assert!(source.checks() >= 2, "{}", source.checks());
}

#[test]
fn a_failed_automatic_check_is_quiet_and_a_failed_manual_check_says_why() {
    let dir = project("failed");
    let source = FakeSource::new(RUNNING, None, &dir.0);
    *source.answer.lock().unwrap() = Err("HTTP 404".into());
    let mut h = H::build(&dir, host(false, ""), HeadlessPlatform::default(), Some(source.clone()));
    assert_eq!(source.checks(), 1);
    // The whole answer and not only the number: the status line also names the folder, whose name has digits of the clock.
    assert!(!h.status().contains("HTTP 404"), "{}", h.status());
    h.command("updates.check");
    assert!(h.status().contains("Could not check for updates: HTTP 404"), "{}", h.status());
}

#[test]
fn check_for_updates_says_when_the_version_is_current() {
    let dir = project("current");
    let source = FakeSource::new(RUNNING, None, &dir.0);
    let mut h = H::build(&dir, host(false, ""), HeadlessPlatform::default(), Some(source));
    h.command("updates.check");
    assert!(h.status().contains(&format!("Taco {RUNNING} is up to date")), "{}", h.status());
}

#[test]
fn a_build_without_a_version_explains_that_it_takes_no_updates() {
    let dir = project("dev");
    let source = Arc::new(FakeSource {
        current: None,
        answer: Mutex::new(Ok(None)),
        checks: AtomicUsize::new(0),
        downloads: AtomicUsize::new(0),
        file: dir.0.join("x"),
    });
    let mut h = H::build(&dir, host(false, ""), HeadlessPlatform::default(), Some(source.clone()));
    h.command("updates.check");
    let t = h.tree();
    t.expect(Role::Dialog, "Check for updates");
    assert!(h.has_button("Close"));
    assert_eq!(source.checks.load(Ordering::Relaxed), 0);
}

#[test]
fn a_build_without_a_source_says_so() {
    let dir = project("nosource");
    let mut h = H::build(&dir, host(false, ""), HeadlessPlatform::default(), None);
    h.command("updates.check");
    assert!(h.status().contains("Updates are not available in this build"), "{}", h.status());
}

#[test]
fn the_settings_menu_has_the_command_and_the_two_choices_and_the_choices_are_kept() {
    let dir = project("menu");
    let host = host(false, "");
    let machine = host.machine.clone().unwrap();
    let (mut h, _, _) = desktop(&dir, host, true);
    h.click(taco_app::ids::menu_button("Settings"));
    let t = h.tree();
    t.expect(Role::MenuItem, "Check for updates");
    assert_eq!(t.expect(Role::MenuItemCheckBox, "Check for updates automatically").toggled(), Some(Toggled::True));
    assert_eq!(t.expect(Role::MenuItemCheckBox, "Install updates without asking").toggled(), Some(Toggled::False));
    h.key("escape");
    // The choices are written to the machine file, where they are read from.
    h.command("updates.toggle_install");
    h.command("updates.toggle_check");
    let text = std::fs::read_to_string(&machine).unwrap();
    assert!(text.contains("[updates]") && text.contains("install = true") && text.contains("check = false"), "{text}");
    h.click(taco_app::ids::menu_button("Settings"));
    let t = h.tree();
    assert_eq!(t.expect(Role::MenuItemCheckBox, "Check for updates automatically").toggled(), Some(Toggled::False));
    assert_eq!(t.expect(Role::MenuItemCheckBox, "Install updates without asking").toggled(), Some(Toggled::True));
}

#[test]
fn the_palette_lists_check_for_updates_and_runs_it() {
    let dir = project("palette");
    let source = FakeSource::new(RUNNING, None, &dir.0);
    let mut h =
        H::build(&dir, host(false, "[updates]\ncheck = false\n"), HeadlessPlatform::default(), Some(source.clone()));
    h.key("ctrl-shift-p");
    h.ui.text_input(&TextInput::Insert("check for upd".into()));
    h.frames(4);
    let t = h.tree();
    let options = t.by_role(Role::ListBoxOption);
    assert!(options[0].label().unwrap().starts_with("Settings: Check for updates"), "{}", t.dump());
    h.key("enter");
    assert_eq!(source.checks(), 1);
}

// ---- Android: the system's package installer ----

#[test]
fn on_android_update_now_downloads_then_hands_the_file_to_the_system_installer() {
    let dir = project("android");
    let (mut h, source) = android(&dir, host(false, ""));
    h.click(Id::new("update-now"));
    assert_eq!(source.downloads(), 1);
    assert_eq!(
        h.installs.files.borrow().as_slice(),
        std::slice::from_ref(&source.file),
        "the checked file, nothing else"
    );
    assert!(h.notice().unwrap().contains("Waiting for the system"), "{:?}", h.notice());
    assert!(!h.has_button("Update now"), "no second start while the system has it");
    // The system shows its own dialog; declining brings the notice back and keeps the editor as it was.
    assert!(h.installs.answer(InstallOutcome::Confirming));
    h.frames(4);
    assert!(h.status().contains("Confirm the installation"), "{}", h.status());
    assert!(h.installs.answer(InstallOutcome::Cancelled));
    h.frames(4);
    assert!(h.status().contains("installation was cancelled"), "{}", h.status());
    assert!(h.has_button("Update now"), "{}", h.tree().dump());
}

#[test]
fn on_android_a_missing_install_permission_is_explained_once_and_the_settings_screen_opens() {
    let dir = project("permission");
    let (mut h, source) = android(&dir, host(false, ""));
    h.installs.denied.set(true);
    h.click(Id::new("update-now"));
    h.tree().expect(Role::Dialog, "Allow Taco to install updates");
    assert_eq!(source.downloads(), 0, "nothing is downloaded before the permission is there");
    h.click(Id::new("update-open-settings"));
    assert_eq!(h.installs.settings_opened.get(), 1);
    assert!(h.tree().find(Role::Dialog, "Allow Taco to install updates").is_none());
    // The person allowed it and chooses Update now again.
    h.installs.denied.set(false);
    h.click(Id::new("update-now"));
    assert_eq!(source.downloads(), 1);
    assert_eq!(h.installs.files.borrow().len(), 1);
}

#[test]
fn on_android_a_permission_that_the_system_asks_for_late_opens_the_same_explanation() {
    let dir = project("late-permission");
    let (mut h, _) = android(&dir, host(false, ""));
    h.click(Id::new("update-now"));
    assert!(h.installs.answer(InstallOutcome::NeedsPermission));
    h.frames(4);
    h.tree().expect(Role::Dialog, "Allow Taco to install updates");
}

#[test]
fn on_android_a_refusal_of_the_system_is_said_and_the_notice_stays() {
    let dir = project("refused");
    let (mut h, _) = android(&dir, host(false, ""));
    h.click(Id::new("update-now"));
    assert!(h.installs.answer(InstallOutcome::Failed("the signatures differ".into())));
    h.frames(4);
    assert!(h.status().contains("the signatures differ"), "{}", h.status());
    assert!(h.has_button("Update now"));
}

#[test]
fn on_android_unsaved_files_are_asked_about_before_the_install_and_saved_when_the_person_says_so() {
    let dir = project("android-unsaved");
    let (mut h, _) = android(&dir, host(false, ""));
    h.dirty();
    h.click(Id::new("update-now"));
    h.tree().expect(Role::Dialog, "Unsaved files");
    assert!(h.installs.files.borrow().is_empty(), "nothing is handed over before the answer");
    assert_eq!(dir.read("README.md"), "# Demo\n");
    h.click(Id::new("update-save"));
    assert_eq!(dir.read("README.md"), "edit # Demo\n");
    assert_eq!(h.installs.files.borrow().len(), 1);
}

#[test]
fn cancelling_the_question_about_unsaved_files_leaves_everything_as_it_was() {
    let dir = project("android-cancel");
    let (mut h, _) = android(&dir, host(false, ""));
    h.dirty();
    h.click(Id::new("update-now"));
    h.click(Id::new("update-close"));
    assert!(h.tree().find(Role::Dialog, "Unsaved files").is_none());
    assert!(h.installs.files.borrow().is_empty());
    assert_eq!(h.app.dirty_count(&h.ui.cx), 1, "the edit is still there");
    assert_eq!(dir.read("README.md"), "# Demo\n");
}

#[test]
fn with_saving_by_itself_on_the_files_are_saved_without_a_question() {
    let dir = project("android-autosave");
    let (mut h, _) = android(&dir, host(true, ""));
    h.dirty();
    h.click(Id::new("update-now"));
    assert!(h.tree().find(Role::Dialog, "Unsaved files").is_none());
    assert_eq!(dir.read("README.md"), "edit # Demo\n");
    assert_eq!(h.installs.files.borrow().len(), 1);
}

// ---- desktops: the installer of Taco ----

#[test]
fn on_a_desktop_update_now_starts_the_installer_and_closes_the_editor() {
    let dir = project("desktop");
    let host = host(false, "");
    let config = host.machine.clone().unwrap().parent().unwrap().to_owned();
    let (mut h, _, state) = desktop(&dir, host, true);
    h.click(Id::new("update-now"));
    let started = state.started.lock().unwrap().clone();
    assert_eq!(started.len(), 1);
    let (installer, channel, log) = &started[0];
    assert_eq!(installer, Path::new("taco-installer"));
    assert_eq!(*channel, Channel::Preview, "the channel of the running version");
    assert_eq!(*log, config.join("update.log"), "the log is next to the machine settings");
    assert!(h.closed(), "the editor closes for the installer");
    assert!(h.notice().unwrap().contains("Closing Taco"), "{:?}", h.notice());
    assert!(h.status().contains("update.log"), "{}", h.status());
}

#[test]
fn on_a_desktop_without_the_installer_the_person_is_told_how_to_update() {
    let dir = project("no-installer");
    let (mut h, _, state) = desktop(&dir, host(false, ""), false);
    h.click(Id::new("update-now"));
    h.tree().expect(Role::Dialog, "Update Taco");
    assert!(h.tree().dump().contains("Install Taco with the installer, channel preview."), "{}", h.tree().dump());
    assert!(state.started.lock().unwrap().is_empty());
    assert!(!h.closed());
}

#[test]
fn an_installer_that_does_not_start_keeps_the_editor_open() {
    let dir = project("broken-installer");
    let source = FakeSource::new(RUNNING, Some(OFFERED), &dir.0);
    let state = Arc::new(LauncherState { installer: Some("taco-installer".into()), fail: true, ..Default::default() });
    let mut h = H::build(&dir, host(false, ""), HeadlessPlatform::default(), Some(source));
    h.app.set_update_launcher(Box::new(FakeLauncher(state)));
    h.click(Id::new("update-now"));
    assert!(h.status().contains("Could not start the installer: no such program"), "{}", h.status());
    assert!(!h.closed());
    assert!(h.has_button("Update now"));
}

#[test]
fn on_a_desktop_unsaved_files_are_asked_about_before_the_editor_closes() {
    let dir = project("desktop-unsaved");
    let (mut h, _, state) = desktop(&dir, host(false, ""), true);
    h.dirty();
    h.click(Id::new("update-now"));
    h.tree().expect(Role::Dialog, "Unsaved files");
    assert!(state.started.lock().unwrap().is_empty());
    assert!(!h.closed());
    h.click(Id::new("update-save"));
    assert_eq!(dir.read("README.md"), "edit # Demo\n");
    assert_eq!(state.started.lock().unwrap().len(), 1);
    assert!(h.closed());
}

// ---- Install updates without asking ----

const INSTALL: &str = "[updates]\ninstall = true\n";

#[test]
fn without_asking_a_desktop_shows_a_countdown_with_cancel_and_then_updates() {
    let dir = project("auto-desktop");
    let (mut h, _, state) = desktop(&dir, host(false, INSTALL), true);
    let notice = h.notice().expect("the notice is shown all the same");
    assert!(notice.contains("installs in"), "{notice}");
    assert!(h.has_button("Cancel") && h.has_button("Update now"));
    assert!(state.started.lock().unwrap().is_empty(), "not at once");
    h.wait(20.0);
    assert_eq!(state.started.lock().unwrap().len(), 1);
    assert!(h.closed());
}

#[test]
fn cancelling_the_countdown_stops_it_for_good() {
    let dir = project("auto-cancel");
    let (mut h, _, state) = desktop(&dir, host(false, INSTALL), true);
    h.click(Id::new("update-cancel"));
    h.wait(60.0);
    assert!(state.started.lock().unwrap().is_empty());
    assert!(!h.closed());
    assert!(h.notice().is_none());
}

#[test]
fn without_asking_waits_for_a_moment_with_no_unsaved_file() {
    let dir = project("auto-unsaved");
    let (mut h, _, state) = desktop(&dir, host(false, INSTALL), true);
    // The countdown runs from the first frames; an unsaved file cancels the safe moment before it ends.
    h.dirty();
    h.wait(60.0);
    assert!(state.started.lock().unwrap().is_empty(), "an unsaved file is never a safe moment");
    assert!(h.tree().find(Role::Dialog, "Unsaved files").is_none(), "and nothing is asked");
    h.command("file.save");
    h.wait(40.0);
    assert_eq!(state.started.lock().unwrap().len(), 1);
    assert_eq!(dir.read("README.md"), "edit # Demo\n");
}

#[test]
fn without_asking_android_downloads_at_once_and_the_system_still_confirms() {
    let dir = project("auto-android");
    let (h, source) = android(&dir, host(false, INSTALL));
    assert_eq!(source.downloads(), 1);
    assert_eq!(h.installs.files.borrow().len(), 1, "handed to the system, whose dialog is the consent");
    assert!(h.notice().unwrap().contains("Waiting for the system"), "{:?}", h.notice());
}

#[test]
fn without_asking_tries_a_version_once_and_not_on_a_metered_network() {
    let dir = project("auto-once");
    let (mut h, source) = android(&dir, host(false, INSTALL));
    assert!(h.installs.answer(InstallOutcome::Cancelled));
    h.wait(120.0);
    assert_eq!(source.downloads(), 1, "the person declined; it is not tried again for this version");
    // A metered network holds a first try back.
    let dir = project("auto-metered");
    let source = FakeSource::new(RUNNING, None, &dir.0);
    let platform = HeadlessPlatform::default().with_package_installer();
    platform.installs.metered.set(true);
    let mut h = H::build(&dir, host(false, INSTALL), platform, Some(source.clone()));
    *source.answer.lock().unwrap() = Ok(Some(update(OFFERED)));
    h.command("updates.check");
    h.wait(60.0);
    assert_eq!(source.downloads(), 0);
    h.installs.metered.set(false);
    h.wait(30.0);
    assert_eq!(source.downloads(), 1);
}

#[test]
fn asking_is_the_default_nothing_installs_by_itself() {
    let dir = project("ask");
    let (mut h, source) = android(&dir, host(false, ""));
    h.wait(300.0);
    assert_eq!(source.downloads(), 0);
    assert!(h.installs.files.borrow().is_empty());
    assert!(h.has_button("Update now"));
}
