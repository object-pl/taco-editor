//! Reading a pack file back: whole objects, `OFS_DELTA` and `REF_DELTA` entries.
//!
//! A server answers a fetch with a pack that usually holds deltas, so the reader resolves them.
//! The pack is held in memory; a session fetch is a handful of small objects.

use std::collections::HashMap;
use std::io::Read;

use flate2::bufread::ZlibDecoder;
use sha1::{Digest, Sha1};

use super::object::{Kind, Object, ObjectId};

enum Entry {
    Whole(Object),
    Ofs { base_offset: usize, delta: Vec<u8> },
    Ref { base: ObjectId, delta: Vec<u8> },
}

/// Parses a version 2 pack, checks its trailer and resolves every delta.
pub fn parse_pack(data: &[u8]) -> Result<Vec<Object>, String> {
    if data.len() < 32 || &data[..4] != b"PACK" {
        return Err("not a pack".into());
    }
    if data[4..8] != 2u32.to_be_bytes() {
        return Err("unsupported pack version".into());
    }
    let count = u32::from_be_bytes(data[8..12].try_into().expect("4 bytes")) as usize;
    let (body, trailer) = data.split_at(data.len() - 20);
    if Sha1::digest(body).as_slice() != trailer {
        return Err("pack checksum mismatch".into());
    }

    let mut entries: Vec<(usize, Entry)> = Vec::with_capacity(count);
    let mut pos = 12usize;
    for _ in 0..count {
        let start = pos;
        let (kind, size) = read_header(body, &mut pos)?;
        let entry_kind = match kind {
            1 => Some(Kind::Commit),
            2 => Some(Kind::Tree),
            3 => Some(Kind::Blob),
            6 | 7 => None,
            4 => return Err("a tag object in the pack".into()),
            other => return Err(format!("unknown pack entry type {other}")),
        };
        let entry = match kind {
            6 => {
                let back = read_ofs(body, &mut pos)?;
                let base_offset = start.checked_sub(back).ok_or("delta base before the pack")?;
                Entry::Ofs { base_offset, delta: inflate(body, &mut pos, size)? }
            }
            7 => {
                let base = body.get(pos..pos + 20).and_then(ObjectId::from_bytes).ok_or("truncated delta base")?;
                pos += 20;
                Entry::Ref { base, delta: inflate(body, &mut pos, size)? }
            }
            _ => Entry::Whole(Object::new(entry_kind.expect("whole entry"), inflate(body, &mut pos, size)?)),
        };
        entries.push((start, entry));
    }
    if pos != body.len() {
        return Err("trailing bytes after the last pack entry".into());
    }

    let mut done: Vec<Option<Object>> = vec![None; entries.len()];
    let by_offset: HashMap<usize, usize> = entries.iter().enumerate().map(|(i, (o, _))| (*o, i)).collect();
    let mut by_id: HashMap<ObjectId, usize> = HashMap::new();
    let mut progress = true;
    while progress {
        progress = false;
        for i in 0..entries.len() {
            if done[i].is_some() {
                continue;
            }
            let resolved = match &entries[i].1 {
                Entry::Whole(o) => Some(o.clone()),
                Entry::Ofs { base_offset, delta } => {
                    let bi = *by_offset.get(base_offset).ok_or("delta base is not an entry")?;
                    match &done[bi] {
                        Some(b) => Some(Object::new(b.kind, apply_delta(&b.data, delta)?)),
                        None => None,
                    }
                }
                Entry::Ref { base, delta } => match by_id.get(base).and_then(|bi| done[*bi].as_ref()) {
                    Some(b) => Some(Object::new(b.kind, apply_delta(&b.data, delta)?)),
                    None => None,
                },
            };
            if let Some(o) = resolved {
                by_id.insert(o.id(), i);
                done[i] = Some(o);
                progress = true;
            }
        }
    }
    done.into_iter().collect::<Option<Vec<_>>>().ok_or_else(|| "a delta whose base is not in the pack".to_string())
}

fn read_header(body: &[u8], pos: &mut usize) -> Result<(u8, usize), String> {
    let first = *body.get(*pos).ok_or("truncated entry header")?;
    *pos += 1;
    let kind = (first >> 4) & 7;
    let mut size = (first & 0x0f) as usize;
    let mut shift = 4;
    let mut byte = first;
    while byte & 0x80 != 0 {
        byte = *body.get(*pos).ok_or("truncated entry header")?;
        *pos += 1;
        size |= ((byte & 0x7f) as usize) << shift;
        shift += 7;
        if shift > 56 {
            return Err("entry size too large".into());
        }
    }
    Ok((kind, size))
}

fn read_ofs(body: &[u8], pos: &mut usize) -> Result<usize, String> {
    let mut byte = *body.get(*pos).ok_or("truncated offset")?;
    *pos += 1;
    let mut off = (byte & 0x7f) as usize;
    while byte & 0x80 != 0 {
        byte = *body.get(*pos).ok_or("truncated offset")?;
        *pos += 1;
        off = ((off + 1) << 7) | (byte & 0x7f) as usize;
    }
    Ok(off)
}

fn inflate(body: &[u8], pos: &mut usize, size: usize) -> Result<Vec<u8>, String> {
    let mut rest = &body[*pos..];
    let before = rest.len();
    let mut out = Vec::with_capacity(size.min(1 << 24));
    ZlibDecoder::new(&mut rest).read_to_end(&mut out).map_err(|e| format!("inflate: {e}"))?;
    if out.len() != size {
        return Err("inflated size differs from the header".into());
    }
    *pos += before - rest.len();
    Ok(out)
}

fn delta_varint(delta: &[u8], p: &mut usize) -> Result<usize, String> {
    let mut v = 0usize;
    let mut shift = 0;
    loop {
        let b = *delta.get(*p).ok_or("truncated delta")?;
        *p += 1;
        v |= ((b & 0x7f) as usize) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            return Ok(v);
        }
        if shift > 56 {
            return Err("delta size too large".into());
        }
    }
}

/// Applies git's delta format: two sizes, then copy-from-base and insert instructions.
pub fn apply_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>, String> {
    let mut p = 0;
    if delta_varint(delta, &mut p)? != base.len() {
        return Err("delta does not fit its base".into());
    }
    let target = delta_varint(delta, &mut p)?;
    let mut out = Vec::with_capacity(target.min(1 << 26));
    while p < delta.len() {
        let op = delta[p];
        p += 1;
        if op & 0x80 != 0 {
            let (mut offset, mut size) = (0usize, 0usize);
            for i in 0..4 {
                if op & (1 << i) != 0 {
                    offset |= (*delta.get(p).ok_or("truncated copy")? as usize) << (8 * i);
                    p += 1;
                }
            }
            for i in 0..3 {
                if op & (0x10 << i) != 0 {
                    size |= (*delta.get(p).ok_or("truncated copy")? as usize) << (8 * i);
                    p += 1;
                }
            }
            if size == 0 {
                size = 0x10000;
            }
            let chunk = base.get(offset..offset + size).ok_or("copy outside the base")?;
            out.extend_from_slice(chunk);
        } else if op != 0 {
            let n = op as usize;
            out.extend_from_slice(delta.get(p..p + n).ok_or("truncated insert")?);
            p += n;
        } else {
            return Err("delta instruction 0".into());
        }
    }
    if out.len() != target {
        return Err("delta produced the wrong size".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::build_pack;

    #[test]
    fn roundtrip_of_whole_objects() {
        let objects = vec![
            Object::new(Kind::Blob, vec![7; 5000]),
            Object::new(Kind::Blob, b"hello".to_vec()),
            Object::new(Kind::Commit, b"tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\n\nx\n".to_vec()),
        ];
        let back = parse_pack(&build_pack(&objects)).unwrap();
        assert_eq!(back, objects);
    }

    #[test]
    fn delta_copy_and_insert() {
        let base = b"0123456789".to_vec();
        // sizes 10 and 9; copy 5 bytes from offset 2; insert "xyz"; copy 1 byte from offset 0
        let delta = [10u8, 9, 0x91, 2, 5, 3, b'x', b'y', b'z', 0x90, 0];
        // the last instruction (0x90 with size flag but no byte) is "copy 0x10000": must fail
        assert!(apply_delta(&base, &delta).is_err());
        let ok = [10u8, 9, 0x91, 2, 5, 3, b'x', b'y', b'z', 0x91, 0, 1];
        assert_eq!(apply_delta(&base, &ok).unwrap(), b"23456xyz0".to_vec());
        assert!(apply_delta(b"short", &ok).is_err());
    }

    #[test]
    fn offset_delta_entry() {
        // A pack of one blob and one OFS_DELTA against it, assembled by hand.
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;
        let base = b"0123456789".to_vec();
        let delta = vec![10u8, 9, 0x91, 2, 5, 3, b'x', b'y', b'z', 0x91, 0, 1];
        let z = |d: &[u8]| {
            let mut e = ZlibEncoder::new(Vec::new(), Compression::default());
            e.write_all(d).unwrap();
            e.finish().unwrap()
        };
        let mut pack = b"PACK".to_vec();
        pack.extend_from_slice(&2u32.to_be_bytes());
        pack.extend_from_slice(&2u32.to_be_bytes());
        let first = pack.len();
        pack.push((3 << 4) | base.len() as u8);
        pack.extend_from_slice(&z(&base));
        let second = pack.len();
        pack.push(0x80 | (6 << 4) | (delta.len() as u8 & 0x0f));
        pack.push(delta.len() as u8 >> 4);
        pack.push((second - first) as u8);
        pack.extend_from_slice(&z(&delta));
        let sum = Sha1::digest(&pack);
        pack.extend_from_slice(&sum);
        let objs = parse_pack(&pack).unwrap();
        assert_eq!(objs.len(), 2);
        assert_eq!(objs[1].data, b"23456xyz0".to_vec());
        assert_eq!(objs[1].kind, Kind::Blob);
    }
}
