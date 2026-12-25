//! The `.taco` module container (ROADMAP.md, Phase 11).
//!
//! A `.taco` file is a ZIP archive with a `module.toml` manifest, a payload and an ed25519
//! signature. The manifest declares the name, version, licence, kind, where the module runs and the
//! permissions it asks for. A language pack carries `grammar.wasm` (plus, when present,
//! `queries/*.scm` and editing rules); a module with code carries `module.wasm`.
//!
//! The archive holds the signer's public key in `public_key`, next to the `signature` entry, both
//! in standard base64. The signature covers the exact bytes of `module.toml` and the name, length
//! and SHA-256 of every payload file, so neither a permission nor a file can be changed without it.
//! It proves that the archive is whole, not who made it: anyone can sign with a key of their own.
//! [`Module::open`] returns the key as [`OpenedModule::signer`], and the caller decides whether it
//! trusts that key.
//!
//! The container has one strict layout: stored (uncompressed) files only, no folder entries, no
//! symbolic links, no comments, no extra fields and no other bytes. Timestamps and file modes are
//! ignored and not signed, so a hash of the whole file does not identify a module.
//!
//! A bare `.wasm` file is not a module: without `module.toml` there is no name and no permission
//! list, so [`Module::open`] refuses it.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Cursor, Read, Write};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const MANIFEST_FILE: &str = "module.toml";
const SIGNATURE_FILE: &str = "signature";
const PUBLIC_KEY_FILE: &str = "public_key";
const SIGNING_CONTEXT: &[u8] = b"taco.module.v1\0";

/// The largest `.taco` file that is read or built.
pub const MAX_FILE_BYTES: usize = 64 * 1024 * 1024;
/// The largest `module.toml`.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// The most entries in one file, with the manifest, the signature and the key.
pub const MAX_ENTRIES: usize = 1024;
/// The longest name of an entry, with its folders.
pub const MAX_NAME_BYTES: usize = 200;

/// Everything that can go wrong with a `.taco` file, with one variant per refusal reason.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ModuleError {
    /// The archive has no `module.toml`, or the bytes are a bare `.wasm` file and not a module.
    #[error("module.toml is missing; a bare .wasm file is not a module")]
    MissingManifest,
    /// The container is not a ZIP archive of the layout a `.taco` file has.
    #[error("invalid .taco file: {0}")]
    BadArchive(String),
    /// `module.toml` is malformed or declares something invalid.
    #[error("invalid module manifest: {0}")]
    BadManifest(String),
    /// The signature is missing, malformed or does not verify against the contents and key.
    #[error("invalid module signature: {0}")]
    BadSignature(String),
    /// The payload is missing or does not match what the module kind requires.
    #[error("invalid module payload: {0}")]
    MissingPayload(String),
}

/// What a module provides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ModuleKind {
    /// A language pack: `grammar.wasm` and its queries and editing rules.
    LanguagePack,
    /// A module with code: `module.wasm`.
    Code,
}

/// Where a module runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RunTarget {
    Editor,
    Node,
    Browser,
}

/// Network access a module asks for: `none`, `lan`, or a list of named hosts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NetworkMode {
    None,
    Lan,
}

/// Network permission: a mode (`"none"` or `"lan"`) or an explicit list of hosts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NetworkPermission {
    Mode(NetworkMode),
    Hosts(Vec<String>),
}

impl Default for NetworkPermission {
    fn default() -> Self {
        Self::Mode(NetworkMode::None)
    }
}

/// What a module asks for from the host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Permissions {
    /// Reading files of the open project.
    pub read_project_files: bool,
    /// Writing files of the open project.
    pub write_project_files: bool,
    /// Programs the module may start.
    pub programs: Vec<String>,
    /// Network access: `none`, `lan`, or a list of hosts.
    pub network: NetworkPermission,
}

/// The contents of `module.toml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleManifest {
    pub name: String,
    pub version: String,
    pub license: String,
    pub kind: ModuleKind,
    pub runs: Vec<RunTarget>,
    #[serde(default)]
    pub permissions: Permissions,
}

/// A `.taco` file whose signature matches its contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenedModule {
    pub manifest: ModuleManifest,
    /// The key the file is signed with. It is not trusted yet: compare it with the publisher's key.
    pub signer: VerifyingKey,
    /// The payload files the signature covers, by name.
    pub payload: BTreeMap<String, Vec<u8>>,
}

/// Namespace for reading and building `.taco` files.
pub struct Module;

impl Module {
    /// Opens a `.taco` file and returns its contents after the container, signature, manifest and
    /// payload have all passed validation. The caller still has to check [`OpenedModule::signer`].
    pub fn open(bytes: &[u8]) -> Result<OpenedModule, ModuleError> {
        if bytes.starts_with(b"\0asm") {
            return Err(ModuleError::MissingManifest);
        }
        let mut files = read_archive(bytes)?;
        let manifest_bytes = files.remove(MANIFEST_FILE).ok_or(ModuleError::MissingManifest)?;
        let signature_text = files
            .remove(SIGNATURE_FILE)
            .ok_or_else(|| ModuleError::BadSignature("signature entry is missing".into()))?;
        let public_key_text = files
            .remove(PUBLIC_KEY_FILE)
            .ok_or_else(|| ModuleError::BadSignature("public_key entry is missing".into()))?;
        let payload = files;
        // Nothing is parsed before the signature over it holds.
        let signer = verify_signature(&signature_text, &public_key_text, &manifest_bytes, &payload)?;

        if manifest_bytes.len() > MAX_MANIFEST_BYTES {
            return Err(ModuleError::BadManifest(format!("module.toml is larger than {MAX_MANIFEST_BYTES} bytes")));
        }
        let manifest_text = std::str::from_utf8(&manifest_bytes)
            .map_err(|e| ModuleError::BadManifest(format!("module.toml is not UTF-8: {e}")))?;
        let manifest: ModuleManifest =
            toml::from_str(manifest_text).map_err(|e| ModuleError::BadManifest(e.to_string()))?;
        validate(&manifest)?;
        validate_payload(manifest.kind, &payload)?;
        Ok(OpenedModule { manifest, signer, payload })
    }

    /// Builds a `.taco` file from a manifest, payload files and a signing key. Every payload entry
    /// name must be a safe relative path; the required file for the module kind must be present.
    pub fn build(
        manifest: &ModuleManifest,
        payload: &BTreeMap<String, Vec<u8>>,
        signing_key: &SigningKey,
    ) -> Result<Vec<u8>, ModuleError> {
        validate(manifest)?;
        let reserved = [MANIFEST_FILE, SIGNATURE_FILE, PUBLIC_KEY_FILE];
        check_names(reserved.into_iter().chain(payload.keys().map(String::as_str)))?;
        validate_payload(manifest.kind, payload)?;
        if reserved.len() + payload.len() > MAX_ENTRIES {
            return Err(ModuleError::BadArchive(format!("more than {MAX_ENTRIES} entries")));
        }

        let manifest_toml = toml::to_string_pretty(manifest)
            .map_err(|e| ModuleError::BadManifest(format!("cannot serialize module.toml: {e}")))?;
        if manifest_toml.len() > MAX_MANIFEST_BYTES {
            return Err(ModuleError::BadManifest(format!("module.toml is larger than {MAX_MANIFEST_BYTES} bytes")));
        }
        let signature = signing_key.sign(&signing_input(manifest_toml.as_bytes(), payload));
        let signature_base64 = STANDARD.encode(signature.to_bytes());
        let public_key_base64 = STANDARD.encode(signing_key.verifying_key().to_bytes());

        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        write_entry(&mut writer, MANIFEST_FILE, manifest_toml.as_bytes())?;
        for (name, data) in payload {
            write_entry(&mut writer, name, data)?;
        }
        write_entry(&mut writer, SIGNATURE_FILE, signature_base64.as_bytes())?;
        write_entry(&mut writer, PUBLIC_KEY_FILE, public_key_base64.as_bytes())?;
        let bytes = writer
            .finish()
            .map_err(|e| ModuleError::BadArchive(format!("cannot finish the archive: {e}")))?
            .into_inner();
        if bytes.len() > MAX_FILE_BYTES {
            return Err(ModuleError::BadArchive(format!("larger than {MAX_FILE_BYTES} bytes")));
        }
        Ok(bytes)
    }
}

fn validate(manifest: &ModuleManifest) -> Result<(), ModuleError> {
    if manifest.name.trim().is_empty() {
        return Err(ModuleError::BadManifest("name must not be empty".into()));
    }
    if manifest.version.trim().is_empty() {
        return Err(ModuleError::BadManifest("version must not be empty".into()));
    }
    if manifest.license.trim().is_empty() {
        return Err(ModuleError::BadManifest("license must not be empty".into()));
    }
    if manifest.runs.is_empty() {
        return Err(ModuleError::BadManifest("runs must name at least one target".into()));
    }
    if let NetworkPermission::Hosts(hosts) = &manifest.permissions.network {
        if hosts.is_empty() {
            return Err(ModuleError::BadManifest("network host list must not be empty".into()));
        }
        if hosts.iter().any(|host| host.trim().is_empty()) {
            return Err(ModuleError::BadManifest("network host list contains an empty host".into()));
        }
    }
    Ok(())
}

fn required_payload(kind: ModuleKind) -> &'static str {
    match kind {
        ModuleKind::LanguagePack => "grammar.wasm",
        ModuleKind::Code => "module.wasm",
    }
}

fn validate_payload(kind: ModuleKind, payload: &BTreeMap<String, Vec<u8>>) -> Result<(), ModuleError> {
    let required = required_payload(kind);
    if payload.is_empty() {
        return Err(ModuleError::MissingPayload(format!("payload is empty; expected {required}")));
    }
    if !payload.contains_key(required) {
        return Err(ModuleError::MissingPayload(format!("{kind:?} module requires {required}")));
    }
    Ok(())
}

// Sizes of the fixed parts of the ZIP records, for the layout checks.
const LOCAL_HEADER: u64 = 30;
const CENTRAL_HEADER: u64 = 46;
const END_RECORD: usize = 22;
const CENTRAL_SIGNATURE: &[u8] = b"PK\x01\x02";

/// What the last bytes of the archive say about its list of files (the central directory).
struct EndRecord {
    entries: usize,
    directory_size: u64,
    directory_start: u64,
}

/// Reads the end record and refuses one that does not close the file exactly: the list of files
/// must end where the record starts, on one disk, without a comment. Read before the ZIP library
/// sees the file, so the entry count is known to be small by then.
fn read_end_record(bytes: &[u8]) -> Result<EndRecord, ModuleError> {
    let bad = |why: &str| ModuleError::BadArchive(why.to_owned());
    let start = bytes.len().checked_sub(END_RECORD).ok_or_else(|| bad("not a ZIP archive"))?;
    let record = &bytes[start..];
    let short = |at: usize| u16::from_le_bytes([record[at], record[at + 1]]);
    let long = |at: usize| u32::from_le_bytes([record[at], record[at + 1], record[at + 2], record[at + 3]]);
    if !record.starts_with(b"PK\x05\x06") {
        return Err(bad("not a ZIP archive, or it has a comment or added data at the end"));
    }
    let entries = short(10);
    let (directory_size, directory_start) = (u64::from(long(12)), u64::from(long(16)));
    // Two disk numbers, the count on this disk and the length of the comment.
    let plain = short(4) == 0 && short(6) == 0 && short(8) == entries && short(20) == 0;
    if !plain || directory_start + directory_size != start as u64 {
        return Err(bad("its end record does not match the file"));
    }
    // Without a header there the ZIP library would look for an earlier end record, with a count
    // nobody checked.
    if !bytes[directory_start as usize..].starts_with(CENTRAL_SIGNATURE) {
        return Err(bad("its end record does not point at the list of files"));
    }
    if usize::from(entries) > MAX_ENTRIES {
        return Err(ModuleError::BadArchive(format!("more than {MAX_ENTRIES} entries")));
    }
    Ok(EndRecord { entries: usize::from(entries), directory_size, directory_start })
}

/// Reads every file of the archive and refuses anything a `.taco` file does not have.
fn read_archive(bytes: &[u8]) -> Result<BTreeMap<String, Vec<u8>>, ModuleError> {
    let bad = |why: String| ModuleError::BadArchive(why);
    if bytes.len() > MAX_FILE_BYTES {
        return Err(bad(format!("larger than {MAX_FILE_BYTES} bytes")));
    }
    let end = read_end_record(bytes)?;
    let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|e| bad(format!("not a ZIP archive: {e}")))?;
    // The library must have used the same end record, not a ZIP64 one it found elsewhere.
    if archive.len() != end.entries || archive.central_directory_start() != end.directory_start {
        return Err(bad("its end record does not match the file".into()));
    }
    // `.taco` files come from outside, so local headers must agree with the central directory
    // and no local entry may be missing from it (zip >= 9.0.5, RUSTSEC-2026-0548).
    archive.validate_header_consistency().map_err(|e| bad(format!("inconsistent ZIP headers: {e}")))?;

    let mut files = BTreeMap::new();
    let (mut local_bytes, mut directory_bytes) = (0, 0);
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(|e| bad(format!("cannot read an entry: {e}")))?;
        let name = entry.name().map_err(|e| bad(format!("cannot decode an entry name: {e}")))?.into_owned();
        if !entry.is_file() {
            return Err(bad(format!("{name:?} is a folder or a symbolic link")));
        }
        if entry.compression() != CompressionMethod::Stored {
            return Err(bad(format!("{name:?} is compressed; the files must be stored")));
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(|e| bad(format!("cannot read {name:?}: {e}")))?;
        local_bytes += LOCAL_HEADER + name.len() as u64 + data.len() as u64;
        // Each header of the list starts where the one before it ends and holds only the name.
        let header = end.directory_start + directory_bytes;
        if entry.central_header_start() != header || !is_plain_header(bytes, header as usize) {
            return Err(bad(format!("{name:?} has a comment or an extra field")));
        }
        directory_bytes += CENTRAL_HEADER + name.len() as u64;
        if files.insert(name.clone(), data).is_some() {
            return Err(bad(format!("{name:?} is there twice")));
        }
    }
    check_names(files.keys().map(String::as_str))?;
    // The headers, names and files must account for every byte of both parts, and the end record
    // closes the file. What is left would be unsigned: a comment, an extra field, or added bytes.
    if local_bytes != end.directory_start || directory_bytes != end.directory_size {
        return Err(bad("it holds bytes that belong to no file (a comment, an extra field or added data)".into()));
    }
    Ok(files)
}

/// Whether the central header at `at` has neither an extra field nor a comment.
fn is_plain_header(bytes: &[u8], at: usize) -> bool {
    bytes.get(at..at + CENTRAL_HEADER as usize).is_some_and(|h| h.starts_with(CENTRAL_SIGNATURE) && h[30..34] == [0; 4])
}

/// Every name must be safe on each system Taco runs on, and no two may be one path on a system
/// that ignores case.
fn check_names<'a>(names: impl Iterator<Item = &'a str>) -> Result<(), ModuleError> {
    let mut seen = BTreeSet::new();
    for name in names {
        if !valid_entry_name(name) {
            return Err(ModuleError::BadArchive(format!("unsafe file name {name:?}")));
        }
        if !seen.insert(name.to_ascii_lowercase()) {
            return Err(ModuleError::BadArchive(format!("{name:?} is there twice, or only its case differs")));
        }
    }
    for name in &seen {
        if name.match_indices('/').any(|(at, _)| seen.contains(&name[..at])) {
            return Err(ModuleError::BadArchive(format!("a folder of {name:?} is also a file")));
        }
    }
    Ok(())
}

/// A relative path of ASCII letters, digits, `.`, `_`, `-` and `/`, without the parts that mean
/// something else on Windows: a trailing dot (which also covers `.` and `..`) and device names.
/// The length is limited because the check for a folder that is also a file grows with its square.
fn valid_entry_name(name: &str) -> bool {
    name.len() <= MAX_NAME_BYTES
        && name.split('/').all(|part| {
            !part.is_empty()
                && !part.ends_with('.')
                && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
                && !is_device_name(part)
        })
}

/// Windows opens a device for these names, with any extension.
fn is_device_name(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    match stem.as_str() {
        "CON" | "PRN" | "AUX" | "NUL" => true,
        _ => {
            stem.len() == 4
                && (stem.starts_with("COM") || stem.starts_with("LPT"))
                && stem.ends_with(|c: char| c.is_ascii_digit())
        }
    }
}

/// What is signed: the context, the manifest as it is in the file, then each payload file in name
/// order. Every part has a fixed length or its length in front, so bytes cannot move between parts.
fn signing_input(manifest: &[u8], payload: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let mut input = SIGNING_CONTEXT.to_vec();
    input.extend_from_slice(&(manifest.len() as u64).to_le_bytes());
    input.extend_from_slice(manifest);
    for (name, data) in payload {
        input.extend_from_slice(&(name.len() as u64).to_le_bytes());
        input.extend_from_slice(name.as_bytes());
        input.extend_from_slice(&(data.len() as u64).to_le_bytes());
        input.extend_from_slice(&Sha256::digest(data));
    }
    input
}

fn verify_signature(
    signature_text: &[u8],
    public_key_text: &[u8],
    manifest: &[u8],
    payload: &BTreeMap<String, Vec<u8>>,
) -> Result<VerifyingKey, ModuleError> {
    let signature_text = std::str::from_utf8(signature_text)
        .map_err(|_| ModuleError::BadSignature("signature entry is not UTF-8".into()))?;
    let signature_bytes = STANDARD
        .decode(signature_text.trim())
        .map_err(|e| ModuleError::BadSignature(format!("signature is not base64: {e}")))?;
    let signature = Signature::from_slice(&signature_bytes)
        .map_err(|e| ModuleError::BadSignature(format!("signature is not an ed25519 signature: {e}")))?;

    let public_key_text = std::str::from_utf8(public_key_text)
        .map_err(|_| ModuleError::BadSignature("public_key entry is not UTF-8".into()))?;
    let public_key_bytes = STANDARD
        .decode(public_key_text.trim())
        .map_err(|e| ModuleError::BadSignature(format!("public_key is not base64: {e}")))?;
    let public_key_array: [u8; 32] =
        public_key_bytes.try_into().map_err(|_| ModuleError::BadSignature("public_key is not 32 bytes".into()))?;
    let public_key = VerifyingKey::from_bytes(&public_key_array)
        .map_err(|e| ModuleError::BadSignature(format!("public_key is not an ed25519 key: {e}")))?;

    public_key
        .verify_strict(&signing_input(manifest, payload), &signature)
        .map_err(|_| ModuleError::BadSignature("signature does not match the contents".into()))?;
    Ok(public_key)
}

fn write_entry(writer: &mut ZipWriter<Cursor<Vec<u8>>>, name: &str, data: &[u8]) -> Result<(), ModuleError> {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer
        .start_file(name, options)
        .map_err(|e| ModuleError::BadArchive(format!("cannot start archive entry {name}: {e}")))?;
    writer.write_all(data).map_err(|e| ModuleError::BadArchive(format!("cannot write archive entry {name}: {e}")))
}

#[cfg(test)]
mod tests;
