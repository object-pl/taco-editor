//! One group per device: the editor used to keep its group in `identity/` and the node in `node/`,
//! two groups joined by hand. The group directory of the node is the one that stays. [`adopt`]
//! takes the group of the old folder over, when that loses nothing.
//!
//! - The old folder holds a group and the node's does not: the three files (`device.key`,
//!   `group.key`, `group.state`) move to the node's folder. A key the node's folder holds without a
//!   group is kept next to them as `device.key.unused`; nothing is deleted without a copy.
//! - Both hold the same group: nothing to do.
//! - Both hold different groups: the node's stays, the old folder is not touched, and the answer
//!   says so, for the log and for a line in the Group panel.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use taco_identity::GroupState;

use crate::identity::GroupDir;

/// What [`adopt`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Adopted {
    /// There was nothing to take over.
    Nothing,
    /// The group of the old folder is the node's now.
    Moved,
    /// Two different groups: the node's is used, the old folder is as it was. The text is for the
    /// person.
    Kept(String),
}

const FILES: [&str; 3] = ["device.key", "group.key", "group.state"];

fn group_of(dir: &Path) -> Option<taco_identity::GroupId> {
    GroupState::from_bytes(&fs::read(dir.join("group.state")).ok()?).ok().map(|s| s.group())
}

/// A name for a file that is in the way: `name.unused`, `name.unused1`, ...
fn spare(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (0..)
        .map(|i| path.with_file_name(if i == 0 { format!("{name}.unused") } else { format!("{name}.unused{i}") }))
        .find(|p| !p.exists())
        .expect("an unused name exists")
}

/// Takes the group of `old` (the editor's former `identity` folder) over into `new` (the node's group
/// directory).
pub fn adopt(old: &Path, new: &Path) -> io::Result<Adopted> {
    let (o, n) = (GroupDir::new(old), GroupDir::new(new));
    if !o.has_group() || !o.has_device() {
        return Ok(Adopted::Nothing);
    }
    if n.has_group() {
        let same = matches!((group_of(old), group_of(new)), (Some(a), Some(b)) if a == b);
        if same {
            return Ok(Adopted::Nothing);
        }
        return Ok(Adopted::Kept(
            "The folder \"identity\" next to the node's folder holds another group. It was not taken over: \
             the group of the node is the one this device is in, and the other folder is untouched."
                .to_owned(),
        ));
    }
    fs::create_dir_all(new)?;
    // What the node's folder holds without a group is not the node's identity yet; it is kept aside.
    let mut aside = Vec::new();
    for name in ["device.key", "group.key"] {
        let path = new.join(name);
        if path.exists() {
            let to = spare(&path);
            fs::rename(&path, &to)?;
            aside.push((path, to));
        }
    }
    let copied = (|| -> io::Result<()> {
        for name in FILES {
            let from = old.join(name);
            if from.is_file() {
                fs::copy(&from, new.join(name))?;
            }
        }
        // The copy must be a group this device is in before the old files go.
        n.load().map(|_| ())
    })();
    if let Err(e) = copied {
        // Put things back as they were.
        for name in FILES {
            let _ = fs::remove_file(new.join(name));
        }
        for (path, to) in aside {
            let _ = fs::rename(to, path);
        }
        return Err(e);
    }
    for name in FILES {
        let _ = fs::remove_file(old.join(name));
    }
    Ok(Adopted::Moved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("taco-pair-migrate-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn read(dir: &Path, name: &str) -> Vec<u8> {
        fs::read(dir.join(name)).unwrap()
    }

    #[test]
    fn a_group_in_the_old_folder_moves_to_the_node_folder() {
        let (old, new) = (temp("m-old"), temp("m-new"));
        GroupDir::new(&old).create_group("desk").unwrap();
        let (key, state, group) = (read(&old, "device.key"), read(&old, "group.state"), read(&old, "group.key"));
        assert_eq!(adopt(&old, &new).unwrap(), Adopted::Moved);
        assert_eq!((read(&new, "device.key"), read(&new, "group.state"), read(&new, "group.key")), (key, state, group));
        assert!(GroupDir::new(&new).load().is_ok());
        for f in FILES {
            assert!(!old.join(f).exists(), "{f} is gone from the old folder");
        }
        // The second start has nothing to do.
        assert_eq!(adopt(&old, &new).unwrap(), Adopted::Nothing);
        for d in [old, new] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn a_device_that_joined_has_no_group_key_and_moves_without_one() {
        let (a, old, new) = (temp("j-intro"), temp("j-old"), temp("j-new"));
        let intro = GroupDir::new(&a);
        intro.create_group("desk").unwrap();
        let joined = GroupDir::new(&old);
        let key = joined.ensure_device().unwrap();
        intro.enroll(key.id(), "tablet").unwrap();
        fs::copy(a.join("group.state"), old.join("group.state")).unwrap();
        assert_eq!(adopt(&old, &new).unwrap(), Adopted::Moved);
        assert!(!new.join("group.key").exists());
        assert!(GroupDir::new(&new).load().is_ok());
        for d in [a, old, new] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn a_key_the_node_folder_holds_without_a_group_is_kept_aside_not_overwritten() {
        let (old, new) = (temp("k-old"), temp("k-new"));
        GroupDir::new(&old).create_group("desk").unwrap();
        GroupDir::new(&new).ensure_device().unwrap();
        let lonely = read(&new, "device.key");
        assert_eq!(adopt(&old, &new).unwrap(), Adopted::Moved);
        assert_eq!(read(&new, "device.key.unused"), lonely, "the old key of the node folder is still there");
        assert_ne!(read(&new, "device.key"), lonely);
        for d in [old, new] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn two_different_groups_keep_the_node_and_leave_the_old_folder_alone() {
        let (old, new) = (temp("c-old"), temp("c-new"));
        GroupDir::new(&old).create_group("editor-side").unwrap();
        GroupDir::new(&new).create_group("node-side").unwrap();
        let before: Vec<Vec<u8>> = FILES.iter().map(|f| read(&old, f)).collect();
        let node_before: Vec<Vec<u8>> = FILES.iter().map(|f| read(&new, f)).collect();
        let Adopted::Kept(note) = adopt(&old, &new).unwrap() else { panic!("expected a conflict") };
        assert!(note.contains("another group") && note.contains("untouched"), "{note}");
        assert_eq!(FILES.iter().map(|f| read(&old, f)).collect::<Vec<_>>(), before);
        assert_eq!(FILES.iter().map(|f| read(&new, f)).collect::<Vec<_>>(), node_before);
        for d in [old, new] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn the_same_group_in_both_folders_is_no_conflict() {
        let (old, new) = (temp("s-old"), temp("s-new"));
        GroupDir::new(&old).create_group("desk").unwrap();
        fs::create_dir_all(&new).unwrap();
        for f in FILES {
            fs::copy(old.join(f), new.join(f)).unwrap();
        }
        assert_eq!(adopt(&old, &new).unwrap(), Adopted::Nothing);
        assert!(old.join("device.key").exists(), "nothing is taken from the old folder");
        for d in [old, new] {
            let _ = fs::remove_dir_all(d);
        }
    }

    #[test]
    fn nothing_to_take_when_the_old_folder_is_empty_or_missing_or_has_only_a_key() {
        let (old, new) = (temp("e-old"), temp("e-new"));
        assert_eq!(adopt(&old, &new).unwrap(), Adopted::Nothing);
        GroupDir::new(&old).ensure_device().unwrap();
        assert_eq!(adopt(&old, &new).unwrap(), Adopted::Nothing);
        assert!(!new.exists(), "no folder is made for nothing");
        GroupDir::new(&new).create_group("node-side").unwrap();
        let state = read(&new, "group.state");
        assert_eq!(adopt(&old, &new).unwrap(), Adopted::Nothing);
        assert_eq!(read(&new, "group.state"), state);
        for d in [old, new] {
            let _ = fs::remove_dir_all(d);
        }
    }
}
