//! Desktop entry: `taco [folder...]` opens each folder as a workspace (the first is active).
//! Android starts from `android_main` in the library.

#[cfg(not(target_os = "android"))]
fn main() {
    taco_editor::run();
}

#[cfg(target_os = "android")]
fn main() {}
