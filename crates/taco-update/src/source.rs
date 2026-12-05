//! What the editor asks of the update machinery: look at the feed, download an update. [`UpdateSource`] is the
//! port the editor sees (a test passes a fake one); [`HttpSource`] is the real one, which fetches the feed of the
//! channel from the `feed` release of this repository over https, checks it ([`crate::feed::verify`]) and downloads
//! the asset ([`crate::download::download`]) on a thread of its own.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
#[cfg(not(target_arch = "wasm32"))]
use std::{path::Path, sync::mpsc::channel};

use ed25519_dalek::VerifyingKey;

use crate::download::Fetch;
#[cfg(not(target_arch = "wasm32"))]
use crate::download::download;
use crate::feed::{Build, FeedError, Update, find_update, verify};
use crate::version::{Channel, Version};

/// Where the feeds are (`docs/release.md`): files of the release `feed`, replaced on every publish.
pub const FEED_BASE: &str = "https://github.com/object-pl/taco-editor/releases/download/feed";

/// The feed and its signature are small; more than this is not a feed.
const FEED_LIMIT: u64 = 1024 * 1024;
const SIGNATURE_LIMIT: u64 = 4096;

/// The running program: its version, and so the channel it follows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Current {
    pub version: Version,
    pub channel: Channel,
}

impl Current {
    pub fn new(version: Version) -> Current {
        let channel = version.channel();
        Current { version, channel }
    }

    /// The version this program was built as: `TACO_VERSION` at build time (the release workflow sets it to the
    /// version of the release). `None` for a build without it (`cargo build` on a developer's machine, a test): such
    /// a build is not part of any channel and never offers or applies an update.
    pub fn built() -> Option<Current> {
        option_env!("TACO_VERSION").and_then(Version::parse).map(Current::new)
    }
}

/// Progress of a download, as the editor receives it.
#[derive(Debug, PartialEq, Eq)]
pub enum DownloadEvent {
    /// Bytes received and the total the feed announced.
    Progress {
        done: u64,
        total: u64,
    },
    /// The file is complete and its SHA-256 and size equal the feed's.
    Done(PathBuf),
    Failed(String),
}

/// A download that runs: the events, and the way to stop it.
pub struct Download {
    pub events: Receiver<DownloadEvent>,
    cancel: Arc<AtomicBool>,
}

impl Download {
    pub fn new(events: Receiver<DownloadEvent>, cancel: Arc<AtomicBool>) -> Download {
        Download { events, cancel }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

/// The answer of one look at the feed: an update, none, or the reason it could not be told.
pub type CheckResult = Result<Option<Update>, String>;

pub trait UpdateSource: Send + Sync {
    /// The running version, or `None` when this build takes no updates.
    fn current(&self) -> Option<Current>;

    /// Looks at the feed of the running channel. The answer arrives once, on the channel.
    fn check(&self) -> Receiver<CheckResult>;

    /// Downloads and verifies the file of `update`.
    fn download(&self, update: &Update) -> Download;
}

/// The real source: https to GitHub releases, the key built into the program. Not in the browser build.
#[cfg(not(target_arch = "wasm32"))]
pub struct HttpSource {
    fetch: Arc<dyn Fetch>,
    key: VerifyingKey,
    current: Option<Current>,
    build: Option<Build>,
    dir: PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
impl HttpSource {
    /// The source of this program: its built-in version and key, the package of this platform. Files are downloaded
    /// into `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> HttpSource {
        let key = crate::feed::parse_key(crate::feed::PUBLIC_KEY).expect("keys/release.pub is a public key");
        HttpSource::with(Arc::new(crate::net::UreqFetch::new()), key, Current::built(), Build::this(), dir)
    }

    /// With everything given: a test's fetcher, key, version and package.
    pub fn with(
        fetch: Arc<dyn Fetch>,
        key: VerifyingKey,
        current: Option<Current>,
        build: Option<Build>,
        dir: impl Into<PathBuf>,
    ) -> HttpSource {
        HttpSource { fetch, key, current, build, dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// One look at the feed, on the calling thread: fetches `<channel>.json` and its `.sig`, verifies them at `now` and
/// picks the update for `build`.
pub fn check(
    fetch: &dyn Fetch,
    key: &VerifyingKey,
    build: Build,
    current: &Current,
    base: &str,
    now: i64,
) -> Result<Option<Update>, String> {
    let name = current.channel.name();
    let mut json = Vec::new();
    fetch.get(&format!("{base}/{name}.json"), FEED_LIMIT, &mut json).map_err(|e| format!("the feed: {e}"))?;
    let mut sig = Vec::new();
    fetch
        .get(&format!("{base}/{name}.json.sig"), SIGNATURE_LIMIT, &mut sig)
        .map_err(|e| format!("the signature: {e}"))?;
    let sig =
        String::from_utf8(sig).map_err(|_| FeedError::Malformed("the signature is not text".into()).to_string())?;
    let feed = verify(&json, &sig, key, current.channel, now).map_err(|e| e.to_string())?;
    find_update(&feed, build, &current.version).map_err(|e| e.to_string())
}

#[cfg(not(target_arch = "wasm32"))]
fn now_unix() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

#[cfg(not(target_arch = "wasm32"))]
impl UpdateSource for HttpSource {
    fn current(&self) -> Option<Current> {
        self.current.clone()
    }

    fn check(&self) -> Receiver<CheckResult> {
        let (tx, rx) = channel();
        let (Some(current), Some(build)) = (self.current.clone(), self.build) else {
            let _ = tx.send(Ok(None));
            return rx;
        };
        let (fetch, key) = (self.fetch.clone(), self.key);
        std::thread::spawn(move || {
            let _ = tx.send(check(fetch.as_ref(), &key, build, &current, FEED_BASE, now_unix()));
        });
        rx
    }

    fn download(&self, update: &Update) -> Download {
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (fetch, dir, update, flag) = (self.fetch.clone(), self.dir.clone(), update.clone(), cancel.clone());
        std::thread::spawn(move || {
            // One event for each percent: the editor draws a frame for each of them.
            let mut sent = u64::MAX;
            let total = update.size;
            let result = download(fetch.as_ref(), &update, &dir, &flag, &mut |done| {
                let percent = done * 100 / total.max(1);
                if percent != sent {
                    sent = percent;
                    let _ = tx.send(DownloadEvent::Progress { done, total });
                }
            });
            let _ = tx.send(match result {
                Ok(path) => DownloadEvent::Done(path),
                Err(e) => DownloadEvent::Failed(e.to_string()),
            });
        });
        Download::new(rx, cancel)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::Mutex;

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD as B64;
    use ed25519_dalek::{Signer, SigningKey};
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::download::hex;

    struct Fake {
        files: Vec<(String, Vec<u8>)>,
        asked: Mutex<Vec<String>>,
    }

    impl Fetch for Fake {
        fn get(&self, url: &str, limit: u64, out: &mut dyn Write) -> Result<(), String> {
            self.asked.lock().unwrap().push(url.to_owned());
            let (_, body) = self.files.iter().find(|(u, _)| u == url).ok_or_else(|| format!("404 {url}"))?;
            if body.len() as u64 > limit {
                return Err("too large".into());
            }
            out.write_all(body).map_err(|e| e.to_string())
        }
    }

    const BASE: &str = "https://example.test/feed";
    const NOW: i64 = 1_796_000_000;

    fn feed(apk: &[u8], version: &str) -> String {
        format!(
            r#"{{"format":1,"channel":"preview","published":"2026-12-02T12:00:00Z","expires":"2027-01-01T12:00:00Z",
"packages":[{{"id":"taco-android","version":"{version}","title":"t","license":"MIT","depends":[],"notes":"n",
"targets":{{"aarch64-linux-android":{{"url":"https://github.com/object-pl/taco-editor/releases/download/preview/taco-android-{version}-aarch64-linux-android.apk","sha256":"{}","size":{}}}}}}}],"workloads":[]}}"#,
            hex(&Sha256::digest(apk)),
            apk.len()
        )
    }

    fn setup(version: &str) -> (Fake, VerifyingKey, Vec<u8>) {
        let key = SigningKey::generate(&mut rand::rngs::OsRng);
        let apk = b"the apk".to_vec();
        let json = feed(&apk, version);
        let sig = format!("{}\n", B64.encode(key.sign(json.as_bytes()).to_bytes()));
        let fake = Fake {
            files: vec![
                (format!("{BASE}/preview.json"), json.into_bytes()),
                (format!("{BASE}/preview.json.sig"), sig.into_bytes()),
            ],
            asked: Mutex::default(),
        };
        (fake, key.verifying_key(), apk)
    }

    const BUILD: Build = Build { package: "taco-android", target: "aarch64-linux-android" };

    fn running(text: &str) -> Current {
        Current::new(Version::parse(text).unwrap())
    }

    #[test]
    fn the_check_fetches_the_feed_of_the_channel_of_the_running_version() {
        let (fake, key, _) = setup("0.1.1-preview.20261204.2");
        let update = check(&fake, &key, BUILD, &running("0.1.1-preview.20261203.19"), BASE, NOW).unwrap().unwrap();
        assert_eq!(update.version.as_str(), "0.1.1-preview.20261204.2");
        assert_eq!(*fake.asked.lock().unwrap(), [format!("{BASE}/preview.json"), format!("{BASE}/preview.json.sig")]);
    }

    #[test]
    fn a_current_version_gets_no_update() {
        let (fake, key, _) = setup("0.1.1-preview.20261204.2");
        assert_eq!(check(&fake, &key, BUILD, &running("0.1.1-preview.20261204.2"), BASE, NOW), Ok(None));
    }

    #[test]
    fn a_feed_signed_with_another_key_is_an_error_and_never_an_update() {
        let (fake, _, _) = setup("0.1.1-preview.20261204.2");
        let other = SigningKey::generate(&mut rand::rngs::OsRng).verifying_key();
        let err = check(&fake, &other, BUILD, &running("0.0.0-preview.1"), BASE, NOW).unwrap_err();
        assert!(err.contains("signature"), "{err}");
    }

    #[test]
    fn a_missing_feed_is_an_error() {
        let fake = Fake { files: vec![], asked: Mutex::default() };
        let key = SigningKey::generate(&mut rand::rngs::OsRng).verifying_key();
        assert!(check(&fake, &key, BUILD, &running("0.0.0"), BASE, NOW).unwrap_err().contains("404"));
    }

    #[test]
    fn a_stable_build_reads_the_stable_feed() {
        let (fake, key, _) = setup("0.1.1");
        // The fake has only preview files, so a stable build asks for stable.json and does not get it.
        let err = check(&fake, &key, BUILD, &running("0.1.0"), BASE, NOW).unwrap_err();
        assert!(err.contains("stable.json"), "{err}");
    }

    #[test]
    fn a_build_without_a_version_takes_no_updates() {
        let source = HttpSource::with(
            Arc::new(Fake { files: vec![], asked: Mutex::default() }),
            SigningKey::generate(&mut rand::rngs::OsRng).verifying_key(),
            None,
            Some(BUILD),
            std::env::temp_dir(),
        );
        assert!(source.current().is_none());
        assert_eq!(source.check().recv().unwrap(), Ok(None));
    }
}
