//! Capturing the working state: the files on disk plus the unsaved buffers, as the tree of a
//! snapshot commit (Memento). Only what differs from `HEAD` becomes new objects.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;

use crate::SessionError;
use crate::crypto::{DeviceId, GroupCrypto};
use crate::git::{Object, ObjectId, build_tree, parse_commit};
use crate::local::{Flat, Head, LocalRepo, ScanCache};

/// The default limit for one file in a snapshot.
pub const DEFAULT_MAX_FILE_SIZE: u64 = 8 * 1024 * 1024;

/// The state of the working tree, ready to be wrapped in a commit.
#[derive(Debug)]
pub struct Prepared {
    pub head: Head,
    /// The tree of the full working state.
    pub tree: ObjectId,
    /// Blobs and trees the remote may not have. The commit is added by the caller.
    pub objects: Vec<Object>,
    /// Paths that differ from `HEAD`: added, changed or deleted.
    pub changed: usize,
    /// Files left out because of their size.
    pub skipped: Vec<String>,
}

pub struct Capturer {
    repo: LocalRepo,
    cache: ScanCache,
    head_flat: Option<(Option<ObjectId>, Flat)>,
    max_file_size: u64,
}

impl Capturer {
    pub fn open(workdir: impl AsRef<Path>, max_file_size: u64) -> Result<Self, SessionError> {
        Ok(Self { repo: LocalRepo::open(workdir)?, cache: ScanCache::default(), head_flat: None, max_file_size })
    }

    pub fn repo(&self) -> &LocalRepo {
        &self.repo
    }

    /// The flattened tree of `HEAD`, kept until `HEAD` moves.
    pub fn head_flat(&mut self, head: &Head) -> Result<&Flat, SessionError> {
        let stale = self.head_flat.as_ref().is_none_or(|(c, _)| *c != head.commit);
        if stale {
            let flat = match head.commit {
                Some(c) => self.repo.flatten(self.repo.tree_of(c)?)?,
                None => Flat::default(),
            };
            self.head_flat = Some((head.commit, flat));
        }
        Ok(&self.head_flat.as_ref().expect("just set").1)
    }

    /// Reads the working tree and the buffers and builds the tree. `known` holds ids the remote
    /// has already, so their objects are not sent again.
    pub fn prepare(
        &mut self,
        buffers: &BTreeMap<String, Vec<u8>>,
        known: &HashSet<ObjectId>,
    ) -> Result<Prepared, SessionError> {
        let head = self.repo.head()?;
        self.head_flat(&head)?;
        let flat = &self.head_flat.as_ref().expect("just set").1;
        let scan = self.repo.scan(flat, &mut self.cache, buffers, known, self.max_file_size)?;
        let (tree, trees) = build_tree(&scan.entries)?;
        let changed = scan.entries.iter().filter(|(p, v)| flat.files.get(*p) != Some(v)).count()
            + flat.files.keys().filter(|p| !scan.entries.contains_key(*p)).count();
        let mut objects = scan.blobs;
        objects.extend(trees.into_iter().filter(|t| !flat.trees.contains(&t.id()) && !known.contains(&t.id())));
        Ok(Prepared { head, tree, objects, changed, skipped: scan.skipped })
    }
}

/// What the device signs in a snapshot commit: the tree, the parents, the device and the time.
fn signed_payload(tree: ObjectId, parents: &[ObjectId], device: &str, time: i64) -> Vec<u8> {
    let parents: Vec<String> = parents.iter().map(|p| p.to_hex()).collect();
    format!("taco-snapshot/1\n{tree}\n{}\n{device}\n{time}", parents.join(",")).into_bytes()
}

/// The message of a snapshot commit: the device, the time and the device's signature (spec 11.2).
pub fn signed_message(crypto: &dyn GroupCrypto, tree: ObjectId, parents: &[ObjectId], time: i64) -> String {
    let device = &crypto.device().0;
    let sig = B64.encode(crypto.sign(&signed_payload(tree, parents, device, time)));
    format!("taco snapshot\n\nTaco-Device: {device}\nTaco-Time: {time}\nTaco-Signature: {sig}\n")
}

/// The device that signed a snapshot commit, if the signature verifies against the group's
/// device list. A commit without a valid signature is ignored.
pub fn verify_commit(crypto: &dyn GroupCrypto, commit: &Object) -> Option<DeviceId> {
    let info = parse_commit(&commit.data).ok()?;
    let field = |key: &str| info.message.lines().find_map(|l| l.strip_prefix(key)).map(|v| v.trim().to_string());
    let device = DeviceId(field("Taco-Device:")?);
    let time: i64 = field("Taco-Time:")?.parse().ok()?;
    let sig = B64.decode(field("Taco-Signature:")?).ok()?;
    crypto.verify(&device, &signed_payload(info.tree, &info.parents, &device.0, time), &sig).then_some(device)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::CryptoError;
    use crate::git::build_commit;

    struct Fake;
    impl GroupCrypto for Fake {
        fn group(&self) -> &str {
            "g"
        }
        fn device(&self) -> &DeviceId {
            static D: std::sync::OnceLock<DeviceId> = std::sync::OnceLock::new();
            D.get_or_init(|| DeviceId("dev-a".into()))
        }
        fn sign(&self, bytes: &[u8]) -> Vec<u8> {
            use sha1::Digest;
            sha1::Sha1::digest(bytes).to_vec()
        }
        fn verify(&self, signer: &DeviceId, bytes: &[u8], signature: &[u8]) -> bool {
            signer.0 == "dev-a" && self.sign(bytes) == signature
        }
        fn encrypt(&self, p: &[u8]) -> Result<Vec<u8>, CryptoError> {
            Ok(p.to_vec())
        }
        fn decrypt(&self, c: &[u8]) -> Result<Vec<u8>, CryptoError> {
            Ok(c.to_vec())
        }
    }

    #[test]
    fn a_signed_commit_verifies_and_a_changed_tree_does_not() {
        let tree = ObjectId::from_hex("4b825dc642cb6eb9a060e54bf8d69288fbee4904").unwrap();
        let msg = signed_message(&Fake, tree, &[], 100);
        let good = build_commit(tree, &[], &msg, 100);
        assert_eq!(verify_commit(&Fake, &good), Some(DeviceId("dev-a".into())));
        let other_tree = ObjectId::from_hex("e69de29bb2d1d6434b8b29ae775ad8c2e48c5391").unwrap();
        assert_eq!(verify_commit(&Fake, &build_commit(other_tree, &[], &msg, 100)), None);
        assert_eq!(verify_commit(&Fake, &build_commit(tree, &[], "plain commit", 100)), None);
    }
}
