//! The signed feed (`docs/release.md`, "The feed"): checking its signature, its format, its channel and its expiry,
//! and choosing the package of this device from it.
//!
//! The feed is `<channel>.json` next to `<channel>.json.sig`: the signature (Ed25519, base64 of the 64 bytes) covers
//! the exact bytes of the JSON file, so the bytes are checked first and parsed after. Nothing in a feed is trusted
//! before that: its sizes, hashes and URLs are what the download is checked against.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::Deserialize;

use crate::version::{Channel, Version};

/// The format number the feed writer and the installer use.
pub const FORMAT: u32 = 1;

/// The public key of the release signature (`keys/release.pub`), as the standard base64 of its 32 bytes.
pub const PUBLIC_KEY: &str = include_str!("../../../keys/release.pub");

/// Why a feed was not accepted, or why nothing came of it.
#[derive(Debug, PartialEq, Eq)]
pub enum FeedError {
    /// The key, the signature or the JSON is not what it should be.
    Malformed(String),
    /// The signature does not match the bytes of the feed.
    BadSignature,
    /// A feed of another format than this program reads.
    Format(u32),
    /// A feed of another channel than the one asked for (a stable file served as the preview feed, or the reverse).
    Channel { wanted: &'static str, got: String },
    /// The feed's `expires` has passed: an old copy, possibly an old one that someone keeps serving.
    Expired(String),
}

impl std::fmt::Display for FeedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FeedError::Malformed(why) => write!(f, "the feed is malformed: {why}"),
            FeedError::BadSignature => f.write_str("the signature of the feed does not match"),
            FeedError::Format(n) => write!(f, "the feed has format {n}; this program reads format {FORMAT}"),
            FeedError::Channel { wanted, got } => write!(f, "the feed is for the channel {got}, not {wanted}"),
            FeedError::Expired(at) => write!(f, "the feed expired at {at}"),
        }
    }
}

impl std::error::Error for FeedError {}

/// The parts of a feed that an update reads; the rest (workloads, the installer block, next keys) is ignored.
#[derive(Debug, Deserialize)]
pub struct Feed {
    pub format: u32,
    pub channel: String,
    pub published: String,
    pub expires: String,
    pub packages: Vec<Package>,
}

#[derive(Debug, Deserialize)]
pub struct Package {
    pub id: String,
    pub version: String,
    #[serde(default)]
    pub notes: String,
    pub targets: std::collections::BTreeMap<String, Target>,
}

#[derive(Debug, Deserialize)]
pub struct Target {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

/// The package that a device installs, for one build: `package` is the id in the feed and `target` the key of its
/// `targets`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Build {
    pub package: &'static str,
    pub target: &'static str,
}

impl Build {
    /// The build this program is, or `None` where no package is published (a platform without releases).
    pub fn this() -> Option<Build> {
        if cfg!(target_os = "android") {
            return cfg!(target_arch = "aarch64")
                .then_some(Build { package: "taco-android", target: "aarch64-linux-android" });
        }
        if cfg!(all(windows, target_arch = "x86_64")) {
            return Some(Build { package: "taco-editor", target: "x86_64-pc-windows-msvc" });
        }
        if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            return Some(Build { package: "taco-editor", target: "x86_64-unknown-linux-gnu" });
        }
        None
    }
}

/// A newer version that the feed offers for this device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub version: Version,
    pub channel: Channel,
    /// The page of the release.
    pub notes: String,
    pub url: String,
    /// The SHA-256 of the file, 64 lowercase hex digits.
    pub sha256: String,
    pub size: u64,
}

/// The public key from its text (`PUBLIC_KEY` or a test's).
pub fn parse_key(text: &str) -> Result<VerifyingKey, FeedError> {
    let bytes = B64.decode(text.trim()).map_err(|_| FeedError::Malformed("the public key is not base64".into()))?;
    let raw: [u8; 32] = bytes.try_into().map_err(|_| FeedError::Malformed("the public key is not 32 bytes".into()))?;
    VerifyingKey::from_bytes(&raw).map_err(|e| FeedError::Malformed(format!("the public key is not valid: {e}")))
}

/// Checks the signature over `bytes`, then the format, the channel and the expiry at `now` (seconds since 1970, UTC),
/// and returns the feed.
pub fn verify(
    bytes: &[u8],
    signature: &str,
    key: &VerifyingKey,
    channel: Channel,
    now: i64,
) -> Result<Feed, FeedError> {
    let sig = B64.decode(signature.trim()).map_err(|_| FeedError::Malformed("the signature is not base64".into()))?;
    let sig: [u8; 64] = sig.try_into().map_err(|_| FeedError::Malformed("the signature is not 64 bytes".into()))?;
    key.verify(bytes, &Signature::from_bytes(&sig)).map_err(|_| FeedError::BadSignature)?;
    let feed: Feed = serde_json::from_slice(bytes).map_err(|e| FeedError::Malformed(e.to_string()))?;
    if feed.format != FORMAT {
        return Err(FeedError::Format(feed.format));
    }
    if feed.channel != channel.name() {
        return Err(FeedError::Channel { wanted: channel.name(), got: feed.channel });
    }
    let expires = parse_utc(&feed.expires).ok_or_else(|| FeedError::Malformed("`expires` is not a time".into()))?;
    if expires <= now {
        return Err(FeedError::Expired(feed.expires));
    }
    Ok(feed)
}

/// The update for `build` when the feed offers a version newer than `current`; `Ok(None)` when it does not, or does
/// not list the package for this target. A version, hash or size that is not usable is an error, not silence: the
/// feed is signed, so such a feed is a mistake of the publisher and worth a line in the log.
pub fn find_update(feed: &Feed, build: Build, current: &Version) -> Result<Option<Update>, FeedError> {
    let Some(package) = feed.packages.iter().find(|p| p.id == build.package) else { return Ok(None) };
    let Some(target) = package.targets.get(build.target) else { return Ok(None) };
    let version = Version::parse(&package.version)
        .ok_or_else(|| FeedError::Malformed(format!("`{}` is not a version", package.version)))?;
    if version <= *current {
        return Ok(None);
    }
    let sha256 = target.sha256.to_ascii_lowercase();
    if sha256.len() != 64 || !sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(FeedError::Malformed(format!("the sha256 of {} is not 64 hex digits", build.package)));
    }
    if target.size == 0 {
        return Err(FeedError::Malformed(format!("the size of {} is zero", build.package)));
    }
    let channel = match feed.channel.as_str() {
        "stable" => Channel::Stable,
        _ => Channel::Preview,
    };
    Ok(Some(Update {
        version,
        channel,
        notes: package.notes.clone(),
        url: target.url.clone(),
        sha256,
        size: target.size,
    }))
}

/// Seconds since 1970 of an RFC 3339 time in UTC with whole seconds and a `Z` (`2026-12-02T12:00:00Z`), the form the
/// feed writes.
pub fn parse_utc(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'Z'
    {
        return None;
    }
    let num = |a: usize, z: usize| text.get(a..z)?.parse::<i64>().ok();
    let (y, mo, d, h, mi, s) = (num(0, 4)?, num(5, 7)?, num(8, 10)?, num(11, 13)?, num(14, 16)?, num(17, 19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return None;
    }
    // Days since 1970-01-01 of a civil date.
    let y = if mo <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if mo > 2 { mo - 3 } else { mo + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + h * 3600 + mi * 60 + s)
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::{Signer, SigningKey};

    use super::*;

    const NOW: i64 = 1_796_000_000; // 2026-11-30

    /// A feed as `taco-feed build` writes it (docs/release.md), trimmed to two packages.
    fn feed_json(channel: &str, android: &str, expires: &str) -> String {
        format!(
            r#"{{
  "format": 1,
  "channel": "{channel}",
  "published": "2026-12-02T12:00:00Z",
  "expires": "{expires}",
  "packages": [
    {{
      "id": "taco-editor",
      "version": "{android}",
      "title": "Taco editor",
      "license": "MIT",
      "depends": [],
      "targets": {{
        "x86_64-pc-windows-msvc": {{
          "url": "https://github.com/object-pl/taco-editor/releases/download/preview/taco-editor-{android}-x86_64-pc-windows-msvc.zip",
          "sha256": "{h1}",
          "size": 1000
        }}
      }},
      "notes": "https://github.com/object-pl/taco-editor/releases/tag/preview"
    }},
    {{
      "id": "taco-android",
      "version": "{android}",
      "title": "Taco for Android",
      "license": "MIT",
      "depends": [],
      "targets": {{
        "aarch64-linux-android": {{
          "url": "https://github.com/object-pl/taco-editor/releases/download/preview/taco-android-{android}-aarch64-linux-android.apk",
          "sha256": "{h2}",
          "size": 2000
        }}
      }},
      "notes": "https://github.com/object-pl/taco-editor/releases/tag/preview"
    }}
  ],
  "workloads": []
}}
"#,
            h1 = "a".repeat(64),
            h2 = "B".repeat(64),
        )
    }

    fn keys() -> (SigningKey, VerifyingKey) {
        let key = SigningKey::generate(&mut rand::rngs::OsRng);
        let public = key.verifying_key();
        (key, public)
    }

    fn sign(key: &SigningKey, bytes: &[u8]) -> String {
        format!("{}\n", B64.encode(key.sign(bytes).to_bytes()))
    }

    const ANDROID: Build = Build { package: "taco-android", target: "aarch64-linux-android" };

    fn current(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn a_good_signature_gives_the_feed() {
        let (key, public) = keys();
        let json = feed_json("preview", "0.1.1-preview.20261204.2", "2027-01-01T12:00:00Z");
        let feed = verify(json.as_bytes(), &sign(&key, json.as_bytes()), &public, Channel::Preview, NOW).unwrap();
        assert_eq!(feed.channel, "preview");
        assert_eq!(feed.packages.len(), 2);
    }

    #[test]
    fn a_tampered_feed_is_refused() {
        let (key, public) = keys();
        let json = feed_json("preview", "0.1.1-preview.20261204.2", "2027-01-01T12:00:00Z");
        let sig = sign(&key, json.as_bytes());
        // One digit of the hash changed after signing.
        let tampered = json.replacen(&"a".repeat(64), &format!("{}b", "a".repeat(63)), 1);
        assert_eq!(
            verify(tampered.as_bytes(), &sig, &public, Channel::Preview, NOW).unwrap_err(),
            FeedError::BadSignature
        );
        // A trailing space is enough: the signature covers the exact bytes.
        let padded = format!("{json} ");
        assert_eq!(
            verify(padded.as_bytes(), &sig, &public, Channel::Preview, NOW).unwrap_err(),
            FeedError::BadSignature
        );
    }

    #[test]
    fn a_signature_of_another_key_is_refused() {
        let (_, public) = keys();
        let (other, _) = keys();
        let json = feed_json("preview", "0.1.1-preview.20261204.2", "2027-01-01T12:00:00Z");
        let err = verify(json.as_bytes(), &sign(&other, json.as_bytes()), &public, Channel::Preview, NOW).unwrap_err();
        assert_eq!(err, FeedError::BadSignature);
    }

    #[test]
    fn a_signature_that_is_not_a_signature_is_malformed() {
        let (_, public) = keys();
        let json = feed_json("preview", "0.1.1-preview.20261204.2", "2027-01-01T12:00:00Z");
        for sig in ["", "not base64!", "AAAA"] {
            assert!(matches!(
                verify(json.as_bytes(), sig, &public, Channel::Preview, NOW),
                Err(FeedError::Malformed(_))
            ));
        }
    }

    #[test]
    fn the_channel_of_the_feed_has_to_be_the_one_asked_for() {
        let (key, public) = keys();
        let json = feed_json("stable", "0.1.1", "2027-01-01T12:00:00Z");
        let err = verify(json.as_bytes(), &sign(&key, json.as_bytes()), &public, Channel::Preview, NOW).unwrap_err();
        assert_eq!(err, FeedError::Channel { wanted: "preview", got: "stable".into() });
    }

    #[test]
    fn an_expired_feed_is_refused() {
        let (key, public) = keys();
        let json = feed_json("preview", "0.1.1-preview.20261204.2", "2026-11-01T00:00:00Z");
        let err = verify(json.as_bytes(), &sign(&key, json.as_bytes()), &public, Channel::Preview, NOW).unwrap_err();
        assert!(matches!(err, FeedError::Expired(_)));
    }

    #[test]
    fn another_format_is_refused() {
        let (key, public) = keys();
        let json = feed_json("preview", "0.1.1", "2027-01-01T12:00:00Z").replacen("\"format\": 1", "\"format\": 2", 1);
        let err = verify(json.as_bytes(), &sign(&key, json.as_bytes()), &public, Channel::Preview, NOW).unwrap_err();
        assert_eq!(err, FeedError::Format(2));
    }

    #[test]
    fn a_newer_version_is_offered_with_its_hash_size_and_url() {
        let (key, public) = keys();
        let json = feed_json("preview", "0.1.1-preview.20261204.2", "2027-01-01T12:00:00Z");
        let feed = verify(json.as_bytes(), &sign(&key, json.as_bytes()), &public, Channel::Preview, NOW).unwrap();
        let update = find_update(&feed, ANDROID, &current("0.1.1-preview.20261203.19")).unwrap().unwrap();
        assert_eq!(update.version.as_str(), "0.1.1-preview.20261204.2");
        assert_eq!(update.channel, Channel::Preview);
        assert_eq!(update.size, 2000);
        // Upper-case hex in the feed is read as lower case.
        assert_eq!(update.sha256, "b".repeat(64));
        assert!(update.url.ends_with("taco-android-0.1.1-preview.20261204.2-aarch64-linux-android.apk"));
    }

    #[test]
    fn the_same_or_an_older_version_is_not_offered() {
        let (key, public) = keys();
        let json = feed_json("preview", "0.1.1-preview.20261204.2", "2027-01-01T12:00:00Z");
        let feed = verify(json.as_bytes(), &sign(&key, json.as_bytes()), &public, Channel::Preview, NOW).unwrap();
        assert_eq!(find_update(&feed, ANDROID, &current("0.1.1-preview.20261204.2")).unwrap(), None);
        assert_eq!(find_update(&feed, ANDROID, &current("0.1.1")).unwrap(), None);
        assert_eq!(find_update(&feed, ANDROID, &current("0.2.0")).unwrap(), None);
    }

    #[test]
    fn a_target_the_feed_does_not_list_gets_nothing() {
        let (key, public) = keys();
        let json = feed_json("preview", "0.1.1-preview.20261204.2", "2027-01-01T12:00:00Z");
        let feed = verify(json.as_bytes(), &sign(&key, json.as_bytes()), &public, Channel::Preview, NOW).unwrap();
        let linux = Build { package: "taco-editor", target: "x86_64-unknown-linux-gnu" };
        assert_eq!(find_update(&feed, linux, &current("0.0.0")).unwrap(), None);
        let other = Build { package: "taco-node", target: "x86_64-pc-windows-msvc" };
        assert_eq!(find_update(&feed, other, &current("0.0.0")).unwrap(), None);
    }

    #[test]
    fn a_hash_or_a_version_that_is_not_usable_is_an_error() {
        let (key, public) = keys();
        let good = feed_json("preview", "0.1.1-preview.20261204.2", "2027-01-01T12:00:00Z");
        for bad in [good.replacen(&"B".repeat(64), "short", 1), good.replacen("\"size\": 2000", "\"size\": 0", 1)] {
            let feed = verify(bad.as_bytes(), &sign(&key, bad.as_bytes()), &public, Channel::Preview, NOW).unwrap();
            assert!(matches!(find_update(&feed, ANDROID, &current("0.0.0")), Err(FeedError::Malformed(_))));
        }
        let bad = feed_json("preview", "banana", "2027-01-01T12:00:00Z");
        let feed = verify(bad.as_bytes(), &sign(&key, bad.as_bytes()), &public, Channel::Preview, NOW).unwrap();
        assert!(matches!(find_update(&feed, ANDROID, &current("0.0.0")), Err(FeedError::Malformed(_))));
    }

    #[test]
    fn times_are_read_as_utc() {
        assert_eq!(parse_utc("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_utc("2026-12-02T12:00:00Z"), Some(1_796_212_800));
        assert_eq!(parse_utc("2024-02-29T00:00:00Z"), Some(1_709_164_800));
        for bad in ["", "2026-12-02", "2026-12-02T12:00:00+01:00", "2026-13-02T12:00:00Z", "2026-12-02 12:00:00Z"] {
            assert_eq!(parse_utc(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn the_embedded_public_key_is_a_valid_key() {
        parse_key(PUBLIC_KEY).expect("keys/release.pub is a public key");
    }

    #[test]
    fn this_build_has_a_package_where_releases_exist() {
        let build = Build::this();
        if cfg!(any(
            target_os = "android",
            all(target_os = "linux", target_arch = "x86_64"),
            all(windows, target_arch = "x86_64")
        )) {
            assert!(build.is_some());
        }
    }
}
