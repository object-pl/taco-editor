//! The Android implementation of `taco_platform::Platform`: winit with `android-activity` and
//! GameActivity (not NativeActivity, which handles the soft keyboard and IME poorly), window
//! insets and the clipboard through JNI, the soft keyboard's text model, and TalkBack through
//! AccessKit's Android adapter (enabled in `taco-platform-winit`).
//!
//! Pattern: Adapter. The crate is empty on other systems. The APK build setup is in
//! `apps/gallery/android`; the activity must be a `GameActivity` subclass.
//!
//! What winit 0.30 does not give and how this crate gets it:
//!
//! - Window insets: polled through JNI (`View.getRootWindowInsets`), see [`insets`].
//! - `onPause`: winit swallows the activity callbacks. The host reports `Lifecycle::Paused` when
//!   the window loses focus, which on a phone or tablet is the same moment within a few
//!   milliseconds, and `Lifecycle::Suspended` when the surface goes.
//! - Text events of GameActivity: lost by winit, so [`ime`] reads the keyboard's text buffer.
//! - The camera: a small Java activity (`ScanActivity`) shows the preview and hands the frames to
//!   Rust, which reads the QR code, see [`scan`].
//! - Updates: the system's package installer takes the downloaded APK (`UpdateInstaller`, `UpdateReceiver`), see [`update`].

#![cfg(target_os = "android")]

mod clipboard;
mod fontscale;
mod ime;
mod insets;
mod intent;
mod names;
pub mod scan;
pub mod update;
pub mod webview;

use taco_platform::{
    App, Clipboard, FileWatcher, Insets, Platform, PlatformError, Pty, PtySpec, WebViewCommand, WebViewEvent,
    WebViewSync,
};
pub use taco_platform_winit::winit::platform::android::activity::AndroidApp;
use taco_platform_winit::{NotifyWatcher, Options};

/// The string extra `name` of the intent that started the activity, such as `adb shell am start
/// --es folder /path`.
pub fn intent_extra(app: &AndroidApp, name: &str) -> Option<String> {
    intent::string_extra(app, name)
}

/// Hands the system's names for this device (device name, Bluetooth name, make and model) to
/// `taco_pair::naming`, which chooses the name of this device in the group. Call it before the group
/// is created, joined or the node starts.
pub fn install_device_names(app: &AndroidApp) {
    taco_pair::naming::install(Box::new(names::read(app)));
}

/// Hands `Settings.Secure.ANDROID_ID` to `taco_pair::machine`, which turns it into the hint that lets
/// another device of the group recognize this one when it joins again with a new device key. Call it
/// next to [`install_device_names`].
pub fn install_machine_id(app: &AndroidApp) {
    struct AndroidId(Option<String>);
    impl taco_pair::machine::SystemMachine for AndroidId {
        fn machine_id(&self) -> Option<String> {
            self.0.clone()
        }
    }
    taco_pair::machine::install(Box::new(AndroidId(names::android_id(app))));
}

/// Sends `log` to logcat. Idempotent; `run` calls it too, call it earlier to log from `android_main`
/// before the loop starts.
pub fn init_logger() {
    android_logger::init_once(
        android_logger::Config::default()
            .with_max_level(log::LevelFilter::Info)
            .with_filter(android_logger::FilterBuilder::new().parse(LOG_FILTER).build()),
    );
}

/// Taco and the app at `info`; the networking stack (iroh, QUIC, relay, DNS) only from `warn`, because at
/// `info` it logs a line for every packet it sends.
const LOG_FILTER: &str = "info,iroh=warn,iroh_base=warn,iroh_relay=warn,iroh_dns=warn,iroh_metrics=warn,noq=warn,noq_proto=warn,noq_udp=warn,quinn=warn,quinn_proto=warn,netwatch=warn,portmapper=warn,hickory_proto=warn,hickory_resolver=warn,rustls=warn,n0_future=warn,reqwest=warn,hyper=warn,hyper_util=warn,h2=warn,tokio_tungstenite=warn,tungstenite=warn,swarm_discovery=warn,mainline=warn,pkarr=warn";

pub struct AndroidPlatform {
    app: AndroidApp,
    clipboard: clipboard::AndroidClipboard,
    ime: ime::ImeSync,
    webview: webview::AndroidWebView,
}

impl AndroidPlatform {
    pub fn new(app: AndroidApp) -> AndroidPlatform {
        use taco_platform_winit::winit::platform::android::activity::input::{ImeOptions, InputType, TextInputAction};
        // The text area needs Enter, so the keyboard must be multi-line without an action key.
        app.set_ime_editor_info(
            InputType::TYPE_CLASS_TEXT | InputType::TYPE_TEXT_FLAG_MULTI_LINE,
            TextInputAction::None,
            ImeOptions::IME_FLAG_NO_ENTER_ACTION,
        );
        AndroidPlatform {
            clipboard: clipboard::AndroidClipboard::new(&app),
            app,
            ime: ime::ImeSync::default(),
            webview: webview::AndroidWebView::default(),
        }
    }
}

impl Platform for AndroidPlatform {
    fn name(&self) -> &'static str {
        "android"
    }

    fn clipboard(&mut self) -> &mut dyn Clipboard {
        &mut self.clipboard
    }

    fn file_watcher(&mut self) -> Result<Box<dyn FileWatcher>, PlatformError> {
        Ok(Box::new(NotifyWatcher::new()?))
    }

    fn folder_roots(&self) -> Vec<std::path::PathBuf> {
        // The app's files folder is where `adb push` puts projects; shared storage is readable only
        // when the person gave the app access to all files, and is listed when it can be read.
        let mut roots = Vec::new();
        if let Some(p) = self.app.external_data_path() {
            roots.push(p.to_path_buf());
        }
        let shared = std::path::PathBuf::from("/sdcard");
        if std::fs::read_dir(&shared).is_ok_and(|mut d| d.next().is_some()) {
            roots.push(shared);
        }
        roots
    }

    fn has_pty(&self) -> bool {
        false
    }

    fn spawn_pty(&mut self, _spec: &PtySpec) -> Result<Box<dyn Pty>, PlatformError> {
        // Builds and tests run on a node, not on the tablet (spec 2, stage 1).
        Err(PlatformError::unsupported("a PTY", "Android"))
    }

    fn text_scale(&mut self) -> f32 {
        match fontscale::read(&self.app) {
            Ok(s) => fontscale::clamp(s),
            Err(e) => {
                log::warn!("font scale: {e}");
                1.0
            }
        }
    }

    fn insets(&mut self, scale: f32) -> Insets {
        match insets::read(&self.app, scale) {
            Ok(i) => i,
            Err(e) => {
                log::warn!("insets: {e}");
                Insets::default()
            }
        }
    }

    fn can_scan_qr(&self) -> bool {
        true
    }

    fn scan_qr(&mut self) -> Result<std::sync::mpsc::Receiver<taco_platform::QrScan>, PlatformError> {
        scan::start(&self.app)
    }

    fn network_is_metered(&mut self) -> bool {
        update::metered(&self.app)
    }

    fn can_install_packages(&self) -> bool {
        true
    }

    fn install_permitted(&mut self) -> bool {
        update::permitted(&self.app)
    }

    fn open_install_settings(&mut self) -> Result<(), PlatformError> {
        update::open_settings(&self.app)
    }

    fn install_package(
        &mut self,
        file: &std::path::Path,
    ) -> Result<std::sync::mpsc::Receiver<taco_platform::InstallOutcome>, PlatformError> {
        update::install(&self.app, file)
    }

    fn sync_ime(&mut self, client: &mut dyn taco_platform::ImeClient) {
        self.ime.sync(&self.app, client);
    }

    fn has_webview(&self) -> bool {
        true
    }

    fn webview_sync(&mut self, state: WebViewSync) {
        self.webview.sync(&self.app, state);
    }

    fn webview_command(&mut self, cmd: WebViewCommand) -> Result<(), PlatformError> {
        self.webview.command(&self.app, cmd)
    }

    fn webview_poll(&mut self) -> Vec<WebViewEvent> {
        self.webview.poll()
    }

    fn open_external_url(&mut self, url: &str) -> Result<(), PlatformError> {
        self.webview.open_external(&self.app, url)
    }
}

/// Runs `app` on the activity until it finishes. Call it from `android_main`.
pub fn run(android: AndroidApp, app: impl App + 'static, options: Options) -> Result<(), PlatformError> {
    use taco_platform_winit::UserEvent;
    use taco_platform_winit::winit::event_loop::EventLoop;
    use taco_platform_winit::winit::platform::android::EventLoopBuilderExtAndroid;

    init_logger();
    let event_loop = EventLoop::<UserEvent>::with_user_event()
        .with_android_app(android.clone())
        .build()
        .map_err(|e| PlatformError(e.to_string()))?;
    taco_platform_winit::run(event_loop, AndroidPlatform::new(android), app, options)
}
