use super::*;
use ed25519_dalek::SigningKey;

fn signing_key() -> SigningKey {
    SigningKey::from_bytes(&[7u8; 32])
}

fn language_manifest() -> ModuleManifest {
    ModuleManifest {
        name: "phl".into(),
        version: "0.1.0".into(),
        license: "MIT".into(),
        kind: ModuleKind::LanguagePack,
        runs: vec![RunTarget::Editor, RunTarget::Node, RunTarget::Browser],
        permissions: Permissions {
            read_project_files: true,
            write_project_files: false,
            programs: Vec::new(),
            network: NetworkPermission::Mode(NetworkMode::Lan),
        },
    }
}

fn language_payload() -> BTreeMap<String, Vec<u8>> {
    let mut payload = BTreeMap::new();
    payload.insert("grammar.wasm".into(), b"\0asmgrammar".to_vec());
    payload.insert("queries/phl.scm".into(), b"(highlights) @keyword".to_vec());
    payload.insert("editing.toml".into(), b"extensions = [\"phl\"]\n".to_vec());
    payload
}

fn zip_entries(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, data) in entries {
        writer.start_file(*name, options).unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

fn read_entries(bytes: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut archive = ZipArchive::new(Cursor::new(bytes)).unwrap();
    let mut entries = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).unwrap();
        let mut data = Vec::new();
        entry.read_to_end(&mut data).unwrap();
        entries.push((entry.name().unwrap().into_owned(), data));
    }
    entries
}

fn rewrite_entry(bytes: &[u8], target: &str, replacement: Option<&[u8]>) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, data) in read_entries(bytes) {
        if name == target {
            if let Some(replacement) = replacement {
                writer.start_file(name, options).unwrap();
                writer.write_all(replacement).unwrap();
            }
            continue;
        }
        writer.start_file(name, options).unwrap();
        writer.write_all(&data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

#[test]
fn language_pack_round_trip_preserves_the_manifest() {
    let manifest = language_manifest();
    let payload = language_payload();
    let bytes = Module::build(&manifest, &payload, &signing_key()).unwrap();
    let opened = Module::open(&bytes).unwrap();
    assert_eq!(opened, manifest);
}

#[test]
fn code_module_round_trip_with_named_hosts() {
    let manifest = ModuleManifest {
        name: "example-agent".into(),
        version: "1.2.0".into(),
        license: "Apache-2.0".into(),
        kind: ModuleKind::Code,
        runs: vec![RunTarget::Node],
        permissions: Permissions {
            read_project_files: true,
            write_project_files: true,
            programs: vec!["rustc".into(), "cargo".into()],
            network: NetworkPermission::Hosts(vec!["api.example.com".into(), "cdn.example.com".into()]),
        },
    };
    let mut payload = BTreeMap::new();
    payload.insert("module.wasm".into(), b"\0asmcomponent".to_vec());
    let bytes = Module::build(&manifest, &payload, &signing_key()).unwrap();
    assert_eq!(Module::open(&bytes).unwrap(), manifest);
}

#[test]
fn manifest_parses_all_network_forms() {
    let base = r#"
name = "x"
version = "1.0.0"
license = "MIT"
kind = "language-pack"
runs = ["editor"]
[permissions]
read_project_files = true
"#;
    let none_manifest: ModuleManifest = toml::from_str(&format!("{base}network = \"none\"\n")).unwrap();
    assert_eq!(none_manifest.permissions.network, NetworkPermission::Mode(NetworkMode::None));

    let lan_manifest: ModuleManifest = toml::from_str(&format!("{base}network = \"lan\"\n")).unwrap();
    assert_eq!(lan_manifest.permissions.network, NetworkPermission::Mode(NetworkMode::Lan));

    let hosts_manifest: ModuleManifest =
        toml::from_str(&format!("{base}network = [\"one.example\", \"two.example\"]\n")).unwrap();
    assert_eq!(
        hosts_manifest.permissions.network,
        NetworkPermission::Hosts(vec!["one.example".into(), "two.example".into()])
    );
}

#[test]
fn missing_manifest_is_refused() {
    let bytes = zip_entries(&[("grammar.wasm", b"\0asmgrammar"), ("signature", b"AAAA")]);
    assert_eq!(Module::open(&bytes), Err(ModuleError::MissingManifest));
}

#[test]
fn bare_wasm_is_refused() {
    let wasm = b"\0asm\x01\0\0\0";
    assert_eq!(Module::open(wasm), Err(ModuleError::MissingManifest));
}

#[test]
fn wasm_inside_a_zip_without_manifest_is_refused() {
    let bytes = zip_entries(&[("module.wasm", b"\0asmcomponent")]);
    assert_eq!(Module::open(&bytes), Err(ModuleError::MissingManifest));
}

#[test]
fn bad_toml_is_refused() {
    let bytes =
        zip_entries(&[("module.toml", b"name = [\n"), ("grammar.wasm", b"\0asmgrammar"), ("signature", b"AAAA")]);
    assert!(matches!(Module::open(&bytes), Err(ModuleError::BadManifest(_))));
}

#[test]
fn unknown_manifest_field_is_refused() {
    let bytes = zip_entries(&[
        (
            "module.toml",
            b"name = \"x\"\nversion = \"1\"\nlicense = \"MIT\"\nkind = \"code\"\nruns = [\"node\"]\nextra = true\n",
        ),
        ("module.wasm", b"\0asmcomponent"),
        ("signature", b"AAAA"),
    ]);
    assert!(matches!(Module::open(&bytes), Err(ModuleError::BadManifest(_))));
}

#[test]
fn broken_signature_is_refused() {
    let manifest = language_manifest();
    let payload = language_payload();
    let bytes = Module::build(&manifest, &payload, &signing_key()).unwrap();
    let zero_signature = STANDARD.encode([0u8; 64]);
    let tampered = rewrite_entry(&bytes, SIGNATURE_FILE, Some(zero_signature.as_bytes()));
    assert!(matches!(Module::open(&tampered), Err(ModuleError::BadSignature(_))));
}

#[test]
fn missing_signature_is_refused() {
    let manifest = language_manifest();
    let payload = language_payload();
    let bytes = Module::build(&manifest, &payload, &signing_key()).unwrap();
    let unsigned = rewrite_entry(&bytes, SIGNATURE_FILE, None);
    assert!(matches!(Module::open(&unsigned), Err(ModuleError::BadSignature(_))));
}

#[test]
fn tampered_payload_is_refused() {
    let manifest = language_manifest();
    let payload = language_payload();
    let bytes = Module::build(&manifest, &payload, &signing_key()).unwrap();
    let tampered = rewrite_entry(&bytes, "queries/phl.scm", Some(b"(injection) @comment".as_slice()));
    assert!(matches!(Module::open(&tampered), Err(ModuleError::BadSignature(_))));
}

#[test]
fn payload_signed_by_another_key_is_refused() {
    let manifest = language_manifest();
    let payload = language_payload();
    let bytes = Module::build(&manifest, &payload, &signing_key()).unwrap();
    let other_key = SigningKey::from_bytes(&[9u8; 32]);
    let other_public = STANDARD.encode(other_key.verifying_key().to_bytes());
    let tampered = rewrite_entry(&bytes, PUBLIC_KEY_FILE, Some(other_public.as_bytes()));
    assert!(matches!(Module::open(&tampered), Err(ModuleError::BadSignature(_))));
}

#[test]
fn missing_payload_is_refused() {
    let manifest = language_manifest();
    let mut payload = BTreeMap::new();
    payload.insert("queries/phl.scm".into(), b"(highlights) @keyword".to_vec());
    assert!(matches!(Module::build(&manifest, &payload, &signing_key()), Err(ModuleError::MissingPayload(_))));

    let manifest_toml = toml::to_string(&manifest).unwrap();
    let bytes =
        zip_entries(&[("module.toml", manifest_toml.as_bytes()), ("queries/phl.scm", b"(highlights) @keyword")]);
    assert!(matches!(Module::open(&bytes), Err(ModuleError::MissingPayload(_))));
}

#[test]
fn inconsistent_local_header_is_refused() {
    let manifest = language_manifest();
    let payload = language_payload();
    let bytes = Module::build(&manifest, &payload, &signing_key()).unwrap();
    let position = bytes
        .windows(MANIFEST_FILE.len())
        .position(|window| window == MANIFEST_FILE.as_bytes())
        .expect("local header contains module.toml");
    let mut tampered = bytes.clone();
    tampered[position + MANIFEST_FILE.len() - 1] = b'X';
    let error = Module::open(&tampered).unwrap_err();
    assert!(matches!(error, ModuleError::BadManifest(_)), "unexpected error: {error}");
}

#[test]
fn code_module_requires_module_wasm() {
    let manifest = ModuleManifest {
        name: "x".into(),
        version: "1.0.0".into(),
        license: "MIT".into(),
        kind: ModuleKind::Code,
        runs: vec![RunTarget::Node],
        permissions: Permissions::default(),
    };
    let mut payload = BTreeMap::new();
    payload.insert("grammar.wasm".into(), b"\0asmgrammar".to_vec());
    assert!(matches!(Module::build(&manifest, &payload, &signing_key()), Err(ModuleError::MissingPayload(_))));
}
