//! The project folder the scenarios open. Fake data only.

use std::path::{Path, PathBuf};

/// The files of the demo project: the same small crate the UI tests of `taco-app` use.
pub const DEMO: &[(&str, &str)] = &[
    ("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n"),
    ("README.md", "# Demo\n\nA small project.\n"),
    ("src/main.rs", "fn main() {\n    println!(\"hello\");\n}\n"),
    ("src/util/mod.rs", "pub fn answer() -> u32 {\n    42\n}\n"),
    ("target/debug/junk.txt", "build output with hello"),
];

/// `src/lib.rs` of the scenarios with the scripted language server: it calls `answer`, which the
/// server knows (`taco-fake-lsp`).
pub const FAKE_LSP_LIB: &str = "mod util;\n\npub fn run() -> u32 {\n    util::answer()\n}\n";

/// A folder on this machine. A temporary one is removed when the value is dropped.
pub struct Project {
    dir: PathBuf,
    temporary: bool,
}

impl Project {
    /// A new temporary folder holding the demo project.
    pub fn demo_in_temp() -> Project {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        // Two tests can read the same clock value on Windows; the counter keeps the names apart.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let k = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("taco-acceptance-{}-{n}-{k}", std::process::id()));
        let p = Project { dir, temporary: true };
        p.seed();
        p
    }

    /// A folder made for the tests (the one a running Taco has open): its content is replaced
    /// by the demo project. Never point this at a folder with work in it.
    pub fn demo_in(dir: &Path) -> Project {
        let p = Project { dir: dir.to_owned(), temporary: false };
        p.clear();
        p.seed();
        p
    }

    /// A folder that exists and stays: the project of a device in a multi-device scenario.
    pub fn existing(dir: &Path) -> Project {
        Project { dir: dir.to_owned(), temporary: false }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn seed(&self) {
        for (path, text) in DEMO {
            self.write(path, text);
        }
        // A plain shell, so the terminal scenarios do not depend on a user's profile.
        // `TACO_DEMO_SHELL` names the shell of the machine the project is copied to.
        let shell = std::env::var("TACO_DEMO_SHELL")
            .unwrap_or_else(|_| if cfg!(windows) { "cmd.exe" } else { "sh" }.to_owned());
        // Auto save is off, so that saving stays a step of the scenario; `use_auto_save` turns it on.
        self.write(".taco/settings.toml", &format!("auto_save = false\n[terminal]\nshell = \"{shell}\"\n"));
    }

    /// Turns auto save on in the project's settings; the demo project has it off.
    pub fn use_auto_save(&self) {
        let settings = self.read(".taco/settings.toml").unwrap_or_default();
        self.write(".taco/settings.toml", &settings.replace("auto_save = false", "auto_save = true"));
    }

    /// Adds `src/lib.rs`, which calls `answer`, and points the project's language server at the
    /// scripted one that runs inside the application.
    pub fn use_fake_lsp(&self) {
        self.write("src/lib.rs", FAKE_LSP_LIB);
        let settings = self.read(".taco/settings.toml").unwrap_or_default();
        self.write(".taco/settings.toml", &format!("{settings}\n[lsp]\nrust = \"{}\"\n", taco_app::FAKE_SERVER));
    }

    /// Makes the folder a git repository with everything in it committed.
    pub fn commit_everything(&self) {
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&self.dir)
                .args(["-c", "user.name=Demo", "-c", "user.email=demo@example.invalid"])
                .args(args)
                .output()
                .expect("git is needed for this step");
            assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        };
        git(&["init", "-q"]);
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "demo"]);
    }

    fn clear(&self) {
        if let Ok(entries) = std::fs::read_dir(&self.dir) {
            for e in entries.flatten() {
                let p = e.path();
                let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
            }
        }
    }

    pub fn write(&self, path: &str, text: &str) {
        let full = self.dir.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("create the folder");
        }
        std::fs::write(full, text).expect("write the file");
    }

    pub fn read(&self, path: &str) -> Option<String> {
        std::fs::read_to_string(self.dir.join(path)).ok()
    }

    pub fn remove(&self, path: &str) {
        let _ = std::fs::remove_file(self.dir.join(path));
    }
}

impl Drop for Project {
    fn drop(&mut self) {
        if self.temporary {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// Host settings for in-process drivers: the language server is off, because the demo project
/// has a `Cargo.toml` and a rust-analyzer installed on the machine would put its own messages
/// in the status line the scenarios read.
pub fn quiet_host() -> taco_app::HostPaths {
    // A folder for each window: the layout of the panels is kept next to the machine settings, and a
    // scenario must not start with the layout the one before it left.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("taco-acceptance-host-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a folder for the host settings");
    let machine = dir.join("machine.toml");
    std::fs::write(&machine, "auto_save = false\n[lsp]\nrust = \"off\"\n").expect("the machine settings");
    taco_app::HostPaths { group: None, machine: Some(machine), identity: None }
}
