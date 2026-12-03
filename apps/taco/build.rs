//! Puts the icon of the program into `taco.exe`: Explorer, the Start menu, a pinned taskbar entry
//! and Alt+Tab take it from the icon resource of the exe (the window itself sets its icon at run
//! time, `taco_platform_winit::WindowIcon`).
//!
//! The resource is written here, as a `.res` file, from `taco.ico` (7 sizes, 16 to 256 px, made
//! from `assets/icons/rustaco.png`; see `assets/icons/README.md`) and handed to the linker, which
//! reads `.res` files itself (`link.exe` and `lld-link`). That is why the build needs no resource
//! compiler (`rc.exe`, `windres`, `llvm-rc`), no extra crate and runs the same on the Windows CI
//! job and in the cross build from Linux (`cargo xwin`).

use std::env;
use std::fs;
use std::path::PathBuf;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
/// The numeric name of the group; the lowest id sorts first, and Explorer shows the first group.
const GROUP_ID: u16 = 1;

fn main() {
    println!("cargo:rerun-if-changed=taco.ico");
    println!("cargo:rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("cargo sets the manifest dir"));
    let ico = fs::read(dir.join("taco.ico")).expect("apps/taco/taco.ico");
    let res = resource_file(&ico).expect("taco.ico is a valid icon file");
    let out = PathBuf::from(env::var("OUT_DIR").expect("cargo sets OUT_DIR")).join("taco-icon.res");
    fs::write(&out, res).expect("write the resource file");
    println!("cargo:rustc-link-arg-bins={}", out.display());
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// The `.res` file for an icon file: one RT_ICON per image and an RT_GROUP_ICON that lists them.
fn resource_file(ico: &[u8]) -> Option<Vec<u8>> {
    if u16_at(ico, 0)? != 0 || u16_at(ico, 2)? != 1 {
        return None;
    }
    let count = u16_at(ico, 4)? as usize;
    let mut res = Vec::new();
    // A .res file starts with an empty resource, which tells the reader the format.
    entry(&mut res, 0, 0, &[]);
    let mut group = Vec::new();
    group.extend_from_slice(&0u16.to_le_bytes());
    group.extend_from_slice(&1u16.to_le_bytes());
    group.extend_from_slice(&(count as u16).to_le_bytes());
    for i in 0..count {
        let at = 6 + 16 * i;
        let size = u32_at(ico, at + 8)? as usize;
        let offset = u32_at(ico, at + 12)? as usize;
        let image = ico.get(offset..offset + size)?;
        let id = i as u16 + 1;
        entry(&mut res, RT_ICON, id, image);
        // The directory entry of the group: the 12 bytes of the file's entry that describe the
        // image, then the id of the RT_ICON resource instead of the offset.
        group.extend_from_slice(ico.get(at..at + 12)?);
        group.extend_from_slice(&id.to_le_bytes());
    }
    entry(&mut res, RT_GROUP_ICON, GROUP_ID, &group);
    Some(res)
}

/// One resource: a header of 32 bytes with numeric type and name, the data and padding to 4 bytes.
fn entry(out: &mut Vec<u8>, kind: u16, name: u16, data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // data size
    out.extend_from_slice(&32u32.to_le_bytes()); // header size
    out.extend_from_slice(&[0xff, 0xff]); // type is a number
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&[0xff, 0xff]); // name is a number
    out.extend_from_slice(&name.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // data version
    // Moveable, discardable and pure, as `rc.exe` writes it for icons.
    out.extend_from_slice(&(if kind == 0 { 0u16 } else { 0x1030 }).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes()); // language: neutral
    out.extend_from_slice(&0u32.to_le_bytes()); // version
    out.extend_from_slice(&0u32.to_le_bytes()); // characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}
