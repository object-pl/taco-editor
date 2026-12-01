//! The messages of the automation endpoint: one JSON object per line in each direction.
//!
//! A request carries the session token, a number the answer repeats, and the operation:
//! `{"token":"...","id":1,"op":"key","keys":"ctrl-s"}`. The answer is
//! `{"id":1,"ok":true,"result":{...}}` or `{"id":1,"ok":false,"error":"..."}`.

use serde::{Deserialize, Serialize};

/// What to act on: a node by id, or the `nth` (from 0) node with a role and a label. A role is
/// compared without case or spaces, so `tree item` and `TreeItem` are the same.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Target {
    /// Serialized as `node`: `id` belongs to the envelope of the request.
    #[serde(default, rename = "node", skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nth: Option<usize>,
}

impl Target {
    pub fn id(id: impl Into<String>) -> Target {
        Target { id: Some(id.into()), ..Target::default() }
    }

    pub fn find(role: impl Into<String>, label: impl Into<String>) -> Target {
        Target { role: Some(role.into()), label: Some(label.into()), ..Target::default() }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    /// A primary-button click at the centre of the node, as a pointer would.
    Click,
    /// Moves keyboard focus to the node without a click.
    Focus,
    /// The accessibility action `click` as an assistive technology sends it (a double tap in
    /// TalkBack, the Invoke pattern in UI Automation), not a pointer event.
    Activate,
}

/// How far one move of a screen reader goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unit {
    Character,
    Word,
    Line,
}

/// What a move read and where the selection went.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Traversal {
    /// The text a screen reader says: the character, the word or the line moved over.
    pub spoken: String,
    /// The new selection as (anchor, focus) chars of the text of the field.
    pub selection: [usize; 2],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// The program, the platform and the window size.
    Hello,
    /// The accessibility tree of the current frame.
    Tree,
    Action {
        #[serde(flatten)]
        target: Target,
        kind: ActionKind,
    },
    /// One move of a screen reader through the focused text field, computed from the tree as the
    /// platform adapters do; the answer is a [`Traversal`].
    Traverse {
        unit: Unit,
        forward: bool,
        #[serde(default)]
        extend: bool,
    },
    /// A key or a chord in the keymap's notation: `enter`, `ctrl-shift-p`.
    Key { keys: String },
    /// Typed text, as a soft keyboard delivers it.
    Text { text: String },
    /// The current frame as a PNG.
    Screenshot,
    /// The status line messages after sequence number `since`.
    Status {
        #[serde(default)]
        since: u64,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Envelope {
    pub token: String,
    #[serde(default)]
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
    pub result: serde_json::Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl Response {
    pub fn ok(result: serde_json::Value) -> Response {
        Response { id: 0, ok: true, result, error: None }
    }

    pub fn err(message: impl Into<String>) -> Response {
        Response { id: 0, ok: false, result: serde_json::Value::Null, error: Some(message.into()) }
    }
}

/// One node of the tree answer, in reading order; `depth` is the nesting.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NodeInfo {
    pub id: String,
    pub depth: usize,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default)]
    pub focused: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    /// `true`, `false` or `mixed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggled: Option<String>,
    #[serde(default)]
    pub disabled: bool,
    /// x0, y0, x1, y1 in physical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<[f64; 4]>,
    /// What a screen reader announces after the label (an editor says where the caret is).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `polite` or `assertive` for a live region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<String>,
    #[serde(default)]
    pub read_only: bool,
    /// A dialog that blocks what is behind it.
    #[serde(default)]
    pub modal: bool,
    /// The actions the node offers: `click`, `focus`, `set_text_selection`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<String>,
    /// The text of a text area: its runs, one per line, joined. `value` of such a node is the
    /// line the caret is on, which is what a screen reader says when the caret arrives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The selection of a text area as (anchor, focus) chars of `text`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<[usize; 2]>,
    /// Column of the caret in its line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<usize>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TreeSnapshot {
    pub nodes: Vec<NodeInfo>,
    /// The id of the focused node.
    pub focus: String,
    /// Physical pixels per logical pixel.
    pub scale: f64,
}

impl TreeSnapshot {
    /// Compares roles the way [`Target`] does.
    pub fn same_role(a: &str, b: &str) -> bool {
        let norm = |s: &str| {
            s.chars().filter(|c| !c.is_whitespace() && *c != '_' && *c != '-').collect::<String>().to_lowercase()
        };
        norm(a) == norm(b)
    }

    pub fn find(&self, role: &str, label: &str) -> Option<&NodeInfo> {
        self.find_nth(role, label, 0)
    }

    /// Whether a node is called `label`: its name is that, or it is a live region, whose name is
    /// its label and its text (`Task status: running`).
    pub fn has_label(n: &NodeInfo, label: &str) -> bool {
        match n.label.as_deref() {
            Some(l) => {
                l == label || (n.live.is_some() && l.strip_prefix(label).is_some_and(|rest| rest.starts_with(": ")))
            }
            None => false,
        }
    }

    pub fn find_nth(&self, role: &str, label: &str, nth: usize) -> Option<&NodeInfo> {
        self.nodes.iter().filter(|n| Self::same_role(&n.role, role) && Self::has_label(n, label)).nth(nth)
    }

    pub fn by_role(&self, role: &str) -> Vec<&NodeInfo> {
        self.nodes.iter().filter(|n| Self::same_role(&n.role, role)).collect()
    }

    pub fn resolve(&self, target: &Target) -> Option<&NodeInfo> {
        if let Some(id) = &target.id {
            return self.nodes.iter().find(|n| &n.id == id);
        }
        let nth = target.nth.unwrap_or(0);
        match (&target.role, &target.label) {
            (Some(r), Some(l)) => self.find_nth(r, l, nth),
            (Some(r), None) => self.by_role(r).into_iter().nth(nth),
            (None, Some(l)) => self.nodes.iter().filter(|n| Self::has_label(n, l)).nth(nth),
            (None, None) => None,
        }
    }

    /// An indented outline with the node ids, the form an agent reads.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        for n in &self.nodes {
            out.push_str(&"  ".repeat(n.depth));
            out.push_str(&format!("[{}] {}", n.id, n.role));
            if let Some(l) = &n.label {
                out.push_str(&format!(" {l:?}"));
            }
            if let Some(v) = &n.value {
                out.push_str(&format!(" value={v:?}"));
            }
            if n.selected == Some(true) {
                out.push_str(" selected");
            }
            match n.expanded {
                Some(true) => out.push_str(" expanded"),
                Some(false) => out.push_str(" collapsed"),
                None => {}
            }
            if let Some(t) = &n.toggled {
                out.push_str(&format!(" toggled={t}"));
            }
            if n.disabled {
                out.push_str(" disabled");
            }
            if n.focused {
                out.push_str(" (focus)");
            }
            out.push('\n');
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub program: String,
    pub platform: String,
    /// The window size in physical pixels.
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusEntry {
    pub seq: u64,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct StatusLog {
    pub entries: Vec<StatusEntry>,
    /// The sequence number to pass as `since` next time.
    pub last: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Screenshot {
    pub width: u32,
    pub height: u32,
    /// The PNG file, base64 encoded.
    pub png_base64: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_one_flat_json_object() {
        let e = Envelope { token: "t".into(), id: 3, request: Request::Key { keys: "ctrl-s".into() } };
        let s = serde_json::to_string(&e).unwrap();
        assert_eq!(s, r#"{"token":"t","id":3,"op":"key","keys":"ctrl-s"}"#);
        let back: Envelope = serde_json::from_str(&s).unwrap();
        assert_eq!(back.request, e.request);
    }

    #[test]
    fn an_action_flattens_its_target() {
        let e = Envelope {
            token: "t".into(),
            id: 1,
            request: Request::Action { target: Target::find("button", "Save"), kind: ActionKind::Click },
        };
        let s = serde_json::to_string(&e).unwrap();
        assert_eq!(s, r#"{"token":"t","id":1,"op":"action","role":"button","label":"Save","kind":"click"}"#);
        let back: Envelope = serde_json::from_str(&s).unwrap();
        assert_eq!(back.request, e.request);
    }

    #[test]
    fn a_node_id_does_not_collide_with_the_request_id() {
        let e = Envelope {
            token: "t".into(),
            id: 7,
            request: Request::Action { target: Target::id("ab12"), kind: ActionKind::Focus },
        };
        let back: Envelope = serde_json::from_str(&serde_json::to_string(&e).unwrap()).unwrap();
        assert_eq!(back.id, 7);
        assert_eq!(back.request, e.request);
    }

    #[test]
    fn roles_compare_without_case_and_spaces() {
        assert!(TreeSnapshot::same_role("tree item", "TreeItem"));
        assert!(TreeSnapshot::same_role("multiline_text_input", "MultilineTextInput"));
        assert!(!TreeSnapshot::same_role("tab", "tab panel"));
    }
}
