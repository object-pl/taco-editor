//! The Taco editor as a program: `taco-app` on the platform crates (`taco-platform-desktop` on
//! the desktop, `taco-platform-android` in the GameActivity), like the gallery.
//!
//! `taco folder...` opens the folders as workspaces; without an argument it opens the folder opened
//! last (`state.toml` next to `machine.toml`), or shows an empty window. The group and machine
//! settings are `group.toml` and `machine.toml` in the configuration folder (`%APPDATA%\Taco`, or
//! `$XDG_CONFIG_HOME/taco`, or `~/.config/taco`); `TACO_CONFIG_DIR` overrides it. The project
//! settings are `.taco/settings.toml` inside a workspace.

use std::path::PathBuf;

#[cfg(target_os = "android")]
mod android_scan;
#[cfg(target_os = "android")]
mod android_update;
#[cfg(target_os = "android")]
mod android_webview;
#[cfg(not(target_os = "android"))]
mod logfile;
#[cfg(target_os = "android")]
mod node_link;
#[cfg(not(target_os = "android"))]
mod tray_link;

use taco_app::{HostPaths, WorkspaceSpec};
use taco_platform_winit::{Options, WindowIcon};

/// What to open: the folders and where the settings files of this device are.
pub struct Launch {
    pub folders: Vec<PathBuf>,
    /// When `true`, `folders` belong to one multi-folder workspace (restored from `state.toml`)
    /// rather than separate workspace slots.
    pub multi_root: bool,
    pub host: HostPaths,
    /// The automation endpoint: address and token, set by the environment (`TACO_AUTOMATION`,
    /// `TACO_AUTOMATION_TOKEN`) or on Android by the intent extras `automation` and
    /// `automation_token`. Used only by a build with the `automation` feature.
    pub automation: Option<(String, Option<String>)>,
}

impl Launch {
    pub fn from_args(args: impl Iterator<Item = String>, config_dir: Option<PathBuf>) -> Launch {
        let mut folders: Vec<PathBuf> = args.map(|a| path_from_argument(&a)).collect();
        let mut multi_root = false;
        let machine = config_dir.as_ref().map(|d| d.join("machine.toml"));
        if folders.is_empty() {
            // No argument: the workspace folders opened last, if they are still there. Not the
            // current folder: a program started from the Start menu runs in its install folder.
            // With nothing to open the window shows the empty state (Open folder..., recent list).
            let recent = machine.as_deref().map(taco_app::recent::Recents::load).unwrap_or_default();
            let saved = recent.last_workspace_existing();
            multi_root = saved.len() > 1;
            folders.extend(saved);
        }
        let host = HostPaths {
            group: config_dir.as_ref().map(|d| d.join("group.toml")),
            identity: config_dir.as_ref().map(|d| d.join("node")),
            machine: config_dir.map(|d| d.join("machine.toml")),
        };
        let automation = std::env::var("TACO_AUTOMATION")
            .ok()
            .filter(|a| !a.trim().is_empty())
            .map(|a| (a, std::env::var("TACO_AUTOMATION_TOKEN").ok().filter(|t| !t.is_empty())));
        Launch { folders, multi_root, host, automation }
    }

    /// The workspaces that could be opened; a folder that cannot be is reported and skipped.
    pub fn specs(&self) -> Vec<WorkspaceSpec> {
        if self.multi_root && self.folders.len() > 1 {
            let valid: Vec<PathBuf> = self
                .folders
                .iter()
                .filter(|f| {
                    if f.is_dir() {
                        true
                    } else {
                        log::error!("{}: not a folder", f.display());
                        false
                    }
                })
                .cloned()
                .collect();
            if valid.is_empty() {
                return Vec::new();
            }
            return match WorkspaceSpec::local_folders(valid) {
                Ok(spec) => vec![spec],
                Err(e) => {
                    log::error!("{e}");
                    eprintln!("{e}");
                    Vec::new()
                }
            };
        }
        self.folders
            .iter()
            .filter_map(|f| match WorkspaceSpec::local(f) {
                Ok(s) => Some(s),
                Err(e) => {
                    log::error!("{}: {e}", f.display());
                    eprintln!("{}: {e}", f.display());
                    None
                }
            })
            .collect()
    }
}

/// A command-line argument as a path: a file manager passes `file:///home/me/a%20b` for "Open with"
/// (`%U` in a `.desktop` file), a shell passes the path itself.
fn path_from_argument(arg: &str) -> PathBuf {
    let Some(rest) = arg.strip_prefix("file://") else { return PathBuf::from(arg) };
    // `file://host/path` and `file:///path`: the path starts at the first slash after the host.
    let path = &rest[rest.find('/').unwrap_or(rest.len())..];
    let bytes = path.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16);
        match (bytes[i], bytes.get(i + 1).copied().and_then(hex), bytes.get(i + 2).copied().and_then(hex)) {
            (b'%', Some(h), Some(l)) => {
                out.push((h * 16 + l) as u8);
                i += 3;
            }
            (b, _, _) => {
                out.push(b);
                i += 1;
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(out))
    }
    #[cfg(not(unix))]
    {
        let text = String::from_utf8_lossy(&out).into_owned();
        // `file:///C:/dir` carries the drive after a slash that is not part of the path.
        PathBuf::from(text.strip_prefix('/').filter(|t| t.as_bytes().get(1) == Some(&b':')).unwrap_or(&text))
    }
}

/// The folder of the group and machine settings on this system.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("TACO_CONFIG_DIR") {
        return Some(PathBuf::from(d));
    }
    if cfg!(windows) {
        return std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Taco"));
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(x).join("taco"));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config").join("taco"))
}

/// The group connection of this device: the connectors, and a sentence for the Group panel when
/// something about the group needs saying.
///
/// One group per device: the editor's identity folder is the group directory of the node
/// (`node/`). A group that an older version kept in `identity/` is taken over first
/// (`taco_pair::migrate`). Then, on a desktop, the node is the tray process: the editor starts it if
/// it is not running and talks to it over the local link (`tray_link`). The tablet has no tray and
/// hosts the node in the app (`node_link`).
type Linked = (taco_app::HostPaths, taco_app::Connectors);
fn linked(host: taco_app::HostPaths) -> Linked {
    let note = adopt_old_identity(&host);
    #[cfg(target_os = "android")]
    let mut connectors = {
        let link = node_link::connect(&host);
        taco_app::Connectors {
            lsp: Some(link.lsp),
            agents: Some(link.agents),
            tasks: Some(link.tasks),
            group: Some(link.group),
            shell: Some(link.shell),
            group_note: None,
            updates: None,
        }
    };
    #[cfg(not(target_os = "android"))]
    let (mut connectors, note) = match &host.identity {
        Some(dir) => {
            let (found, why) = tray_link::connect(dir);
            (found, why.or(note))
        }
        None => (taco_app::Connectors::default(), note),
    };
    connectors.group_note = note;
    connectors.updates = update_source(&host);
    (host, connectors)
}

/// Where this build looks for updates: the release feed (`taco-update`), with downloads kept in `updates` next to the
/// machine settings. A build without a release version (`TACO_VERSION`) has a source that offers nothing.
fn update_source(host: &taco_app::HostPaths) -> Option<std::sync::Arc<dyn taco_update::UpdateSource>> {
    let dir = host.machine.as_deref()?.parent()?.join("updates");
    Some(std::sync::Arc::new(taco_update::HttpSource::new(dir)))
}

/// Moves the group of the former `identity` folder to the node's folder; the sentence says what was
/// left alone when the two folders hold different groups.
fn adopt_old_identity(host: &taco_app::HostPaths) -> Option<String> {
    let new = host.identity.as_deref()?;
    let old = new.parent()?.join("identity");
    match taco_pair::migrate::adopt(&old, new) {
        Ok(taco_pair::migrate::Adopted::Nothing) => None,
        Ok(taco_pair::migrate::Adopted::Moved) => {
            log::info!("the group of {} now lives in {}", old.display(), new.display());
            None
        }
        Ok(taco_pair::migrate::Adopted::Kept(note)) => {
            log::warn!("{}: {note}", old.display());
            Some(note)
        }
        Err(e) => {
            log::error!("the group of {} was not taken over: {e}", old.display());
            Some(format!("The group in the folder \"identity\" could not be taken over: {e}"))
        }
    }
}

/// The editor as an app for a platform host; `touch` makes rows and controls larger.
#[cfg(not(feature = "automation"))]
pub fn new_app(touch: bool, launch: Launch) -> taco_platform::UiShell {
    let (host, connectors) = linked(launch.host.clone());
    let mut shell = taco_app::new_shell_with(touch, launch.specs(), host, connectors);
    shell.ui.cx.set_reader_profile(taco_ui::ReaderProfile::native());
    shell
}

/// The same, wrapped for the automation endpoint, which starts when the launch asks for it.
#[cfg(feature = "automation")]
pub fn new_app(touch: bool, launch: Launch) -> impl taco_platform::App {
    let (host, connectors) = linked(launch.host.clone());
    let mut shell = taco_app::new_shell_with(touch, launch.specs(), host, connectors);
    shell.ui.cx.set_reader_profile(taco_ui::ReaderProfile::native());
    let config = launch.automation.map(|(addr, token)| taco_automation::Config { addr, token });
    taco_automation::host::Hosted::new(shell, config)
}

/// The window: the application draws its own title bar on the desktop (Windows, and Linux under
/// Wayland and X11 alike, where GNOME has no server-side frame); `TACO_SYSTEM_FRAME=1` keeps the
/// frame of the system. Android ignores both the frame and the icon.
fn options() -> Options {
    const ICON_SIDE: u32 = 256;
    Options {
        title: "Taco".to_owned(),
        client_decorations: !cfg!(target_os = "android")
            && std::env::var_os("TACO_SYSTEM_FRAME").is_none_or(|v| v.is_empty() || v == "0"),
        icon: taco_app::icon_rgba(ICON_SIDE).map(|rgba| WindowIcon { rgba, width: ICON_SIDE, height: ICON_SIDE }),
        // Linux shells find the launcher of the window, and with it the icon, by this id: the installer names its
        // desktop file `pl.taco.editor.desktop` and sets `StartupWMClass=pl.taco.editor`. It is the id of the Android app too.
        app_id: Some("pl.taco.editor".to_owned()),
        ..Options::default()
    }
}

/// Runs the editor on the desktop until the window closes.
#[cfg(not(target_os = "android"))]
pub fn run() {
    if let Some(dir) = config_dir() {
        logfile::init(&dir);
    }
    let launch = Launch::from_args(std::env::args().skip(1), config_dir());
    if let Err(e) = taco_platform_desktop::run(new_app(false, launch), options()) {
        log::error!("{e}");
        eprintln!("{e}");
    }
}

/// The folders to open on Android: the workspace folder of the app (created here, in the app's
/// external files folder, where `adb push` can reach it), after the folder named by the intent
/// extra `folder` when there is one:
/// `adb shell am start -S -n pl.taco.editor/.MainActivity --es folder /sdcard/Android/data/pl.taco.editor/files/project`.
#[cfg(target_os = "android")]
pub fn android_launch(app: &taco_platform_android::AndroidApp) -> Launch {
    taco_platform_android::init_logger();
    taco_platform_android::install_device_names(app);
    taco_platform_android::install_machine_id(app);
    let dir = |p: Option<std::path::PathBuf>| p.unwrap_or_else(|| PathBuf::from("."));
    let workspace = dir(app.external_data_path().map(|p| p.to_path_buf())).join("workspace");
    if let Err(e) = std::fs::create_dir_all(&workspace) {
        log::error!("{}: {e}", workspace.display());
    }
    // The settings, the identity and the session's keys live in the app's private folder. The intent
    // extra `config` moves them to a folder `adb` can reach, which is how the device checks put the
    // machine settings and read the pairing code (never for a device in daily use).
    let config = taco_platform_android::intent_extra(app, "config")
        .map(PathBuf::from)
        .unwrap_or_else(|| dir(app.internal_data_path().map(|p| p.to_path_buf())));
    let mut folders = Vec::new();
    match taco_platform_android::intent_extra(app, "folder") {
        Some(f) if std::path::Path::new(&f).is_dir() => folders.push(PathBuf::from(f)),
        Some(f) => log::error!("the intent asks for {f}, which is not a folder this app can read"),
        None => {}
    }
    // Like the desktop: without a request the workspace folders opened last, and the app's own
    // workspace folder when there is none (or next to the requested one, which is what the device checks rely on).
    let mut multi_root = false;
    if folders.is_empty() {
        let machine = config.join("machine.toml");
        let saved = taco_app::recent::Recents::load(&machine).last_workspace_existing();
        if saved.is_empty() {
            folders.push(workspace);
        } else {
            multi_root = saved.len() > 1;
            folders.extend(saved);
        }
    } else if std::fs::canonicalize(&folders[0]).ok() != std::fs::canonicalize(&workspace).ok() {
        folders.push(workspace);
    }
    let automation = taco_platform_android::intent_extra(app, "automation")
        .map(|a| (a, taco_platform_android::intent_extra(app, "automation_token")));
    Launch {
        folders,
        multi_root,
        host: HostPaths {
            group: Some(config.join("group.toml")),
            machine: Some(config.join("machine.toml")),
            identity: Some(config.join("node")),
        },
        automation,
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
fn android_main(app: taco_platform_android::AndroidApp) {
    let launch = android_launch(&app);
    if let Err(e) = taco_platform_android::run(app, new_app(true, launch), options()) {
        log::error!("{e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taco-launch-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn remember(config: &std::path::Path, folders: &[&std::path::Path]) {
        let mut recent = taco_app::recent::Recents::new();
        for f in folders.iter().rev() {
            recent.add(f.to_path_buf());
        }
        recent.save(&config.join("machine.toml")).unwrap();
    }

    #[test]
    fn a_file_manager_uri_is_a_path() {
        #[cfg(unix)]
        {
            assert_eq!(path_from_argument("file:///home/me/a%20b"), PathBuf::from("/home/me/a b"));
            assert_eq!(path_from_argument("file://localhost/srv/z%C5%82o"), PathBuf::from("/srv/zło"));
        }
        #[cfg(windows)]
        assert_eq!(path_from_argument("file:///C:/work/a%20b"), PathBuf::from("C:/work/a b"));
        assert_eq!(path_from_argument("plain/dir"), PathBuf::from("plain/dir"));
    }

    #[test]
    fn without_arguments_the_folder_opened_last_is_opened() {
        let config = config("last");
        let (one, two) = (config.join("one"), config.join("two"));
        std::fs::create_dir_all(&one).unwrap();
        std::fs::create_dir_all(&two).unwrap();
        remember(&config, &[&two, &one]);
        let launch = Launch::from_args(std::iter::empty(), Some(config.clone()));
        assert_eq!(launch.folders, [two]);
        // Arguments win, and the current directory is never the answer.
        let launch = Launch::from_args(["x".to_owned()].into_iter(), Some(config.clone()));
        assert_eq!(launch.folders, [PathBuf::from("x")]);
        let _ = std::fs::remove_dir_all(config);
    }

    #[test]
    fn without_arguments_and_without_a_last_folder_nothing_is_opened() {
        let config = config("none");
        assert!(Launch::from_args(std::iter::empty(), Some(config.clone())).folders.is_empty(), "no state file");
        // The newest folder is gone: the window starts empty instead of opening an older one.
        let older = config.join("older");
        std::fs::create_dir_all(&older).unwrap();
        remember(&config, &[&config.join("gone"), &older]);
        assert!(Launch::from_args(std::iter::empty(), Some(config.clone())).folders.is_empty());
        assert!(Launch::from_args(std::iter::empty(), None).folders.is_empty(), "no configuration folder");
        let _ = std::fs::remove_dir_all(config);
    }
}
