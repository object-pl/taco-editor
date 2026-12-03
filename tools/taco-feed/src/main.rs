//! `taco-feed`: writes, signs and verifies the Taco release feed.
//!
//! ```text
//! taco-feed keygen --private <file> --public <file>
//! taco-feed build  --channel stable|preview --version <v> --repo <owner/name> --manifest <packages.json>
//!                  --dir <archives> --out <feed.json> [--published <RFC 3339>] [--installer <json>]
//! taco-feed sign   --key-env <NAME> | --key <file>   <feed.json>   (writes <feed.json>.sig)
//! taco-feed verify --pub <file> | --pub-b64 <text>   <feed.json> [<feed.json.sig>] [--ignore-expiry]
//! ```
//!
//! Encodings: a key is the standard base64 (RFC 4648, with padding) of its 32 raw bytes, the
//! private key being the Ed25519 seed. A signature is the base64 of the 64 raw bytes, on one line.
//! The feed format is `taco-installer/DESIGN.md`, section "The feed"; `docs/release.md` here.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use ed25519_dalek::{Signature, Signer, SigningKey, Verifier, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Feed format version the installer checks.
const FORMAT: u32 = 1;
/// A feed is valid for this long after it is published.
const VALIDITY_DAYS: i64 = 30;
/// Archive extensions a package can have, as published.
const EXTENSIONS: [&str; 3] = ["zip", "tar.zst", "apk"];

type Result<T> = std::result::Result<T, String>;

// ---------------------------------------------------------------------------------------------
// The feed

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
struct Feed {
    format: u32,
    channel: String,
    published: String,
    expires: String,
    /// Absent until the installer publishes itself.
    #[serde(skip_serializing_if = "Option::is_none", default)]
    installer: Option<serde_json::Value>,
    /// Hex public keys the installer accepts next, for a key rotation. Absent when none is named.
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    next_keys: Vec<String>,
    packages: Vec<Package>,
    workloads: Vec<Workload>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
struct Package {
    id: String,
    version: String,
    title: String,
    license: String,
    depends: Vec<String>,
    targets: BTreeMap<String, Target>,
    notes: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
struct Target {
    url: String,
    sha256: String,
    size: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
struct Workload {
    id: String,
    title: String,
    packages: Vec<String>,
}

/// `release/packages.json`: what the feed says about each package besides its archives.
#[derive(Deserialize, Debug)]
struct Manifest {
    packages: Vec<PackageInfo>,
    workloads: Vec<Workload>,
}

#[derive(Deserialize, Debug)]
struct PackageInfo {
    id: String,
    title: String,
    license: String,
    #[serde(default)]
    depends: Vec<String>,
    /// The version of a package that Taco does not build (an upstream pin, `release/upstream.json`): its
    /// archives are named with it and the feed says it, instead of the version of the release.
    #[serde(default)]
    version: Option<String>,
}

struct BuildArgs<'a> {
    channel: &'a str,
    version: &'a str,
    repo: &'a str,
    published: &'a str,
    next_keys: Vec<String>,
}

/// Where the assets of a version are: the release of the tag `v<version>` on the stable channel,
/// the rolling release `preview` on the preview channel.
fn release_tag(channel: &str, version: &str) -> String {
    if channel == "stable" { format!("v{version}") } else { channel.to_string() }
}

/// Splits `<id>-<version>-<target>.<ext>` and returns the target, if the name is one of `id`'s at `version`.
fn target_of(file: &str, id: &str, version: &str) -> Option<String> {
    let rest = file.strip_prefix(&format!("{id}-{version}-"))?;
    EXTENSIONS.iter().find_map(|ext| rest.strip_suffix(&format!(".{ext}"))).map(str::to_string)
}

/// `MAJOR.MINOR.PATCH` with an optional `-prerelease` of dot-separated alphanumerics, which is what the installer's
/// semver parser accepts. A feed with any other version is refused by every installer, so it is never written.
fn is_semver(v: &str) -> bool {
    let (core, pre) = match v.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (v, None),
    };
    let num = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0'));
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|s| num(s))
        && pre.is_none_or(|p| {
            p.split('.').all(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
        })
}

fn sha256_of(path: &Path) -> Result<(String, u64)> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    Ok((hex, bytes.len() as u64))
}

fn build_feed(args: &BuildArgs, manifest: &Manifest, dir: &Path, installer: Option<serde_json::Value>) -> Result<Feed> {
    if args.channel != "stable" && args.channel != "preview" {
        return Err(format!("channel must be stable or preview, not {}", args.channel));
    }
    let mut files: Vec<String> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .collect();
    files.sort();
    let tag = release_tag(args.channel, args.version);
    let base = format!("https://github.com/{}/releases", args.repo);
    let mut packages = Vec::new();
    for info in &manifest.packages {
        let version = info.version.as_deref().unwrap_or(args.version);
        if !is_semver(version) {
            return Err(format!(
                "package {} has version {version:?}, which is not semver (MAJOR.MINOR.PATCH[-pre])",
                info.id
            ));
        }
        let mut targets = BTreeMap::new();
        for file in &files {
            if let Some(target) = target_of(file, &info.id, version) {
                let (sha256, size) = sha256_of(&dir.join(file))?;
                targets.insert(target, Target { url: format!("{base}/download/{tag}/{file}"), sha256, size });
            }
        }
        if targets.is_empty() {
            continue; // Not built in this run: the feed names only what it can deliver.
        }
        packages.push(Package {
            id: info.id.clone(),
            version: version.to_string(),
            title: info.title.clone(),
            license: info.license.clone(),
            depends: info.depends.clone(),
            targets,
            notes: format!("{base}/tag/{tag}"),
        });
    }
    if packages.is_empty() {
        return Err(format!("no archive of version {} in {}", args.version, dir.display()));
    }
    // A workload lists only packages that are in the feed; one that would be empty is left out.
    let workloads = manifest
        .workloads
        .iter()
        .map(|w| Workload {
            id: w.id.clone(),
            title: w.title.clone(),
            packages: w.packages.iter().filter(|p| packages.iter().any(|q| &q.id == *p)).cloned().collect(),
        })
        .filter(|w| !w.packages.is_empty())
        .collect();
    let expires = format_utc(parse_utc(args.published)? + VALIDITY_DAYS * 86_400);
    Ok(Feed {
        format: FORMAT,
        channel: args.channel.to_string(),
        published: args.published.to_string(),
        expires,
        installer,
        next_keys: args.next_keys.clone(),
        packages,
        workloads,
    })
}

/// The exact bytes that are signed and published.
fn feed_bytes(feed: &Feed) -> Vec<u8> {
    let mut text = serde_json::to_string_pretty(feed).expect("a feed serializes");
    text.push('\n');
    text.into_bytes()
}

// ---------------------------------------------------------------------------------------------
// Keys and signatures

fn generate_keys() -> (String, String) {
    let key = SigningKey::generate(&mut rand::rngs::OsRng);
    (B64.encode(key.to_bytes()), B64.encode(key.verifying_key().to_bytes()))
}

fn parse_signing_key(text: &str) -> Result<SigningKey> {
    let bytes = B64.decode(text.trim()).map_err(|_| "the private key is not base64".to_string())?;
    let seed: [u8; 32] = bytes.try_into().map_err(|_| "the private key is not 32 bytes".to_string())?;
    Ok(SigningKey::from_bytes(&seed))
}

fn parse_verifying_key(text: &str) -> Result<VerifyingKey> {
    let bytes = B64.decode(text.trim()).map_err(|_| "the public key is not base64".to_string())?;
    let raw: [u8; 32] = bytes.try_into().map_err(|_| "the public key is not 32 bytes".to_string())?;
    VerifyingKey::from_bytes(&raw).map_err(|e| format!("the public key is not valid: {e}"))
}

fn sign_bytes(key: &SigningKey, data: &[u8]) -> String {
    let mut sig = B64.encode(key.sign(data).to_bytes());
    sig.push('\n');
    sig
}

fn verify_bytes(key: &VerifyingKey, data: &[u8], sig_text: &str) -> Result<()> {
    let bytes = B64.decode(sig_text.trim()).map_err(|_| "the signature is not base64".to_string())?;
    let raw: [u8; 64] = bytes.try_into().map_err(|_| "the signature is not 64 bytes".to_string())?;
    key.verify(data, &Signature::from_bytes(&raw)).map_err(|_| "the signature does not match the feed".to_string())
}

// ---------------------------------------------------------------------------------------------
// Time: UTC, RFC 3339 with a `Z` and whole seconds, as in the feed.

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

fn format_utc(secs: i64) -> String {
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    let t = secs.rem_euclid(86_400);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", t / 3600, t % 3600 / 60, t % 60)
}

fn parse_utc(text: &str) -> Result<i64> {
    let bad = || format!("{text:?} is not a time like 2026-12-02T12:00:00Z");
    let b = text.as_bytes();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'Z'
    {
        return Err(bad());
    }
    let n = |r: std::ops::Range<usize>| text[r].parse::<i64>().map_err(|_| bad());
    let (y, mo, d, h, mi, s) = (n(0..4)?, n(5..7)?, n(8..10)?, n(11..13)?, n(14..16)?, n(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || s > 60 {
        return Err(bad());
    }
    Ok(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + s)
}

fn now_utc() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

// ---------------------------------------------------------------------------------------------
// Command line

struct Args {
    options: BTreeMap<String, String>,
    flags: Vec<String>,
    positional: Vec<String>,
}

fn parse_args(raw: &[String], flag_names: &[&str]) -> Result<Args> {
    let mut args = Args { options: BTreeMap::new(), flags: Vec::new(), positional: Vec::new() };
    let mut it = raw.iter();
    while let Some(a) = it.next() {
        if let Some(name) = a.strip_prefix("--") {
            if flag_names.contains(&name) {
                args.flags.push(name.to_string());
            } else {
                let value = it.next().ok_or_else(|| format!("--{name} needs a value"))?;
                args.options.insert(name.to_string(), value.clone());
            }
        } else {
            args.positional.push(a.clone());
        }
    }
    Ok(args)
}

impl Args {
    fn need(&self, name: &str) -> Result<&str> {
        self.options.get(name).map(String::as_str).ok_or_else(|| format!("--{name} is required"))
    }
}

/// `--next-keys` is a comma-separated list of public keys as 64 hex characters.
fn next_keys(list: &str) -> Result<Vec<String>> {
    list.split(',')
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(|k| {
            if k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit()) {
                Ok(k.to_ascii_lowercase())
            } else {
                Err(format!("{k:?} is not a public key as 64 hex characters"))
            }
        })
        .collect()
}

fn read_text(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

fn write_new(path: &Path, text: &str, secret: bool) -> Result<()> {
    use std::io::Write as _;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if secret {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = secret;
    let mut file =
        options.open(path).map_err(|e| format!("{}: {e} (an existing key is never overwritten)", path.display()))?;
    file.write_all(text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
}

fn signing_key_from(args: &Args) -> Result<SigningKey> {
    if let Some(name) = args.options.get("key-env") {
        let text = std::env::var(name).map_err(|_| format!("environment variable {name} is not set"))?;
        parse_signing_key(&text)
    } else {
        parse_signing_key(&read_text(Path::new(args.need("key")?))?)
    }
}

fn run(raw: &[String]) -> Result<()> {
    let (command, rest) = raw.split_first().ok_or("usage: taco-feed keygen | build | sign | verify")?;
    match command.as_str() {
        "keygen" => {
            let args = parse_args(rest, &[])?;
            let (private, public) = generate_keys();
            write_new(Path::new(args.need("private")?), &format!("{private}\n"), true)?;
            write_new(Path::new(args.need("public")?), &format!("{public}\n"), false)?;
            println!("public key: {public}");
            Ok(())
        }
        "build" => {
            let args = parse_args(rest, &[])?;
            let manifest: Manifest = serde_json::from_str(&read_text(Path::new(args.need("manifest")?))?)
                .map_err(|e| format!("manifest: {e}"))?;
            let installer = match args.options.get("installer") {
                Some(p) => {
                    Some(serde_json::from_str(&read_text(Path::new(p))?).map_err(|e| format!("installer block: {e}"))?)
                }
                None => None,
            };
            let published = args.options.get("published").cloned().unwrap_or_else(|| format_utc(now_utc()));
            let feed = build_feed(
                &BuildArgs {
                    channel: args.need("channel")?,
                    version: args.need("version")?,
                    repo: args.need("repo")?,
                    published: &published,
                    next_keys: next_keys(args.options.get("next-keys").map(String::as_str).unwrap_or(""))?,
                },
                &manifest,
                &PathBuf::from(args.need("dir")?),
                installer,
            )?;
            let out = args.need("out")?;
            fs::write(out, feed_bytes(&feed)).map_err(|e| format!("{out}: {e}"))?;
            println!("{out}: {} channel, {} packages, expires {}", feed.channel, feed.packages.len(), feed.expires);
            Ok(())
        }
        "sign" => {
            let args = parse_args(rest, &[])?;
            let file = args.positional.first().ok_or("sign needs the feed file")?;
            let data = fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            let sig = sign_bytes(&signing_key_from(&args)?, &data);
            let out = format!("{file}.sig");
            fs::write(&out, sig).map_err(|e| format!("{out}: {e}"))?;
            println!("{out}");
            Ok(())
        }
        "verify" => {
            let args = parse_args(rest, &["ignore-expiry"])?;
            let key = match args.options.get("pub-b64") {
                Some(text) => parse_verifying_key(text)?,
                None => parse_verifying_key(&read_text(Path::new(args.need("pub")?))?)?,
            };
            let file = args.positional.first().ok_or("verify needs the feed file")?;
            let sig_path = args.positional.get(1).cloned().unwrap_or_else(|| format!("{file}.sig"));
            let data = fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            verify_bytes(&key, &data, &read_text(Path::new(&sig_path))?)?;
            let feed: Feed = serde_json::from_slice(&data).map_err(|e| format!("{file}: {e}"))?;
            if feed.format != FORMAT {
                return Err(format!("feed format {} is not {FORMAT}", feed.format));
            }
            let expires = parse_utc(&feed.expires)?;
            if expires <= now_utc() && !args.flags.iter().any(|f| f == "ignore-expiry") {
                return Err(format!("the feed expired at {}", feed.expires));
            }
            println!(
                "ok: {} channel, published {}, expires {}, {} packages",
                feed.channel,
                feed.published,
                feed.expires,
                feed.packages.len()
            );
            Ok(())
        }
        other => Err(format!("unknown command {other}; use keygen, build, sign or verify")),
    }
}

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    match run(&raw) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("taco-feed: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        serde_json::from_str(
            r#"{
              "packages": [
                {"id": "taco-editor", "title": "Taco editor", "license": "MIT"},
                {"id": "taco-node", "title": "Taco node", "license": "MIT", "depends": []},
                {"id": "taco-android", "title": "Taco for Android", "license": "MIT"}
              ],
              "workloads": [
                {"id": "editor", "title": "Editor on this computer", "packages": ["taco-editor", "taco-node"]},
                {"id": "tablet", "title": "Tablet or phone", "packages": ["taco-android"]}
              ]
            }"#,
        )
        .unwrap()
    }

    fn archive_dir(names: &[&str]) -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "taco-feed-test-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        fs::create_dir_all(&dir).unwrap();
        for name in names {
            fs::write(dir.join(name), format!("contents of {name}")).unwrap();
        }
        dir
    }

    fn args<'a>(channel: &'a str, version: &'a str) -> BuildArgs<'a> {
        BuildArgs { channel, version, repo: "example/taco", published: "2026-12-02T12:00:00Z", next_keys: Vec::new() }
    }

    #[test]
    fn time_round_trips_and_expires_after_thirty_days() {
        assert_eq!(parse_utc("1970-01-01T00:00:00Z").unwrap(), 0);
        assert_eq!(format_utc(parse_utc("2026-12-02T12:00:00Z").unwrap()), "2026-12-02T12:00:00Z");
        let published = parse_utc("2026-12-02T12:00:00Z").unwrap();
        assert_eq!(format_utc(published + VALIDITY_DAYS * 86_400), "2027-01-01T12:00:00Z");
        // Across a leap day.
        assert_eq!(format_utc(parse_utc("2028-02-10T00:00:00Z").unwrap() + 30 * 86_400), "2028-03-11T00:00:00Z");
        assert!(parse_utc("2026-12-02 12:00:00").is_err());
        assert!(parse_utc("2026-13-02T12:00:00Z").is_err());
    }

    #[test]
    fn archive_names_are_matched_per_package_and_version() {
        let v = "0.0.0-preview.20261202.7";
        assert_eq!(
            target_of(&format!("taco-editor-{v}-x86_64-pc-windows-msvc.zip"), "taco-editor", v).as_deref(),
            Some("x86_64-pc-windows-msvc")
        );
        assert_eq!(
            target_of(&format!("taco-node-{v}-x86_64-unknown-linux-gnu.tar.zst"), "taco-node", v).as_deref(),
            Some("x86_64-unknown-linux-gnu")
        );
        assert_eq!(
            target_of(&format!("taco-android-{v}-aarch64-linux-android.apk"), "taco-android", v).as_deref(),
            Some("aarch64-linux-android")
        );
        // `taco-editor` is not a prefix match for another package, and another version is not this one.
        assert_eq!(target_of(&format!("taco-editor-extra-{v}-x.zip"), "taco-editor", v), None);
        assert_eq!(target_of("taco-editor-0.1.0-x.zip", "taco-editor", v), None);
        assert_eq!(target_of(&format!("taco-editor-{v}-x.txt"), "taco-editor", v), None);
    }

    #[test]
    fn preview_feed_lists_checksums_sizes_and_rolling_urls() {
        let v = "0.0.0-preview.20261202.7";
        let dir = archive_dir(&[
            &format!("taco-editor-{v}-x86_64-pc-windows-msvc.zip"),
            &format!("taco-editor-{v}-x86_64-unknown-linux-gnu.tar.zst"),
            &format!("taco-node-{v}-x86_64-pc-windows-msvc.zip"),
            "unrelated.txt",
        ]);
        let feed = build_feed(&args("preview", v), &manifest(), &dir, None).unwrap();
        assert_eq!(feed.format, 1);
        assert_eq!(feed.channel, "preview");
        assert_eq!(feed.expires, "2027-01-01T12:00:00Z");
        // The android package has no archive, so it is not listed, and neither is its workload.
        let ids: Vec<_> = feed.packages.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, ["taco-editor", "taco-node"]);
        assert_eq!(feed.workloads.len(), 1);
        assert_eq!(feed.workloads[0].packages, ["taco-editor", "taco-node"]);
        let editor = &feed.packages[0];
        assert_eq!(editor.targets.len(), 2);
        let win = &editor.targets["x86_64-pc-windows-msvc"];
        let name = format!("taco-editor-{v}-x86_64-pc-windows-msvc.zip");
        assert_eq!(win.url, format!("https://github.com/example/taco/releases/download/preview/{name}"));
        assert_eq!(win.size, format!("contents of {name}").len() as u64);
        let expected = Sha256::digest(format!("contents of {name}").as_bytes());
        assert_eq!(win.sha256, expected.iter().map(|b| format!("{b:02x}")).collect::<String>());
        assert_eq!(editor.notes, "https://github.com/example/taco/releases/tag/preview");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn stable_feed_points_at_the_release_of_the_tag() {
        let dir = archive_dir(&["taco-editor-0.1.0-x86_64-pc-windows-msvc.zip"]);
        let feed = build_feed(&args("stable", "0.1.0"), &manifest(), &dir, None).unwrap();
        assert_eq!(
            feed.packages[0].targets["x86_64-pc-windows-msvc"].url,
            "https://github.com/example/taco/releases/download/v0.1.0/taco-editor-0.1.0-x86_64-pc-windows-msvc.zip"
        );
        assert_eq!(feed.packages[0].notes, "https://github.com/example/taco/releases/tag/v0.1.0");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn versions_have_to_be_semver() {
        for ok in ["0.3.3138", "26.14.0", "0.0.0-preview.20261203.10", "1.2.3-rc.1"] {
            assert!(is_semver(ok), "{ok}");
        }
        for bad in ["2026-11-30", "1.2", "01.2.3", "1.2.3.4", "v1.2.3", "", "1.2.3-"] {
            assert!(!is_semver(bad), "{bad}");
        }
        let dir = archive_dir(&["taco-editor-2026-11-30-x86_64-pc-windows-msvc.zip"]);
        assert!(build_feed(&args("stable", "2026-11-30"), &manifest(), &dir, None).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_pinned_package_keeps_its_own_version_in_names_and_feed() {
        let manifest: Manifest = serde_json::from_str(
            r#"{
              "packages": [
                {"id": "taco-editor", "title": "Taco editor", "license": "MIT"},
                {"id": "agent-claude-code", "title": "Claude Code", "license": "Apache-2.0", "depends": ["node-runtime"], "version": "0.113.0"},
                {"id": "node-runtime", "title": "Node.js", "license": "MIT", "version": "26.14.0"}
              ],
              "workloads": [{"id": "agents", "title": "Agents", "packages": ["node-runtime", "agent-claude-code"]}]
            }"#,
        )
        .unwrap();
        let v = "0.0.0-preview.20261202.7";
        let dir = archive_dir(&[
            &format!("taco-editor-{v}-x86_64-pc-windows-msvc.zip"),
            "agent-claude-code-0.113.0-x86_64-pc-windows-msvc.zip",
            "node-runtime-26.14.0-x86_64-unknown-linux-gnu.tar.zst",
            // A pinned package from another night is not this night's.
            "node-runtime-26.13.0-x86_64-unknown-linux-gnu.tar.zst",
        ]);
        let feed = build_feed(&args("preview", v), &manifest, &dir, None).unwrap();
        let by_id = |id: &str| feed.packages.iter().find(|p| p.id == id).unwrap();
        assert_eq!(by_id("taco-editor").version, v);
        assert_eq!(by_id("agent-claude-code").version, "0.113.0");
        assert_eq!(by_id("agent-claude-code").depends, ["node-runtime"]);
        let node = by_id("node-runtime");
        assert_eq!(node.version, "26.14.0");
        assert_eq!(node.targets.len(), 1);
        assert_eq!(
            node.targets["x86_64-unknown-linux-gnu"].url,
            "https://github.com/example/taco/releases/download/preview/node-runtime-26.14.0-x86_64-unknown-linux-gnu.tar.zst"
        );
        assert_eq!(feed.workloads[0].packages, ["node-runtime", "agent-claude-code"]);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn the_installer_block_is_optional() {
        let dir = archive_dir(&["taco-editor-0.1.0-x86_64-pc-windows-msvc.zip"]);
        let without = build_feed(&args("stable", "0.1.0"), &manifest(), &dir, None).unwrap();
        assert!(!String::from_utf8(feed_bytes(&without)).unwrap().contains("installer"));
        let block = serde_json::json!({"version": "0.1.0", "packages": {}});
        let with = build_feed(&args("stable", "0.1.0"), &manifest(), &dir, Some(block.clone())).unwrap();
        let parsed: Feed = serde_json::from_slice(&feed_bytes(&with)).unwrap();
        assert_eq!(parsed.installer, Some(block));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn next_keys_are_written_only_when_given() {
        let dir = archive_dir(&["taco-editor-0.1.0-x86_64-pc-windows-msvc.zip"]);
        let plain =
            String::from_utf8(feed_bytes(&build_feed(&args("stable", "0.1.0"), &manifest(), &dir, None).unwrap()))
                .unwrap();
        assert!(!plain.contains("next_keys"));
        let key = "ab".repeat(32);
        let mut with = args("stable", "0.1.0");
        with.next_keys = next_keys(&format!("{}, ", key.to_uppercase())).unwrap();
        let feed = build_feed(&with, &manifest(), &dir, None).unwrap();
        assert_eq!(feed.next_keys, [key]);
        assert!(next_keys("abc").is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_feed_without_archives_or_with_an_unknown_channel_is_refused() {
        let dir = archive_dir(&["unrelated.txt"]);
        assert!(build_feed(&args("stable", "0.1.0"), &manifest(), &dir, None).is_err());
        assert!(build_feed(&args("nightly", "0.1.0"), &manifest(), &dir, None).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn signature_covers_the_exact_bytes() {
        let (private, public) = generate_keys();
        let key = parse_signing_key(&private).unwrap();
        let public_key = parse_verifying_key(&public).unwrap();
        let dir = archive_dir(&["taco-editor-0.1.0-x86_64-pc-windows-msvc.zip"]);
        let feed = build_feed(&args("stable", "0.1.0"), &manifest(), &dir, None).unwrap();
        let bytes = feed_bytes(&feed);
        let sig = sign_bytes(&key, &bytes);
        assert!(sig.ends_with('\n') && sig.trim().len() == 88); // 64 bytes as base64
        verify_bytes(&public_key, &bytes, &sig).unwrap();

        // One changed byte, a re-serialized feed with other whitespace, another key: all refused.
        let mut tampered = bytes.clone();
        tampered[bytes.len() / 2] ^= 1;
        assert!(verify_bytes(&public_key, &tampered, &sig).is_err());
        let compact = serde_json::to_vec(&feed).unwrap();
        assert!(verify_bytes(&public_key, &compact, &sig).is_err());
        let (_, other_public) = generate_keys();
        assert!(verify_bytes(&parse_verifying_key(&other_public).unwrap(), &bytes, &sig).is_err());
        assert!(verify_bytes(&public_key, &bytes, "not a signature").is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn keys_use_standard_base64_of_32_bytes() {
        let (private, public) = generate_keys();
        assert_eq!(B64.decode(&private).unwrap().len(), 32);
        assert_eq!(B64.decode(&public).unwrap().len(), 32);
        assert_eq!(
            parse_signing_key(&private).unwrap().verifying_key().to_bytes().to_vec(),
            B64.decode(&public).unwrap()
        );
        assert!(parse_signing_key("AAAA").is_err());
        assert!(parse_verifying_key("AAAA").is_err());
    }

    #[test]
    fn command_line_signs_and_verifies_a_written_feed() {
        let dir = archive_dir(&["taco-editor-0.1.0-x86_64-pc-windows-msvc.zip"]);
        let s = |v: &str| v.to_string();
        let manifest_path = dir.join("packages.json");
        fs::write(
            &manifest_path,
            r#"{"packages":[{"id":"taco-editor","title":"Taco editor","license":"MIT"}],"workloads":[]}"#,
        )
        .unwrap();
        let (private, public) = (dir.join("key"), dir.join("key.pub"));
        let p = |path: &Path| path.to_string_lossy().into_owned();
        run(&[s("keygen"), s("--private"), p(&private), s("--public"), p(&public)]).unwrap();
        // Keys are not overwritten.
        assert!(run(&[s("keygen"), s("--private"), p(&private), s("--public"), p(&public)]).is_err());
        let feed = dir.join("feed.json");
        let now = format_utc(now_utc());
        run(&[
            s("build"),
            s("--channel"),
            s("stable"),
            s("--version"),
            s("0.1.0"),
            s("--repo"),
            s("example/taco"),
            s("--manifest"),
            p(&manifest_path),
            s("--dir"),
            p(&dir),
            s("--out"),
            p(&feed),
            s("--published"),
            now,
        ])
        .unwrap();
        run(&[s("sign"), s("--key"), p(&private), p(&feed)]).unwrap();
        run(&[s("verify"), s("--pub"), p(&public), p(&feed)]).unwrap();
        // A changed feed fails.
        let mut bytes = fs::read(&feed).unwrap();
        bytes[3] ^= 1;
        fs::write(&feed, bytes).unwrap();
        assert!(run(&[s("verify"), s("--pub"), p(&public), p(&feed)]).is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_expired_feed_fails_verification_unless_told_otherwise() {
        let dir = archive_dir(&["taco-editor-0.1.0-x86_64-pc-windows-msvc.zip"]);
        let s = |v: &str| v.to_string();
        let p = |path: &Path| path.to_string_lossy().into_owned();
        let manifest_path = dir.join("packages.json");
        fs::write(
            &manifest_path,
            r#"{"packages":[{"id":"taco-editor","title":"Taco editor","license":"MIT"}],"workloads":[]}"#,
        )
        .unwrap();
        let (private, public) = (dir.join("key"), dir.join("key.pub"));
        run(&[s("keygen"), s("--private"), p(&private), s("--public"), p(&public)]).unwrap();
        let feed = dir.join("feed.json");
        run(&[
            s("build"),
            s("--channel"),
            s("preview"),
            s("--version"),
            s("0.1.0"),
            s("--repo"),
            s("example/taco"),
            s("--manifest"),
            p(&manifest_path),
            s("--dir"),
            p(&dir),
            s("--out"),
            p(&feed),
            s("--published"),
            s("2020-01-01T00:00:00Z"),
        ])
        .unwrap();
        run(&[s("sign"), s("--key"), p(&private), p(&feed)]).unwrap();
        assert!(run(&[s("verify"), s("--pub"), p(&public), p(&feed)]).is_err());
        run(&[s("verify"), s("--pub"), p(&public), p(&feed), s("--ignore-expiry")]).unwrap();
        let _ = fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod pins {
    use super::*;

    /// `release/packages.json` and `release/upstream.json` both carry the version of an upstream package; they
    /// have to agree, or the archive the script makes is not the one the feed looks for.
    #[test]
    fn the_manifest_and_the_upstream_pins_agree() {
        let release = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../release");
        let manifest: Manifest = serde_json::from_str(&read_text(&release.join("packages.json")).unwrap()).unwrap();
        let pins: serde_json::Value =
            serde_json::from_str(&read_text(&release.join("upstream.json")).unwrap()).unwrap();
        let pinned = pins.as_object().unwrap();
        for info in &manifest.packages {
            assert!(info.version.as_deref().is_none_or(is_semver), "{} version is not semver", info.id);
            match (&info.version, pinned.get(&info.id)) {
                (Some(v), Some(pin)) => assert_eq!(pin["version"].as_str(), Some(v.as_str()), "{}", info.id),
                (None, None) => {}
                _ => panic!("{} is pinned in only one of packages.json and upstream.json", info.id),
            }
        }
        for id in pinned.keys() {
            assert!(manifest.packages.iter().any(|p| &p.id == id), "{id} is pinned but not in packages.json");
        }
    }
}
