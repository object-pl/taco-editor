//! Desktop entry: `taco [folder...]` opens each folder as a workspace (the first is active).
//! Android starts from `android_main` in the library.

// A release build on Windows is a GUI program: no console window opens next to it. Logs and the
// frame count check (`TACO_EXIT_AFTER`) go to stderr, which a caller can redirect to a file.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(not(target_os = "android"))]
fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        return println!("taco {}", taco_agents::build_version());
    }
    taco_editor::run();
}

#[cfg(target_os = "android")]
fn main() {}
