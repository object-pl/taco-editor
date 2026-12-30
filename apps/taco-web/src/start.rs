//! The start of the page: identity, pairing, the connection to the node, the tree, the editor.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use taco_app::{App, HostPaths, WorkspaceSpec};
use taco_identity::{DeviceKey, GroupState, PairingOffer};
use taco_net::join::{PAIR_ALPN, join};
use taco_net::lsp::LSP_ALPN;
use taco_net::{
    Compressed, IrohTransport, MirrorWorkspace, NetConfig, Node, PeerAddr, Reconnecting, RelayChoice, RelayOnly,
    WORKSPACE_ALPN, WorkspaceClient,
};
use taco_node::Workspace;
use taco_platform::UiShell;
use taco_platform_web::{WebHandle, WebOptions, WebPlatform};
use taco_ui::{Cx, Theme, ThemeExt, Ui};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use web_sys::HtmlCanvasElement;

use crate::lsp::{self, Phase, Shared, WebLsp};
use crate::page::{self, ask_for_code, fetch_bytes, set_fact, set_phase, storage};
use crate::store;

/// The wire to a service of the node: compressed, one retry, through the relay.
type Wire = Reconnecting<Compressed<IrohTransport<RelayOnly>>>;

fn wire(node: &Node, alpn: &'static [u8]) -> Wire {
    Reconnecting::new(Compressed(node.transport(alpn, RelayOnly)), 2, Duration::from_millis(100))
}

/// The fonts of the design system, fetched next to the bundle (Phosphor is inside the app).
const FONTS: &[&str] = &[
    "fonts/IBMPlexSans-Variable.ttf",
    "fonts/IBMPlexMono-Regular.ttf",
    "fonts/IBMPlexMono-Medium.ttf",
    "fonts/IBMPlexMono-SemiBold.ttf",
    "fonts/IBMPlexMono-Bold.ttf",
    "fonts/IBMPlexMono-Italic.ttf",
];

fn diagnostics() {
    std::panic::set_hook(Box::new(|info| {
        let text = format!("taco panicked: {info}");
        web_sys::console::error_1(&text.clone().into());
        set_phase("failed", &text);
    }));
    struct Console;
    impl log::Log for Console {
        fn enabled(&self, m: &log::Metadata<'_>) -> bool {
            m.level() <= log::Level::Info
        }

        fn log(&self, r: &log::Record<'_>) {
            if self.enabled(r.metadata()) {
                let line = format!("{} {}", r.level(), r.args());
                match r.level() {
                    log::Level::Error => web_sys::console::error_1(&line.into()),
                    log::Level::Warn => web_sys::console::warn_1(&line.into()),
                    _ => web_sys::console::log_1(&line.into()),
                }
            }
        }

        fn flush(&self) {}
    }
    static CONSOLE: Console = Console;
    let _ = log::set_logger(&CONSOLE);
    log::set_max_level(log::LevelFilter::Info);
}

fn load_device() -> Result<DeviceKey, String> {
    let storage = storage()?;
    if let Some(secret) = storage.get_item(store::KEY_DEVICE).ok().flatten().and_then(|t| store::unhex32(&t)) {
        return Ok(DeviceKey::from_secret_bytes(secret));
    }
    let key = DeviceKey::generate();
    storage
        .set_item(store::KEY_DEVICE, &store::hex(&key.secret_bytes()))
        .map_err(|e| format!("cannot keep the device key: {e:?}"))?;
    Ok(key)
}

/// The node this browser paired with, if it did.
fn load_paired() -> Option<PeerAddr> {
    let storage = storage().ok()?;
    let node = store::decode_node(&storage.get_item(store::KEY_NODE).ok().flatten()?)?;
    // Without the group state the pairing did not finish.
    storage.get_item(store::KEY_GROUP_STATE).ok().flatten()?;
    Some(node)
}

async fn bind(device: &DeviceKey, node: &PeerAddr) -> Result<Node, String> {
    let relay = store::relay_of(node)
        .ok_or("the pairing code names no relay, and a browser reaches a node only through one")?
        .to_owned();
    let config = NetConfig::default().with_relay(RelayChoice::Own(vec![relay]));
    Node::bind(device, &config).await.map_err(|e| e.to_string())
}

/// Joins the group with a pairing code and keeps what the node granted.
async fn pair(device: &DeviceKey, code: &str) -> Result<PeerAddr, String> {
    let offer = PairingOffer::decode(code).map_err(|e| format!("this is not a pairing code ({e})"))?;
    let node = PeerAddr::from_hints(offer.introducer, &offer.hints);
    let net = bind(device, &node).await?;
    let transport = net.transport(PAIR_ALPN, RelayOnly);
    let state: GroupState = join(&transport, &offer, device, "browser").await.map_err(|e| e.to_string())?;
    let storage = storage()?;
    let set = |key: &str, value: &str| storage.set_item(key, value).map_err(|e| format!("cannot keep {key}: {e:?}"));
    // A group key of a version before round ten has no use any more.
    let _ = storage.remove_item(store::KEY_GROUP_KEY_OLD);
    set(store::KEY_GROUP_STATE, &store::hex(&state.to_bytes().map_err(|e| e.to_string())?))?;
    set(store::KEY_NODE, &store::encode_node(&node))?;
    net.close().await;
    Ok(node)
}

async fn load_fonts() -> Vec<Vec<u8>> {
    let mut fonts = Vec::new();
    for url in FONTS {
        match fetch_bytes(url).await {
            Ok(bytes) => fonts.push(bytes),
            Err(e) => log::warn!("font not loaded: {e}"),
        }
    }
    fonts
}

fn fail(message: String) -> JsValue {
    log::error!("{message}");
    set_phase("failed", &message);
    JsValue::from_str(&message)
}

/// Starts Taco on the canvas with the given id.
#[wasm_bindgen]
pub async fn start(canvas_id: String) -> Result<(), JsValue> {
    diagnostics();
    let canvas: HtmlCanvasElement = page::document()
        .get_element_by_id(&canvas_id)
        .ok_or_else(|| fail(format!("no canvas with id `{canvas_id}`")))?
        .dyn_into()
        .map_err(|_| fail(format!("`{canvas_id}` is not a canvas")))?;

    let device = load_device().map_err(fail)?;
    set_fact("device", &device.id().short());
    let node_addr = match load_paired() {
        Some(addr) => addr,
        None => {
            let mut note = None;
            // A link that carries the code (`?code=taco-pair:1:...`, from a QR code or a message) pairs
            // without typing. The code works once and leaves the address bar at once.
            let mut from_link = page::take_code_from_url();
            loop {
                let code = match from_link.take() {
                    Some(code) => code,
                    None => {
                        set_phase("pairing", "waiting for a pairing code");
                        ask_for_code(note.as_deref()).await?
                    }
                };
                set_phase("connecting", "pairing with the node");
                match pair(&device, &code).await {
                    Ok(addr) => break addr,
                    Err(e) => note = Some(e),
                }
            }
        }
    };

    set_phase("connecting", "connecting to the node");
    let net = bind(&device, &node_addr).await.map_err(fail)?;
    let client = Arc::new(WorkspaceClient::new(Arc::new(wire(&net, WORKSPACE_ALPN)), node_addr.clone()));
    let project = client.info().await.map_err(|e| fail(format!("the node did not answer: {e}")))?;
    set_fact("project", &project);
    set_phase("loading", "loading the project");
    let mirror = MirrorWorkspace::load(&*client).await.map_err(|e| fail(format!("the project did not load: {e}")))?;
    let fonts = load_fonts().await;
    set_fact("fonts", &fonts.len().to_string());
    let has_cargo = mirror.is_dir(std::path::Path::new("")) && mirror.read(std::path::Path::new("Cargo.toml")).is_ok();

    // The editor.
    let mut cx = Cx::new(Theme::dark().with_touch(page::pointer_is_coarse()));
    for font in fonts {
        cx.text.register_font(font);
    }
    let spec = WorkspaceSpec::remote(project.clone(), Rc::new(mirror.clone()));
    let app = Rc::new(RefCell::new(App::new(&mut cx, vec![spec], HostPaths::default())));
    let ui = Ui::new(cx, taco_app::commands::keymap(), "Taco");

    // Things the frame hook needs that exist only after the host has started.
    let handle: Rc<RefCell<Option<WebHandle>>> = Rc::default();
    let lsp_shared = Shared::new();
    let web_lsp: Rc<RefCell<Option<WebLsp>>> =
        Rc::new(RefCell::new(has_cargo.then(|| WebLsp::new(lsp_shared.clone()))));
    let flushing = Rc::new(Cell::new(false));

    let (for_view, for_editor, for_lifecycle, for_services, for_post, for_save) =
        (app.clone(), app.clone(), app.clone(), app.clone(), app.clone(), app.clone());
    let services = {
        let (mirror, client, handle, web_lsp, flushing) =
            (mirror.clone(), client.clone(), handle.clone(), web_lsp.clone(), flushing.clone());
        move |cx: &mut Cx, platform: &mut dyn taco_platform::Platform| {
            let mut app = for_services.borrow_mut();
            app.service(cx, platform);
            if let Some(lsp) = web_lsp.borrow_mut().as_mut() {
                let before = lsp.phase().clone();
                lsp.poll(&mut app, cx);
                if *lsp.phase() != before {
                    set_fact("lsp", &describe(lsp.phase()));
                }
                set_fact("problems", &lsp.problem_count().to_string());
            }
            if mirror.pending() > 0 && !flushing.get() {
                flushing.set(true);
                set_fact("sync", "writing");
                let (mirror, client, handle, flushing) =
                    (mirror.clone(), client.clone(), handle.clone(), flushing.clone());
                wasm_bindgen_futures::spawn_local(async move {
                    match mirror.flush(&*client).await {
                        Ok(_) => set_fact("sync", "saved"),
                        Err(e) => {
                            log::warn!("writing to the node failed: {e}");
                            set_fact("sync", &format!("failed: {e}"));
                            n0_future::time::sleep(Duration::from_secs(2)).await;
                        }
                    }
                    flushing.set(false);
                    if let Some(h) = handle.borrow().as_ref() {
                        h.wake();
                    }
                });
            }
        }
    };
    let shell = UiShell::new(ui, move |cx| for_view.borrow_mut().view(cx))
        .with_editor_finder(move |cx| for_editor.borrow().focused_editor(cx))
        .with_lifecycle_hook(move |l| for_lifecycle.borrow_mut().lifecycle(l))
        .with_save_hook(move |cx, moment| for_save.borrow_mut().save_moment(cx, moment))
        .with_services(services)
        .with_post_frame(move |cx, platform, scale, overlay| {
            for_post.borrow_mut().sync_webview(cx, platform, scale, overlay)
        });

    let started = taco_platform_web::start(canvas, WebPlatform::new(), Box::new(shell), WebOptions::default())
        .await
        .map_err(|e| fail(format!("the page cannot draw: {e}")))?;
    *handle.borrow_mut() = Some(started.clone());

    if has_cargo {
        set_fact("lsp", "starting");
        let lsp_wire = Rc::new(wire(&net, LSP_ALPN));
        let wake = started.clone();
        wasm_bindgen_futures::spawn_local(lsp::run_pump(lsp_wire, node_addr, project, lsp_shared, move || wake.wake()));
    }
    set_phase("ready", "the session is open");
    started.wake();
    Ok(())
}

fn describe(phase: &Phase) -> String {
    match phase {
        Phase::Starting => "starting".to_owned(),
        Phase::Ready => "ready".to_owned(),
        Phase::Failed(why) => format!("failed: {why}"),
    }
}
