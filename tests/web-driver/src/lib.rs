//! Browser automation for the web build of Taco, in Rust and for tests only: nothing of it ships.
//!
//! [`Browser`] starts a headless Chromium (Chrome DevTools Protocol) or Firefox (WebDriver BiDi)
//! and drives one page. [`Session`] is what the web tests do with it: open the page, pair it with a
//! node, read the accessibility mirror as the tree of the other platforms, click, type, take
//! screenshots. The acceptance harness (`tests/acceptance/src/browser.rs`) and the three binaries
//! of this crate (`taco-web-smoke`, `taco-aria-snapshot`, `taco-webgl-probe`) use it.

mod browser;
mod conn;
pub mod keys;
mod session;

pub use browser::{Browser, Kind, Launch, find_binary};
pub use session::{Session, SessionOptions, find_node};
