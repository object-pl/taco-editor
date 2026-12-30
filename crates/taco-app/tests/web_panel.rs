//! Headless UI tests for Phase 2 of `docs/agent-present.md`:
//! `Panel::Web`, `taco_propose_url`, `agents.open_pages` (`ask` / `auto` / `never`),
//! Taco's unforgeable address bar and controls, overlay occlusion hiding, and the phone layout.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use taco_agents::{
    AgentRequest, AgentResponse, AgentSnapshot, AgentStatus, AgentsConnector, NodeInfo, PRESENT_PROTOCOL_VERSION,
    PresentHub,
};
use taco_app::{AgentOpenPages, App, HostPaths, Msg, Panel, WorkspaceSpec, ids, new_app};
use taco_platform::headless::{FakeWebView, HeadlessPlatform};
use taco_platform::{Platform, WebViewCommand, WebViewEvent};
use taco_ui::{A11yTree, Button, Id, Keystroke, Modifiers, Role, TextInput, Toggled, Ui};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-web-panel-{tag}-{}-{k}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn write(&self, path: &str, contents: &str) {
        let full = self.0.join(path);
        std::fs::create_dir_all(full.parent().unwrap()).unwrap();
        std::fs::write(full, contents).unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn demo_project(tag: &str) -> TempDir {
    let d = TempDir::new(tag);
    d.write("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n");
    d.write("src/main.rs", "fn main() {\n    println!(\"hello\");\n}\n");
    d
}

fn quiet_host(extra: &str) -> HostPaths {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("taco-web-host-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let machine = dir.join("machine.toml");
    std::fs::write(&machine, format!("auto_save = false\n[lsp]\nrust = \"off\"\n{extra}")).unwrap();
    HostPaths { group: None, machine: Some(machine), identity: Some(dir.join("node")) }
}

struct FakePresentConnector {
    node: String,
    agent: String,
    hub: Arc<PresentHub>,
}

impl AgentsConnector for FakePresentConnector {
    fn nodes(&self) -> Vec<String> {
        vec![self.node.clone()]
    }

    fn call(&self, node: &str, request: &AgentRequest) -> Result<AgentResponse, String> {
        if node != self.node {
            return Err(format!("unknown node {node}"));
        }
        Ok(match request {
            AgentRequest::Info => AgentResponse::Info(NodeInfo {
                node: self.node.clone(),
                repos: vec!["demo".into()],
                kinds: vec!["fake".into()],
            }),
            AgentRequest::List => AgentResponse::Agents(vec![AgentSnapshot {
                name: self.agent.clone(),
                node: self.node.clone(),
                repo: "demo".into(),
                branch: format!("agent/{}", self.agent),
                status: AgentStatus::Idle,
                task: Some("Share specification and walkthrough".into()),
                changed_files: Vec::new(),
                tokens: None,
                cost: None,
                pending_approvals: 0,
                version: 1,
                present_connected: false,
                title: None,
                kind: Some("claude".into()),
                mode: None,
                modes: Vec::new(),
            }]),
            AgentRequest::Approvals => AgentResponse::Approvals(Vec::new()),
            AgentRequest::Activity { since, .. } => AgentResponse::Activity { lines: Vec::new(), next: *since },
            AgentRequest::PresentSync { version, agent, since, ui } => {
                if *version != PRESENT_PROTOCOL_VERSION {
                    return Ok(AgentResponse::PresentSync {
                        version: PRESENT_PROTOCOL_VERSION,
                        commands: Vec::new(),
                        next: *since,
                    });
                }
                match self.hub.sync(agent, *since, ui.as_deref().cloned()) {
                    Ok((commands, next)) => {
                        AgentResponse::PresentSync { version: PRESENT_PROTOCOL_VERSION, commands, next }
                    }
                    Err(e) => AgentResponse::Error(e),
                }
            }
            _ => AgentResponse::Done,
        })
    }

    fn place(&self, _repo: &str) -> Result<String, String> {
        Ok(self.node.clone())
    }
}

struct Harness {
    ui: Ui,
    app: App,
    now: f64,
    platform: Box<dyn Platform>,
    webviews: Rc<FakeWebView>,
    hub: Arc<PresentHub>,
    token: String,
    _dir: TempDir,
}

impl Harness {
    fn new(tag: &str) -> Self {
        Self::build(tag, (1280.0, 800.0), false, true, "")
    }

    fn with_setting(tag: &str, mode: &str) -> Self {
        Self::build(tag, (1280.0, 800.0), false, true, &format!("[agents]\nopen_pages = \"{mode}\"\n"))
    }

    fn without_platform_webview(tag: &str, mode: &str) -> Self {
        Self::build(tag, (1280.0, 800.0), false, false, &format!("[agents]\nopen_pages = \"{mode}\"\n"))
    }

    fn phone(tag: &str, mode: &str) -> Self {
        Self::build(tag, (412.0, 915.0), true, true, &format!("[agents]\nopen_pages = \"{mode}\"\n"))
    }

    fn build(tag: &str, size: (f32, f32), touch: bool, with_webview: bool, extra_settings: &str) -> Self {
        let dir = demo_project(tag);
        let hub = Arc::new(PresentHub::new());
        let token = hub.register("guide", dir.0.clone(), dir.0.clone(), "agent/guide".into());
        let connector =
            Arc::new(FakePresentConnector { node: "desktop".into(), agent: "guide".into(), hub: hub.clone() });
        let specs = vec![WorkspaceSpec::local(&dir.0).unwrap()];
        let (mut ui, mut app) = new_app(touch, specs, quiet_host(extra_settings));
        app.set_agents_connector(connector);
        ui.set_viewport(size.0, size.1, 1.0);
        let mut p = HeadlessPlatform::default();
        if with_webview {
            p = p.with_webview();
        }
        let webviews = p.webviews.clone();
        let mut h = Harness { ui, app, now: 0.0, platform: Box::new(p), webviews, hub, token, _dir: dir };
        h.frames(2);
        if touch && size.0 < 600.0 {
            h.app.handle(&mut h.ui.cx, Msg::PhonePanel(Panel::Agents.id().to_owned()));
        } else {
            h.app.handle(&mut h.ui.cx, Msg::TogglePanel(Panel::Agents));
        }
        h.pump_polls();
        h
    }

    fn frames(&mut self, n: usize) {
        for _ in 0..n {
            self.now += 0.25;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut *self.platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
            let scale = self.ui.cx.scale;
            self.app.sync_webview(&mut self.ui.cx, &mut *self.platform, scale, false);
        }
    }

    fn pump_polls(&mut self) {
        for _ in 0..8 {
            self.now += 0.35;
            self.ui.set_time(self.now);
            self.app.service(&mut self.ui.cx, &mut *self.platform);
            let app = &mut self.app;
            self.ui.frame(self.now, &mut |cx| app.view(cx));
            let scale = self.ui.cx.scale;
            self.app.sync_webview(&mut self.ui.cx, &mut *self.platform, scale, false);
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn propose(&self, url: &str, title: &str, reason: &str) -> String {
        let res = self
            .hub
            .call_tool(&self.token, "taco_propose_url", &json!({"url": url, "title": title, "reason": reason}))
            .unwrap();
        res["ids"][0].as_str().unwrap().to_owned()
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
}

#[test]
fn ask_mode_queues_proposal_card_waits_for_click_and_updates_address_bar() {
    let mut h = Harness::new("ask-flow");
    assert_eq!(h.app.effective_open_pages(), AgentOpenPages::Ask);

    let pid = h.propose("https://example.test/spec", "Protocol spec", "Check section 2");
    h.pump_polls();

    // Under `ask`, Panel::Web stays closed and no navigation occurs until the user clicks Open.
    assert!(!h.app.panel_open(&h.ui.cx, Panel::Web));
    assert!(h.webviews.commands.borrow().is_empty());
    assert!(!h.webviews.is_visible());

    // Proposal card is in the agent chat with Open and Dismiss buttons.
    let t = h.tree();
    t.validate().unwrap_or_else(|e| panic!("{e}\n{}", t.dump()));
    assert!(
        t.by_role(Role::Group)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.contains("guide") && l.contains("https://example.test/spec"))),
        "{}",
        t.dump()
    );
    t.expect(Role::Button, "Open");
    t.expect(Role::Button, "Dismiss");

    // Clicking Open opens Panel::Web, displays the URL in the address bar, and syncs the webview rect.
    h.click(Id::new("web-prop-open").with(&pid));
    assert!(h.app.panel_open(&h.ui.cx, Panel::Web));
    assert_eq!(h.app.web_current_url(), Some("https://example.test/spec"));
    assert_eq!(h.webviews.last_navigated_url().as_deref(), Some("https://example.test/spec"));
    assert!(h.webviews.is_visible());
    let body_rect = h.ui.rect_of(ids::web_body()).expect("web panel body rect");
    let sync = h.webviews.last_sync().expect("webview sync");
    assert_eq!(sync.rect, body_rect);
    assert!(sync.rect.w > 50.0 && sync.rect.h > 50.0, "{sync:?}");

    // Read-only address bar exposes the current URL.
    let tree = h.tree();
    let addr = tree.expect(Role::TextInput, "Web address");
    assert_eq!(addr.value(), Some("https://example.test/spec"));

    // A redirect reported by the platform updates the address bar.
    h.webviews.push_event(WebViewEvent::UrlChanged("https://example.test/spec/v2".into()));
    h.frames(3);
    assert_eq!(h.app.web_current_url(), Some("https://example.test/spec/v2"));
    assert_eq!(h.tree().expect(Role::TextInput, "Web address").value(), Some("https://example.test/spec/v2"));

    // Back, Reload, and Open in external browser forward to the platform.
    h.click(Id::new("web-back"));
    h.click(Id::new("web-reload"));
    h.click(Id::new("web-open-external"));
    let cmds = h.webviews.commands.borrow().clone();
    assert!(cmds.contains(&WebViewCommand::Back), "{cmds:?}");
    assert!(cmds.contains(&WebViewCommand::Reload), "{cmds:?}");
    assert_eq!(*h.webviews.external_urls.borrow(), vec!["https://example.test/spec/v2".to_owned()]);

    // Blocked popups surface an external-browser action.
    h.webviews.push_event(WebViewEvent::PopupBlocked("https://popup.example.test/login".into()));
    h.frames(3);
    h.click(Id::new("web-popup-open"));
    assert_eq!(
        *h.webviews.external_urls.borrow(),
        vec!["https://example.test/spec/v2".to_owned(), "https://popup.example.test/login".to_owned()]
    );

    // Close destroys the webview and hides Panel::Web.
    h.click(Id::new("web-close"));
    assert!(!h.app.panel_open(&h.ui.cx, Panel::Web));
    assert!(!h.webviews.is_visible());
    assert!(h.webviews.commands.borrow().contains(&WebViewCommand::Close));
}

#[test]
fn ask_mode_dismiss_removes_card_without_opening_webview() {
    let mut h = Harness::new("ask-dismiss");
    let pid = h.propose("https://example.test/notes", "Notes", "Optional reading");
    h.pump_polls();

    h.click(Id::new("web-prop-dismiss").with(&pid));
    assert!(h.app.web_proposals().is_empty());
    assert!(!h.app.panel_open(&h.ui.cx, Panel::Web));
    assert!(h.webviews.commands.borrow().is_empty());
}

#[test]
fn auto_mode_opens_web_panel_at_once_and_keeps_chat_card_with_close() {
    let mut h = Harness::with_setting("auto-flow", "auto");
    assert_eq!(h.app.effective_open_pages(), AgentOpenPages::Auto);

    let pid = h.propose("https://www.youtube.com/watch?v=dQw4w9WgXcQ", "Talk", "Walkthrough");
    h.pump_polls();

    assert!(h.app.panel_open(&h.ui.cx, Panel::Web));
    assert_eq!(h.app.web_current_url(), Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ"));
    assert!(h.webviews.is_visible());
    // Ensure the agent's chat view is open (splitting the bottom row may narrow the Agents panel).
    h.app.handle(&mut h.ui.cx, Msg::Agents(taco_app::AgentsMsg::Select(0)));
    h.frames(3);
    // Chat card remains as a record with a Close action.
    assert!(h.ui.rect_of(Id::new("web-prop-close").with(&pid)).is_some());

    h.click(Id::new("web-prop-close").with(&pid));
    assert!(!h.app.panel_open(&h.ui.cx, Panel::Web));
    assert!(!h.webviews.is_visible());
    assert!(h.webviews.commands.borrow().contains(&WebViewCommand::Close));
}

#[test]
fn never_mode_and_platforms_without_webview_offer_external_browser_only() {
    for mut h in [Harness::with_setting("never-setting", "never"), Harness::without_platform_webview("no-wv", "auto")] {
        assert_eq!(h.app.effective_open_pages(), AgentOpenPages::Never);
        let pid = h.propose("https://example.test/manual", "Manual", "Reference");
        h.pump_polls();

        assert!(!h.app.panel_open(&h.ui.cx, Panel::Web));
        assert!(h.webviews.commands.borrow().is_empty());
        assert!(h.ui.rect_of(Id::new("web-prop-open").with(&pid)).is_none());
        assert!(h.ui.rect_of(Id::new("web-prop-external").with(&pid)).is_some());

        h.click(Id::new("web-prop-external").with(&pid));
        assert_eq!(*h.webviews.external_urls.borrow(), vec!["https://example.test/manual".to_owned()]);
    }
}

#[test]
fn webview_hides_under_menus_palette_and_dialogs_and_shows_placeholder() {
    let mut h = Harness::with_setting("overlays", "auto");
    h.propose("https://example.test/docs", "Docs", "API reference");
    h.pump_polls();
    assert!(h.webviews.is_visible());

    // Open Settings menu -> webview hides immediately and placeholder card announces pause.
    h.click(ids::menu_button("Settings"));
    assert!(!h.webviews.is_visible());
    assert!(
        h.tree()
            .by_role(Role::Note)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.contains("Web view paused while menu is open"))),
        "{}",
        h.tree().dump()
    );
    // Close menu -> webview comes back.
    h.app.handle(&mut h.ui.cx, Msg::CloseMenu);
    h.frames(3);
    assert!(h.webviews.is_visible());

    // Open command palette -> webview hides.
    h.app.handle(&mut h.ui.cx, Msg::PaletteOpen(taco_app::PaletteMode::Commands));
    h.frames(3);
    assert!(!h.webviews.is_visible());
    assert!(
        h.tree()
            .by_role(Role::Note)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.contains("Web view paused while command palette is open")))
    );
    h.app.handle(&mut h.ui.cx, Msg::PaletteClose);
    h.frames(3);
    assert!(h.webviews.is_visible());

    // Open modal dialog -> webview hides.
    h.app.run_command(&mut h.ui.cx, "device.join");
    h.frames(3);
    assert!(!h.webviews.is_visible());
    assert!(
        h.tree()
            .by_role(Role::Note)
            .iter()
            .any(|n| n.label().is_some_and(|l| l.contains("Web view paused while dialog is open")))
    );
    h.app.handle(&mut h.ui.cx, Msg::Session(taco_app::SessionAction::Close));
    h.frames(3);
    assert!(h.webviews.is_visible());

    // Hide Panel::Web via the rail -> webview hides.
    h.app.handle(&mut h.ui.cx, Msg::TogglePanel(Panel::Web));
    h.frames(3);
    assert!(!h.webviews.is_visible());
}

#[test]
fn settings_menu_exposes_open_agent_pages_and_persists_choice() {
    let mut h = Harness::new("settings-menu");
    h.click(ids::menu_button("Settings"));
    let t = h.tree();
    let item = t.expect(Role::MenuItem, "Open agent pages");
    assert_eq!(item.is_expanded(), Some(false));

    // Running the commands updates the live setting.
    h.app.run_command(&mut h.ui.cx, "agents.open_pages_auto");
    h.frames(3);
    assert_eq!(h.app.effective_open_pages(), AgentOpenPages::Auto);

    h.app.run_command(&mut h.ui.cx, "agents.open_pages_never");
    h.frames(3);
    assert_eq!(h.app.effective_open_pages(), AgentOpenPages::Never);

    h.app.run_command(&mut h.ui.cx, "agents.open_pages_ask");
    h.frames(3);
    assert_eq!(h.app.effective_open_pages(), AgentOpenPages::Ask);

    // Re-open Settings menu and open the submenu via its bounds to verify checked state.
    h.app.handle(&mut h.ui.cx, Msg::CloseMenu);
    h.frames(2);
    h.click(ids::menu_button("Settings"));
    let bounds = h.tree().expect(Role::MenuItem, "Open agent pages").bounds().expect("menu item bounds");
    let (cx, cy) = (((bounds.x0 + bounds.x1) / 2.0) as f32, ((bounds.y0 + bounds.y1) / 2.0) as f32);
    h.ui.pointer_down(cx, cy, Button::Primary, Modifiers::NONE, false);
    h.ui.pointer_up(cx, cy, Button::Primary, Modifiers::NONE, false);
    h.frames(4);
    assert_eq!(h.tree().expect(Role::MenuItemCheckBox, "Ask before opening").toggled(), Some(Toggled::True));
    assert_eq!(h.tree().expect(Role::MenuItemCheckBox, "Open automatically").toggled(), Some(Toggled::False));
    assert_eq!(
        h.tree().expect(Role::MenuItemCheckBox, "Never embed (external browser)").toggled(),
        Some(Toggled::False)
    );
}

#[test]
fn phone_layout_shows_web_panel_and_hides_webview_when_another_panel_is_active() {
    let mut h = Harness::phone("phone-web", "auto");
    assert!(h.app.phone_mode());

    h.propose("https://example.test/mobile", "Mobile spec", "Read on phone");
    h.pump_polls();

    assert_eq!(h.app.phone_panel(), Panel::Web.id());
    assert!(h.webviews.is_visible());
    assert_eq!(h.tree().expect(Role::TextInput, "Web address").value(), Some("https://example.test/mobile"));

    // Switching to another panel hides the native webview immediately.
    h.app.handle(&mut h.ui.cx, Msg::PhonePanel(Panel::Editor.id().to_owned()));
    h.frames(3);
    assert_eq!(h.app.phone_panel(), Panel::Editor.id());
    assert!(!h.webviews.is_visible());

    // Switching back to Web restores visibility.
    h.app.handle(&mut h.ui.cx, Msg::PhonePanel(Panel::Web.id().to_owned()));
    h.frames(3);
    assert!(h.webviews.is_visible());
}

#[test]
fn typing_address_in_web_panel_navigates_validates_and_escape_restores() {
    let mut h = Harness::new("typed-addr");
    h.app.handle(&mut h.ui.cx, Msg::TogglePanel(Panel::Web));
    h.frames(4);

    // Focus Web address bar, type a bare host `example.com`, press Enter -> navigates to https://example.com/.
    h.click(ids::web_address_bar());
    h.ui.text_input(&TextInput::Insert("example.com".into()));
    h.frames(2);
    h.ui.key_down(&Keystroke::parse("enter").unwrap(), None);
    h.frames(4);

    assert_eq!(h.app.web_current_url(), Some("https://example.com/"));
    assert_eq!(h.webviews.last_navigated_url().as_deref(), Some("https://example.com/"));
    assert!(h.webviews.is_visible());
    assert_eq!(h.tree().expect(Role::TextInput, "Web address").value(), Some("https://example.com/"));

    // Start typing something else, then press Escape -> restores the current URL without navigating.
    h.click(ids::web_address_bar());
    h.ui.key_down(&Keystroke::parse("ctrl-a").unwrap(), None);
    h.ui.text_input(&TextInput::Insert("unfinished.example".into()));
    h.frames(2);
    assert_eq!(h.tree().expect(Role::TextInput, "Web address").value(), Some("unfinished.example"));
    h.ui.key_down(&Keystroke::parse("escape").unwrap(), None);
    h.frames(4);
    assert_eq!(h.tree().expect(Role::TextInput, "Web address").value(), Some("https://example.com/"));
    assert_eq!(h.app.web_current_url(), Some("https://example.com/"));

    // Disallowed scheme is rejected with a notice and does not navigate.
    h.click(ids::web_address_bar());
    h.ui.key_down(&Keystroke::parse("ctrl-a").unwrap(), None);
    h.ui.text_input(&TextInput::Insert("file:///etc/passwd".into()));
    h.frames(2);
    h.ui.key_down(&Keystroke::parse("enter").unwrap(), None);
    h.frames(4);
    assert_eq!(h.app.web_current_url(), Some("https://example.com/"));
    assert_eq!(h.webviews.last_navigated_url().as_deref(), Some("https://example.com/"));
    assert!(
        h.tree().by_role(Role::Note).iter().any(|n| n.label().is_some_and(|l| l.contains("not allowed"))),
        "{}",
        h.tree().dump()
    );
    // Escape clears the bad input back to the loaded URL.
    h.ui.key_down(&Keystroke::parse("escape").unwrap(), None);
    h.frames(4);
    assert_eq!(h.tree().expect(Role::TextInput, "Web address").value(), Some("https://example.com/"));

    // Redirect reported by the platform updates the editable address field too.
    h.webviews.push_event(WebViewEvent::UrlChanged("https://example.com/welcome".into()));
    h.frames(3);
    assert_eq!(h.tree().expect(Role::TextInput, "Web address").value(), Some("https://example.com/welcome"));
}

#[test]
fn typed_address_ignores_agents_open_pages_never_while_agent_proposals_still_obey_it() {
    let mut h = Harness::with_setting("typed-never", "never");
    assert_eq!(h.app.effective_open_pages(), AgentOpenPages::Never);

    // Agent proposal still obeys `agents.open_pages = "never"`.
    let pid = h.propose("https://example.test/from-agent", "Agent doc", "Ref");
    h.pump_polls();
    assert!(!h.app.panel_open(&h.ui.cx, Panel::Web));
    assert!(h.ui.rect_of(Id::new("web-prop-open").with(&pid)).is_none());

    // Opening Panel::Web manually and typing an address navigates and embeds normally.
    h.app.handle(&mut h.ui.cx, Msg::TogglePanel(Panel::Web));
    h.frames(4);
    h.click(ids::web_address_bar());
    h.ui.text_input(&TextInput::Insert("example.test/typed".into()));
    h.frames(2);
    h.ui.key_down(&Keystroke::parse("enter").unwrap(), None);
    h.frames(4);

    assert_eq!(h.app.web_current_url(), Some("https://example.test/typed"));
    assert_eq!(h.webviews.last_navigated_url().as_deref(), Some("https://example.test/typed"));
    assert!(h.webviews.is_visible());
    assert_eq!(h.tree().expect(Role::TextInput, "Web address").value(), Some("https://example.test/typed"));
    assert!(h.ui.audit_accessibility().is_empty(), "{:?}", h.ui.audit_accessibility());
}
