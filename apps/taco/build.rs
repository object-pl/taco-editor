//! Puts the icon of the program into `taco.exe`: Explorer, the Start menu, a pinned taskbar entry
//! and Alt+Tab take it from the icon resource of the exe. The window sets its own icon at run time
//! (`taco_platform_winit::WindowIcon`). The helper is the one `taco-installer` uses, so the editor
//! and its installer carry the same `taco.ico`.

#[path = "../../assets/icons/icon_res.rs"]
mod icon_res;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    icon_res::embed_icon();
}
