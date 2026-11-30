//! Line endings between the working tree and the object store, following `core.autocrlf`.
//!
//! With `core.autocrlf=true` (the default of Git for Windows) a checkout has CRLF on disk and
//! LF in the blobs. Hashing the disk bytes as they are would make every text file look
//! changed, so files are converted the way git converts them before they are hashed, and
//! restored files are converted back before they are written. `.gitattributes` is not read
//! yet; a file is text when its first 8000 bytes have no NUL, as in git's own guess.

/// The conversion configured for a repository.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Eol {
    /// `core.autocrlf` unset or false: bytes go through unchanged.
    #[default]
    AsIs,
    /// `core.autocrlf=input`: CRLF becomes LF on the way in, nothing changes on the way out.
    Input,
    /// `core.autocrlf=true`: CRLF becomes LF on the way in, LF becomes CRLF on the way out.
    Crlf,
}

impl Eol {
    /// From the value of `core.autocrlf`.
    pub fn from_autocrlf(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("input") => Eol::Input,
            Some("true" | "yes" | "on" | "1") => Eol::Crlf,
            _ => Eol::AsIs,
        }
    }

    /// Disk bytes to blob bytes.
    pub fn to_git(self, data: Vec<u8>) -> Vec<u8> {
        if self == Eol::AsIs || !is_text(&data) || !data.windows(2).any(|w| w == b"\r\n") {
            return data;
        }
        let mut out = Vec::with_capacity(data.len());
        let mut i = 0;
        while i < data.len() {
            if data[i] == b'\r' && data.get(i + 1) == Some(&b'\n') {
                i += 1;
                continue;
            }
            out.push(data[i]);
            i += 1;
        }
        out
    }

    /// Blob bytes to disk bytes. A blob that already has a CR is left alone, as git does.
    pub fn to_worktree(self, data: Vec<u8>) -> Vec<u8> {
        if self != Eol::Crlf || !is_text(&data) || data.contains(&b'\r') || !data.contains(&b'\n') {
            return data;
        }
        let mut out = Vec::with_capacity(data.len() + data.len() / 32);
        for b in data {
            if b == b'\n' {
                out.push(b'\r');
            }
            out.push(b);
        }
        out
    }
}

fn is_text(data: &[u8]) -> bool {
    !data[..data.len().min(8000)].contains(&0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autocrlf_values_are_read_like_git_reads_them() {
        assert_eq!(Eol::from_autocrlf(None), Eol::AsIs);
        assert_eq!(Eol::from_autocrlf(Some("false")), Eol::AsIs);
        assert_eq!(Eol::from_autocrlf(Some("input")), Eol::Input);
        assert_eq!(Eol::from_autocrlf(Some("true")), Eol::Crlf);
        assert_eq!(Eol::from_autocrlf(Some("TRUE")), Eol::Crlf);
    }

    #[test]
    fn crlf_round_trips_through_the_blob() {
        let disk = b"fn main() {}\r\nline\r\n".to_vec();
        let blob = Eol::Crlf.to_git(disk.clone());
        assert_eq!(blob, b"fn main() {}\nline\n");
        assert_eq!(Eol::Crlf.to_worktree(blob), disk);
        assert_eq!(Eol::Input.to_worktree(b"a\n".to_vec()), b"a\n");
        assert_eq!(Eol::AsIs.to_git(disk.clone()), disk);
    }

    #[test]
    fn binary_and_lone_cr_are_left_alone() {
        let bin = b"\0\r\n".to_vec();
        assert_eq!(Eol::Crlf.to_git(bin.clone()), bin);
        assert_eq!(Eol::Crlf.to_worktree(b"\0\n".to_vec()), b"\0\n");
        assert_eq!(Eol::Crlf.to_git(b"a\rb\r\n".to_vec()), b"a\rb\n");
        assert_eq!(Eol::Crlf.to_worktree(b"a\r\nb\n".to_vec()), b"a\r\nb\n");
    }
}
