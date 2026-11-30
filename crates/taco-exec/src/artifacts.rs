//! Collecting the artifacts a task declared (spec 8). The executing node never writes to session
//! refs: files a task produced travel back as a result, and the lease holder applies them as its
//! own edit.

use std::fs;
use std::path::{Component, Path, PathBuf};

use crate::task::ArtifactSpec;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Artifact {
    /// Relative to the worktree root, with `/` separators.
    pub path: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Collection {
    pub found: Vec<Artifact>,
    /// Declared but not produced.
    pub missing: Vec<String>,
    /// Declared with a path that leaves the worktree, or larger than the limit, with the reason.
    pub rejected: Vec<(String, String)>,
}

/// Reads the declared files (a directory stands for the files below it) from `worktree`.
/// A path with `..` or a root is rejected, and so is a file over `max_bytes`.
pub fn collect(worktree: &Path, specs: &[ArtifactSpec], max_bytes: u64) -> Collection {
    let mut out = Collection::default();
    for spec in specs {
        let rel = Path::new(&spec.path);
        let escapes =
            rel.is_absolute() || rel.components().any(|c| matches!(c, Component::ParentDir | Component::Prefix(_)));
        if escapes {
            out.rejected.push((spec.path.clone(), "path leaves the worktree".into()));
            continue;
        }
        let full = worktree.join(rel);
        let mut files = Vec::new();
        if full.is_dir() {
            walk(&full, &mut files);
            files.sort();
        } else if full.is_file() {
            files.push(full.clone());
        } else {
            out.missing.push(spec.path.clone());
            continue;
        }
        for f in files {
            let name = f
                .strip_prefix(worktree)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| spec.path.clone());
            match fs::metadata(&f) {
                Ok(m) if m.len() > max_bytes => {
                    out.rejected.push((name, format!("{} bytes, the limit is {max_bytes}", m.len())))
                }
                Ok(_) => match fs::read(&f) {
                    Ok(bytes) => out.found.push(Artifact { path: name, bytes }),
                    Err(e) => out.rejected.push((name, e.to_string())),
                },
                Err(e) => out.rejected.push((name, e.to_string())),
            }
        }
    }
    out
}

fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            walk(&p, files);
        } else {
            files.push(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(p: &str) -> ArtifactSpec {
        ArtifactSpec { path: p.to_owned() }
    }

    #[test]
    fn collects_files_directories_and_reports_the_rest() {
        let root = std::env::temp_dir().join(format!("taco-art-test-{}", std::process::id()));
        fs::create_dir_all(root.join("out/sub")).unwrap();
        fs::write(root.join("out/a.txt"), b"alpha").unwrap();
        fs::write(root.join("out/sub/b.txt"), b"beta").unwrap();
        fs::write(root.join("big.bin"), vec![0u8; 100]).unwrap();

        let c = collect(&root, &[spec("out"), spec("nope.txt"), spec("../secret"), spec("big.bin")], 50);
        fs::remove_dir_all(&root).unwrap();

        let names: Vec<_> = c.found.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(names, ["out/a.txt", "out/sub/b.txt"]);
        assert_eq!(c.found[0].bytes, b"alpha");
        assert_eq!(c.missing, ["nope.txt"]);
        assert_eq!(c.rejected.len(), 2);
        assert_eq!(c.rejected[0].0, "../secret");
        assert!(c.rejected[1].1.contains("limit is 50"));
    }
}
