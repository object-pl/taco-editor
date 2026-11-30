//! Desktop entry of the spike. Android starts from `android_main` in the library.

#[cfg(not(target_os = "android"))]
fn main() {
    let event_loop = winit::event_loop::EventLoop::new().expect("an event loop");
    taco_spike_text::run(event_loop);
}

#[cfg(target_os = "android")]
fn main() {}
