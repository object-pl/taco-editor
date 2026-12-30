//! Updates inside the editor, always with the person's consent.
//!
//! `taco_update::UpdateSource` looks at the signed feed and downloads the file; this module is what the editor does
//! with the answers: a notice under the top bar ("Taco 0.1.1 is available" with Update now and Later), the settings
//! `updates.check` (on by default) and `updates.install` (off by default, the standing consent), the command
//! "Check for updates", and the steps after "Update now" on each platform:
//!
//! - Where the platform hands packages to a system installer (`Platform::can_install_packages`, Android): the
//!   permission to install is checked first and explained once when it is missing, the APK is downloaded and checked
//!   against the signed feed, unsaved files are saved (or the person is asked), and the file goes to the system's
//!   installer, whose own confirmation is the consent.
//! - On a desktop the installer of Taco replaces the editor ([`UpdateLauncher`]): the editor saves (or asks about)
//!   unsaved files, starts the installer's detached helper and closes.
//!
//! "Install updates without asking" still shows the notice. It starts at a safe moment only: no unsaved file, no menu,
//! palette or dialog open, and not on a metered network. On a desktop the notice counts down 15 seconds first and
//! has a Cancel button; on Android the download starts at once and the system's confirmation follows. One automatic
//! try per version and run, so a failure does not repeat.
//!
//! Nothing here touches the network or the platform directly: the checks, the download and the platform calls are
//! made from `App::update_service`, which the shell calls once per frame with the platform.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError};

use taco_platform::{InstallOutcome, Platform};
use taco_ui::tokens::layout;
use taco_ui::widgets::{ButtonKind, button};
use taco_ui::{Access, Cx, Element, Id, Live, Role, WindowRequest, div, text};
use taco_update::{CHECK_EVERY, Channel, CheckResult, Download, DownloadEvent, Update, UpdateSource};

use crate::app::{App, Msg, send};

/// How long the notice counts down before an installation that was not asked for starts (desktops).
const AUTO_DELAY: f64 = 15.0;
/// When the network is metered or a moment is not safe, look again after this many seconds.
const RETRY_AFTER: f64 = 300.0;
/// A moment that is not safe for an installation without the question: try again after this many seconds.
const SAFE_RETRY: f64 = 5.0;
const DIALOG_WIDTH: f32 = 460.0;

/// What a button of the notice or of an update dialog asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpdateMsg {
    /// "Update now".
    Now,
    /// "Later": the notice goes away until the next start or the next version.
    Later,
    /// "Cancel": stops a download or a countdown.
    Cancel,
    /// "Save all and update" in the question about unsaved files.
    SaveAndUpdate,
    /// "Open settings" in the explanation of the install permission.
    OpenSettings,
    /// Close an update dialog and do nothing.
    CloseDialog,
}

/// What a desktop does to update: the Taco installer, found and started on the machine. A trait so that a test can
/// stand in for the system.
pub trait UpdateLauncher {
    /// The installer's program, or `None` when none was installed (a build from source).
    fn installer(&self) -> Option<PathBuf>;
    /// Starts `installer` so that it updates `channel` once the editor has closed. The editor closes after this returns
    /// `Ok`.
    fn start(&self, installer: &Path, channel: Channel, log: &Path) -> std::io::Result<()>;
    /// How to update without it.
    fn hint(&self, channel: Channel) -> String;
}

/// The real one: `taco_update::desktop`.
#[cfg(not(target_arch = "wasm32"))]
pub struct SystemLauncher;

#[cfg(not(target_arch = "wasm32"))]
impl UpdateLauncher for SystemLauncher {
    fn installer(&self) -> Option<PathBuf> {
        taco_update::desktop::find_installer()
    }

    fn start(&self, installer: &Path, channel: Channel, log: &Path) -> std::io::Result<()> {
        taco_update::desktop::start_update(installer, channel, log)
    }

    fn hint(&self, channel: Channel) -> String {
        taco_update::desktop::manual_update_hint(channel)
    }
}

#[derive(Default)]
enum Stage {
    #[default]
    Idle,
    Downloading {
        download: Download,
        done: u64,
        total: u64,
    },
    /// The package is with the system's installer; its dialog is on screen.
    Installing(Receiver<InstallOutcome>),
    /// The installer's helper is running and the editor is closing.
    Closing,
}

/// A dialog of the update flow. Shown only while no session dialog is.
pub(crate) enum UpdateDialog {
    /// The person has not allowed Taco to install packages; explains it and opens the system's screen.
    AllowInstalls,
    /// Files have unsaved changes and saving them by itself is off.
    UnsavedFiles(usize),
    /// A message with a Close button.
    Notice { title: &'static str, text: String },
}

#[derive(Default)]
pub(crate) struct Updates {
    source: Option<Arc<dyn UpdateSource>>,
    launcher: Option<Box<dyn UpdateLauncher>>,
    checking: Option<Receiver<CheckResult>>,
    /// The running check was asked for by the person: it reports "up to date" and errors.
    manual: bool,
    want_check: bool,
    /// When the next automatic check is due, on the clock of `Cx::now`.
    next_check: f64,
    available: Option<Update>,
    /// The version whose notice "Later" put away.
    hidden: Option<String>,
    /// The version the status line said "is available" for.
    announced: Option<String>,
    want_update: bool,
    want_finish: bool,
    want_settings: bool,
    /// The person said "Save all and update".
    confirmed_save: bool,
    stage: Stage,
    pub(crate) dialog: Option<UpdateDialog>,
    /// The version an installation without the question was started for.
    auto_tried: Option<String>,
    /// When an installation without the question starts, desktops.
    countdown: Option<f64>,
    /// The seconds the notice shows, to redraw only when they change.
    shown_secs: u64,
    /// The downloaded package, until it is handed over.
    file: Option<PathBuf>,
}

impl App {
    /// Gives the editor a place to look for updates. The host does it once; a build without a source has no update
    /// notice, and its "Check for updates" says so.
    pub fn set_update_source(&mut self, source: Arc<dyn UpdateSource>) {
        self.updates.source = Some(source);
        #[cfg(not(target_arch = "wasm32"))]
        if self.updates.launcher.is_none() {
            self.updates.launcher = Some(Box::new(SystemLauncher));
        }
    }

    /// Replaces what a desktop uses to update itself (a test's stand-in).
    pub fn set_update_launcher(&mut self, launcher: Box<dyn UpdateLauncher>) {
        self.updates.launcher = Some(launcher);
    }

    /// The version that is on offer, when there is one and the notice was not put away.
    pub fn update_offered(&self) -> Option<&Update> {
        self.updates.available.as_ref().filter(|u| self.updates.hidden.as_deref() != Some(u.version.as_str()))
    }

    // ---- commands and buttons ----

    pub(crate) fn update_command(&mut self, cx: &mut Cx, id: &str) -> bool {
        match id {
            "updates.check" => {
                self.updates.want_check = true;
                cx.notify();
            }
            "updates.install_now" => {
                if self.updates.available.is_some() {
                    self.handle_update(cx, UpdateMsg::Now);
                } else {
                    self.say("No update is waiting. Use Check for updates to look.");
                }
            }
            "updates.toggle_check" => {
                let next = !self.settings.updates_check;
                self.set_setting(cx, crate::settings::Layer::Machine, "updates.check", toml::Value::Boolean(next));
                self.say(if next {
                    "Taco checks for updates by itself"
                } else {
                    "Taco no longer checks for updates by itself"
                });
            }
            "updates.toggle_install" => {
                let next = !self.settings.updates_install;
                self.set_setting(cx, crate::settings::Layer::Machine, "updates.install", toml::Value::Boolean(next));
                self.say(if next {
                    "Taco installs updates without asking, when no file is unsaved"
                } else {
                    "Taco asks before it installs an update"
                });
            }
            _ => return false,
        }
        true
    }

    pub(crate) fn handle_update(&mut self, cx: &mut Cx, msg: UpdateMsg) {
        let version = self.updates.available.as_ref().map(|u| u.version.to_string());
        match msg {
            UpdateMsg::Now => {
                if self.updates.available.is_some() && matches!(self.updates.stage, Stage::Idle) {
                    self.updates.want_update = true;
                    self.updates.countdown = None;
                    self.updates.confirmed_save = false;
                }
            }
            UpdateMsg::Later => {
                self.updates.hidden = version;
                self.updates.countdown = None;
            }
            UpdateMsg::Cancel => {
                if let Stage::Downloading { download, .. } = &self.updates.stage {
                    download.cancel();
                    self.updates.stage = Stage::Idle;
                    self.say("Download of the update cancelled");
                }
                self.updates.hidden = version;
                self.updates.countdown = None;
            }
            UpdateMsg::SaveAndUpdate => {
                self.updates.dialog = None;
                self.updates.confirmed_save = true;
                self.updates.want_finish = true;
            }
            UpdateMsg::OpenSettings => {
                self.updates.dialog = None;
                self.updates.want_settings = true;
            }
            UpdateMsg::CloseDialog => {
                self.updates.dialog = None;
                self.updates.file = None;
            }
        }
        cx.notify();
    }

    // ---- the per-frame work ----

    /// The work that needs the platform: the check and its schedule, the download, the hand-over. Called by
    /// `App::service`.
    pub(crate) fn update_service(&mut self, cx: &mut Cx, platform: &mut dyn Platform) {
        let Some(source) = self.updates.source.clone() else {
            if std::mem::take(&mut self.updates.want_check) {
                self.say("Updates are not available in this build");
            }
            return;
        };
        let now = cx.now();
        let current = source.current();

        if std::mem::take(&mut self.updates.want_check) {
            match &current {
                None => {
                    self.updates.dialog = Some(UpdateDialog::Notice {
                        title: "Check for updates",
                        text: "This build has no release version, so it takes no updates. A copy built from source \
                               is updated by pulling the source and building it again; a release is installed with \
                               the Taco installer (https://github.com/object-pl/taco-installer/releases)."
                            .to_owned(),
                    });
                    cx.notify();
                }
                Some(_) if self.updates.checking.is_some() => self.say("Already looking for updates"),
                Some(_) => {
                    self.updates.hidden = None;
                    self.updates.manual = true;
                    self.start_check(cx, &*source, now);
                }
            }
        }
        let Some(current) = current else { return };

        // The schedule: at the start and every few hours, never on a metered network, never when switched off.
        if self.settings.updates_check
            && self.updates.checking.is_none()
            && matches!(self.updates.stage, Stage::Idle)
            && now >= self.updates.next_check
        {
            if platform.network_is_metered() {
                self.updates.next_check = now + RETRY_AFTER;
            } else {
                self.start_check(cx, &*source, now);
            }
        }
        self.poll_check(cx, &current.version.to_string());

        if std::mem::take(&mut self.updates.want_settings) {
            match platform.open_install_settings() {
                Ok(()) => self.say("Allow Taco to install updates there, come back and choose Update now again"),
                Err(e) => self.say(format!("Could not open the setting: {e}")),
            }
        }

        self.poll_download(cx);
        self.poll_install(cx);
        self.auto_install(cx, platform, now);

        if std::mem::take(&mut self.updates.want_update) {
            self.begin_update(cx, platform, &*source, current.channel);
        }
        if std::mem::take(&mut self.updates.want_finish) {
            self.finish_update(cx, platform, current.channel);
        }

        // Wake up for what is waited for: an answer, the next check, the countdown.
        if self.updates.checking.is_some()
            || matches!(self.updates.stage, Stage::Downloading { .. } | Stage::Installing(_))
        {
            cx.request_frame_at(now + 0.25);
        } else if self.settings.updates_check && self.updates.next_check > now {
            cx.request_frame_at(self.updates.next_check);
        }
    }

    fn start_check(&mut self, cx: &mut Cx, source: &dyn UpdateSource, now: f64) {
        self.updates.checking = Some(source.check());
        self.updates.next_check = now + CHECK_EVERY.as_secs_f64();
        cx.request_frame_at(now + 0.25);
    }

    fn poll_check(&mut self, cx: &mut Cx, running: &str) {
        let Some(rx) = &self.updates.checking else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("the check stopped without an answer".to_owned()),
        };
        self.updates.checking = None;
        let manual = std::mem::take(&mut self.updates.manual);
        match result {
            Ok(Some(update)) => {
                let version = update.version.to_string();
                if self.updates.announced.as_deref() != Some(&version) || manual {
                    self.say(format!("Taco {version} is available"));
                    self.updates.announced = Some(version);
                }
                // An update that is under way keeps the version it started with.
                if matches!(self.updates.stage, Stage::Idle) {
                    self.updates.available = Some(update);
                }
            }
            Ok(None) => {
                if matches!(self.updates.stage, Stage::Idle) {
                    self.updates.available = None;
                }
                if manual {
                    self.say(format!("Taco {running} is up to date"));
                }
            }
            Err(why) => {
                log::warn!("update check: {why}");
                if manual {
                    self.say(format!("Could not check for updates: {why}"));
                }
            }
        }
        cx.notify();
    }

    fn poll_download(&mut self, cx: &mut Cx) {
        let stage = std::mem::take(&mut self.updates.stage);
        let Stage::Downloading { download, mut done, mut total } = stage else {
            self.updates.stage = stage;
            return;
        };
        let mut end = None;
        loop {
            match download.events.try_recv() {
                Ok(DownloadEvent::Progress { done: d, total: t }) => (done, total) = (d, t),
                Ok(DownloadEvent::Done(path)) => {
                    end = Some(Ok(path));
                    break;
                }
                Ok(DownloadEvent::Failed(why)) => {
                    end = Some(Err(why));
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    end = Some(Err("the download stopped without an answer".to_owned()));
                    break;
                }
            }
        }
        match end {
            None => self.updates.stage = Stage::Downloading { download, done, total },
            Some(Ok(path)) => {
                self.updates.file = Some(path);
                self.updates.want_finish = true;
            }
            Some(Err(why)) => self.say(format!("The update was not downloaded: {why}")),
        }
        cx.notify();
    }

    fn poll_install(&mut self, cx: &mut Cx) {
        let mut events = Vec::new();
        let mut gone = false;
        if let Stage::Installing(rx) = &self.updates.stage {
            loop {
                match rx.try_recv() {
                    Ok(event) => events.push(event),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        gone = true;
                        break;
                    }
                }
            }
        } else {
            return;
        }
        let mut end = gone;
        for event in events {
            match event {
                InstallOutcome::Confirming => self.say("Confirm the installation in the system's dialog"),
                InstallOutcome::NeedsPermission => {
                    self.updates.dialog = Some(UpdateDialog::AllowInstalls);
                    end = true;
                }
                InstallOutcome::Cancelled => {
                    self.say("The installation was cancelled");
                    end = true;
                }
                InstallOutcome::Failed(why) => {
                    self.say(format!("The system did not install the update: {why}"));
                    end = true;
                }
            }
        }
        if end {
            self.updates.stage = Stage::Idle;
            cx.notify();
        }
    }

    /// Whether this is a moment to install without asking: nothing is unsaved and nothing is open on screen.
    fn safe_moment(&self, cx: &Cx) -> bool {
        self.dirty_count(cx) == 0
            && self.dialog.is_none()
            && self.updates.dialog.is_none()
            && self.menu.is_none()
            && self.menu_bar.open(cx).is_none()
            && self.palette.is_none()
    }

    /// "Install updates without asking": starts the installation of an offered version at a safe moment, and carries
    /// on with the countdown of a desktop.
    fn auto_install(&mut self, cx: &mut Cx, platform: &mut dyn Platform, now: f64) {
        if let Some(deadline) = self.updates.countdown {
            if now >= deadline {
                if self.safe_moment(cx) {
                    self.updates.countdown = None;
                    self.updates.want_update = true;
                } else {
                    self.updates.countdown = Some(now + SAFE_RETRY);
                }
            } else {
                let left = (deadline - now).ceil() as u64;
                if left != self.updates.shown_secs {
                    self.updates.shown_secs = left;
                    cx.notify();
                }
                cx.request_frame_at((now + 0.5).min(deadline));
            }
            return;
        }
        if !self.settings.updates_install || !matches!(self.updates.stage, Stage::Idle) || self.updates.want_update {
            return;
        }
        let Some(version) = self.updates.available.as_ref().map(|u| u.version.to_string()) else { return };
        if self.updates.hidden.as_deref() == Some(&version) || self.updates.auto_tried.as_deref() == Some(&version) {
            return;
        }
        if !self.safe_moment(cx) || platform.network_is_metered() {
            cx.request_frame_at(now + SAFE_RETRY);
            return;
        }
        self.updates.auto_tried = Some(version.clone());
        if platform.can_install_packages() {
            self.say(format!("Installing Taco {version}: updates are installed without asking"));
            self.updates.want_update = true;
        } else {
            self.say(format!(
                "Taco {version} installs in {} seconds: updates are installed without asking",
                AUTO_DELAY as u64
            ));
            self.updates.countdown = Some(now + AUTO_DELAY);
            self.updates.shown_secs = AUTO_DELAY as u64;
        }
        cx.notify();
    }

    /// "Update now": the first step on this platform.
    fn begin_update(&mut self, cx: &mut Cx, platform: &mut dyn Platform, source: &dyn UpdateSource, channel: Channel) {
        let Some(update) = self.updates.available.clone() else { return };
        if platform.can_install_packages() {
            if !platform.install_permitted() {
                self.updates.dialog = Some(UpdateDialog::AllowInstalls);
                cx.notify();
                return;
            }
            self.say(format!("Downloading Taco {}", update.version));
            let download = source.download(&update);
            self.updates.stage = Stage::Downloading { download, done: 0, total: update.size };
        } else {
            let Some(launcher) = &self.updates.launcher else {
                self.say("This build cannot update itself");
                return;
            };
            if launcher.installer().is_none() {
                let text = launcher.hint(channel);
                self.updates.dialog = Some(UpdateDialog::Notice { title: "Update Taco", text });
            } else {
                self.updates.want_finish = true;
            }
        }
        cx.notify();
    }

    /// The last step: save, then hand over. Asks first when files are unsaved and saving by itself is off.
    fn finish_update(&mut self, cx: &mut Cx, platform: &mut dyn Platform, channel: Channel) {
        let Some(update) = self.updates.available.clone() else { return };
        let unsaved = self.dirty_count(cx);
        let has_agent_unsaved =
            self.live().is_some_and(|l| l.buffers.iter().any(|b| b.changed_by_agent.is_some() && b.is_dirty(cx)));
        if unsaved > 0 {
            if (self.settings.auto_save && !has_agent_unsaved) || self.updates.confirmed_save {
                self.save_all(cx);
            } else {
                self.updates.dialog = Some(UpdateDialog::UnsavedFiles(unsaved));
                cx.notify();
                return;
            }
        }
        self.updates.confirmed_save = false;
        if platform.can_install_packages() {
            let Some(file) = self.updates.file.take() else { return };
            match platform.install_package(&file) {
                Ok(rx) => self.updates.stage = Stage::Installing(rx),
                Err(e) => self.say(format!("Could not hand the update to the system: {e}")),
            }
        } else {
            let Some(launcher) = &self.updates.launcher else { return };
            let Some(installer) = launcher.installer() else { return };
            let log = self.update_log_path();
            match launcher.start(&installer, channel, &log) {
                Ok(()) => {
                    self.updates.stage = Stage::Closing;
                    self.say(format!(
                        "Updating to Taco {}: Taco closes now and the installer takes over (its log: {})",
                        update.version,
                        log.display()
                    ));
                    cx.request_window(WindowRequest::Close);
                }
                Err(e) => self.say(format!("Could not start the installer: {e}")),
            }
        }
        cx.notify();
    }

    /// Where the installer's output goes: next to the machine settings.
    fn update_log_path(&self) -> PathBuf {
        match self.host.machine.as_deref().and_then(Path::parent) {
            Some(dir) => dir.join("update.log"),
            None => std::env::temp_dir().join("taco-update.log"),
        }
    }

    // ---- what is drawn ----

    /// The notice under the top bar, while a version is on offer or an update is under way.
    pub(crate) fn update_notice(&self, cx: &mut Cx) -> Option<Element> {
        let u = &self.updates;
        let version = u.available.as_ref().map(|a| a.version.to_string())?;
        let t = cx.theme.clone();
        let q = self.queue;
        let act = move |m: UpdateMsg| move |cx: &mut Cx| send(cx, q, Msg::Update(m));
        let mut buttons: Vec<Element> = Vec::new();
        let message = match &u.stage {
            Stage::Idle if u.countdown.is_some() => {
                buttons.push(button(cx, Id::new("update-now"), "Update now", ButtonKind::Primary, act(UpdateMsg::Now)));
                buttons.push(button(cx, Id::new("update-cancel"), "Cancel", ButtonKind::Ghost, act(UpdateMsg::Cancel)));
                format!("Taco {version} installs in {} s", u.shown_secs)
            }
            Stage::Idle => {
                if u.hidden.as_deref() == Some(&version) {
                    return None;
                }
                buttons.push(button(cx, Id::new("update-now"), "Update now", ButtonKind::Primary, act(UpdateMsg::Now)));
                buttons.push(button(cx, Id::new("update-later"), "Later", ButtonKind::Ghost, act(UpdateMsg::Later)));
                format!("Taco {version} is available")
            }
            Stage::Downloading { done, total, .. } => {
                buttons.push(button(cx, Id::new("update-cancel"), "Cancel", ButtonKind::Ghost, act(UpdateMsg::Cancel)));
                format!("Downloading Taco {version}: {}%", done * 100 / (*total).max(1))
            }
            Stage::Installing(_) => format!("Waiting for the system to install Taco {version}"),
            Stage::Closing => format!("Closing Taco to install {version}"),
        };
        // The message is a polite live region, as the status line is; the buttons stay outside it.
        let said = div()
            .grow(1.0)
            .child(text(&message, t.ui_text(), t.text))
            .access(Access::new(Role::Status).label(message.clone()).live(Live::Polite));
        // The bar grows around its controls (24 px with a mouse, 40 px with a finger) so the buttons
        // keep their height and lie inside the 1 px card frame.
        Some(
            div()
                .id(Id::new("update-notice"))
                .row()
                .items_center()
                .gap(12.0)
                .min_h(t.control_height() + 8.0)
                .px(layout::TEXT_INSET)
                .py(4.0)
                .no_shrink()
                .bg(t.paper)
                .border(t.line)
                .child(said)
                .children(buttons)
                .access(Access::new(Role::Group).label("Update")),
        )
    }

    /// The dialog of the update flow, when one is open.
    pub(crate) fn update_dialog_popup(&self, cx: &mut Cx) -> Option<Element> {
        let dialog = self.updates.dialog.as_ref()?;
        let t = cx.theme.clone();
        let q = self.queue;
        let act = move |m: UpdateMsg| move |cx: &mut Cx| send(cx, q, Msg::Update(m));
        let line = |s: &str| text(s, t.ui_text(), t.text).wrapped().access(Access::new(Role::Label).label(s));
        let width = crate::view::modal_width(cx, DIALOG_WIDTH);
        let mut body = div().col().gap(12.0).p(16.0).w(width);
        let mut buttons: Vec<Element> = Vec::new();
        let title: &str;
        match dialog {
            UpdateDialog::AllowInstalls => {
                title = "Allow Taco to install updates";
                body = body
                    .child(line(
                        "Android lets an app install another version of itself only when the person has allowed it \
                         for that app. The setting is \"Install unknown apps\", and it is asked once.",
                    ))
                    .child(line(
                        "Open the setting, switch on the permission for Taco, come back and choose Update now again. \
                         Android still shows its own confirmation before anything is installed.",
                    ));
                buttons.push(button(
                    cx,
                    Id::new("update-open-settings"),
                    "Open settings",
                    ButtonKind::Primary,
                    act(UpdateMsg::OpenSettings),
                ));
                buttons.push(button(
                    cx,
                    Id::new("update-close"),
                    "Cancel",
                    ButtonKind::Ghost,
                    act(UpdateMsg::CloseDialog),
                ));
            }
            UpdateDialog::UnsavedFiles(n) => {
                title = "Unsaved files";
                let files = if *n == 1 { "1 file has".to_owned() } else { format!("{n} files have") };
                body = body.child(line(&format!(
                    "{files} unsaved changes. Taco saves them first, then installs the update; the editor restarts or \
                     closes for it."
                )));
                buttons.push(button(
                    cx,
                    Id::new("update-save"),
                    "Save all and update",
                    ButtonKind::Primary,
                    act(UpdateMsg::SaveAndUpdate),
                ));
                buttons.push(button(
                    cx,
                    Id::new("update-close"),
                    "Cancel",
                    ButtonKind::Ghost,
                    act(UpdateMsg::CloseDialog),
                ));
            }
            UpdateDialog::Notice { title: heading, text: message } => {
                title = *heading;
                body = body.child(line(message));
                buttons.push(button(
                    cx,
                    Id::new("update-close"),
                    "Close",
                    ButtonKind::Primary,
                    act(UpdateMsg::CloseDialog),
                ));
            }
        }
        let content =
            div().col().w(width).child(body).child(div().h(1.0).bg(t.line).no_shrink()).child(
                div().row().items_center().justify_end().gap(8.0).px(16.0).py(10.0).bg(t.raised).children(buttons),
            );
        let dismiss: Rc<dyn Fn(&mut Cx)> = Rc::new(move |cx| send(cx, q, Msg::Update(UpdateMsg::CloseDialog)));
        Some(taco_ui::widgets::dialog(cx, Id::new("update-dialog"), title, dismiss, content))
    }
}
