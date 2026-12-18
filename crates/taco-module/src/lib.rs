//! The `.taco` module container (ROADMAP.md, Phase 11).
//!
//! A `.taco` file is a ZIP archive with a `module.toml` manifest, a payload and an ed25519
//! signature over the payload. The manifest declares the name, version, licence, kind, where the
//! module runs and the permissions it asks for. A language pack carries `grammar.wasm` (plus,
//! when present, `queries/*.scm` and editing rules); a module with code carries `module.wasm`.
//!
//! The archive holds the signer's public key in `public_key`, next to the `signature` entry, both
//! in standard base64. A caller that needs a specific publisher checks the key separately; this
//! crate only refuses an archive whose signature does not match its own key and payload.
//!
//! A bare `.wasm` file is not a module: without `module.toml` there is no name and no permission
//! list, so [`Module::open`] refuses it.

use std::collections::BTreeMap;
use std::io::{Cursor, Read, Write};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, Signer as _, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const MANIFEST_FILE: &str = "module.toml";
const SIGNATURE_FILE: &str = "signature";
const PUBLIC_KEY_FILE: &str = "public_key";
const SIGNING_CONTEXT: &[u8] = b"taco.module.payload.v1\0";

/// Everything that can go wrong with a `.taco` file, with one variant per refusal reason.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ModuleError {
    /// The archive has no `module.toml`, or the bytes are a bare `.wasm` file and not a module.
    #[error("module.toml is missing; a bare .wasm file is not a module")]
    MissingManifest,
    /// The container or `module.toml` is malformed (not a ZIP, bad TOML, invalid manifest).
    #[error("invalid module manifest: {0}")]
    BadManifest(String),
    /// The signature is missing, malformed or does not verify against the payload and key.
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

/// Namespace for reading and building `.taco` files.
pub struct Module;

impl Module {
    /// Opens a `.taco` file and returns its manifest after the container, manifest, payload and
    /// signature have all passed validation.
    pub fn open(bytes: &[u8]) -> Result<ModuleManifest, ModuleError> {
        let mut archive = ZipArchive::new(Cursor::new(bytes)).map_err(|err| {
            if bytes.starts_with(b"\0asm") {
                ModuleError::MissingManifest
            } else {
                ModuleError::BadManifest(format!("not a .taco ZIP archive: {err}"))
            }
        })?;
        // `.taco` files come from outside, so local headers must agree with the central directory
        // and no local entry may be missing from it (zip >= 9.0.5, RUSTSEC-2026-0548).
        archive
            .validate_header_consistency()
            .map_err(|err| ModuleError::BadManifest(format!("inconsistent ZIP headers: {err}")))?;

        let manifest_text = read_entry(&mut archive, MANIFEST_FILE)?.ok_or(ModuleError::MissingManifest)?;
        let manifest_text = String::from_utf8(manifest_text)
            .map_err(|e| ModuleError::BadManifest(format!("module.toml is not UTF-8: {e}")))?;
        let manifest: ModuleManifest =
            toml::from_str(&manifest_text).map_err(|e| ModuleError::BadManifest(e.to_string()))?;
        validate(&manifest)?;

        let mut payload = BTreeMap::new();
        for index in 0..archive.len() {
            let mut entry = archive
                .by_index(index)
                .map_err(|e| ModuleError::BadManifest(format!("cannot read archive entry: {e}")))?;
            if entry.is_dir() {
                continue;
            }
            let name = entry
                .name()
                .map_err(|e| ModuleError::BadManifest(format!("cannot decode archive entry name: {e}")))?
                .into_owned();
            if matches!(name.as_str(), MANIFEST_FILE | SIGNATURE_FILE | PUBLIC_KEY_FILE) {
                continue;
            }
            if !valid_entry_name(&name) {
                return Err(ModuleError::BadManifest(format!("unsafe archive entry name: {name}")));
            }
            let mut data = Vec::new();
            entry.read_to_end(&mut data).map_err(|e| ModuleError::BadManifest(format!("cannot read {name}: {e}")))?;
            if payload.insert(name.clone(), data).is_some() {
                return Err(ModuleError::BadManifest(format!("duplicate archive entry: {name}")));
            }
        }
        validate_payload(manifest.kind, &payload)?;

        let signature_text = read_entry(&mut archive, SIGNATURE_FILE)?
            .ok_or_else(|| ModuleError::BadSignature("signature entry is missing".into()))?;
        let public_key_text = read_entry(&mut archive, PUBLIC_KEY_FILE)?
            .ok_or_else(|| ModuleError::BadSignature("public_key entry is missing".into()))?;
        verify_signature(&signature_text, &public_key_text, &payload)?;

        Ok(manifest)
    }

    /// Builds a `.taco` file from a manifest, payload files and a signing key. Every payload entry
    /// name must be a safe relative path; the required file for the module kind must be present.
    pub fn build(
        manifest: &ModuleManifest,
        payload: &BTreeMap<String, Vec<u8>>,
        signing_key: &SigningKey,
    ) -> Result<Vec<u8>, ModuleError> {
        validate(manifest)?;
        for name in payload.keys() {
            if matches!(name.as_str(), MANIFEST_FILE | SIGNATURE_FILE | PUBLIC_KEY_FILE) {
                return Err(ModuleError::BadManifest(format!("reserved payload entry name: {name}")));
            }
            if !valid_entry_name(name) {
                return Err(ModuleError::BadManifest(format!("unsafe payload entry name: {name}")));
            }
        }
        validate_payload(manifest.kind, payload)?;

        let manifest_toml = toml::to_string_pretty(manifest)
            .map_err(|e| ModuleError::BadManifest(format!("cannot serialize module.toml: {e}")))?;
        let signature = signing_key.sign(&signing_input(payload));
        let signature_base64 = STANDARD.encode(signature.to_bytes());
        let public_key_base64 = STANDARD.encode(signing_key.verifying_key().to_bytes());

        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        write_entry(&mut writer, MANIFEST_FILE, manifest_toml.as_bytes())?;
        for (name, data) in payload {
            write_entry(&mut writer, name, data)?;
        }
        write_entry(&mut writer, SIGNATURE_FILE, signature_base64.as_bytes())?;
        write_entry(&mut writer, PUBLIC_KEY_FILE, public_key_base64.as_bytes())?;
        let cursor =
            writer.finish().map_err(|e| ModuleError::BadManifest(format!("cannot finish .taco archive: {e}")))?;
        Ok(cursor.into_inner())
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

fn valid_entry_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains('\\')
        && !name.split('/').any(|part| part.is_empty() || part == "." || part == "..")
}

fn signing_input(payload: &BTreeMap<String, Vec<u8>>) -> Vec<u8> {
    let mut input = SIGNING_CONTEXT.to_vec();
    for (name, data) in payload {
        input.extend_from_slice(&(name.len() as u64).to_le_bytes());
        input.extend_from_slice(name.as_bytes());
        input.extend_from_slice(&(data.len() as u64).to_le_bytes());
        input.extend_from_slice(data);
    }
    input
}

fn verify_signature(
    signature_text: &[u8],
    public_key_text: &[u8],
    payload: &BTreeMap<String, Vec<u8>>,
) -> Result<(), ModuleError> {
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
        .verify_strict(&signing_input(payload), &signature)
        .map_err(|_| ModuleError::BadSignature("signature does not match the payload".into()))
}

fn read_entry(archive: &mut ZipArchive<Cursor<&[u8]>>, name: &str) -> Result<Option<Vec<u8>>, ModuleError> {
    match archive.by_name(name) {
        Ok(mut entry) => {
            let mut data = Vec::new();
            entry.read_to_end(&mut data).map_err(|e| ModuleError::BadManifest(format!("cannot read {name}: {e}")))?;
            Ok(Some(data))
        }
        Err(zip::result::ZipError::FileNotFound) => Ok(None),
        Err(e) => Err(ModuleError::BadManifest(format!("cannot open archive entry {name}: {e}"))),
    }
}

fn write_entry(writer: &mut ZipWriter<Cursor<Vec<u8>>>, name: &str, data: &[u8]) -> Result<(), ModuleError> {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer
        .start_file(name, options)
        .map_err(|e| ModuleError::BadManifest(format!("cannot start archive entry {name}: {e}")))?;
    writer.write_all(data).map_err(|e| ModuleError::BadManifest(format!("cannot write archive entry {name}: {e}")))
}

#[cfg(test)]
mod tests;
