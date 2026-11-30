//! A pack file of whole (undeltified) objects.

use std::io::Write;

use flate2::Compression;
use flate2::write::ZlibEncoder;
use sha1::{Digest, Sha1};

use super::object::Object;

/// Builds a version 2 pack holding `objects`, each stored whole and deflated. An object that
/// occurs twice is stored once: GitHub's index-pack refuses a pack with duplicates, git's own
/// accepts it.
pub fn build_pack(objects: &[Object]) -> Vec<u8> {
    let mut seen = std::collections::HashSet::new();
    let objects: Vec<&Object> = objects.iter().filter(|o| seen.insert(o.id())).collect();
    let mut out = Vec::new();
    out.extend_from_slice(b"PACK");
    out.extend_from_slice(&2u32.to_be_bytes());
    out.extend_from_slice(&(objects.len() as u32).to_be_bytes());
    for object in objects {
        write_entry_header(&mut out, object.kind.pack_type(), object.data.len() as u64);
        let mut z = ZlibEncoder::new(Vec::new(), Compression::default());
        z.write_all(&object.data).expect("writing to a Vec does not fail");
        out.extend_from_slice(&z.finish().expect("writing to a Vec does not fail"));
    }
    let trailer = Sha1::digest(&out);
    out.extend_from_slice(&trailer);
    out
}

/// Type in bits 4 to 6 of the first byte, the size in 4 bits and then 7-bit groups, low first.
fn write_entry_header(out: &mut Vec<u8>, pack_type: u8, mut size: u64) {
    let mut byte = (pack_type << 4) | (size & 0x0f) as u8;
    size >>= 4;
    while size > 0 {
        out.push(byte | 0x80);
        byte = (size & 0x7f) as u8;
        size >>= 7;
    }
    out.push(byte);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::object::Kind;

    #[test]
    fn header_and_trailer() {
        let pack = build_pack(&[Object::new(Kind::Blob, vec![7; 300])]);
        assert_eq!(&pack[..4], b"PACK");
        assert_eq!(&pack[4..12], &[0, 0, 0, 2, 0, 0, 0, 1]);
        // type 3, size 300 = 0b1_0010_1100: low nibble 12, then 18 -> bytes 0xbc 0x12
        assert_eq!(&pack[12..14], &[0xbc, 0x12]);
        let body = &pack[..pack.len() - 20];
        assert_eq!(&pack[pack.len() - 20..], Sha1::digest(body).as_slice());
    }

    #[test]
    fn duplicates_are_stored_once() {
        let o = Object::new(Kind::Blob, vec![1, 2, 3]);
        assert_eq!(build_pack(&[o.clone(), o.clone()]), build_pack(&[o]));
    }

    #[test]
    fn empty_pack_is_valid() {
        assert_eq!(build_pack(&[]).len(), 12 + 20);
    }
}
