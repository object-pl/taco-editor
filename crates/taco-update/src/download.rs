//! The download of an update: only from the releases of this repository, written to a `.part` file while its SHA-256
//! and size are computed, and renamed to the final name only when both equal what the signed feed says.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

use crate::feed::Update;

/// Every asset of an update is below this address: the releases of the repository (GitHub redirects the request to
/// its own storage, which the HTTP client follows over https).
pub const ASSET_PREFIX: &str = "https://github.com/object-pl/taco-editor/releases/download/";

/// A source of bytes by URL, so that a test can serve a feed and a file without a network.
pub trait Fetch: Send + Sync {
    /// Writes the body of `url` to `out`. A body of more than `limit` bytes is an error, not a truncated success.
    fn get(&self, url: &str, limit: u64, out: &mut dyn Write) -> Result<(), String>;
}

#[derive(Debug, PartialEq, Eq)]
pub enum DownloadError {
    /// The URL is not an asset of a release of this repository.
    Address(String),
    /// The transfer failed or was cancelled.
    Transfer(String),
    /// The file is not the one the feed describes. It has been deleted.
    Size {
        expected: u64,
        got: u64,
    },
    Hash {
        expected: String,
        got: String,
    },
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DownloadError::Address(url) => write!(f, "{url} is not a release asset of this repository"),
            DownloadError::Transfer(why) => write!(f, "the download failed: {why}"),
            DownloadError::Size { expected, got } => {
                write!(f, "the downloaded file has {got} bytes; the feed says {expected}")
            }
            DownloadError::Hash { .. } => f.write_str("the downloaded file does not match the checksum in the feed"),
        }
    }
}

impl std::error::Error for DownloadError {}

/// The file name of an asset URL, when the URL is one of this repository's release assets and the name is plain.
pub fn asset_name(url: &str) -> Option<&str> {
    let rest = url.strip_prefix(ASSET_PREFIX)?;
    let (tag, name) = rest.split_once('/')?;
    let plain = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
    };
    (plain(tag) && plain(name)).then_some(name)
}

/// Passes bytes to the file and to the hash, counts them and stops at the size the feed gave.
struct Sink<'a> {
    file: fs::File,
    hash: Sha256,
    written: u64,
    limit: u64,
    cancel: &'a AtomicBool,
    progress: &'a mut dyn FnMut(u64),
}

impl Write for Sink<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("cancelled"));
        }
        if self.written + buf.len() as u64 > self.limit {
            return Err(io::Error::other("more bytes than the feed says"));
        }
        self.file.write_all(buf)?;
        self.hash.update(buf);
        self.written += buf.len() as u64;
        (self.progress)(self.written);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Removes what an earlier download left in `dir`: archives and `.part` files of Taco.
pub fn clean(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("taco-") && [".apk", ".zip", ".zst", ".part"].iter().any(|e| name.ends_with(e)) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Downloads `update` into `dir` and returns the path of the file. `progress` gets the bytes written so far; setting
/// `cancel` stops the transfer and removes the partial file. On a size or hash that is not the feed's the file is
/// deleted: nothing unverified stays where the installer could find it.
pub fn download(
    fetch: &dyn Fetch,
    update: &Update,
    dir: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<PathBuf, DownloadError> {
    let name = asset_name(&update.url).ok_or_else(|| DownloadError::Address(update.url.clone()))?;
    fs::create_dir_all(dir).map_err(|e| DownloadError::Transfer(format!("{}: {e}", dir.display())))?;
    clean(dir);
    let part = dir.join(format!("{name}.part"));
    let file = fs::File::create(&part).map_err(|e| DownloadError::Transfer(format!("{}: {e}", part.display())))?;
    let mut sink = Sink { file, hash: Sha256::new(), written: 0, limit: update.size, cancel, progress };
    let transfer = fetch.get(&update.url, update.size, &mut sink);
    let Sink { file, hash, written, .. } = sink;
    drop(file);
    let fail = |e: DownloadError| {
        let _ = fs::remove_file(&part);
        Err(e)
    };
    if let Err(why) = transfer {
        return fail(DownloadError::Transfer(why));
    }
    if written != update.size {
        return fail(DownloadError::Size { expected: update.size, got: written });
    }
    let got = hex(&hash.finalize());
    if got != update.sha256 {
        return fail(DownloadError::Hash { expected: update.sha256.clone(), got });
    }
    let done = dir.join(name);
    fs::rename(&part, &done).map_err(|e| DownloadError::Transfer(format!("{}: {e}", done.display())))?;
    Ok(done)
}

/// Lower-case hex of bytes.
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::version::{Channel, Version};

    /// Serves fixed bytes for fixed URLs and counts the requests.
    pub(crate) struct Fake {
        pub files: Vec<(String, Vec<u8>)>,
        pub asked: Mutex<Vec<String>>,
    }

    impl Fetch for Fake {
        fn get(&self, url: &str, limit: u64, out: &mut dyn Write) -> Result<(), String> {
            self.asked.lock().unwrap().push(url.to_owned());
            let (_, body) = self.files.iter().find(|(u, _)| u == url).ok_or_else(|| format!("404 {url}"))?;
            if body.len() as u64 > limit {
                return Err("too large".into());
            }
            // In pieces, as a socket gives it.
            for piece in body.chunks(7) {
                out.write_all(piece).map_err(|e| e.to_string())?;
            }
            Ok(())
        }
    }

    const URL: &str = "https://github.com/object-pl/taco-editor/releases/download/preview/taco-android-0.1.1-aarch64-linux-android.apk";

    fn update_of(body: &[u8]) -> Update {
        Update {
            version: Version::parse("0.1.1").unwrap(),
            channel: Channel::Stable,
            notes: String::new(),
            url: URL.to_owned(),
            sha256: hex(&Sha256::digest(body)),
            size: body.len() as u64,
        }
    }

    fn temp(tag: &str) -> PathBuf {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("taco-update-{tag}-{}-{n}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run(body: &[u8], served: &[u8], tag: &str) -> (Result<PathBuf, DownloadError>, PathBuf) {
        let dir = temp(tag);
        let fake = Fake { files: vec![(URL.to_owned(), served.to_vec())], asked: Mutex::default() };
        let result = download(&fake, &update_of(body), &dir, &AtomicBool::new(false), &mut |_| {});
        (result, dir)
    }

    #[test]
    fn a_file_with_the_right_hash_and_size_is_kept_under_its_name() {
        let body = b"an apk, more or less".repeat(10);
        let (result, dir) = run(&body, &body, "good");
        let path = result.unwrap();
        assert_eq!(path.file_name().unwrap(), "taco-android-0.1.1-aarch64-linux-android.apk");
        assert_eq!(fs::read(&path).unwrap(), body);
        assert!(!dir.join("taco-android-0.1.1-aarch64-linux-android.apk.part").exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_file_with_another_hash_is_deleted_and_refused() {
        let body = b"the file the feed describes".to_vec();
        let mut served = body.clone();
        served[3] ^= 1; // same size, one bit different
        let (result, dir) = run(&body, &served, "hash");
        assert!(matches!(result, Err(DownloadError::Hash { .. })));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0, "nothing stays in the folder");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_shorter_file_is_refused_and_a_longer_one_stops_the_transfer() {
        let body = b"0123456789".to_vec();
        let (short, dir) = run(&body, &body[..6], "short");
        assert_eq!(short, Err(DownloadError::Size { expected: 10, got: 6 }));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
        let mut long = body.clone();
        long.extend_from_slice(b"extra");
        let (result, dir) = run(&body, &long, "long");
        assert!(matches!(result, Err(DownloadError::Transfer(_))));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_failed_transfer_leaves_nothing_behind() {
        let dir = temp("fail");
        let fake = Fake { files: vec![], asked: Mutex::default() };
        let result = download(&fake, &update_of(b"abc"), &dir, &AtomicBool::new(false), &mut |_| {});
        assert!(matches!(result, Err(DownloadError::Transfer(_))));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn cancelling_stops_the_transfer() {
        let dir = temp("cancel");
        let body = vec![1u8; 100];
        let fake = Fake { files: vec![(URL.to_owned(), body.clone())], asked: Mutex::default() };
        let cancel = AtomicBool::new(false);
        let mut seen = 0;
        let result = download(&fake, &update_of(&body), &dir, &cancel, &mut |n| {
            seen = n;
            if n >= 14 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert!(matches!(result, Err(DownloadError::Transfer(_))));
        assert!(seen < 100);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn progress_counts_the_bytes_written() {
        let dir = temp("progress");
        let body = vec![9u8; 50];
        let fake = Fake { files: vec![(URL.to_owned(), body.clone())], asked: Mutex::default() };
        let mut last = 0;
        download(&fake, &update_of(&body), &dir, &AtomicBool::new(false), &mut |n| last = n).unwrap();
        assert_eq!(last, 50);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_assets_of_this_repository_are_downloaded() {
        let body = b"x".to_vec();
        let dir = temp("address");
        for bad in [
            "http://github.com/object-pl/taco-editor/releases/download/preview/taco-x.apk",
            "https://github.com/someone-else/taco-editor/releases/download/preview/taco-x.apk",
            "https://example.com/object-pl/taco-editor/releases/download/preview/taco-x.apk",
            "https://github.com/object-pl/taco-editor/releases/download/preview/../../../x.apk",
            "https://github.com/object-pl/taco-editor/releases/download/preview/a/b.apk",
            "https://github.com/object-pl/taco-editor/releases/download/preview/",
            "https://github.com/object-pl/taco-editor/releases/download/preview/x.apk?token=1",
        ] {
            let mut update = update_of(&body);
            update.url = bad.to_owned();
            let fake = Fake { files: vec![(bad.to_owned(), body.clone())], asked: Mutex::default() };
            let result = download(&fake, &update, &dir, &AtomicBool::new(false), &mut |_| {});
            assert_eq!(result, Err(DownloadError::Address(bad.to_owned())));
            assert!(fake.asked.lock().unwrap().is_empty(), "{bad} was requested");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_earlier_download_is_removed_first() {
        let dir = temp("clean");
        fs::write(dir.join("taco-android-0.0.9-aarch64-linux-android.apk"), b"old").unwrap();
        fs::write(dir.join("taco-android-0.0.9-aarch64-linux-android.apk.part"), b"older").unwrap();
        fs::write(dir.join("notes.txt"), b"mine").unwrap();
        let body = b"new".to_vec();
        let fake = Fake { files: vec![(URL.to_owned(), body.clone())], asked: Mutex::default() };
        download(&fake, &update_of(&body), &dir, &AtomicBool::new(false), &mut |_| {}).unwrap();
        let mut names: Vec<_> =
            fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["notes.txt", "taco-android-0.1.1-aarch64-linux-android.apk"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hex_is_lower_case_and_padded() {
        assert_eq!(hex(&[0, 15, 255]), "000fff");
    }
}
