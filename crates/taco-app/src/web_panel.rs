//! Embedded Web / Video panel (`Panel::Web`) and agent URL proposal cards (`docs/agent-present.md` §2).
//!
//! Keeps all Web panel state, proposal cards in the agent chat, Taco's unforgeable address bar and
//! controls, overlay occlusion detection, placeholder rendering, and `Platform` webview sync in one
//! platform-free module.

use std::rc::Rc;

use taco_platform::{Platform, WebViewCommand, WebViewEvent, WebViewSync, split_display_url, validate_http_url};
use taco_ui::tokens::layout;
use taco_ui::widgets::{ButtonKind, InputHooks, InputState, PanelHeader, button, icon_button, input};
use taco_ui::{Access, Cx, Element, Entity, Id, Role, div, text};

use crate::app::{App, Msg, ids, send};
use crate::icons::{ExtraIcon, Icon, SIZE_SMALL, extra_icon_sized, icon_sized};
use crate::panels::Panel;
use crate::settings::AgentOpenPages;

/// Maximum URL proposals retained in memory across agents.
const MAX_PROPOSALS: usize = 64;

/// Messages handled by the Web panel module.
#[derive(Clone, Debug)]
pub enum WebMsg {
    /// Open a proposed URL inside `Panel::Web` (after user click in `ask` mode).
    OpenProposal { node: String, agent: String, id: String },
    /// Dismiss a proposal card from the agent's chat.
    DismissProposal { node: String, agent: String, id: String },
    /// Close the currently loaded page in `Panel::Web` (keeps history cleared and destroys webview).
    ClosePage,
    /// Navigate back inside the embedded webview.
    Back,
    /// Reload the current page inside the embedded webview.
    Reload,
    /// Open an `http(s)` URL in the user's external browser.
    OpenExternal(String),
    /// Dismiss the blocked-popup banner in the Web panel.
    DismissNotice,
    /// Navigate to a URL typed by the user in the Web address field.
    NavigateAddress(String),
    /// Restore the Web address field to the currently loaded URL (Escape).
    ResetAddress,
}

/// Returns whether `raw` explicitly specifies a URI scheme (e.g. `https://`, `javascript:`,
/// `file:///`, `ftp://`) rather than a bare `host` or `host:port/path`.
fn has_explicit_scheme(raw: &str) -> bool {
    if raw.contains("://") {
        return true;
    }
    let Some((before, after)) = raw.split_once(':') else { return false };
    let valid_scheme = !before.is_empty()
        && before.as_bytes()[0].is_ascii_alphabetic()
        && before.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
    if !valid_scheme {
        return false;
    }
    let port_part = after.split(['/', '?', '#']).next().unwrap_or("");
    let looks_like_port = !port_part.is_empty() && port_part.bytes().all(|b| b.is_ascii_digit());
    !looks_like_port
}

/// Normalizes and validates a URL typed by the user: bare hostnames like `example.com` get
/// `https://` prepended; only `http://` and `https://` URLs pass [`validate_http_url`].
pub fn normalize_typed_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || has_explicit_scheme(trimmed) {
        validate_http_url(trimmed)
    } else {
        validate_http_url(&format!("https://{trimmed}"))
    }
}

/// One URL proposed by an agent via `taco_propose_url`.
#[derive(Clone, Debug)]
pub struct UrlProposal {
    pub id: String,
    pub node: String,
    pub agent: String,
    pub url: String,
    pub title: Option<String>,
    pub reason: Option<String>,
    pub dismissed: bool,
    pub opened: bool,
}

/// Per-application state for `Panel::Web` and agent URL proposals.
pub(crate) struct WebPanelState {
    pub proposals: Vec<UrlProposal>,
    /// Currently loaded validated `http(s)` URL in `Panel::Web`.
    pub current_url: Option<String>,
    /// Editable address bar input state.
    pub address_input: Entity<InputState>,
    /// Proposal currently shown in `Panel::Web`, if any.
    pub active_proposal_id: Option<String>,
    /// Agent that proposed the currently loaded page (`None` when the user navigated by hand).
    pub active_agent: Option<String>,
    /// Optional title of the currently loaded page.
    pub active_title: Option<String>,
    /// URL of the most recently blocked popup (so the user can open it externally).
    pub blocked_popup: Option<String>,
    /// Last error or blocked-navigation notice.
    pub notice: Option<String>,
    /// Cached `platform.has_webview()` updated on each `App::service` call.
    pub platform_supported: bool,
    /// Commands waiting to be flushed to `Platform::webview_command`.
    pub pending_commands: Vec<WebViewCommand>,
    /// URLs waiting to be handed to `Platform::open_external_url`.
    pub pending_external: Vec<String>,
    /// Overlay currently covering the Web panel (hides native child webview and shows placeholder).
    pub occluded_by: Option<&'static str>,
}

impl WebPanelState {
    pub(crate) fn new(cx: &mut Cx) -> Self {
        Self {
            proposals: Vec::new(),
            current_url: None,
            address_input: cx.new_entity(InputState::new("")),
            active_proposal_id: None,
            active_agent: None,
            active_title: None,
            blocked_popup: None,
            notice: None,
            platform_supported: false,
            pending_commands: Vec::new(),
            pending_external: Vec::new(),
            occluded_by: None,
        }
    }
}

impl App {
    /// Effective page-opening mode on this device.
    ///
    /// When the platform build has no embedded webview backend (such as Linux builds without the
    /// optional LGPL WebKitGTK feature), this degrades cleanly to [`AgentOpenPages::Never`].
    pub fn effective_open_pages(&self) -> AgentOpenPages {
        if !self.web.platform_supported {
            return AgentOpenPages::Never;
        }
        self.settings.agents_open_pages
    }

    /// Currently displayed URL in the Web panel's address bar, if any.
    pub fn web_current_url(&self) -> Option<&str> {
        self.web.current_url.as_deref()
    }

    /// Active (non-dismissed) URL proposals across agents.
    pub fn web_proposals(&self) -> Vec<&UrlProposal> {
        self.web.proposals.iter().filter(|p| !p.dismissed).collect()
    }

    /// Handles a `PresentCommand::ProposeUrl` received from a followed agent.
    pub(crate) fn on_propose_url(&mut self, cx: &mut Cx, mut proposal: UrlProposal) {
        let Ok(url) = validate_http_url(&proposal.url) else {
            self.say(format!("Ignored unsafe URL from {}", proposal.agent));
            return;
        };
        proposal.url = url.clone();
        self.web.proposals.retain(|p| !(p.node == proposal.node && p.agent == proposal.agent && p.id == proposal.id));
        let auto_open = self.effective_open_pages() == AgentOpenPages::Auto;
        proposal.dismissed = false;
        proposal.opened = auto_open;
        let (id, agent, title) = (proposal.id.clone(), proposal.agent.clone(), proposal.title.clone());
        self.web.proposals.push(proposal);
        while self.web.proposals.len() > MAX_PROPOSALS {
            self.web.proposals.remove(0);
        }
        if auto_open {
            self.open_in_web_panel(cx, Some(id), Some(agent), title, url);
        } else {
            self.say(format!("{agent} proposed a web page"));
        }
    }

    /// Offers `url` in `agent`'s chat as a page card that the person opens with a click, whatever
    /// `agents.open_pages` says: the editor's own result (a pull request), not an agent's request.
    pub(crate) fn propose_local_url(&mut self, mut proposal: UrlProposal) -> bool {
        let Ok(url) = validate_http_url(&proposal.url) else {
            self.say(format!("Ignored an unsafe URL for {}", proposal.agent));
            return false;
        };
        proposal.url = url;
        proposal.dismissed = false;
        proposal.opened = false;
        self.web.proposals.retain(|p| !(p.node == proposal.node && p.agent == proposal.agent && p.id == proposal.id));
        self.web.proposals.push(proposal);
        while self.web.proposals.len() > MAX_PROPOSALS {
            self.web.proposals.remove(0);
        }
        true
    }

    /// Removes proposals (and closes an agent's active web page) on `taco_clear` / Dismiss marks.
    pub(crate) fn clear_agent_web_proposals(&mut self, cx: &mut Cx, node: &str, agent: &str, id: Option<&str>) {
        match id {
            Some(target_id) => {
                self.web.proposals.retain(|p| !(p.node == node && p.agent == agent && p.id == target_id));
                if self.web.active_proposal_id.as_deref() == Some(target_id)
                    && self.web.active_agent.as_deref() == Some(agent)
                {
                    self.close_web_page(cx);
                }
            }
            None => {
                self.web.proposals.retain(|p| !(p.node == node && p.agent == agent));
                if self.web.active_agent.as_deref() == Some(agent) {
                    self.close_web_page(cx);
                }
            }
        }
    }

    fn sync_web_address_input(&mut self, cx: &mut Cx) {
        let text = self.web.current_url.as_deref().unwrap_or("");
        cx.update(&self.web.address_input, |s, _| *s = InputState::new(text));
    }

    /// Whether the currently loaded page may be embedded in the native webview: `agents.open_pages`
    /// restricts agent-proposed pages only, never addresses the user typed by hand.
    fn can_embed_current_page(&self, platform_supported: bool) -> bool {
        platform_supported
            && (self.web.active_agent.is_none() || self.settings.agents_open_pages != AgentOpenPages::Never)
    }

    /// Opens a validated `http(s)` URL proposed by an agent in `Panel::Web`.
    fn open_in_web_panel(
        &mut self,
        cx: &mut Cx,
        proposal_id: Option<String>,
        agent: Option<String>,
        title: Option<String>,
        url: String,
    ) {
        let Ok(url) = validate_http_url(&url) else {
            self.say("Only http:// and https:// URLs can be opened");
            return;
        };
        if self.effective_open_pages() == AgentOpenPages::Never {
            self.web.pending_external.push(url);
            cx.notify();
            return;
        }
        self.web.current_url = Some(url.clone());
        self.web.active_proposal_id = proposal_id;
        self.web.active_agent = agent;
        self.web.active_title = title;
        self.web.blocked_popup = None;
        self.web.notice = None;
        self.sync_web_address_input(cx);
        self.web.pending_commands.push(WebViewCommand::Navigate(url.clone()));
        self.show_panel(cx, Panel::Web);
        self.say(format!("Opened {url}"));
        cx.notify();
    }

    /// Navigates `Panel::Web` to a URL typed by hand in the address bar. Ignores `agents.open_pages`.
    fn navigate_typed_url(&mut self, cx: &mut Cx, raw: &str) {
        let url = match normalize_typed_url(raw) {
            Ok(valid) => valid,
            Err(why) => {
                self.web.notice = Some(why.clone());
                self.say(format!("Web panel: {why}"));
                cx.notify();
                return;
            }
        };
        if let Some(pid) = self.web.active_proposal_id.take() {
            for p in &mut self.web.proposals {
                if p.id == pid {
                    p.opened = false;
                }
            }
        }
        self.web.current_url = Some(url.clone());
        self.web.active_agent = None;
        self.web.active_title = None;
        self.web.blocked_popup = None;
        self.web.notice = None;
        self.sync_web_address_input(cx);
        if self.web.platform_supported {
            self.web.pending_commands.push(WebViewCommand::Navigate(url.clone()));
        }
        self.show_panel(cx, Panel::Web);
        self.say(format!("Opened {url}"));
        cx.notify();
    }

    /// Closes the active web page, destroying the ephemeral webview profile.
    pub(crate) fn close_web_page(&mut self, cx: &mut Cx) {
        let had_page = self.web.current_url.take().is_some();
        if let Some(pid) = self.web.active_proposal_id.take() {
            for p in &mut self.web.proposals {
                if p.id == pid {
                    p.opened = false;
                }
            }
        }
        self.web.active_agent = None;
        self.web.active_title = None;
        self.web.blocked_popup = None;
        self.web.notice = None;
        self.sync_web_address_input(cx);
        if had_page {
            self.web.pending_commands.push(WebViewCommand::Close);
            cx.notify();
        }
    }

    /// Handles `agents.open_pages` commands from the Settings menu or command palette.
    pub(crate) fn web_settings_command(&mut self, cx: &mut Cx, id: &str) -> bool {
        let mode = match id {
            "agents.open_pages_ask" => AgentOpenPages::Ask,
            "agents.open_pages_auto" => AgentOpenPages::Auto,
            "agents.open_pages_never" => AgentOpenPages::Never,
            _ => return false,
        };
        self.set_setting(
            cx,
            crate::settings::Layer::Machine,
            "agents.open_pages",
            toml::Value::String(mode.as_str().into()),
        );
        if mode == AgentOpenPages::Never && self.web.active_agent.is_some() {
            self.close_web_page(cx);
        }
        self.say(match mode {
            AgentOpenPages::Ask => "Agent web pages will ask before opening",
            AgentOpenPages::Auto => "Agent web pages will open automatically in the Web panel",
            AgentOpenPages::Never => "Agent web pages will open in external browser only",
        });
        true
    }

    /// Handles Web panel and URL proposal card actions.
    pub(crate) fn handle_web(&mut self, cx: &mut Cx, msg: WebMsg) {
        match msg {
            WebMsg::OpenProposal { node, agent, id } => {
                let found =
                    self.web.proposals.iter_mut().find(|p| p.node == node && p.agent == agent && p.id == id).map(|p| {
                        p.opened = true;
                        (p.url.clone(), p.title.clone())
                    });
                if let Some((url, title)) = found {
                    self.open_in_web_panel(cx, Some(id), Some(agent), title, url);
                }
            }
            WebMsg::DismissProposal { node, agent, id } => {
                for p in &mut self.web.proposals {
                    if p.node == node && p.agent == agent && p.id == id {
                        p.dismissed = true;
                        p.opened = false;
                    }
                }
                if self.web.active_proposal_id.as_deref() == Some(id.as_str()) {
                    self.close_web_page(cx);
                }
                self.say("Dismissed web page proposal");
            }
            WebMsg::ClosePage => {
                self.close_web_page(cx);
                self.hide_panel(cx, Panel::Web);
            }
            WebMsg::Back => {
                if self.web.current_url.is_some() && self.can_embed_current_page(self.web.platform_supported) {
                    self.web.pending_commands.push(WebViewCommand::Back);
                }
            }
            WebMsg::Reload => {
                if self.web.current_url.is_some() && self.can_embed_current_page(self.web.platform_supported) {
                    self.web.pending_commands.push(WebViewCommand::Reload);
                }
            }
            WebMsg::OpenExternal(url) => match validate_http_url(&url) {
                Ok(valid) => {
                    self.web.pending_external.push(valid);
                }
                Err(why) => self.say(why),
            },
            WebMsg::DismissNotice => {
                self.web.blocked_popup = None;
                self.web.notice = None;
            }
            WebMsg::NavigateAddress(raw) => {
                self.navigate_typed_url(cx, &raw);
            }
            WebMsg::ResetAddress => {
                self.sync_web_address_input(cx);
                self.web.notice = None;
            }
        }
        cx.notify();
    }

    // ---- per-frame platform service & occlusion sync ----

    /// Detects any Taco overlay that can cover the Web panel so the native child webview hides
    /// immediately and never clips menus, palettes, dialogs, or dock drag targets.
    pub(crate) fn web_overlay_reason(&self, cx: &Cx, shell_overlay: bool) -> Option<&'static str> {
        if shell_overlay
            || self.menu.is_some()
            || self.menu_bar.open(cx).is_some()
            || self.files.menu.is_some()
            || self.tab_menu.menu.is_some()
            || self.agents_picker_open()
        {
            return Some("menu");
        }
        if cx.rect_of(App::dock_id().with("menu")).is_some_and(|r| !r.is_empty()) {
            return Some("menu");
        }
        if self.palette.is_some() {
            return Some("command palette");
        }
        if self.dialog.is_some()
            || self.updates.dialog.is_some()
            || self.files.dialog.is_some()
            || self.tab_menu.confirm_close.is_some()
        {
            return Some("dialog");
        }
        if cx.read(&self.dock, |d| d.busy()) {
            return Some("panel drag");
        }
        None
    }

    /// Runs during `App::service` (before `view`): caches platform capability, drains webview
    /// events, flushes queued commands / external opens, and syncs geometry.
    pub(crate) fn web_service(&mut self, cx: &mut Cx, platform: &mut dyn Platform) {
        let supported = platform.has_webview();
        if self.web.platform_supported != supported {
            self.web.platform_supported = supported;
            cx.notify();
        }
        if self.settings.agents_open_pages == AgentOpenPages::Never && self.web.active_agent.is_some() {
            self.close_web_page(cx);
        }

        for event in platform.webview_poll() {
            match event {
                WebViewEvent::UrlChanged(url) => {
                    if let Ok(valid) = validate_http_url(&url) {
                        self.web.current_url = Some(valid);
                        self.web.notice = None;
                        self.sync_web_address_input(cx);
                        cx.notify();
                    }
                }
                WebViewEvent::PopupBlocked(url) => {
                    if let Ok(valid) = validate_http_url(&url) {
                        self.web.blocked_popup = Some(valid);
                        self.say("Blocked popup window in Web panel");
                        cx.notify();
                    }
                }
                WebViewEvent::NavigationBlocked(url) => {
                    self.web.notice = Some(format!("Blocked non-http(s) navigation: {url}"));
                    self.say("Blocked disallowed URL scheme in Web panel");
                    cx.notify();
                }
                WebViewEvent::Error(msg) => {
                    self.web.notice = Some(msg.clone());
                    self.say(format!("Web panel: {msg}"));
                    cx.notify();
                }
            }
        }

        for cmd in std::mem::take(&mut self.web.pending_commands) {
            if let Err(e) = platform.webview_command(cmd) {
                self.web.notice = Some(e.to_string());
                self.say(format!("Web panel: {e}"));
                cx.notify();
            }
        }

        for url in std::mem::take(&mut self.web.pending_external) {
            match platform.open_external_url(&url) {
                Ok(()) => self.say(format!("Opened {url} in external browser")),
                Err(e) => self.say(format!("Could not open external browser: {e}")),
            }
        }

        self.sync_webview(cx, platform, cx.scale, false);
    }

    /// Synchronizes the native/DOM webview rectangle and visibility with the laid-out Web panel.
    /// Called from both `App::service` and `UiShell`'s post-frame hook (with exact scale & edit-menu state).
    pub fn sync_webview(&mut self, cx: &mut Cx, platform: &mut dyn Platform, scale: f32, shell_overlay: bool) {
        let occluded = self.web_overlay_reason(cx, shell_overlay);
        if self.web.occluded_by != occluded {
            self.web.occluded_by = occluded;
            cx.notify();
        }
        let dock_visible = if self.phone.on {
            self.phone.panel == Panel::Web.id()
        } else {
            cx.read(&self.dock, |d| {
                d.layout.is_open(Panel::Web.id()) && d.maximized().is_none_or(|m| m == Panel::Web.id())
            })
        };
        let rect = cx.rect_of(ids::web_body()).unwrap_or_default();
        let can_embed = self.can_embed_current_page(platform.has_webview());
        let visible = can_embed
            && dock_visible
            && self.web.current_url.is_some()
            && occluded.is_none()
            && rect.w > 1.0
            && rect.h > 1.0;
        platform.webview_sync(WebViewSync { rect, scale, visible });
    }

    // ---- UI rendering: proposal cards in agent chat ----

    /// Inline URL proposal cards for `(node, agent)` rendered inside the agent's chat stream.
    pub(crate) fn web_proposal_cards(&self, cx: &Cx, node: &str, agent: &str) -> Vec<Element> {
        let t = &cx.theme;
        let q = self.queue;
        let mode = self.effective_open_pages();
        let mut cards = Vec::new();

        for p in self.web.proposals.iter().filter(|p| p.node == node && p.agent == agent && !p.dismissed) {
            let is_open_here = self.web.active_proposal_id.as_deref() == Some(p.id.as_str())
                && self.web.current_url.is_some()
                && mode != AgentOpenPages::Never;

            let badge_label = match mode {
                AgentOpenPages::Auto if is_open_here => "Opened in Web panel",
                AgentOpenPages::Never => "External link",
                _ if is_open_here => "Open in Web panel",
                _ => "Proposed web page",
            };
            let badge = div()
                .row()
                .items_center()
                .gap(4.0)
                .h(18.0)
                .px(6.0)
                .no_shrink()
                .bg(t.selection)
                .child(extra_icon_sized(ExtraIcon::Globe, t.cue, 11.0))
                .child(text(badge_label, t.small_mono().weight(600), t.text));

            let header_row = div().row().items_center().gap(6.0).wrap_children().child(badge).child(text(
                &p.agent,
                t.small_mono().weight(600),
                t.text_muted,
            ));

            let mut body = div().col().grow(1.0).gap(6.0).p(8.0).child(header_row);
            if let Some(title) = &p.title {
                body = body.child(text(title, t.ui_text().weight(600), t.text).wrapped());
            }
            if let Some(reason) = &p.reason {
                body = body.child(text(reason, t.ui_text(), t.text_muted).wrapped());
            }

            // Full parsed URL with scheme and host highlighted.
            let url_box = url_display_box(cx, &p.url);
            body = body.child(url_box);

            let mut btns = div().row().items_center().gap(6.0).wrap_children();
            let (n1, a1, id1) = (p.node.clone(), p.agent.clone(), p.id.clone());
            let (n2, a2, id2) = (p.node.clone(), p.agent.clone(), p.id.clone());
            let ext_url = p.url.clone();

            match mode {
                AgentOpenPages::Never => {
                    btns = btns
                        .child(button(
                            cx,
                            Id::new("web-prop-external").with(&p.id),
                            "Open in external browser",
                            ButtonKind::Primary,
                            move |cx| send(cx, q, Msg::Web(WebMsg::OpenExternal(ext_url.clone()))),
                        ))
                        .child(button(
                            cx,
                            Id::new("web-prop-dismiss").with(&p.id),
                            "Dismiss",
                            ButtonKind::Ghost,
                            move |cx| {
                                send(
                                    cx,
                                    q,
                                    Msg::Web(WebMsg::DismissProposal {
                                        node: n2.clone(),
                                        agent: a2.clone(),
                                        id: id2.clone(),
                                    }),
                                )
                            },
                        ));
                }
                AgentOpenPages::Auto => {
                    if is_open_here {
                        btns = btns.child(button(
                            cx,
                            Id::new("web-prop-close").with(&p.id),
                            "Close",
                            ButtonKind::Secondary,
                            move |cx| send(cx, q, Msg::Web(WebMsg::ClosePage)),
                        ));
                    } else {
                        btns = btns.child(button(
                            cx,
                            Id::new("web-prop-open").with(&p.id),
                            "Open",
                            ButtonKind::Primary,
                            move |cx| {
                                send(
                                    cx,
                                    q,
                                    Msg::Web(WebMsg::OpenProposal {
                                        node: n1.clone(),
                                        agent: a1.clone(),
                                        id: id1.clone(),
                                    }),
                                )
                            },
                        ));
                    }
                    btns = btns.child(button(
                        cx,
                        Id::new("web-prop-external").with(&p.id),
                        "Open in external browser",
                        ButtonKind::Ghost,
                        move |cx| send(cx, q, Msg::Web(WebMsg::OpenExternal(ext_url.clone()))),
                    ));
                }
                AgentOpenPages::Ask => {
                    if is_open_here {
                        btns = btns.child(button(
                            cx,
                            Id::new("web-prop-close").with(&p.id),
                            "Close",
                            ButtonKind::Secondary,
                            move |cx| send(cx, q, Msg::Web(WebMsg::ClosePage)),
                        ));
                    } else {
                        btns = btns.child(button(
                            cx,
                            Id::new("web-prop-open").with(&p.id),
                            "Open",
                            ButtonKind::Primary,
                            move |cx| {
                                send(
                                    cx,
                                    q,
                                    Msg::Web(WebMsg::OpenProposal {
                                        node: n1.clone(),
                                        agent: a1.clone(),
                                        id: id1.clone(),
                                    }),
                                )
                            },
                        ));
                    }
                    btns = btns.child(button(
                        cx,
                        Id::new("web-prop-dismiss").with(&p.id),
                        "Dismiss",
                        ButtonKind::Secondary,
                        move |cx| {
                            send(
                                cx,
                                q,
                                Msg::Web(WebMsg::DismissProposal {
                                    node: n2.clone(),
                                    agent: a2.clone(),
                                    id: id2.clone(),
                                }),
                            )
                        },
                    ));
                }
            }
            body = body.child(btns);

            let a11y_label = match (&p.title, &p.reason) {
                (Some(title), Some(reason)) => {
                    format!("Web page proposal by {}: {title} — {reason} ({})", p.agent, p.url)
                }
                (Some(title), None) => format!("Web page proposal by {}: {title} ({})", p.agent, p.url),
                (None, Some(reason)) => format!("Web page proposal by {}: {reason} ({})", p.agent, p.url),
                (None, None) => format!("Web page proposal by {}: {}", p.agent, p.url),
            };
            let card = div()
                .id(Id::new("web-proposal-card").with(&p.id))
                .row()
                .w_full()
                .no_shrink()
                .bg(t.raised)
                .border(t.line_strong)
                .child(div().w(3.0).bg(t.cue).no_shrink())
                .child(body)
                .access(Access::new(Role::Group).label(a11y_label));
            cards.push(card);
        }
        cards
    }

    // ---- UI rendering: Panel::Web ----

    /// Builds the header and body of `Panel::Web`.
    pub(crate) fn web_panel_parts(&self, cx: &mut Cx) -> (PanelHeader, Element) {
        let t = cx.theme.clone();
        let q = self.queue;
        let mut header = PanelHeader::new("Web").icon(extra_icon_sized(ExtraIcon::Globe, t.text, SIZE_SMALL));
        if let Some(agent) = &self.web.active_agent {
            header = header.counter(format!("by {agent}"));
        }

        let current_url = self.web.current_url.clone();
        let has_page = current_url.is_some();
        let btn_h = t.control_height();

        // Always-visible Taco chrome bar: Back, Reload, read-only Address bar, Open in external browser, Close.
        let back_btn = icon_button(
            cx,
            Id::new("web-back"),
            "Back",
            btn_h,
            None,
            extra_icon_sized(ExtraIcon::ArrowLeft, if has_page { t.text } else { t.disabled }, SIZE_SMALL),
            move |cx| send(cx, q, Msg::Web(WebMsg::Back)),
        );
        let reload_btn = icon_button(
            cx,
            Id::new("web-reload"),
            "Reload",
            btn_h,
            None,
            extra_icon_sized(ExtraIcon::Refresh, if has_page { t.text } else { t.disabled }, SIZE_SMALL),
            move |cx| send(cx, q, Msg::Web(WebMsg::Reload)),
        );

        let address_hooks = InputHooks {
            on_submit: Some(Rc::new(move |cx, value| {
                send(cx, q, Msg::Web(WebMsg::NavigateAddress(value.to_owned())));
            })),
            on_escape: Some(Rc::new(move |cx| {
                send(cx, q, Msg::Web(WebMsg::ResetAddress));
            })),
            ..InputHooks::default()
        };
        let address_bar = input(
            cx,
            ids::web_address_bar(),
            "Web address",
            "Enter URL (e.g. example.com)",
            &self.web.address_input,
            address_hooks,
        );

        let ext_url = current_url.clone();
        let external_btn = icon_button(
            cx,
            Id::new("web-open-external"),
            "Open in external browser",
            btn_h,
            None,
            extra_icon_sized(ExtraIcon::External, if has_page { t.text } else { t.disabled }, SIZE_SMALL),
            move |cx| {
                if let Some(u) = &ext_url {
                    send(cx, q, Msg::Web(WebMsg::OpenExternal(u.clone())));
                }
            },
        );
        let close_btn = icon_button(
            cx,
            Id::new("web-close"),
            "Close web page",
            btn_h,
            None,
            icon_sized(Icon::Close, t.text, SIZE_SMALL),
            move |cx| send(cx, q, Msg::Web(WebMsg::ClosePage)),
        );

        let toolbar = div()
            .id(Id::new("web-toolbar"))
            .row()
            .items_center()
            .gap(4.0)
            .px(8.0)
            .py(4.0)
            .bg(t.raised)
            .no_shrink()
            .child(back_btn)
            .child(reload_btn)
            .child(address_bar.grow(1.0))
            .child(external_btn)
            .child(close_btn)
            .access(Access::new(Role::Toolbar).label("Web navigation"));

        let mut col = div().col().grow(1.0).child(toolbar).child(div().h(1.0).bg(t.line).no_shrink());

        if let Some(popup_url) = &self.web.blocked_popup {
            let open_u = popup_url.clone();
            let banner = div()
                .id(Id::new("web-popup-banner"))
                .row()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(layout::TEXT_INSET)
                .py(4.0)
                .bg(t.selection)
                .no_shrink()
                .child(text(format!("Popup blocked: {popup_url}"), t.small_mono(), t.text).wrapped().grow(1.0))
                .child(button(
                    cx,
                    Id::new("web-popup-open"),
                    "Open in external browser",
                    ButtonKind::Secondary,
                    move |cx| send(cx, q, Msg::Web(WebMsg::OpenExternal(open_u.clone()))),
                ))
                .child(icon_button(
                    cx,
                    Id::new("web-popup-dismiss"),
                    "Dismiss notice",
                    24.0,
                    None,
                    icon_sized(Icon::Close, t.text_muted, SIZE_SMALL),
                    move |cx| send(cx, q, Msg::Web(WebMsg::DismissNotice)),
                ))
                .access(Access::new(Role::Note).label(format!("Popup blocked: {popup_url}")));
            col = col.child(banner).child(div().h(1.0).bg(t.line).no_shrink());
        } else if let Some(notice) = &self.web.notice {
            let banner = div()
                .id(Id::new("web-notice-banner"))
                .row()
                .items_center()
                .justify_between()
                .gap(8.0)
                .px(layout::TEXT_INSET)
                .py(4.0)
                .bg(t.selection)
                .no_shrink()
                .child(text(notice, t.small_mono(), t.note).wrapped().grow(1.0))
                .child(icon_button(
                    cx,
                    Id::new("web-notice-dismiss"),
                    "Dismiss notice",
                    24.0,
                    None,
                    icon_sized(Icon::Close, t.text_muted, SIZE_SMALL),
                    move |cx| send(cx, q, Msg::Web(WebMsg::DismissNotice)),
                ))
                .access(Access::new(Role::Note).label(notice.clone()));
            col = col.child(banner).child(div().h(1.0).bg(t.line).no_shrink());
        }

        // Body rect synced every frame to `Platform::webview_sync`.
        let body_inner = self.web_body_placeholder(cx, current_url.as_deref());
        let body = div().id(ids::web_body()).col().grow(1.0).clip().bg(t.paper).child(body_inner.grow(1.0));

        (header, col.child(body))
    }

    /// Renders either the empty state, the disabled/external-only card, or the placeholder card
    /// (shown whenever an overlay pauses the native child webview or in offscreen rendering).
    fn web_body_placeholder(&self, cx: &Cx, current_url: Option<&str>) -> Element {
        let t = &cx.theme;
        let q = self.queue;

        let Some(url) = current_url else {
            let empty_msg = if !self.web.platform_supported {
                "Embedded web view is disabled in this build (links open in your external browser)."
            } else if self.settings.agents_open_pages == AgentOpenPages::Never {
                "Agent page proposals open in your external browser (agents.open_pages = \"never\"). Type a URL above to open a page here."
            } else {
                "No page open. Type a URL in the address bar above, or open a page proposed by an agent."
            };
            return div()
                .col()
                .items_center()
                .justify_center()
                .gap(8.0)
                .p(16.0)
                .child(extra_icon_sized(ExtraIcon::Globe, t.text_muted, 24.0))
                .child(text("Web panel", t.ui_text().weight(600), t.text))
                .child(text(empty_msg, t.ui_text(), t.text_muted).wrapped())
                .access(Access::new(Role::Note).label(empty_msg));
        };

        let heading = match self.web.occluded_by {
            Some(reason) => format!("Web view paused while {reason} is open"),
            None if !self.web.platform_supported => "Embedded web view is disabled in this Linux build".to_owned(),
            None if !self.can_embed_current_page(self.web.platform_supported) => {
                "Embedded web view is off (agents.open_pages = \"never\")".to_owned()
            }
            None => self.web.active_title.clone().unwrap_or_else(|| "Embedded web view".to_owned()),
        };

        let detail = if self.web.occluded_by.is_some() {
            "Close the overlay to return to the page."
        } else if !self.web.platform_supported {
            "Per project licence policy, LGPL WebKitGTK is off by default. Open the page in your external browser."
        } else {
            "Isolated ephemeral session · http(s) only · no Taco cookies, credentials, or JS bridge."
        };

        let ext_url = url.to_owned();
        let card = div()
            .id(Id::new("web-placeholder-card"))
            .col()
            .max_w(520.0)
            .gap(10.0)
            .p(16.0)
            .bg(t.raised)
            .border(t.line_strong)
            .child(
                div()
                    .row()
                    .items_center()
                    .gap(8.0)
                    .child(extra_icon_sized(ExtraIcon::Globe, t.cue, 16.0))
                    .child(text(&heading, t.ui_text().weight(600), t.text).wrapped().grow(1.0)),
            )
            .child(url_display_box(cx, url))
            .child(text(detail, t.small_mono(), t.text_muted).wrapped())
            .child(div().row().items_center().gap(8.0).wrap_children().child(button(
                cx,
                Id::new("web-placeholder-external"),
                "Open in external browser",
                ButtonKind::Secondary,
                move |cx| send(cx, q, Msg::Web(WebMsg::OpenExternal(ext_url.clone()))),
            )))
            .access(Access::new(Role::Note).label(format!("{heading}: {url}")));

        div().col().items_center().justify_center().p(16.0).child(card)
    }
}

/// Highlighted full URL display box used on proposal cards and the placeholder card.
fn url_display_box(cx: &Cx, url: &str) -> Element {
    let t = &cx.theme;
    let row = match split_display_url(url) {
        Some(parts) => div()
            .row()
            .wrap_children()
            .items_center()
            .child(text(parts.scheme, t.small_mono(), t.cue))
            .child(text(parts.authority, t.small_mono().weight(600), t.text))
            .child(text(parts.rest, t.small_mono(), t.text_muted)),
        None => div().row().child(text(url, t.small_mono(), t.text).wrapped()),
    };
    div().w_full().px(8.0).py(4.0).bg(t.paper).border(t.line).child(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_typed_url_adds_https_to_bare_hosts_and_rejects_disallowed_schemes() {
        assert_eq!(normalize_typed_url("example.com").unwrap(), "https://example.com/");
        assert_eq!(normalize_typed_url("  example.com/docs?q=1  ").unwrap(), "https://example.com/docs?q=1");
        assert_eq!(normalize_typed_url("localhost:8080/app").unwrap(), "https://localhost:8080/app");
        assert_eq!(normalize_typed_url("127.0.0.1:8080").unwrap(), "https://127.0.0.1:8080/");
        assert_eq!(normalize_typed_url("http://127.0.0.1:8080/spec").unwrap(), "http://127.0.0.1:8080/spec");
        assert_eq!(normalize_typed_url("https://example.test/page").unwrap(), "https://example.test/page");

        for bad in [
            "",
            "   ",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,<h1>hi</h1>",
            "ftp://example.com/file",
            "about:blank",
            "mailto:user@example.test",
            "https://user:pass@example.com/",
            "user:pass@example.com",
        ] {
            assert!(normalize_typed_url(bad).is_err(), "expected error for {bad:?}");
        }
    }
}
