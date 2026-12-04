//! Where the tray keeps its group directory when `--group-dir` is not given: next to the
//! editor's settings, in the `node` folder of the configuration folder (`%APPDATA%\Taco`, or
//! `$XDG_CONFIG_HOME/taco`, or `~/.config/taco`; `TACO_CONFIG_DIR` overrides it).

use std::path::PathBuf;

pub fn default_group_dir() -> Option<PathBuf> {
    config_dir().map(|d| d.join("node"))
}

fn config_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("TACO_CONFIG_DIR") {
        return Some(PathBuf::from(d));
    }
    if cfg!(windows) {
        return std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("Taco"));
    }
    if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
        return Some(PathBuf::from(x).join("taco"));
    }
    std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config").join("taco"))
}

/// What a new `machine.toml` says, so "Exclusions" opens a file that explains itself.
pub const MACHINE_TEMPLATE: &str = "\
# Machine settings of this node. Restart the tray after editing.
# A node that excludes a kind of work sends no offer for it, and the \"why here\" view says so.
#
# labels = [\"office\"]
#
# [rules]
# only_on_mains = true
# do_not_wake = true
#
# [[exclude]]
# kind = \"build\"
# project = \"demo\"
#
# kinds: build, test, format, agent, lsp, shell. Leave out `project` to exclude the kind everywhere.
# `shell` is an interactive shell that another device of the group opens on this machine (the
# editor of a tablet or the browser): to refuse them, write
#
# [[exclude]]
# kind = \"shell\"
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_is_a_valid_machine_file_before_and_after_uncommenting() {
        let as_is = taco_node_runner::cli::machine_settings_from(MACHINE_TEMPLATE).unwrap();
        assert!(as_is.exclusions.is_empty());
        let uncommented: String = MACHINE_TEMPLATE
            .lines()
            .filter_map(|l| l.strip_prefix("# "))
            .filter(|l| l.contains('=') || l.starts_with('['))
            .map(|l| format!("{l}\n"))
            .collect();
        let settings = taco_node_runner::cli::machine_settings_from(&uncommented).unwrap();
        assert_eq!(settings.exclusions.len(), 1);
        assert!(settings.rules.only_on_mains && settings.rules.do_not_wake);
    }
}
