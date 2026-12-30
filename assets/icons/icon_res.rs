//! Build-script helper: puts `assets/icons/taco.ico` into the programs as their icon, with no resource compiler.
//!
//! `winresource` and `embed-resource` both need `rc.exe` or `llvm-rc`, which a cross build from Linux
//! (`cargo xwin`) does not have. A `.res` file is a plain list of resources, so this writes one (an `RT_ICON`
//! for each frame of the .ico and an `RT_GROUP_ICON` named 1, the icon Explorer and the taskbar take for the
//! program) and hands it to the linker, which `link.exe` and `lld-link` both accept. Only for MSVC targets.

use std::fs;
use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;

fn u16_at(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// One resource entry of a `.res` file, with an ordinal type and name.
fn entry(out: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes()); // header size
    out.extend([0xFF, 0xFF]);
    out.extend(kind.to_le_bytes());
    out.extend([0xFF, 0xFF]);
    out.extend(name.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // data version
    out.extend(0x1030u16.to_le_bytes()); // moveable, pure, discardable
    out.extend(0u16.to_le_bytes()); // language: neutral
    out.extend(0u32.to_le_bytes()); // version
    out.extend(0u32.to_le_bytes()); // characteristics
    out.extend(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

/// The `.res` bytes for an .ico file.
pub fn res_from_ico(ico: &[u8]) -> Vec<u8> {
    assert!(u16_at(ico, 0) == 0 && u16_at(ico, 2) == 1, "not an .ico file");
    let count = u16_at(ico, 4) as usize;
    let mut res = Vec::new();
    entry(&mut res, 0, 0, &[]); // the empty first entry that marks a 32-bit .res
    let mut group = Vec::new();
    group.extend(0u16.to_le_bytes());
    group.extend(1u16.to_le_bytes());
    group.extend((count as u16).to_le_bytes());
    for i in 0..count {
        let dir = 6 + 16 * i;
        let size = u32_at(ico, dir + 8) as usize;
        let offset = u32_at(ico, dir + 12) as usize;
        let id = (i + 1) as u16;
        entry(&mut res, RT_ICON, id, &ico[offset..offset + size]);
        group.extend(&ico[dir..dir + 8]); // width, height, colours, reserved, planes, bit count
        group.extend((size as u32).to_le_bytes());
        group.extend(id.to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, 1, &group);
    res
}

/// Links the icon into the binaries of the crate being built. Call from `main` of `build.rs`.
pub fn embed_icon() {
    let ico = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../assets/icons/taco.ico");
    println!("cargo:rerun-if-changed={}", ico.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        println!("cargo:warning=the program icon is only embedded for MSVC targets");
        return;
    }
    let bytes = fs::read(&ico).unwrap_or_else(|e| panic!("read {}: {e}", ico.display()));
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("taco-icon.res");
    fs::write(&out, res_from_ico(&bytes)).unwrap();
    println!("cargo:rustc-link-arg-bins={}", out.display());
}
