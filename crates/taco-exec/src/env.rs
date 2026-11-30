//! The environment a task needs, read from the repository: `rust-toolchain.toml` and
//! `mise.toml` (spec 8). Devcontainer and Nix come later.

use std::fs;
use std::path::Path;

use crate::task::Toolchain;

/// Toolchains named by `rust-toolchain.toml` (`[toolchain] channel`) and `mise.toml`
/// (`[tools]`, a version string, a list of them, or a table with `version`). When both name the
/// same tool, `rust-toolchain.toml` wins.
pub fn toolchains_in(dir: &Path) -> Vec<Toolchain> {
    let mut out = Vec::new();
    if let Ok(text) = fs::read_to_string(dir.join("rust-toolchain.toml")) {
        out.extend(parse_rust_toolchain(&text));
    }
    if let Ok(text) = fs::read_to_string(dir.join("mise.toml")) {
        for t in parse_mise(&text) {
            if !out.iter().any(|o| o.name == t.name) {
                out.push(t);
            }
        }
    }
    out
}

pub fn parse_rust_toolchain(text: &str) -> Vec<Toolchain> {
    let Ok(value) = text.parse::<toml::Table>() else { return Vec::new() };
    let channel = value.get("toolchain").and_then(|t| t.get("channel")).and_then(|c| c.as_str());
    match channel {
        Some(c) => vec![Toolchain::new("rust", Some(c))],
        None => Vec::new(),
    }
}

pub fn parse_mise(text: &str) -> Vec<Toolchain> {
    let Ok(value) = text.parse::<toml::Table>() else { return Vec::new() };
    let Some(tools) = value.get("tools").and_then(|t| t.as_table()) else { return Vec::new() };
    let mut out = Vec::new();
    for (name, spec) in tools {
        let version = match spec {
            toml::Value::String(s) => Some(s.as_str()),
            toml::Value::Array(a) => a.first().and_then(|v| v.as_str()),
            toml::Value::Table(t) => t.get("version").and_then(|v| v.as_str()),
            _ => None,
        };
        let version = version.filter(|v| *v != "latest");
        out.push(Toolchain::new(name, version));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_toolchain_channel() {
        let t = parse_rust_toolchain("[toolchain]\nchannel = \"1.85\"\ncomponents = [\"clippy\"]\n");
        assert_eq!(t, vec![Toolchain::new("rust", Some("1.85"))]);
        assert!(parse_rust_toolchain("[toolchain]\nprofile = \"minimal\"\n").is_empty());
        assert!(parse_rust_toolchain("not = = toml").is_empty());
    }

    #[test]
    fn mise_tools_in_all_three_forms() {
        let t = parse_mise(
            "[tools]\nnode = \"20\"\npython = [\"3.12\", \"3.11\"]\nrust = { version = \"1.85\" }\ngo = \"latest\"\n",
        );
        assert!(t.contains(&Toolchain::new("node", Some("20"))));
        assert!(t.contains(&Toolchain::new("python", Some("3.12"))));
        assert!(t.contains(&Toolchain::new("rust", Some("1.85"))));
        assert!(t.contains(&Toolchain::new("go", None)));
    }

    #[test]
    fn repository_files_are_merged_with_rust_toolchain_first() {
        let dir = std::env::temp_dir().join(format!("taco-env-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("rust-toolchain.toml"), "[toolchain]\nchannel = \"stable\"\n").unwrap();
        fs::write(dir.join("mise.toml"), "[tools]\nrust = \"1.70\"\nnode = \"22\"\n").unwrap();
        let t = toolchains_in(&dir);
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(t, vec![Toolchain::new("rust", Some("stable")), Toolchain::new("node", Some("22"))]);
    }
}
