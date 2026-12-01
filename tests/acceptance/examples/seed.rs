//! Writes the demo project into a new or empty folder, for a device run: the folder is copied to
//! the VM or pushed to the tablet before the remote driver starts.
//!
//!     cargo run -p taco-acceptance --example seed -- <empty-folder> [--fake-lsp]
//!
//! `--fake-lsp` adds `src/lib.rs` and points the language server at the scripted one inside the
//! application (a build with the `automation` feature), for the scenarios that need a server.

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("usage: seed <empty-folder> [--fake-lsp]"));
    let empty = std::fs::read_dir(&dir).map(|mut d| d.next().is_none()).unwrap_or(true);
    assert!(empty, "{} is not empty; the seed replaces the content of its folder", dir.display());
    std::fs::create_dir_all(&dir).expect("create the folder");
    let project = taco_acceptance::project::Project::demo_in(&dir);
    if std::env::args().any(|a| a == "--fake-lsp") {
        project.use_fake_lsp();
    }
    println!("demo project in {}", project.dir().display());
}
