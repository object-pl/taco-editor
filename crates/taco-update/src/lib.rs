//! The update check that the editor shares on Android and on desktops.
//!
//! Releases publish a signed feed (`docs/release.md`); this crate reads it and offers a newer version. It never
//! installs anything: it reports an [`Update`], downloads the file when asked ([`UpdateSource::download`]) and checks
//! the file against the SHA-256 and the size of the signed feed. What happens after that is for the platform: the
//! installer on a desktop ([`desktop`]), the package installer on Android (`taco-platform-android`).
//!
//! - [`version`]: versions and their order, the channel a version follows.
//! - [`feed`]: the signature, format, channel and expiry of a feed, and the package of this device in it.
//! - [`download`]: only from this repository's releases, hashed while it is written, deleted when it is not the file
//!   of the feed.
//! - [`source`]: [`UpdateSource`], the port the editor uses, and [`HttpSource`], the real one.
//! - [`desktop`]: finding `taco-installer` and running it after the editor has closed.

#[cfg(not(target_arch = "wasm32"))]
pub mod desktop;
pub mod download;
pub mod feed;
#[cfg(not(target_arch = "wasm32"))]
mod net;
pub mod source;
pub mod version;

pub use download::{DownloadError, Fetch, asset_name};
pub use feed::{Build, FeedError, Update};
#[cfg(not(target_arch = "wasm32"))]
pub use source::HttpSource;
pub use source::{CheckResult, Current, Download, DownloadEvent, UpdateSource};
pub use version::{Channel, Version};

#[cfg(not(target_arch = "wasm32"))]
pub use net::UreqFetch;

/// How long the editor waits between two automatic looks at the feed.
pub const CHECK_EVERY: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);
