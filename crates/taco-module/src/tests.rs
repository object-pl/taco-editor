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

/// An archive with a valid signature over whatever `manifest` and `payload` hold.
fn signed(manifest: &[u8], payload: &[(&str, &[u8])]) -> Vec<u8> {
    let files: BTreeMap<String, Vec<u8>> = payload.iter().map(|(n, d)| ((*n).to_owned(), d.to_vec())).collect();
    let signature = STANDARD.encode(signing_key().sign(&signing_input(manifest, &files)).to_bytes());
    let public_key = STANDARD.encode(signing_key().verifying_key().to_bytes());
    let mut entries: Vec<(&str, &[u8])> = vec![(MANIFEST_FILE, manifest)];
    entries.extend_from_slice(payload);
    entries.push((SIGNATURE_FILE, signature.as_bytes()));
    entries.push((PUBLIC_KEY_FILE, public_key.as_bytes()));
    zip_entries(&entries)
}

fn built() -> Vec<u8> {
    Module::build(&language_manifest(), &language_payload(), &signing_key()).unwrap()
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
    assert_eq!(opened, OpenedModule { manifest, signer: signing_key().verifying_key(), payload });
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
    assert_eq!(Module::open(&bytes).unwrap().manifest, manifest);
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
    let bytes = signed(b"name = [\n", &[("grammar.wasm", b"\0asmgrammar")]);
    assert!(matches!(Module::open(&bytes), Err(ModuleError::BadManifest(_))));
}

#[test]
fn unknown_manifest_field_is_refused() {
    let known = "name = \"x\"\nversion = \"1\"\nlicense = \"MIT\"\nkind = \"code\"\nruns = [\"node\"]\n";
    let payload: [(&str, &[u8]); 1] = [("module.wasm", b"\0asmcomponent")];
    assert!(Module::open(&signed(known.as_bytes(), &payload)).is_ok());
    let bytes = signed(format!("{known}extra = true\n").as_bytes(), &payload);
    assert!(matches!(Module::open(&bytes), Err(ModuleError::BadManifest(_))));
}

#[test]
fn an_oversized_manifest_is_refused() {
    let manifest = "#".repeat(MAX_MANIFEST_BYTES + 1);
    let bytes = signed(manifest.as_bytes(), &[("grammar.wasm", b"\0asmgrammar")]);
    assert!(matches!(Module::open(&bytes), Err(ModuleError::BadManifest(_))));
}

#[test]
fn a_changed_manifest_is_refused() {
    let mut asked = language_manifest();
    asked.permissions.write_project_files = true;
    asked.permissions.programs = vec!["example-program".into()];
    let asked = toml::to_string_pretty(&asked).unwrap();
    let tampered = rewrite_entry(&built(), MANIFEST_FILE, Some(asked.as_bytes()));
    assert!(matches!(Module::open(&tampered), Err(ModuleError::BadSignature(_))));
    // Also when it only reads the same: the signature covers the bytes.
    let same = format!("{}\n", toml::to_string_pretty(&language_manifest()).unwrap());
    let tampered = rewrite_entry(&built(), MANIFEST_FILE, Some(same.as_bytes()));
    assert!(matches!(Module::open(&tampered), Err(ModuleError::BadSignature(_))));
}

#[test]
fn another_signer_is_reported() {
    let other = SigningKey::from_bytes(&[9u8; 32]);
    let bytes = Module::build(&language_manifest(), &language_payload(), &other).unwrap();
    let opened = Module::open(&bytes).unwrap();
    assert_eq!(opened.signer, other.verifying_key());
    assert_ne!(opened.signer, signing_key().verifying_key());
}

#[test]
fn unsafe_and_colliding_names_are_refused() {
    let unsafe_names = [
        "",
        "/x",
        "../x",
        "a/../x",
        "a//x",
        "./x",
        "a\\x",
        "C:/x",
        "module.wasm:evil",
        "a.",
        "a ",
        "a\0",
        "a\n",
        "\u{e9}",
        "NUL",
        "nul.scm",
        "queries/con.scm",
        "COM1",
        "lpt9.txt",
    ];
    for name in unsafe_names {
        assert!(!valid_entry_name(name), "{name:?}");
    }
    for name in ["grammar.wasm", "queries/phl.scm", "a-b_c.d", ".hidden", "console.scm", "com10", "null"] {
        assert!(valid_entry_name(name), "{name:?}");
    }
    let longest = "a/".repeat(MAX_NAME_BYTES / 2 - 1) + "bb";
    assert_eq!(longest.len(), MAX_NAME_BYTES);
    assert!(valid_entry_name(&longest));
    let too_long = longest + "b";
    assert!(!valid_entry_name(&too_long));
    let manifest = toml::to_string_pretty(&language_manifest()).unwrap();
    let grammar: (&str, &[u8]) = ("grammar.wasm", b"\0asmgrammar");
    for extra in
        ["../x", "C:/x", "NUL", "Grammar.wasm", "Module.toml", "SIGNATURE", "public_key/x", "grammar.wasm/x", &too_long]
    {
        let bytes = signed(manifest.as_bytes(), &[grammar, (extra, b"data")]);
        assert!(matches!(Module::open(&bytes), Err(ModuleError::BadArchive(_))), "open took {extra:?}");
        let mut payload = language_payload();
        payload.insert(extra.into(), b"data".to_vec());
        let built = Module::build(&language_manifest(), &payload, &signing_key());
        assert!(matches!(built, Err(ModuleError::BadArchive(_))), "build took {extra:?}");
    }
    let mut payload = language_payload();
    payload.insert(MANIFEST_FILE.into(), b"data".to_vec());
    let built = Module::build(&language_manifest(), &payload, &signing_key());
    assert!(matches!(built, Err(ModuleError::BadArchive(_))));
}

/// Copies the built archive and lets `add` write one more thing into it.
fn with_addition(add: impl FnOnce(&mut ZipWriter<Cursor<Vec<u8>>>)) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, data) in read_entries(&built()) {
        writer.start_file(name, options).unwrap();
        writer.write_all(&data).unwrap();
    }
    add(&mut writer);
    writer.finish().unwrap().into_inner()
}

#[test]
fn everything_unsigned_in_the_container_is_refused() {
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    assert!(Module::open(&with_addition(|_| {})).is_ok(), "the copy itself is a valid module");
    let folder = with_addition(|w| w.add_directory("queries/", options).unwrap());
    let link = with_addition(|w| w.add_symlink("link", "/etc/passwd", options).unwrap());
    let comment = with_addition(|w| w.set_comment("a comment").unwrap());
    let mut before = b"#!/bin/sh\n".to_vec();
    before.extend_from_slice(&built());
    let mut after = built();
    after.extend_from_slice(b"more");
    for (what, bytes) in
        [("folder", folder), ("link", link), ("comment", comment), ("bytes before", before), ("bytes after", after)]
    {
        let error = Module::open(&bytes).unwrap_err();
        assert!(matches!(error, ModuleError::BadArchive(_)), "{what}: {error}");
    }
}

#[test]
fn too_many_entries_are_refused() {
    let names: Vec<String> = (0..MAX_ENTRIES).map(|i| format!("f{i}")).collect();
    let entries: Vec<(&str, &[u8])> =
        std::iter::once(MANIFEST_FILE).chain(names.iter().map(String::as_str)).map(|n| (n, b"".as_slice())).collect();
    assert!(matches!(Module::open(&zip_entries(&entries)), Err(ModuleError::BadArchive(_))));
}

#[test]
fn build_and_open_agree_on_the_most_entries() {
    let mut payload = language_payload();
    // The manifest, the signature and the key are entries too.
    for i in payload.len()..MAX_ENTRIES - 3 {
        payload.insert(format!("queries/f{i}"), Vec::new());
    }
    let bytes = Module::build(&language_manifest(), &payload, &signing_key()).unwrap();
    assert_eq!(Module::open(&bytes).unwrap().payload, payload);
    payload.insert("queries/one-more".into(), Vec::new());
    let built = Module::build(&language_manifest(), &payload, &signing_key());
    assert!(matches!(built, Err(ModuleError::BadArchive(_))));
}

#[test]
fn a_changed_end_record_is_refused() {
    let bytes = built();
    let start = bytes.len() - END_RECORD;
    for at in start..bytes.len() {
        let mut changed = bytes.clone();
        changed[at] ^= 1;
        let error = Module::open(&changed).unwrap_err();
        assert!(matches!(error, ModuleError::BadArchive(_)), "byte {}: {error}", at - start);
    }
    // The directory start and size moved together still add up, but no longer match the records.
    let mut moved = bytes.clone();
    let field = |at: usize| u32::from_le_bytes(bytes[start + at..start + at + 4].try_into().unwrap());
    moved[start + 12..start + 16].copy_from_slice(&(field(12) - 1).to_le_bytes());
    moved[start + 16..start + 20].copy_from_slice(&(field(16) + 1).to_le_bytes());
    assert!(matches!(Module::open(&moved), Err(ModuleError::BadArchive(_))));
    // Shorter than the record.
    assert!(matches!(Module::open(&bytes[start + 1..]), Err(ModuleError::BadArchive(_))));
}

#[test]
fn an_earlier_end_record_is_not_used() {
    // An end record of its own after a whole archive: one entry, an empty list, no header there.
    let mut bytes = built();
    let start = bytes.len() as u32;
    bytes.extend_from_slice(b"PK\x05\x06\0\0\0\0\x01\0\x01\0\0\0\0\0");
    bytes.extend_from_slice(&start.to_le_bytes());
    bytes.extend_from_slice(&[0, 0]);
    assert!(matches!(read_end_record(&bytes), Err(ModuleError::BadArchive(_))));
    assert!(matches!(Module::open(&bytes), Err(ModuleError::BadArchive(_))));
}

#[test]
fn bytes_hidden_behind_a_correct_end_record_are_refused() {
    let bytes = built();
    let end = read_end_record(&bytes).unwrap();
    let (list, record) = (end.directory_start as usize, bytes.len() - END_RECORD);
    let last = bytes.windows(4).rposition(|w| w == CENTRAL_SIGNATURE).unwrap();
    // `at`: where the bytes go; `field`: the end record's number that grows with them.
    let hide = |at: usize, hidden: &[u8], field: usize| {
        let mut out = bytes.clone();
        let value = u32::from_le_bytes(out[record + field..record + field + 4].try_into().unwrap());
        out[record + field..record + field + 4].copy_from_slice(&(value + hidden.len() as u32).to_le_bytes());
        out.splice(at..at, hidden.iter().copied());
        out
    };
    let gap = hide(list, b"gap", 16);
    let mut comment = hide(record, b"note", 12);
    comment[last + 32] = 4;
    let mut extra = hide(record, b"\xfe\xca\0\0", 12);
    extra[last + 30] = 4;
    for (what, bytes) in [("gap", gap), ("comment", comment), ("extra field", extra)] {
        assert!(read_end_record(&bytes).is_ok(), "{what}: the end record itself is right");
        let error = Module::open(&bytes).unwrap_err();
        assert!(matches!(error, ModuleError::BadArchive(_)), "{what}: {error}");
    }
}

#[test]
fn an_oversized_file_is_refused_before_it_is_read() {
    // A module that is right in everything but its size.
    let manifest = toml::to_string_pretty(&language_manifest()).unwrap();
    let grammar = vec![0; MAX_FILE_BYTES];
    let bytes = signed(manifest.as_bytes(), &[("grammar.wasm", &grammar)]);
    let error = Module::open(&bytes).unwrap_err();
    assert_eq!(error, ModuleError::BadArchive(format!("larger than {MAX_FILE_BYTES} bytes")));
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
    let keyless = rewrite_entry(&bytes, PUBLIC_KEY_FILE, None);
    assert!(matches!(Module::open(&keyless), Err(ModuleError::BadSignature(_))));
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
    let bytes = signed(manifest_toml.as_bytes(), &[("queries/phl.scm", b"(highlights) @keyword")]);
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
    assert!(matches!(error, ModuleError::BadArchive(_)), "unexpected error: {error}");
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

/// Where the headers of the first file are: the local one is at 0, this is the one in the list.
fn first_header(bytes: &[u8]) -> usize {
    read_end_record(bytes).unwrap().directory_start as usize
}

#[test]
fn extra_fields_are_refused_before_the_library_reads_them() {
    // In the list of files: the case that costs the library many times the size of the file.
    let mut bytes = built();
    let end = read_end_record(&bytes).unwrap();
    let list = first_header(&bytes);
    bytes[list + 30..list + 32].copy_from_slice(&u16::MAX.to_le_bytes());
    let error = check_headers(&bytes, &end).unwrap_err();
    assert_eq!(error, ModuleError::BadArchive("file 0: it has a comment or an extra field".into()));
    // In front of the data of the first file.
    let mut bytes = built();
    let list = first_header(&bytes);
    bytes[28] = 4;
    bytes.splice(30 + MANIFEST_FILE.len()..30 + MANIFEST_FILE.len(), *b"\xfe\xca\0\0");
    let record = bytes.len() - END_RECORD;
    bytes[record + 16..record + 20].copy_from_slice(&(list as u32 + 4).to_le_bytes());
    let error = Module::open(&bytes).unwrap_err();
    assert_eq!(error, ModuleError::BadArchive("file 0: its two headers differ".into()));
}

#[test]
fn headers_of_anything_but_a_plain_stored_file_are_refused() {
    let bytes = built();
    let list = first_header(&bytes);
    // (offset in the local header, offset in the list, what it is); both headers say the same.
    for (local, central, what) in [(6, 8, "flags"), (8, 10, "method"), (18, 20, "stored size"), (22, 24, "size")] {
        let mut changed = bytes.clone();
        changed[local] ^= 8;
        changed[list + central] ^= 8;
        let error = check_headers(&changed, &read_end_record(&changed).unwrap()).unwrap_err();
        assert!(matches!(error, ModuleError::BadArchive(_)), "{what}: {error}");
        assert!(matches!(Module::open(&changed), Err(ModuleError::BadArchive(_))), "{what}");
    }
    // The attributes that only the list has.
    let mut changed = bytes.clone();
    changed[list + 36] = 1;
    assert!(matches!(Module::open(&changed), Err(ModuleError::BadArchive(_))), "attributes");
    // One header alone: every byte of the local header counts.
    for at in 0..LOCAL_HEADER as usize {
        let mut changed = bytes.clone();
        changed[at] ^= 1;
        assert!(matches!(Module::open(&changed), Err(ModuleError::BadArchive(_))), "local header, byte {at}");
    }
}

#[test]
fn space_around_the_signature_or_the_key_is_refused() {
    for name in [SIGNATURE_FILE, PUBLIC_KEY_FILE] {
        let text = read_entries(&built()).into_iter().find(|(n, _)| n == name).unwrap().1;
        for (before, after) in [(" ", ""), ("", "\n"), ("\u{2003}", "")] {
            let spaced = [before.as_bytes(), &text, after.as_bytes()].concat();
            let error = Module::open(&rewrite_entry(&built(), name, Some(&spaced))).unwrap_err();
            assert!(matches!(error, ModuleError::BadSignature(_)), "{name}: {error}");
        }
    }
}

#[test]
fn manifest_texts_that_mislead_a_reader_are_refused() {
    let with = |change: &dyn Fn(&mut ModuleManifest, String)| {
        for text in ["", "  ", "a\nb", "a\u{1b}[2Jb", "a\u{202e}b", "\u{200b}", "a\u{2028}b"] {
            let mut manifest = language_manifest();
            change(&mut manifest, text.to_owned());
            let built = Module::build(&manifest, &language_payload(), &signing_key());
            assert!(matches!(built, Err(ModuleError::BadManifest(_))), "{manifest:?}");
        }
    };
    with(&|m, text| m.name = text);
    with(&|m, text| m.version = text);
    with(&|m, text| m.license = text);
    with(&|m, text| m.permissions.programs = vec!["cargo".into(), text]);
    with(&|m, text| m.permissions.network = NetworkPermission::Hosts(vec!["one.example".into(), text]));
    let mut manifest = language_manifest();
    manifest.name = "J\u{119}zyk PHL".into();
    assert!(Module::build(&manifest, &language_payload(), &signing_key()).is_ok());
}
