//! The host side of the endpoint: [`Hosted`] wraps the editor's `UiShell` as a platform `App`,
//! takes the requests the socket threads queued and answers them on the UI thread, between
//! frames. With no server it passes everything through.
//!
//! Input requests (`action`, `key`, `text`) go through the same `Event` path as a real window,
//! then the answer waits [`SETTLE_FRAMES`] frames, so the next request sees the state the
//! application settled in. Read requests (`tree`, `status`, `screenshot`) are answered after a
//! frame, one request at a time, in the order they arrived.
//!
//! The host loop only runs frames when something changed, so with a server on `Hosted` wakes the
//! loop every [`POLL_SECONDS`] to look at the queue. The look is one atomic load: a frame runs only
//! when a request is waiting. (A frame per look cost a window with a long agent chat 33 frames a
//! second and ~90% of a core while nothing happened.) A window that is minimised may not be
//! redrawn by the system; the endpoint then answers when it is shown again.

use std::cell::Cell;

use std::collections::{HashMap, VecDeque};

use accesskit::{Action, ActionRequest, NodeId, TreeId};
use taco_platform::{App, Context, Event, ImeClient, UiShell};
pub use taco_render::Renderer;
use taco_render::{Color, Rect, Scene};
use taco_ui::{Button, Keystroke, Modifiers, TextInput, Ui};

use crate::protocol::{
    ActionKind, Hello, NodeInfo, Request, Response, Screenshot, StatusEntry, StatusLog, Target, TreeSnapshot,
};
use crate::server::{Config, Job, Server};

/// Frames an input request waits before it is answered.
pub const SETTLE_FRAMES: u8 = 4;
/// How often an idle host looks at the request queue.
pub const POLL_SECONDS: f64 = 0.03;
/// Status messages kept for the `status` request.
const STATUS_KEPT: usize = 500;

struct Settling {
    job: Job,
    frames: u8,
    /// What the answer carries once the frames have run: the result of the request.
    result: serde_json::Value,
}

pub struct Hosted {
    shell: UiShell,
    server: Option<Server>,
    queue: VecDeque<Job>,
    settling: Option<Settling>,
    status: VecDeque<StatusEntry>,
    status_seq: u64,
    last_status: Option<String>,
    renderer: Option<Renderer>,
    now: f64,
    /// When the loop looks at the request queue next. A `Cell`, because the look happens in
    /// `needs_frame`, which has only `&self`.
    poll_due: Cell<f64>,
    size: (u32, u32),
    scale: f32,
}

impl Hosted {
    /// Starts the endpoint when `config` is given. A socket that cannot be bound is reported and
    /// the editor runs without it.
    pub fn new(shell: UiShell, config: Option<Config>) -> Hosted {
        let server = config.and_then(|c| match Server::bind(&c) {
            Ok(s) => {
                // stderr for a launcher that reads the process output, the log for the rest.
                log::info!("{}", s.announce());
                eprintln!("{}", s.announce());
                Some(s)
            }
            Err(e) => {
                log::error!("automation endpoint: {e}");
                eprintln!("automation endpoint: {e}");
                None
            }
        });
        Hosted {
            shell,
            server,
            queue: VecDeque::new(),
            settling: None,
            status: VecDeque::new(),
            status_seq: 0,
            last_status: None,
            renderer: None,
            now: 0.0,
            poll_due: Cell::new(0.0),
            size: (0, 0),
            scale: 1.0,
        }
    }

    pub fn server(&self) -> Option<&Server> {
        self.server.as_ref()
    }

    pub fn shell(&self) -> &UiShell {
        &self.shell
    }

    fn snapshot(&self) -> (TreeSnapshot, Option<String>) {
        snapshot(&self.shell.ui)
    }

    /// The periodic look at the queue: `true` when a request waits. Moves the next look on, so the
    /// loop sleeps until then instead of spinning on a time in the past.
    fn look_at_queue(&self, server: &Server, now: f64) -> bool {
        if now >= self.poll_due.get() {
            self.poll_due.set(now + POLL_SECONDS);
        }
        server.has_waiting()
    }

    fn record_status(&mut self, status: Option<String>) {
        if status.is_some() && status != self.last_status {
            self.status_seq += 1;
            let text = status.clone().unwrap_or_default();
            self.status.push_back(StatusEntry { seq: self.status_seq, text });
            while self.status.len() > STATUS_KEPT {
                self.status.pop_front();
            }
            self.last_status = status;
        }
    }

    /// Applies an input request through the host's event path. `Err` answers at once.
    fn apply(&mut self, cx: &mut Context<'_>, request: &Request) -> Result<serde_json::Value, String> {
        apply_input(&mut self.shell, cx, request)
    }

    fn read(&mut self, request: &Request) -> Response {
        match request {
            Request::Hello => ok(&Hello {
                program: "taco".into(),
                platform: std::env::consts::OS.into(),
                width: self.size.0,
                height: self.size.1,
            }),
            Request::Tree => ok(&self.snapshot().0),
            Request::Status { since } => {
                let entries: Vec<StatusEntry> = self.status.iter().filter(|e| e.seq > *since).cloned().collect();
                ok(&StatusLog { entries, last: self.status_seq })
            }
            Request::Screenshot => match self.screenshot() {
                Ok(s) => ok(&s),
                Err(e) => Response::err(e),
            },
            _ => Response::err("not a read request"),
        }
    }

    fn screenshot(&mut self) -> Result<Screenshot, String> {
        let (scene, clear) = self.shell.scene();
        render_png(&mut self.renderer, scene, clear, self.size, self.scale)
    }
}

pub fn snapshot(ui: &Ui) -> (TreeSnapshot, Option<String>) {
    let tree = ui.accessibility();
    let update = tree.update();
    let scale = ui.scale() as f64;
    let by_id: HashMap<NodeId, &accesskit::Node> = update.nodes.iter().map(|(i, n)| (*i, n)).collect();
    let root = update.tree.as_ref().map_or(NodeId(1), |t| t.root);
    let mut nodes = Vec::with_capacity(update.nodes.len());
    let mut stack = vec![(root, 0usize)];
    while let Some((id, depth)) = stack.pop() {
        let Some(n) = by_id.get(&id) else { continue };
        let a = tree.node(id);
        // A text area has no value of its own: its text is its runs. `value` is the caret line.
        let text = a.and_then(|a| a.text());
        let caret_line = a.filter(|_| text.is_some()).and_then(|a| a.caret_line());
        nodes.push(NodeInfo {
            id: format!("{:x}", id.0),
            depth,
            role: format!("{:?}", n.role()),
            label: n.label().map(str::to_owned),
            value: n.value().map(str::to_owned).or(caret_line),
            focused: id == update.focus,
            selected: n.is_selected(),
            expanded: n.is_expanded(),
            toggled: n.toggled().map(|t| format!("{t:?}").to_lowercase()),
            disabled: n.is_disabled(),
            bounds: n.bounds().map(|b| [b.x0, b.y0, b.x1, b.y1]),
            description: n.description().map(str::to_owned),
            live: n.live().and_then(|l| match l {
                accesskit::Live::Off => None,
                accesskit::Live::Polite => Some("polite".to_owned()),
                accesskit::Live::Assertive => Some("assertive".to_owned()),
            }),
            read_only: n.is_read_only(),
            modal: n.is_modal(),
            actions: tree.actions_of(id).into_iter().map(str::to_owned).collect(),
            selection: a.filter(|_| text.is_some()).and_then(|a| a.text_selection_offsets()).map(|(x, y)| [x, y]),
            column: a.filter(|_| text.is_some()).and_then(|a| a.caret_column()),
            text,
        });
        for &c in n.children().iter().rev() {
            stack.push((c, depth + 1));
        }
    }
    let status = nodes.iter().find(|n| n.role == "Status").and_then(|n| n.value.clone());
    (TreeSnapshot { nodes, focus: format!("{:x}", update.focus.0), scale }, status)
}

/// Applies an input request (`key`, `text`, `action`) through the event path of a real window.
/// `Ok` is the value of the answer (null for most), `Err` the text of an error answer.
pub fn apply_input(shell: &mut UiShell, cx: &mut Context<'_>, request: &Request) -> Result<serde_json::Value, String> {
    match request {
        Request::Key { keys } => {
            let keystroke = Keystroke::parse(keys).map_err(|e| format!("key {keys:?}: {e}"))?;
            shell.event(cx, Event::Key { keystroke, text: None });
        }
        Request::Text { text } => shell.event(cx, Event::Text(TextInput::Insert(text.clone()))),
        Request::Action { target, kind } => {
            let (tree, _) = snapshot(&shell.ui);
            let node = tree.resolve(target).ok_or_else(|| format!("no node matches {}", describe(target)))?;
            match kind {
                ActionKind::Click => {
                    let b = node.bounds.ok_or("the node has no bounds")?;
                    let (x, y) = (((b[0] + b[2]) / 2.0 / tree.scale) as f32, ((b[1] + b[3]) / 2.0 / tree.scale) as f32);
                    let mods = Modifiers::NONE;
                    shell.event(cx, Event::PointerMove { x, y, mods });
                    shell.event(cx, Event::PointerDown { x, y, button: Button::Primary, mods });
                    shell.event(cx, Event::PointerUp { x, y, button: Button::Primary, mods });
                }
                ActionKind::Focus | ActionKind::Activate => {
                    let id = u64::from_str_radix(&node.id, 16).map_err(|e| e.to_string())?;
                    let (action, verb) = match kind {
                        ActionKind::Focus => (Action::Focus, "take focus"),
                        _ => (Action::Click, "be clicked"),
                    };
                    let request =
                        ActionRequest { action, target_tree: TreeId::ROOT, target_node: NodeId(id), data: None };
                    if !shell.ui.accessibility_action(&request) {
                        return Err(format!("{} cannot {verb}", describe(target)));
                    }
                }
            }
        }
        Request::Traverse { unit, forward, extend } => {
            let moved = crate::reader::traverse(&mut shell.ui, *unit, *forward, *extend)?;
            return Ok(serde_json::to_value(moved).unwrap_or(serde_json::Value::Null));
        }
        _ => return Err("not an input request".into()),
    }
    Ok(serde_json::Value::Null)
}

/// Draws a scene offscreen and encodes the frame as PNG. The renderer is created on first use, so
/// a program that never takes a screenshot never asks for a GPU.
pub fn render_png(
    renderer: &mut Option<Renderer>,
    scene: &Scene,
    clear: Color,
    size: (u32, u32),
    scale: f32,
) -> Result<Screenshot, String> {
    use base64::Engine;
    if renderer.is_none() {
        *renderer = Some(Renderer::headless().map_err(|e| format!("no GPU for a screenshot: {e}"))?);
    }
    let img = renderer
        .as_mut()
        .expect("created above")
        .render_to_image(scene, size, scale, clear)
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, img.width, img.height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header().and_then(|mut w| w.write_image_data(&img.pixels)).map_err(|e| e.to_string())?;
    }
    Ok(Screenshot {
        width: img.width,
        height: img.height,
        png_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

fn ok<T: serde::Serialize>(value: &T) -> Response {
    Response::ok(serde_json::to_value(value).unwrap_or(serde_json::Value::Null))
}

fn describe(t: &Target) -> String {
    match (&t.id, &t.role, &t.label) {
        (Some(id), _, _) => format!("id {id}"),
        (None, r, l) => format!("role {:?} label {:?}", r.as_deref().unwrap_or("*"), l.as_deref().unwrap_or("*")),
    }
}

fn is_input(r: &Request) -> bool {
    matches!(r, Request::Key { .. } | Request::Text { .. } | Request::Action { .. } | Request::Traverse { .. })
}

impl App for Hosted {
    fn event(&mut self, cx: &mut Context<'_>, event: Event) {
        self.now = cx.now;
        self.shell.event(cx, event);
    }

    fn frame(&mut self, cx: &mut Context<'_>) {
        self.now = cx.now;
        self.poll_due.set(cx.now + POLL_SECONDS);
        self.size = cx.window.size();
        self.scale = cx.window.scale();

        // The next request, unless an input request is still settling.
        let mut reading = None;
        let mut next_input = None;
        if self.settling.is_none() {
            if let Some(server) = &self.server {
                while let Some(job) = server.try_next() {
                    self.queue.push_back(job);
                }
            }
            if let Some(job) = self.queue.pop_front() {
                if is_input(&job.request) {
                    match self.apply(cx, &job.request) {
                        Ok(result) => next_input = Some((job, result)),
                        Err(e) => job.respond(Response::err(e)),
                    }
                } else {
                    reading = Some(job);
                }
            }
        }

        self.shell.frame(cx);
        let (_, status) = self.snapshot();
        self.record_status(status);

        if let Some((job, result)) = next_input {
            self.settling = Some(Settling { job, frames: SETTLE_FRAMES, result });
        } else if let Some(mut s) = self.settling.take() {
            s.frames -= 1;
            if s.frames == 0 {
                s.job.respond(Response::ok(s.result));
            } else {
                self.settling = Some(s);
            }
        }
        if let Some(job) = reading {
            let answer = self.read(&job.request);
            job.respond(answer);
        }
    }

    fn scene(&self) -> (&Scene, Color) {
        self.shell.scene()
    }

    fn needs_frame(&self, now: f64) -> bool {
        self.shell.needs_frame(now)
            || self.settling.is_some()
            || !self.queue.is_empty()
            || self.server.as_ref().is_some_and(|s| self.look_at_queue(s, now))
    }

    fn next_frame_at(&self) -> Option<f64> {
        let own = self.server.is_some().then(|| self.poll_due.get().max(self.now));
        match (self.shell.next_frame_at(), own) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn text_input_area(&self) -> Option<Rect> {
        self.shell.text_input_area()
    }

    fn accessibility(&self) -> accesskit::TreeUpdate {
        self.shell.accessibility()
    }

    fn ime(&mut self) -> &mut dyn ImeClient {
        self.shell.ime()
    }
}
