//! Git objects built in memory: blobs, trees, commits. Only what a snapshot needs.

use std::collections::BTreeMap;
use std::fmt;

use sha1::{Digest, Sha1};

use crate::StoreError;

/// A SHA-1 object id.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId([u8; 20]);

impl ObjectId {
    /// The id that stands for "no object" in the push protocol.
    pub const ZERO: ObjectId = ObjectId([0; 20]);

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        Some(Self(bytes.try_into().ok()?))
    }

    pub fn from_hex(hex: &str) -> Option<Self> {
        let hex = hex.as_bytes();
        if hex.len() != 40 {
            return None;
        }
        let mut out = [0u8; 20];
        for (i, pair) in hex.chunks(2).enumerate() {
            let hi = (pair[0] as char).to_digit(16)?;
            let lo = (pair[1] as char).to_digit(16)?;
            out[i] = (hi * 16 + lo) as u8;
        }
        Some(Self(out))
    }

    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }

    pub fn to_vec(&self) -> Vec<u8> {
        self.0.to_vec()
    }

    pub fn to_hex(&self) -> String {
        self.0.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn is_zero(&self) -> bool {
        *self == Self::ZERO
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjectId({})", self.to_hex())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Commit,
    Tree,
    Blob,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Commit => "commit",
            Kind::Tree => "tree",
            Kind::Blob => "blob",
        }
    }

    /// The type number in a pack entry header.
    pub(crate) fn pack_type(self) -> u8 {
        match self {
            Kind::Commit => 1,
            Kind::Tree => 2,
            Kind::Blob => 3,
        }
    }
}

/// A loose object: its kind and its content without the `<kind> <size>\0` header.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub kind: Kind,
    pub data: Vec<u8>,
    id: ObjectId,
}

impl Object {
    pub fn new(kind: Kind, data: Vec<u8>) -> Self {
        let mut hasher = Sha1::new();
        hasher.update(format!("{} {}\0", kind.as_str(), data.len()).as_bytes());
        hasher.update(&data);
        let id = ObjectId(hasher.finalize().into());
        Self { kind, data, id }
    }

    pub fn id(&self) -> ObjectId {
        self.id
    }
}

/// A snapshot commit and the objects that come with it.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub commit: ObjectId,
    pub objects: Vec<Object>,
}

/// Tree entry modes: a regular file, an executable file, a directory.
pub const MODE_FILE: u32 = 0o100644;
pub const MODE_EXEC: u32 = 0o100755;
pub const MODE_DIR: u32 = 0o40000;

enum Node {
    Blob(u32, ObjectId),
    Dir(BTreeMap<String, Node>),
}

/// Builds a commit whose tree holds `files` (path with `/` separators to content). All objects
/// are returned, so the caller sends them as they are. A server that already has a blob
/// ignores it: the cost is bandwidth, not correctness.
pub fn build_snapshot(
    files: &BTreeMap<String, Vec<u8>>,
    parents: &[ObjectId],
    message: &str,
    unix_time: i64,
) -> Result<Snapshot, StoreError> {
    let mut objects: Vec<Object> = Vec::new();
    let mut root = BTreeMap::new();
    for (path, content) in files {
        let parts: Vec<&str> = path.split('/').collect();
        for p in &parts {
            if p.is_empty() || *p == "." || *p == ".." || p.eq_ignore_ascii_case(".git") || p.contains('\0') {
                return Err(StoreError::Invalid(format!("path {path:?} in a snapshot")));
            }
        }
        let blob = Object::new(Kind::Blob, content.clone());
        let id = blob.id();
        objects.push(blob);
        insert(&mut root, &parts, (MODE_FILE, id), path)?;
    }
    let tree = write_tree(&root, &mut objects);
    let commit = build_commit(tree, parents, message, unix_time);
    let commit_id = commit.id();
    objects.push(commit);
    let mut seen = std::collections::HashSet::new();
    objects.retain(|o| seen.insert(o.id()));
    Ok(Snapshot { commit: commit_id, objects })
}

/// A commit object on `tree`, written by the placeholder identity `taco`.
pub fn build_commit(tree: ObjectId, parents: &[ObjectId], message: &str, unix_time: i64) -> Object {
    let mut body = format!("tree {tree}\n");
    for p in parents {
        body.push_str(&format!("parent {p}\n"));
    }
    let who = format!("taco <taco@localhost> {unix_time} +0000");
    body.push_str(&format!("author {who}\ncommitter {who}\n\n{message}"));
    if !body.ends_with('\n') {
        body.push('\n');
    }
    Object::new(Kind::Commit, body.into_bytes())
}

/// Builds the tree objects for a flat map of paths to `(mode, blob id)`. Returns the root tree
/// id and every tree object, including trees of directories that did not change.
pub fn build_tree(entries: &BTreeMap<String, (u32, ObjectId)>) -> Result<(ObjectId, Vec<Object>), StoreError> {
    let mut root = BTreeMap::new();
    for (path, (mode, id)) in entries {
        let parts: Vec<&str> = path.split('/').collect();
        for p in &parts {
            if p.is_empty() || *p == "." || *p == ".." || p.eq_ignore_ascii_case(".git") || p.contains('\0') {
                return Err(StoreError::Invalid(format!("path {path:?} in a snapshot")));
            }
        }
        insert(&mut root, &parts, (*mode, *id), path)?;
    }
    let mut objects = Vec::new();
    let id = write_tree(&root, &mut objects);
    Ok((id, objects))
}

/// One entry of a tree object.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub mode: u32,
    pub name: String,
    pub id: ObjectId,
}

impl TreeEntry {
    pub fn is_dir(&self) -> bool {
        self.mode == MODE_DIR
    }
}

/// Parses the content of a tree object.
pub fn parse_tree(mut data: &[u8]) -> Result<Vec<TreeEntry>, StoreError> {
    let bad = || StoreError::Invalid("malformed tree object".into());
    let mut out = Vec::new();
    while !data.is_empty() {
        let space = data.iter().position(|b| *b == b' ').ok_or_else(bad)?;
        let nul = data.iter().position(|b| *b == 0).ok_or_else(bad)?;
        if nul < space || data.len() < nul + 21 {
            return Err(bad());
        }
        let mode =
            u32::from_str_radix(std::str::from_utf8(&data[..space]).map_err(|_| bad())?, 8).map_err(|_| bad())?;
        let name = String::from_utf8_lossy(&data[space + 1..nul]).into_owned();
        let id = ObjectId::from_bytes(&data[nul + 1..nul + 21]).ok_or_else(bad)?;
        out.push(TreeEntry { mode, name, id });
        data = &data[nul + 21..];
    }
    Ok(out)
}

/// The header fields of a commit object that the session code reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitInfo {
    pub tree: ObjectId,
    pub parents: Vec<ObjectId>,
    /// The `author` line without the leading keyword: `Name <mail> time zone`.
    pub author: String,
    pub message: String,
}

/// Parses the content of a commit object.
pub fn parse_commit(data: &[u8]) -> Result<CommitInfo, StoreError> {
    let bad = |what: &str| StoreError::Invalid(format!("malformed commit object: {what}"));
    let text = String::from_utf8_lossy(data);
    let (head, message) = text.split_once("\n\n").unwrap_or((&text, ""));
    let (mut tree, mut parents, mut author) = (None, Vec::new(), String::new());
    for line in head.lines() {
        if let Some(v) = line.strip_prefix("tree ") {
            tree = ObjectId::from_hex(v);
        } else if let Some(v) = line.strip_prefix("parent ") {
            parents.push(ObjectId::from_hex(v).ok_or_else(|| bad("parent"))?);
        } else if let Some(v) = line.strip_prefix("author ") {
            author = v.to_string();
        }
    }
    Ok(CommitInfo { tree: tree.ok_or_else(|| bad("tree"))?, parents, author, message: message.to_string() })
}

fn insert(
    dir: &mut BTreeMap<String, Node>,
    parts: &[&str],
    blob: (u32, ObjectId),
    full: &str,
) -> Result<(), StoreError> {
    let conflict = || StoreError::Invalid(format!("path {full:?} is both a file and a directory"));
    if parts.len() == 1 {
        if dir.insert(parts[0].to_string(), Node::Blob(blob.0, blob.1)).is_some_and(|n| matches!(n, Node::Dir(_))) {
            return Err(conflict());
        }
        return Ok(());
    }
    match dir.entry(parts[0].to_string()).or_insert_with(|| Node::Dir(BTreeMap::new())) {
        Node::Dir(sub) => insert(sub, &parts[1..], blob, full),
        Node::Blob(..) => Err(conflict()),
    }
}

fn write_tree(dir: &BTreeMap<String, Node>, objects: &mut Vec<Object>) -> ObjectId {
    // Git sorts tree entries by name bytes, comparing a directory as if its name ended in '/'.
    let mut entries: Vec<(Vec<u8>, &str, String, ObjectId)> = Vec::new();
    for (name, node) in dir {
        match node {
            Node::Blob(mode, id) => entries.push((name.clone().into_bytes(), name, format!("{mode:o}"), *id)),
            Node::Dir(sub) => {
                let id = write_tree(sub, objects);
                let mut key = name.clone().into_bytes();
                key.push(b'/');
                entries.push((key, name, "40000".to_string(), id));
            }
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    let mut data = Vec::new();
    for (_, name, mode, id) in entries {
        data.extend_from_slice(mode.as_bytes());
        data.push(b' ');
        data.extend_from_slice(name.as_bytes());
        data.push(0);
        data.extend_from_slice(id.as_bytes());
    }
    let tree = Object::new(Kind::Tree, data);
    let id = tree.id();
    objects.push(tree);
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_ids() {
        // The empty blob and the empty tree, as `git hash-object` prints them.
        assert_eq!(Object::new(Kind::Blob, vec![]).id().to_hex(), "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391");
        assert_eq!(Object::new(Kind::Tree, vec![]).id().to_hex(), "4b825dc642cb6eb9a060e54bf8d69288fbee4904");
        let id = ObjectId::from_hex("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391").unwrap();
        assert_eq!(ObjectId::from_bytes(id.as_bytes()), Some(id));
        assert!(ObjectId::from_hex("zz").is_none());
    }

    #[test]
    fn snapshot_rejects_bad_paths() {
        for bad in ["", "/a", "a//b", "a/../b", ".git/config", "a/"] {
            let mut files = BTreeMap::new();
            files.insert(bad.to_string(), vec![1]);
            assert!(build_snapshot(&files, &[], "m", 0).is_err(), "{bad:?}");
        }
        let mut files = BTreeMap::new();
        files.insert("a".to_string(), vec![1]);
        files.insert("a/b".to_string(), vec![2]);
        assert!(build_snapshot(&files, &[], "m", 0).is_err());
    }

    #[test]
    fn tree_order_compares_directories_with_a_slash() {
        // "a-b" < "a.txt" < "a/" (0x2d < 0x2e < 0x2f). A plain name sort would put "a" first.
        let mut files = BTreeMap::new();
        for p in ["a/x", "a-b", "a.txt"] {
            files.insert(p.to_string(), vec![0]);
        }
        let snap = build_snapshot(&files, &[], "m", 0).unwrap();
        let tree = snap.objects.iter().rfind(|o| o.kind == Kind::Tree).unwrap();
        let names: Vec<String> = tree
            .data
            .split(|b| *b == 0)
            .filter_map(|chunk| std::str::from_utf8(chunk).ok())
            .filter_map(|c| c.split(' ').nth(1).map(str::to_string))
            .collect();
        assert!(names[0].ends_with("a-b") || names[0] == "a-b", "{names:?}");
    }
}
