//! Desktop entry of the gallery. Android starts from `android_main` in the library.

#[cfg(not(target_os = "android"))]
fn main() {
    taco_gallery::run();
}

#[cfg(target_os = "android")]
fn main() {}
