//! Settings in three layers: group, machine, project. The more specific layer wins (spec 7.2).
//!
//! Each layer is a TOML table. This module only parses, merges and serializes; reading and
//! writing the files is the host's job (the group and machine files are plain files on this
//! device, the project file is read through the workspace), so the same code serves a remote
//! workspace.
//!
//! ```toml
//! theme = "dark"                 # light, dark, ember, tidewater, contrast-night, dune, parchment, contrast-day,
//!                                # or the id of a file in the themes folder (user_themes)
//! reduced_motion = false
//! auto_save = true               # save a changed file about a second after the last edit
//!
//! [editor]
//! tab_size = 4
//!
//! [files]
//! exclude = [".git", "target", "node_modules"]
//!
//! [terminal]
//! shell = "bash"
//!
//! [lsp]
//! rust = "rust-analyzer"         # or "off"
//!
//! [session]
//! remote = "https://git.example/me/project.git"   # where `refs/taco/<group>/...` live
//! adapter = "http"               # or "git" (the command line, desktops only)
//! token_env = "TACO_SESSION_TOKEN"  # the environment variable that holds the remote's token
//!
//! [agents]
//! open_pages = "ask"             # "ask" (default), "auto", or "never"
//! ```

use toml::{Table, Value};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Layer {
    /// Shared by every device of the group (synchronized and signed by the session layer).
    Group,
    /// This device only.
    Machine,
    /// One project, in `.taco/settings.toml` inside the workspace.
    Project,
}

impl Layer {
    pub const ALL: [Layer; 3] = [Layer::Group, Layer::Machine, Layer::Project];

    pub fn name(self) -> &'static str {
        match self {
            Layer::Group => "group",
            Layer::Machine => "machine",
            Layer::Project => "project",
        }
    }
}

/// How this device handles web pages proposed by an agent (`agents.open_pages`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentOpenPages {
    /// Show a proposal card in the agent's chat with Open and Dismiss (default).
    #[default]
    Ask,
    /// Open the proposed page in the Web panel immediately and keep a card with Close in the chat.
    Auto,
    /// Never embed web content; show the URL with "Open in external browser" only.
    Never,
}

impl AgentOpenPages {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentOpenPages::Ask => "ask",
            AgentOpenPages::Auto => "auto",
            AgentOpenPages::Never => "never",
        }
    }

    pub fn parse(s: &str) -> Option<AgentOpenPages> {
        match s {
            "ask" => Some(AgentOpenPages::Ask),
            "auto" => Some(AgentOpenPages::Auto),
            "never" => Some(AgentOpenPages::Never),
            _ => None,
        }
    }
}

/// How this device handles UI control and editor editing calls from an agent (`agents.ui_control`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AgentUiControl {
    /// Show a compact approval in the agent's chat for each state-changing call (default).
    #[default]
    Ask,
    /// Run non-destructive calls automatically and log a short line in the chat; destructive calls still ask.
    Auto,
    /// Refuse all state-changing UI control calls with a clear error.
    Never,
}

impl AgentUiControl {
    pub fn as_str(self) -> &'static str {
        match self {
            AgentUiControl::Ask => "ask",
            AgentUiControl::Auto => "auto",
            AgentUiControl::Never => "never",
        }
    }

    pub fn parse(s: &str) -> Option<AgentUiControl> {
        match s {
            "ask" => Some(AgentUiControl::Ask),
            "auto" => Some(AgentUiControl::Auto),
            "never" => Some(AgentUiControl::Never),
            _ => None,
        }
    }

    pub fn to_wire(self) -> taco_agents::UiControlMode {
        match self {
            AgentUiControl::Ask => taco_agents::UiControlMode::Ask,
            AgentUiControl::Auto => taco_agents::UiControlMode::Auto,
            AgentUiControl::Never => taco_agents::UiControlMode::Never,
        }
    }
}

/// The settings the application reads, with the defaults used for anything the layers leave out.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// The id of a theme (`dark`, `contrast-night`, ...); see `Theme::ids`.
    pub theme: String,
    pub reduced_motion: bool,
    /// Save a changed file about a second after the last edit, when the focus leaves the editor or
    /// the window, and before the window closes. Ctrl+S saves at once either way.
    pub auto_save: bool,
    pub tab_size: usize,
    /// Names left out of the file tree, the file list and find in files.
    pub exclude: Vec<String>,
    /// The program the terminal panel starts; the platform's login shell when unset.
    pub shell: Option<String>,
    /// The language server for Rust: a program name, or "off". Unset means rust-analyzer in a
    /// workspace that has a Cargo.toml.
    pub lsp_rust: Option<String>,
    /// The git remote that keeps the session; sessions are off without it.
    pub session_remote: Option<String>,
    pub session_adapter: crate::session::Adapter,
    /// The environment variable the remote's token is read from. The token itself is never a
    /// setting: the platform keystore comes later (spec 11), the variable until then.
    pub session_token_env: String,
    /// A file the remote's token is read from when the variable is not set (first line, white space
    /// trimmed). For a device that cannot set variables, like a tablet: put the file in the
    /// configuration folder and keep it private.
    pub session_token_file: Option<String>,
    /// The relays the node inside the app uses: `public`, `none` or the URL(s) of a relay of your own
    /// (`network.relay`, the text of `taco-node --relay`). The file `relay` in the node's folder wins over it.
    /// Unset means the home network only.
    pub network_relay: Option<String>,
    /// Look at the release feed at start and every few hours (`updates.check`). Off: only "Check for updates" looks.
    pub updates_check: bool,
    /// Install a newer version when one is found, at a safe moment, without the question (`updates.install`). This is
    /// the standing consent of the person, so it is read from the machine file only: not from the group file, which
    /// other devices write, and not from a project, which comes with a repository.
    pub updates_install: bool,
    /// How this device opens web pages proposed by an agent (`agents.open_pages`): `ask` (default),
    /// `auto`, or `never`. A project file cannot escalate this setting to `auto`.
    pub agents_open_pages: AgentOpenPages,
    /// How this device handles UI control calls from an agent (`agents.ui_control`): `ask` (default),
    /// `auto`, or `never`. A project file cannot escalate this setting to `auto`.
    pub agents_ui_control: AgentUiControl,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            theme: taco_ui::DEFAULT_THEME.to_owned(),
            reduced_motion: false,
            auto_save: true,
            tab_size: 4,
            exclude: vec![".git".into(), "target".into(), "node_modules".into()],
            shell: None,
            lsp_rust: None,
            session_remote: None,
            session_adapter: crate::session::Adapter::Http,
            session_token_env: "TACO_SESSION_TOKEN".into(),
            session_token_file: None,
            network_relay: None,
            updates_check: true,
            updates_install: false,
            agents_open_pages: AgentOpenPages::Ask,
            agents_ui_control: AgentUiControl::Ask,
        }
    }
}

fn get<'a>(table: &'a Table, path: &str) -> Option<&'a Value> {
    let mut parts = path.split('.');
    let mut value = table.get(parts.next()?)?;
    for part in parts {
        value = value.as_table()?.get(part)?;
    }
    Some(value)
}

impl Settings {
    /// The token of the session remote: the environment variable, else the first line of
    /// `session.token_file`. Empty values count as unset.
    pub fn session_token(&self) -> Option<String> {
        let from_env = std::env::var(&self.session_token_env).ok().filter(|t| !t.trim().is_empty());
        from_env.or_else(|| {
            let path = self.session_token_file.as_ref()?;
            let text = std::fs::read_to_string(path).ok()?;
            Some(text.lines().next()?.trim().to_owned()).filter(|t| !t.is_empty())
        })
    }

    /// Reads the group's and the machine's files: the machine's keys win key by key, as in the editor.
    pub fn from_texts(group: &str, machine: &str) -> Settings {
        let mut layers = SettingsLayers::new();
        let _ = layers.set_text(Layer::Group, group);
        let _ = layers.set_text(Layer::Machine, machine);
        layers.resolved().0
    }

    /// Reads the settings of one file's text (the machine layer on its own, for example).
    pub fn from_text(text: &str) -> Settings {
        toml::from_str::<Table>(text).map(|t| Settings::from_table(&t).0).unwrap_or_default()
    }

    /// Reads a merged table. A value of the wrong type is ignored and reported in the returned
    /// list, so a typo in a file does not stop the editor from starting.
    pub fn from_table(table: &Table) -> (Settings, Vec<String>) {
        let mut s = Settings::default();
        let mut problems = Vec::new();
        let mut bad = |key: &str, want: &str| problems.push(format!("setting `{key}` must be {want}"));
        if let Some(v) = get(table, "theme") {
            match v.as_str().and_then(<taco_ui::Theme as taco_ui::ThemeExt>::by_id) {
                Some(t) => s.theme = t.id.to_owned(),
                // Not a built-in theme: the id of a theme file in the themes folder. Whether such a file exists
                // is for the app to say when it applies the setting (it has the folder; this table does not).
                None => match v.as_str().filter(|id| crate::user_themes::is_theme_id(id)) {
                    Some(id) => s.theme = id.to_owned(),
                    None => bad(
                        "theme",
                        "the id of a theme: light, dark, ember, tidewater, contrast-night, dune, parchment, contrast-day, or the id of a file in the themes folder",
                    ),
                },
            }
        }
        if let Some(v) = get(table, "reduced_motion") {
            match v.as_bool() {
                Some(b) => s.reduced_motion = b,
                None => bad("reduced_motion", "true or false"),
            }
        }
        if let Some(v) = get(table, "auto_save") {
            match v.as_bool() {
                Some(b) => s.auto_save = b,
                None => bad("auto_save", "true or false"),
            }
        }
        if let Some(v) = get(table, "editor.tab_size") {
            match v.as_integer().filter(|n| (1..=16).contains(n)) {
                Some(n) => s.tab_size = n as usize,
                None => bad("editor.tab_size", "a number from 1 to 16"),
            }
        }
        if let Some(v) = get(table, "files.exclude") {
            match v.as_array().map(|a| a.iter().map(|x| x.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>()) {
                Some(Some(list)) => s.exclude = list,
                _ => bad("files.exclude", "a list of names"),
            }
        }
        if let Some(v) = get(table, "terminal.shell") {
            match v.as_str() {
                Some(p) => s.shell = Some(p.to_owned()),
                None => bad("terminal.shell", "a program name"),
            }
        }
        if let Some(v) = get(table, "lsp.rust") {
            match v.as_str() {
                Some(p) => s.lsp_rust = Some(p.to_owned()),
                None => bad("lsp.rust", "a program name or \"off\""),
            }
        }
        if let Some(v) = get(table, "session.remote") {
            match v.as_str() {
                Some(u) if !u.trim().is_empty() => s.session_remote = Some(u.trim().to_owned()),
                _ => bad("session.remote", "a git URL"),
            }
        }
        if let Some(v) = get(table, "session.adapter") {
            match v.as_str() {
                Some("http") => s.session_adapter = crate::session::Adapter::Http,
                Some("git") => s.session_adapter = crate::session::Adapter::GitCli,
                _ => bad("session.adapter", "\"http\" or \"git\""),
            }
        }
        if let Some(v) = get(table, "session.token_env") {
            match v.as_str() {
                Some(n) if !n.is_empty() => s.session_token_env = n.to_owned(),
                _ => bad("session.token_env", "the name of an environment variable"),
            }
        }
        if let Some(v) = get(table, "network.relay") {
            match v.as_str() {
                Some(r) if !r.trim().is_empty() => s.network_relay = Some(r.trim().to_owned()),
                _ => bad("network.relay", "public, none or a relay URL"),
            }
        }
        if let Some(v) = get(table, "updates.check") {
            match v.as_bool() {
                Some(b) => s.updates_check = b,
                None => bad("updates.check", "true or false"),
            }
        }
        if let Some(v) = get(table, "updates.install") {
            match v.as_bool() {
                Some(b) => s.updates_install = b,
                None => bad("updates.install", "true or false"),
            }
        }
        if let Some(v) = get(table, "session.token_file") {
            match v.as_str() {
                Some(p) if !p.trim().is_empty() => s.session_token_file = Some(p.trim().to_owned()),
                _ => bad("session.token_file", "the path of a file"),
            }
        }
        if let Some(v) = get(table, "agents.open_pages") {
            match v.as_str().and_then(AgentOpenPages::parse) {
                Some(mode) => s.agents_open_pages = mode,
                None => bad("agents.open_pages", "\"ask\", \"auto\" or \"never\""),
            }
        }
        if let Some(v) = get(table, "agents.ui_control") {
            match v.as_str().and_then(AgentUiControl::parse) {
                Some(mode) => s.agents_ui_control = mode,
                None => bad("agents.ui_control", "\"ask\", \"auto\" or \"never\""),
            }
        }
        (s, problems)
    }
}

/// Schema metadata for one Taco setting, shared by settings UI validation and `taco_get_setting` /
/// `taco_set_setting`.
#[derive(Clone, Copy, Debug)]
pub struct SettingSpec {
    pub key: &'static str,
    pub value_type: &'static str,
    /// True for security- or group-affecting settings that ALWAYS require explicit user approval.
    pub sensitive: bool,
    pub description: &'static str,
}

pub const SETTING_SPECS: &[SettingSpec] = &[
    SettingSpec {
        key: "theme",
        value_type: "string (theme id)",
        sensitive: false,
        description: "Active theme id (light, dark, ember, tidewater, contrast-night, dune, parchment, contrast-day, or a user theme id)",
    },
    SettingSpec {
        key: "reduced_motion",
        value_type: "boolean",
        sensitive: false,
        description: "Disable animations and transitions",
    },
    SettingSpec {
        key: "auto_save",
        value_type: "boolean",
        sensitive: false,
        description: "Automatically save changed buffers shortly after edits",
    },
    SettingSpec {
        key: "editor.tab_size",
        value_type: "integer (1..=16)",
        sensitive: false,
        description: "Number of spaces per indentation level",
    },
    SettingSpec {
        key: "files.exclude",
        value_type: "array of strings",
        sensitive: false,
        description: "Folder and file names excluded from Explorer and search",
    },
    SettingSpec {
        key: "terminal.shell",
        value_type: "string",
        sensitive: true,
        description: "Program started in the terminal panel",
    },
    SettingSpec {
        key: "lsp.rust",
        value_type: "string",
        sensitive: true,
        description: "Rust language server command or \"off\"",
    },
    SettingSpec {
        key: "session.remote",
        value_type: "string",
        sensitive: true,
        description: "Git remote URL for session synchronization",
    },
    SettingSpec {
        key: "session.adapter",
        value_type: "enum (\"http\" | \"git\")",
        sensitive: true,
        description: "Transport adapter for session synchronization",
    },
    SettingSpec {
        key: "session.token_env",
        value_type: "string",
        sensitive: true,
        description: "Environment variable name holding the session remote token",
    },
    SettingSpec {
        key: "session.token_file",
        value_type: "string",
        sensitive: true,
        description: "Path to a private file holding the session remote token",
    },
    SettingSpec {
        key: "network.relay",
        value_type: "string",
        sensitive: true,
        description: "Relay configuration for the node (public, none, or relay URL)",
    },
    SettingSpec {
        key: "updates.check",
        value_type: "boolean",
        sensitive: true,
        description: "Check the release feed for updates automatically",
    },
    SettingSpec {
        key: "updates.install",
        value_type: "boolean",
        sensitive: true,
        description: "Install updates automatically without asking",
    },
    SettingSpec {
        key: "agents.open_pages",
        value_type: "enum (\"ask\" | \"auto\" | \"never\")",
        sensitive: true,
        description: "How this device handles web pages proposed by agents",
    },
    SettingSpec {
        key: "agents.ui_control",
        value_type: "enum (\"ask\" | \"auto\" | \"never\")",
        sensitive: true,
        description: "How this device handles UI control and editor editing calls from agents",
    },
];

pub fn find_setting_spec(key: &str) -> Option<&'static SettingSpec> {
    SETTING_SPECS.iter().find(|s| s.key == key)
}

/// Whether modifying `key` affects security, updates, consent, or group sync (always asks).
pub fn is_sensitive_setting(key: &str) -> bool {
    find_setting_spec(key).is_none_or(|s| s.sensitive)
}

/// Validates a JSON value against Taco's settings schema and converts it into a [`toml::Value`].
pub fn validate_setting_json(
    key: &str,
    value: &serde_json::Value,
    user_theme_ids: &[String],
) -> Result<Value, String> {
    let Some(_spec) = find_setting_spec(key) else {
        let valid: Vec<&str> = SETTING_SPECS.iter().map(|s| s.key).collect();
        return Err(format!("unknown setting `{key}`; valid settings are {}", valid.join(", ")));
    };
    let toml_val = match key {
        "theme" => {
            let s = value.as_str().ok_or_else(|| "setting `theme` must be a theme id string".to_owned())?;
            if let Some(t) = <taco_ui::Theme as taco_ui::ThemeExt>::by_id(s) {
                Value::String(t.id.to_owned())
            } else if user_theme_ids.iter().any(|id| id == s) {
                Value::String(s.to_owned())
            } else {
                let mut ids: Vec<String> =
                    <taco_ui::Theme as taco_ui::ThemeExt>::ids().into_iter().map(str::to_owned).collect();
                ids.extend(user_theme_ids.iter().cloned());
                return Err(format!("unknown theme `{s}`; valid themes are {}", ids.join(", ")));
            }
        }
        "reduced_motion" | "auto_save" | "updates.check" | "updates.install" => {
            let b = value.as_bool().ok_or_else(|| format!("setting `{key}` must be true or false"))?;
            Value::Boolean(b)
        }
        "editor.tab_size" => {
            let n = value
                .as_i64()
                .filter(|n| (1..=16).contains(n))
                .ok_or_else(|| "setting `editor.tab_size` must be an integer from 1 to 16".to_owned())?;
            Value::Integer(n)
        }
        "files.exclude" => {
            let arr = value.as_array().ok_or_else(|| "setting `files.exclude` must be an array of strings".to_owned())?;
            let mut items = Vec::with_capacity(arr.len());
            for item in arr {
                let s = item
                    .as_str()
                    .ok_or_else(|| "setting `files.exclude` must contain only strings".to_owned())?;
                items.push(Value::String(s.to_owned()));
            }
            Value::Array(items)
        }
        "terminal.shell" | "lsp.rust" => {
            let s = value.as_str().ok_or_else(|| format!("setting `{key}` must be a string"))?;
            Value::String(s.to_owned())
        }
        "session.remote" | "session.token_env" | "session.token_file" | "network.relay" => {
            let s = value
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| format!("setting `{key}` must be a non-empty string"))?;
            Value::String(s.to_owned())
        }
        "session.adapter" => match value.as_str() {
            Some("http") => Value::String("http".into()),
            Some("git") => Value::String("git".into()),
            _ => return Err("setting `session.adapter` must be \"http\" or \"git\"".into()),
        },
        "agents.open_pages" => match value.as_str().and_then(AgentOpenPages::parse) {
            Some(mode) => Value::String(mode.as_str().into()),
            None => return Err("setting `agents.open_pages` must be \"ask\", \"auto\" or \"never\"".into()),
        },
        "agents.ui_control" => match value.as_str().and_then(AgentUiControl::parse) {
            Some(mode) => Value::String(mode.as_str().into()),
            None => return Err("setting `agents.ui_control` must be \"ask\", \"auto\" or \"never\"".into()),
        },
        _ => return Err(format!("setting `{key}` is not writable")),
    };
    // Double-check against Settings::from_table so validation stays 100% consistent.
    let mut probe = SettingsLayers::new();
    probe.set_value(Layer::Machine, key, toml_val.clone());
    let (_, problems) = probe.resolved();
    if let Some(first) = problems.first() {
        return Err(first.clone());
    }
    Ok(toml_val)
}

impl Settings {
    /// Returns the structured JSON value of a single known setting.
    pub fn value_json(&self, key: &str) -> Option<serde_json::Value> {
        use serde_json::json;
        Some(match key {
            "theme" => json!(self.theme),
            "reduced_motion" => json!(self.reduced_motion),
            "auto_save" => json!(self.auto_save),
            "editor.tab_size" => json!(self.tab_size),
            "files.exclude" => json!(self.exclude),
            "terminal.shell" => json!(self.shell),
            "lsp.rust" => json!(self.lsp_rust),
            "session.remote" => json!(self.session_remote),
            "session.adapter" => json!(match self.session_adapter {
                crate::session::Adapter::Http => "http",
                crate::session::Adapter::GitCli => "git",
            }),
            "session.token_env" => json!(self.session_token_env),
            "session.token_file" => json!(self.session_token_file),
            "network.relay" => json!(self.network_relay),
            "updates.check" => json!(self.updates_check),
            "updates.install" => json!(self.updates_install),
            "agents.open_pages" => json!(self.agents_open_pages.as_str()),
            "agents.ui_control" => json!(self.agents_ui_control.as_str()),
            _ => return None,
        })
    }

    /// Structured snapshot of every known setting (current value, default, diff flag, origin layer).
    pub fn snapshot(&self, layers: &SettingsLayers) -> Vec<taco_agents::SettingInfo> {
        let defaults = Settings::default();
        SETTING_SPECS
            .iter()
            .filter_map(|spec| {
                let current = self.value_json(spec.key)?;
                let default = defaults.value_json(spec.key)?;
                Some(taco_agents::SettingInfo {
                    key: spec.key.to_owned(),
                    differs_from_default: current != default,
                    value_json: current.to_string(),
                    default_json: default.to_string(),
                    origin: layers.origin(spec.key).map(|l| l.name().to_owned()),
                    value_type: spec.value_type.to_owned(),
                    sensitive: spec.sensitive,
                    description: spec.description.to_owned(),
                })
            })
            .collect()
    }
}

/// Adds `over` onto `base`: tables merge key by key, any other value replaces.
pub fn merge(base: &mut Table, over: &Table) {
    for (k, v) in over {
        match (base.get_mut(k), v) {
            (Some(Value::Table(b)), Value::Table(o)) => merge(b, o),
            _ => {
                base.insert(k.clone(), v.clone());
            }
        }
    }
}

/// The three tables.
#[derive(Clone, Debug, Default)]
pub struct SettingsLayers {
    group: Table,
    machine: Table,
    project: Table,
}

impl SettingsLayers {
    pub fn new() -> SettingsLayers {
        SettingsLayers::default()
    }

    fn slot(&mut self, layer: Layer) -> &mut Table {
        match layer {
            Layer::Group => &mut self.group,
            Layer::Machine => &mut self.machine,
            Layer::Project => &mut self.project,
        }
    }

    pub fn table(&self, layer: Layer) -> &Table {
        match layer {
            Layer::Group => &self.group,
            Layer::Machine => &self.machine,
            Layer::Project => &self.project,
        }
    }

    /// Replaces a layer with the contents of its file. Empty text is an empty layer; text that
    /// does not parse leaves the layer as it was and returns the parser's message.
    pub fn set_text(&mut self, layer: Layer, text: &str) -> Result<(), String> {
        let table: Table = toml::from_str(text).map_err(|e| format!("{} settings: {e}", layer.name()))?;
        *self.slot(layer) = table;
        Ok(())
    }

    /// Sets one value in a layer; `path` is dotted (`editor.tab_size`). Returns the layer's new
    /// text for the host to write to its file.
    pub fn set_value(&mut self, layer: Layer, path: &str, value: Value) -> String {
        let mut parts: Vec<&str> = path.split('.').collect();
        let last = parts.pop().unwrap_or(path);
        let mut table = self.slot(layer);
        for part in parts {
            let entry = table.entry(part.to_owned()).or_insert_with(|| Value::Table(Table::new()));
            if !entry.is_table() {
                *entry = Value::Table(Table::new());
            }
            table = entry.as_table_mut().expect("a table was just made");
        }
        table.insert(last.to_owned(), value);
        self.text(layer)
    }

    /// The layer as TOML text.
    pub fn text(&self, layer: Layer) -> String {
        toml::to_string(self.table(layer)).unwrap_or_default()
    }

    /// The three layers merged, group first and project last.
    pub fn merged(&self) -> Table {
        let mut t = self.group.clone();
        merge(&mut t, &self.machine);
        merge(&mut t, &self.project);
        t
    }

    pub fn resolved(&self) -> (Settings, Vec<String>) {
        let (mut s, problems) = Settings::from_table(&self.merged());
        // A project file comes with a repository and must not switch on updates; the group file is written by other
        // devices and must not give this one a standing consent. See `Settings::updates_install`.
        let mut trusted = self.group.clone();
        merge(&mut trusted, &self.machine);
        s.updates_check = get(&trusted, "updates.check").and_then(Value::as_bool).unwrap_or(true);
        s.updates_install = get(&self.machine, "updates.install").and_then(Value::as_bool).unwrap_or(false);
        // A repository's project settings file must not escalate `agents.open_pages` to `auto`.
        if s.agents_open_pages == AgentOpenPages::Auto {
            let trusted_mode =
                get(&trusted, "agents.open_pages").and_then(Value::as_str).and_then(AgentOpenPages::parse);
            if trusted_mode != Some(AgentOpenPages::Auto) {
                s.agents_open_pages = trusted_mode.unwrap_or(AgentOpenPages::Ask);
            }
        }
        // A repository's project settings file must not escalate `agents.ui_control` to `auto`.
        if s.agents_ui_control == AgentUiControl::Auto {
            let trusted_mode =
                get(&trusted, "agents.ui_control").and_then(Value::as_str).and_then(AgentUiControl::parse);
            if trusted_mode != Some(AgentUiControl::Auto) {
                s.agents_ui_control = trusted_mode.unwrap_or(AgentUiControl::Ask);
            }
        }
        (s, problems)
    }

    /// The layer whose value is in effect for `path`.
    pub fn origin(&self, path: &str) -> Option<Layer> {
        Layer::ALL.into_iter().rev().find(|l| get(self.table(*l), path).is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_more_specific_layer_wins_key_by_key() {
        let mut l = SettingsLayers::new();
        l.set_text(Layer::Group, "theme = \"dark\"\n[editor]\ntab_size = 2\n[terminal]\nshell = \"bash\"\n").unwrap();
        l.set_text(Layer::Machine, "[terminal]\nshell = \"zsh\"\n").unwrap();
        l.set_text(Layer::Project, "[editor]\ntab_size = 8\n").unwrap();
        let (s, problems) = l.resolved();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(s.tab_size, 8);
        assert_eq!(s.shell.as_deref(), Some("zsh"));
        assert_eq!(s.theme, "dark");
        assert_eq!(l.origin("editor.tab_size"), Some(Layer::Project));
        assert_eq!(l.origin("terminal.shell"), Some(Layer::Machine));
        assert_eq!(l.origin("theme"), Some(Layer::Group));
        assert_eq!(l.origin("reduced_motion"), None);
    }

    #[test]
    fn the_token_comes_from_the_variable_or_from_a_file() {
        let dir = std::env::temp_dir().join(format!("taco-token-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("token");
        std::fs::write(&file, "  from-file  \nsecond line\n").unwrap();
        let name = "TACO_TEST_TOKEN_UNSET_VARIABLE";
        let text = format!(
            "[session]\ntoken_env = \"{name}\"\ntoken_file = \"{}\"\n",
            file.to_string_lossy().replace('\\', "/")
        );
        let settings = Settings::from_text(&text);
        assert_eq!(settings.session_token().as_deref(), Some("from-file"));
        std::fs::write(&file, "\n").unwrap();
        assert_eq!(settings.session_token(), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_relay_comes_from_the_settings_and_the_machine_wins() {
        let s = Settings::from_texts(
            "[network]
relay = \"https://relay.example.net/\"
",
            "",
        );
        assert_eq!(s.network_relay.as_deref(), Some("https://relay.example.net/"));
        let s = Settings::from_texts(
            "[network]
relay = \"https://relay.example.net/\"
",
            "[network]
relay = \"none\"
",
        );
        assert_eq!(s.network_relay.as_deref(), Some("none"));
        assert_eq!(Settings::from_texts("", "").network_relay, None);
    }

    #[test]
    fn auto_save_is_on_by_default_and_the_project_overrides_the_machine() {
        assert!(Settings::default().auto_save);
        let mut l = SettingsLayers::new();
        l.set_text(Layer::Machine, "auto_save = false\n").unwrap();
        assert!(!l.resolved().0.auto_save);
        l.set_text(Layer::Project, "auto_save = true\n").unwrap();
        assert!(l.resolved().0.auto_save);
        l.set_text(Layer::Project, "auto_save = \"later\"\n").unwrap();
        let (s, problems) = l.resolved();
        assert!(s.auto_save, "a wrong type is ignored and the default applies");
        assert_eq!(problems.len(), 1);
    }

    #[test]
    fn defaults_apply_to_anything_left_out() {
        let (s, p) = SettingsLayers::new().resolved();
        assert_eq!(s, Settings::default());
        assert!(p.is_empty());
        assert!(s.exclude.contains(&"target".to_owned()));
    }

    #[test]
    fn the_session_remote_comes_from_the_most_specific_layer_that_names_it() {
        let mut l = SettingsLayers::new();
        l.set_text(
            Layer::Group,
            "[session]
remote = \"http://group/x.git\"
adapter = \"git\"
",
        )
        .unwrap();
        l.set_text(
            Layer::Project,
            "[session]
remote = \"http://project/x.git\"
",
        )
        .unwrap();
        let (s, problems) = l.resolved();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(s.session_remote.as_deref(), Some("http://project/x.git"));
        assert_eq!(s.session_adapter, crate::session::Adapter::GitCli);
        assert_eq!(s.session_token_env, "TACO_SESSION_TOKEN");
        assert_eq!(Settings::default().session_remote, None);
        l.set_text(
            Layer::Machine,
            "[session]
adapter = \"ftp\"
",
        )
        .unwrap();
        assert_eq!(l.resolved().1.len(), 1);
    }

    #[test]
    fn a_wrong_type_is_reported_and_ignored() {
        let mut l = SettingsLayers::new();
        l.set_text(Layer::Machine, "reduced_motion = \"yes\"\n[editor]\ntab_size = 99\n").unwrap();
        let (s, problems) = l.resolved();
        assert!(!s.reduced_motion);
        assert_eq!(s.tab_size, 4);
        assert_eq!(problems.len(), 2, "{problems:?}");
    }

    #[test]
    fn a_file_that_does_not_parse_leaves_the_layer_alone() {
        let mut l = SettingsLayers::new();
        l.set_text(Layer::Project, "theme = \"high-contrast\"").unwrap();
        let err = l.set_text(Layer::Project, "theme = ").unwrap_err();
        assert!(err.starts_with("project settings"), "{err}");
        assert_eq!(l.resolved().0.theme, "contrast-night");
    }

    #[test]
    fn updates_check_by_default_and_never_install_by_default() {
        let s = SettingsLayers::new().resolved().0;
        assert!(s.updates_check && !s.updates_install);
    }

    #[test]
    fn the_standing_consent_to_install_is_read_from_the_machine_file_only() {
        let mut l = SettingsLayers::new();
        l.set_text(
            Layer::Machine,
            "[updates]
install = true
check = false
",
        )
        .unwrap();
        let s = l.resolved().0;
        assert!(s.updates_install && !s.updates_check);
        // The group file is written by other devices, a project file comes with a repository.
        let mut l = SettingsLayers::new();
        l.set_text(
            Layer::Group,
            "[updates]
install = true
",
        )
        .unwrap();
        l.set_text(
            Layer::Project,
            "[updates]
install = true
check = false
",
        )
        .unwrap();
        let s = l.resolved().0;
        assert!(!s.updates_install, "install comes from the machine file only");
        assert!(s.updates_check, "a project cannot turn the check off either");
        // The group file may turn the check off for every device.
        l.set_text(
            Layer::Group,
            "[updates]
check = false
",
        )
        .unwrap();
        assert!(!l.resolved().0.updates_check);
    }

    #[test]
    fn set_value_creates_tables_and_returns_the_text_to_write() {
        let mut l = SettingsLayers::new();
        let text = l.set_value(Layer::Project, "editor.tab_size", Value::Integer(3));
        assert!(text.contains("[editor]") && text.contains("tab_size = 3"), "{text}");
        let mut again = SettingsLayers::new();
        again.set_text(Layer::Project, &text).unwrap();
        assert_eq!(again.resolved().0.tab_size, 3);
    }

    #[test]
    fn agents_open_pages_defaults_to_ask_parses_all_values_and_blocks_project_auto() {
        assert_eq!(Settings::default().agents_open_pages, AgentOpenPages::Ask);

        let mut l = SettingsLayers::new();
        l.set_text(Layer::Machine, "[agents]\nopen_pages = \"auto\"\n").unwrap();
        let (s, problems) = l.resolved();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(s.agents_open_pages, AgentOpenPages::Auto);

        l.set_text(Layer::Machine, "[agents]\nopen_pages = \"never\"\n").unwrap();
        assert_eq!(l.resolved().0.agents_open_pages, AgentOpenPages::Never);

        // Invalid value is reported and falls back to default.
        l.set_text(Layer::Machine, "[agents]\nopen_pages = \"always\"\n").unwrap();
        let (s, problems) = l.resolved();
        assert_eq!(s.agents_open_pages, AgentOpenPages::Ask);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("agents.open_pages"), "{problems:?}");

        // A project file cannot escalate `agents.open_pages` to `auto`, but may restrict it to `never`.
        let mut l = SettingsLayers::new();
        l.set_text(Layer::Project, "[agents]\nopen_pages = \"auto\"\n").unwrap();
        assert_eq!(l.resolved().0.agents_open_pages, AgentOpenPages::Ask);

        l.set_text(Layer::Machine, "[agents]\nopen_pages = \"auto\"\n").unwrap();
        l.set_text(Layer::Project, "[agents]\nopen_pages = \"never\"\n").unwrap();
        assert_eq!(l.resolved().0.agents_open_pages, AgentOpenPages::Never);
    }
}
