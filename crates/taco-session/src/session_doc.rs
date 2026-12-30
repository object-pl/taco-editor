//! The session document: the UI state, encrypted to the group, signed by the device that wrote
//! it, stored as a one-file commit under `refs/taco/<group>/session`.
//!
//! Older devices: `v` is the format version. A reader that does not know a version ignores the
//! document, so a device that has not been updated falls back to the snapshot alone.

use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::{Deserialize, Serialize};

use crate::SessionError;
use crate::crypto::{DeviceId, GroupCrypto};
use crate::git::{Object, ObjectId, Snapshot, build_snapshot, parse_commit, parse_tree};

pub const FORMAT_VERSION: u32 = 1;

/// Objects by id, as returned by a fetch.
pub type ObjectMap = HashMap<ObjectId, Object>;

pub fn object_map(objects: impl IntoIterator<Item = Object>) -> ObjectMap {
    objects.into_iter().map(|o| (o.id(), o)).collect()
}

/// A commit with no parent whose tree holds one file. Documents live in refs this way, because a
/// ref must point at an object and a commit is the kind every server accepts everywhere.
pub fn file_commit(name: &str, content: Vec<u8>, unix_time: i64, message: &str) -> Snapshot {
    let mut files = std::collections::BTreeMap::new();
    files.insert(name.to_string(), content);
    build_snapshot(&files, &[], message, unix_time).expect("a fixed file name is a valid path")
}

/// The content of `name` in the commit `tip`, if the commit, its tree and the blob are in `objects`.
pub fn read_file_commit(objects: &ObjectMap, tip: ObjectId, name: &str) -> Option<Vec<u8>> {
    let commit = parse_commit(&objects.get(&tip)?.data).ok()?;
    let tree = parse_tree(&objects.get(&commit.tree)?.data).ok()?;
    let entry = tree.iter().find(|e| e.name == name && !e.is_dir())?;
    Some(objects.get(&entry.id)?.data.clone())
}

/// A position in a buffer, zero-based.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    pub anchor: Pos,
    pub head: Pos,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scroll {
    pub top_line: u32,
    pub left_col: u32,
}

/// A folded range of lines, inclusive.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoldRange {
    pub start_line: u32,
    pub end_line: u32,
}

/// One open tab.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiTab {
    pub path: String,
    pub cursors: Vec<Pos>,
    pub selections: Vec<Selection>,
    pub scroll: Scroll,
    pub folds: Vec<FoldRange>,
    /// Whether the tab is pinned to the start of its tab strip.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
}

/// The UI state of a session (spec 6): tabs, layout, cursors, selections, scroll, folds.
/// `layout` is the panel arrangement; the UI owns its schema, so it travels as JSON.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UiState {
    pub tabs: Vec<UiTab>,
    pub active_tab: Option<usize>,
    pub layout: serde_json::Value,
}

/// What is encrypted: the UI state and the reference to the snapshot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionPayload {
    pub v: u32,
    /// Hex id of the snapshot commit the UI state belongs to. `None` before the first snapshot.
    pub snapshot: Option<String>,
    pub branch: String,
    /// Paths whose content in the snapshot is an unsaved buffer, not a file on disk.
    pub unsaved: Vec<String>,
    pub ui: UiState,
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    v: u32,
    device: String,
    generation: u64,
    time: i64,
    ciphertext: String,
    signature: String,
}

fn envelope_bytes(device: &str, generation: u64, time: i64, ciphertext: &[u8]) -> Vec<u8> {
    let mut b = format!("taco-session/1\n{device}\n{generation}\n{time}\n").into_bytes();
    b.extend_from_slice(ciphertext);
    b
}

const FILE: &str = "session.json";

/// Encrypts and signs the payload and wraps it in a commit.
pub fn seal(
    crypto: &dyn GroupCrypto,
    payload: &SessionPayload,
    generation: u64,
    unix_time: i64,
) -> Result<Snapshot, SessionError> {
    let plain = serde_json::to_vec(payload).map_err(|e| SessionError::Local(e.to_string()))?;
    let ciphertext = crypto.encrypt(&plain)?;
    let device = crypto.device().0.clone();
    let signature = crypto.sign(&envelope_bytes(&device, generation, unix_time, &ciphertext));
    let env = Envelope {
        v: FORMAT_VERSION,
        device,
        generation,
        time: unix_time,
        ciphertext: B64.encode(&ciphertext),
        signature: B64.encode(signature),
    };
    let json = serde_json::to_vec(&env).map_err(|e| SessionError::Local(e.to_string()))?;
    Ok(file_commit(FILE, json, unix_time, "taco session"))
}

/// A session document that passed its checks.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenedSession {
    pub writer: DeviceId,
    pub generation: u64,
    pub time: i64,
    pub payload: SessionPayload,
}

/// Reads, verifies and decrypts the session commit `tip`. `None` means the document is ignored:
/// missing objects, an unknown version, a signature that does not verify against the group's
/// device list, or a ciphertext this device cannot open (spec 11.2).
pub fn open(crypto: &dyn GroupCrypto, objects: &ObjectMap, tip: ObjectId) -> Option<OpenedSession> {
    let raw = read_file_commit(objects, tip, FILE)?;
    let env: Envelope = serde_json::from_slice(&raw).ok()?;
    if env.v != FORMAT_VERSION {
        return None;
    }
    let ciphertext = B64.decode(&env.ciphertext).ok()?;
    let signature = B64.decode(&env.signature).ok()?;
    let writer = DeviceId(env.device.clone());
    if !crypto.verify(&writer, &envelope_bytes(&env.device, env.generation, env.time, &ciphertext), &signature) {
        return None;
    }
    let plain = crypto.decrypt(&ciphertext).ok()?;
    let payload: SessionPayload = serde_json::from_slice(&plain).ok()?;
    if payload.v != FORMAT_VERSION {
        return None;
    }
    Some(OpenedSession { writer, generation: env.generation, time: env.time, payload })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_commit_roundtrip() {
        let snap = file_commit("a.json", b"{}".to_vec(), 5, "m");
        let map = object_map(snap.objects.clone());
        assert_eq!(read_file_commit(&map, snap.commit, "a.json"), Some(b"{}".to_vec()));
        assert_eq!(read_file_commit(&map, snap.commit, "b.json"), None);
        assert_eq!(read_file_commit(&ObjectMap::new(), snap.commit, "a.json"), None);
    }

    #[test]
    fn ui_state_is_json() {
        let ui = UiState {
            tabs: vec![UiTab {
                path: "src/main.rs".into(),
                cursors: vec![Pos { line: 3, col: 4 }],
                selections: vec![Selection { anchor: Pos { line: 1, col: 0 }, head: Pos { line: 2, col: 5 } }],
                scroll: Scroll { top_line: 10, left_col: 0 },
                folds: vec![FoldRange { start_line: 20, end_line: 30 }],
                pinned: true,
            }],
            active_tab: Some(0),
            layout: serde_json::json!({"sidebar": 240}),
        };
        let back: UiState = serde_json::from_slice(&serde_json::to_vec(&ui).unwrap()).unwrap();
        assert_eq!(back, ui);
        // Older session documents without `pinned` default to unpinned.
        let legacy: UiTab = serde_json::from_str(
            r#"{"path":"README.md","cursors":[],"selections":[],"scroll":{"top_line":0,"left_col":0},"folds":[]}"#,
        )
        .unwrap();
        assert!(!legacy.pinned);
    }
}
