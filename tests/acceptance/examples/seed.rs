//! Writes the demo project into a new or empty folder, for a device run: the folder is copied to
//! the VM or pushed to the tablet before the remote driver starts.
//!
//!     cargo run -p taco-acceptance --example seed -- <empty-folder>

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("usage: seed <empty-folder>"));
    let empty = std::fs::read_dir(&dir).map(|mut d| d.next().is_none()).unwrap_or(true);
    assert!(empty, "{} is not empty; the seed replaces the content of its folder", dir.display());
    std::fs::create_dir_all(&dir).expect("create the folder");
    let project = taco_acceptance::project::Project::demo_in(&dir);
    println!("demo project in {}", project.dir().display());
}
