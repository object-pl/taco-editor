//! Saving a file without leaving half of it.
//!
//! [`save`] writes the new bytes to a temporary file in the same folder, copies the metadata of
//! an existing target, flushes the bytes and swaps the temporary file into place. When a swap
//! would break hard links, special files or permissions that cannot be copied, the existing file
//! is overwritten in place without truncating it first, keeping the synced temporary copy when
//! that write fails.

use std::io;
use std::path::Path;

const TEMP_PREFIX: &str = ".taco-save-";
const TEMP_SUFFIX: &str = ".tmp";

/// Whether `name` is the file name of a temporary file created by [`save`] or [`save_new`].
pub fn is_temporary(name: &str) -> bool {
    let Some(middle) = name.strip_prefix(TEMP_PREFIX).and_then(|s| s.strip_suffix(TEMP_SUFFIX)) else {
        return false;
    };
    let mut parts = middle.split('-');
    let (Some(a), Some(b), Some(c), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    [a, b, c].into_iter().all(|p| !p.is_empty() && p.bytes().all(|ch| ch.is_ascii_digit()))
}

/// Saves `contents` at `path` so that an interruption or an error leaves either all of the old
/// bytes or all of the new bytes. Creates a missing file, does not create folders, and follows
/// symbolic links to their target.
pub fn save(path: &Path, contents: &[u8]) -> io::Result<()> {
    #[cfg(target_arch = "wasm32")]
    {
        std::fs::write(path, contents)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        imp::save_with(path, contents, &mut imp::RealHooks)
    }
}

/// Creates a new file at `path` with `contents`, failing with [`io::ErrorKind::AlreadyExists`]
/// when `path` exists (even if it appeared while the file was being written).
pub fn save_new(path: &Path, contents: &[u8]) -> io::Result<()> {
    #[cfg(target_arch = "wasm32")]
    {
        use std::io::Write as _;
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
        if let Err(e) = f.write_all(contents) {
            drop(f);
            let _ = std::fs::remove_file(path);
            return Err(e);
        }
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        imp::save_new_with(path, contents, &mut imp::RealHooks)
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::collections::hash_map::RandomState;
    use std::fs::{self, File, OpenOptions};
    use std::hash::{BuildHasher, Hasher};
    use std::io::{self, Seek, SeekFrom, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::{TEMP_PREFIX, TEMP_SUFFIX};

    const MAX_SYMLINK_STEPS: usize = 40;
    static COUNTER: AtomicU64 = AtomicU64::new(0);

    pub(crate) trait Hooks {
        fn before_create(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn temp_name(&mut self) -> String {
            next_temp_name()
        }

        fn after_metadata(&mut self) -> io::Result<()> {
            Ok(())
        }

        fn write_bytes(&mut self, file: &mut File, contents: &[u8], _in_place: bool) -> io::Result<()> {
            file.write_all(contents)
        }

        fn sync_file(&mut self, file: &File, _in_place: bool) -> io::Result<()> {
            // Some network and FUSE file systems have no fsync. That is no reason to refuse the save.
            or_default(file.sync_all(), codes::NO_SYNC)
        }

        fn before_swap(&mut self) -> io::Result<()> {
            Ok(())
        }

        #[cfg(any(windows, test))]
        fn replace(&mut self, target: &Path, temp: &Path, backup: &Path) -> io::Result<()> {
            replace_file(target, temp, backup)
        }

        #[cfg(not(windows))]
        fn rename(&mut self, from: &Path, to: &Path) -> io::Result<()> {
            fs::rename(from, to)
        }

        fn hard_link(&mut self, original: &Path, link: &Path) -> io::Result<()> {
            fs::hard_link(original, link)
        }
    }

    pub(crate) struct RealHooks;
    impl Hooks for RealHooks {}

    struct ExistingTarget {
        file: File,
        #[cfg_attr(not(unix), allow(dead_code))]
        meta: fs::Metadata,
    }

    pub(crate) fn save_with(path: &Path, contents: &[u8], hooks: &mut impl Hooks) -> io::Result<()> {
        if path.as_os_str().is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "empty path"));
        }

        let (target, initial_meta) = resolve_symlinks(path)?;
        let mut existing: Option<ExistingTarget> = None;
        let mut second_way = false;

        if let Some(meta) = initial_meta {
            if !meta.is_file() {
                // Directories fail to open for writing; devices and FIFOs receive a plain write.
                let mut f = OpenOptions::new().write(true).open(&target)?;
                return hooks.write_bytes(&mut f, contents, true);
            }
            let file = OpenOptions::new().write(true).open(&target)?;
            let file_meta = file.metadata()?;
            if !file_meta.is_file() {
                let mut f = file;
                return hooks.write_bytes(&mut f, contents, true);
            }
            if has_multiple_links(&file, &file_meta)? {
                second_way = true;
            }
            existing = Some(ExistingTarget { file, meta: file_meta });
        }

        let dir = parent_dir(&target)?;
        let (temp_path, mut temp_file) = match create_temp(dir, existing.is_some().then_some(target.as_path()), hooks) {
            Ok(pair) => pair,
            Err(e) if existing.is_some() && folder_not_writable(&e) => {
                let mut target_file = existing.expect("checked existing target").file;
                return overwrite_direct(&mut target_file, contents, hooks);
            }
            Err(e) => return Err(e),
        };

        #[cfg(unix)]
        if let Some(ref ex) = existing {
            match copy_unix_metadata(&ex.file, &ex.meta, &temp_file).and_then(|()| hooks.after_metadata()) {
                Ok(()) => {}
                Err(e) if cannot_preserve_metadata(&e) => {
                    second_way = true;
                }
                Err(e) => {
                    drop(temp_file);
                    let _ = fs::remove_file(&temp_path);
                    return Err(e);
                }
            }
        }

        #[cfg(not(unix))]
        if existing.is_some()
            && let Err(e) = hooks.after_metadata()
        {
            if cannot_preserve_metadata(&e) {
                second_way = true;
            } else {
                drop(temp_file);
                let _ = fs::remove_file(&temp_path);
                return Err(e);
            }
        }

        let wrote =
            hooks.write_bytes(&mut temp_file, contents, false).and_then(|()| hooks.sync_file(&temp_file, false));
        drop(temp_file);
        if let Err(e) = wrote {
            let _ = fs::remove_file(&temp_path);
            return Err(e);
        }

        if second_way {
            let mut target_file = existing.expect("second way needs an existing target").file;
            return finish_in_place(&mut target_file, contents, &temp_path, hooks);
        }

        let had_target = existing.is_some();
        drop(existing);

        if let Err(e) = hooks.before_swap() {
            let _ = fs::remove_file(&temp_path);
            return Err(e);
        }

        swap_into_place(&temp_path, &target, dir, had_target, contents, hooks)
    }

    pub(crate) fn save_new_with(path: &Path, contents: &[u8], hooks: &mut impl Hooks) -> io::Result<()> {
        if path.as_os_str().is_empty() {
            return Err(io::Error::new(io::ErrorKind::NotFound, "empty path"));
        }
        match fs::symlink_metadata(path) {
            Ok(_) => return Err(io::Error::new(io::ErrorKind::AlreadyExists, "file already exists")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let dir = parent_dir(path)?;
        let (temp_path, mut temp_file) = create_temp(dir, None, hooks)?;
        let wrote =
            hooks.write_bytes(&mut temp_file, contents, false).and_then(|()| hooks.sync_file(&temp_file, false));
        drop(temp_file);
        if let Err(e) = wrote {
            let _ = fs::remove_file(&temp_path);
            return Err(e);
        }

        match hooks.hard_link(&temp_path, path) {
            Ok(()) => {
                let _ = fs::remove_file(&temp_path);
                sync_dir(dir);
                Ok(())
            }
            Err(e) if hard_link_unsupported(&e) => {
                let _ = fs::remove_file(&temp_path);
                let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
                let res = hooks.write_bytes(&mut f, contents, false).and_then(|()| hooks.sync_file(&f, false));
                drop(f);
                if let Err(err) = res {
                    let _ = fs::remove_file(path);
                    return Err(err);
                }
                sync_dir(dir);
                Ok(())
            }
            Err(e) => {
                let _ = fs::remove_file(&temp_path);
                Err(e)
            }
        }
    }

    pub(crate) fn resolve_symlinks(path: &Path) -> io::Result<(PathBuf, Option<fs::Metadata>)> {
        let mut current = path.to_path_buf();
        for _ in 0..=MAX_SYMLINK_STEPS {
            match fs::symlink_metadata(&current) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    let link = fs::read_link(&current)?;
                    current = current.parent().unwrap_or(Path::new("")).join(link);
                }
                Ok(meta) => return Ok((current, Some(meta))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((current, None)),
                Err(e) => return Err(e),
            }
        }
        Err(symlink_loop_error())
    }

    pub(crate) fn parent_dir(target: &Path) -> io::Result<&Path> {
        match target.parent() {
            Some(p) if p.as_os_str().is_empty() => Ok(Path::new(".")),
            Some(p) => Ok(p),
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "path has no parent folder")),
        }
    }

    fn next_temp_name() -> String {
        let pid = std::process::id();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        // Its keys are random, so another run with the same pid gets another name.
        let mut hasher = RandomState::new().build_hasher();
        hasher.write_u64(seq);
        format!("{TEMP_PREFIX}{pid}-{seq}-{}{TEMP_SUFFIX}", hasher.finish())
    }

    /// Makes the temporary file. When it will replace `target`, nobody who may not read the target
    /// may open it: mode 0600 on Unix, the access list of the target on Windows.
    fn create_temp(dir: &Path, target: Option<&Path>, hooks: &mut impl Hooks) -> io::Result<(PathBuf, File)> {
        hooks.before_create()?;
        #[cfg(windows)]
        let security = target.map(read_security).transpose()?.flatten();
        for _ in 0..16 {
            let candidate = dir.join(hooks.temp_name());
            #[cfg(windows)]
            let opened = match &security {
                Some(security) => create_new_secured(&candidate, security),
                None => OpenOptions::new().write(true).create_new(true).open(&candidate),
            };
            #[cfg(not(windows))]
            let opened = {
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                if target.is_some() {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.mode(0o600);
                }
                #[cfg(not(unix))]
                let _ = target;
                opts.open(&candidate)
            };
            match opened {
                Ok(file) => return Ok((candidate, file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not pick a free temporary file name"))
    }

    /// The access list of `path` as a security descriptor; `None` on a file system without them.
    /// The buffer is of `u64` because the descriptor has to be aligned.
    #[cfg(windows)]
    fn read_security(path: &Path) -> io::Result<Option<Vec<u64>>> {
        use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
        use windows_sys::Win32::Security::{
            DACL_SECURITY_INFORMATION, GetFileSecurityW, SE_DACL_PROTECTED, SetSecurityDescriptorControl,
        };

        let path_w = to_wide(path);
        let mut buf: Vec<u64> = vec![0; 128];
        for _ in 0..4 {
            let mut needed = 0u32;
            let size = std::mem::size_of_val(buf.as_slice()) as u32;
            // SAFETY: path_w is NUL-terminated, buf has `size` writable bytes, needed is writable.
            let ok = unsafe {
                GetFileSecurityW(path_w.as_ptr(), DACL_SECURITY_INFORMATION, buf.as_mut_ptr().cast(), size, &mut needed)
            };
            if ok != 0 {
                // Without this bit the folder adds its own entries, and the target may have fewer:
                // a file moved here from a private folder.
                // SAFETY: buf holds the descriptor that GetFileSecurityW just wrote.
                let ok = unsafe {
                    SetSecurityDescriptorControl(buf.as_mut_ptr().cast(), SE_DACL_PROTECTED, SE_DACL_PROTECTED)
                };
                return if ok != 0 { Ok(Some(buf)) } else { Err(io::Error::last_os_error()) };
            }
            let err = io::Error::last_os_error();
            match err.raw_os_error().map(|c| c as u32) {
                Some(ERROR_INSUFFICIENT_BUFFER) => buf = vec![0; needed as usize / 8 + 1],
                Some(ERROR_INVALID_FUNCTION | ERROR_NOT_SUPPORTED) => return Ok(None),
                _ => return Err(err),
            }
        }
        Err(io::Error::from_raw_os_error(ERROR_INSUFFICIENT_BUFFER as i32))
    }

    /// Creates a new file that has the access list `security` from its first moment.
    #[cfg(windows)]
    fn create_new_secured(path: &Path, security: &[u64]) -> io::Result<File> {
        use std::os::windows::io::FromRawHandle;
        use windows_sys::Win32::Foundation::{GENERIC_WRITE, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
        use windows_sys::Win32::Storage::FileSystem::{
            CREATE_NEW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };

        let path_w = to_wide(path);
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security.as_ptr().cast_mut().cast(),
            bInheritHandle: 0,
        };
        // SAFETY: path_w is NUL-terminated, attributes and the descriptor it points to (made by
        // GetFileSecurityW) outlive the call.
        let handle = unsafe {
            CreateFileW(
                path_w.as_ptr(),
                GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                &attributes,
                CREATE_NEW,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle was just opened and nothing else owns it.
        Ok(unsafe { File::from_raw_handle(handle) })
    }

    fn overwrite_direct(file: &mut File, contents: &[u8], hooks: &mut impl Hooks) -> io::Result<()> {
        file.seek(SeekFrom::Start(0))?;
        hooks.write_bytes(file, contents, true)?;
        file.set_len(contents.len() as u64)?;
        hooks.sync_file(file, true)
    }

    fn finish_in_place(
        target_file: &mut File,
        contents: &[u8],
        temp_path: &Path,
        hooks: &mut impl Hooks,
    ) -> io::Result<()> {
        match overwrite_direct(target_file, contents, hooks) {
            Ok(()) => {
                let _ = fs::remove_file(temp_path);
                Ok(())
            }
            Err(e) => Err(kept_temp_error(e, temp_path)),
        }
    }

    fn kept_temp_error(err: io::Error, temp_path: &Path) -> io::Error {
        io::Error::new(err.kind(), format!("{err}; the complete new text is in {}", temp_path.display()))
    }

    /// The error codes of the system for the cases that a save treats in its own way.
    #[cfg(unix)]
    pub(crate) mod codes {
        #[cfg(test)]
        pub(crate) const DISK_FULL: &[i32] = &[libc::ENOSPC, libc::EDQUOT, libc::EFBIG];
        pub(crate) const FOLDER_NOT_WRITABLE: &[i32] = &[libc::EACCES, libc::EPERM, libc::EROFS];
        pub(crate) const METADATA_NOT_COPIED: &[i32] = &[
            libc::EPERM,
            libc::EACCES,
            libc::ENOTSUP,
            libc::EOPNOTSUPP,
            libc::ENOSYS,
            libc::EINVAL,
            libc::EROFS,
            libc::E2BIG,
            libc::ERANGE,
        ];
        pub(crate) const NO_SYNC: &[i32] = &[libc::EINVAL, libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOSYS];
        /// Android refuses every hard link of an app with EACCES.
        pub(crate) const NO_HARD_LINK: &[i32] =
            &[libc::EPERM, libc::EACCES, libc::EOPNOTSUPP, libc::ENOTSUP, libc::ENOSYS, libc::EXDEV];
        #[cfg(any(target_os = "linux", target_os = "android"))]
        pub(crate) const NO_XATTR: &[i32] = &[libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOSYS];
        #[cfg(any(target_os = "linux", target_os = "android"))]
        pub(crate) const NO_ACL: &[i32] = &[libc::ENODATA, libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOSYS];
        #[cfg(test)]
        pub(crate) const BUSY: &[i32] = &[libc::EBUSY];
    }

    #[cfg(windows)]
    pub(crate) mod codes {
        use windows_sys::Win32::Foundation::*;

        pub(crate) const DISK_FULL: &[i32] = &[
            ERROR_DISK_FULL as i32,
            ERROR_HANDLE_DISK_FULL as i32,
            ERROR_DISK_QUOTA_EXCEEDED as i32,
            ERROR_FILE_TOO_LARGE as i32,
        ];
        pub(crate) const FOLDER_NOT_WRITABLE: &[i32] = &[ERROR_ACCESS_DENIED as i32, ERROR_WRITE_PROTECT as i32];
        pub(crate) const METADATA_NOT_COPIED: &[i32] = &[];
        pub(crate) const NO_SYNC: &[i32] = &[ERROR_INVALID_FUNCTION as i32, ERROR_NOT_SUPPORTED as i32];
        pub(crate) const NO_HARD_LINK: &[i32] =
            &[ERROR_INVALID_FUNCTION as i32, ERROR_NOT_SUPPORTED as i32, ERROR_ACCESS_DENIED as i32];
        /// Another program has the file open for a moment, a virus scanner for example.
        pub(crate) const BUSY: &[i32] = &[
            ERROR_SHARING_VIOLATION as i32,
            ERROR_LOCK_VIOLATION as i32,
            ERROR_ACCESS_DENIED as i32,
            ERROR_UNABLE_TO_REMOVE_REPLACED as i32,
        ];
    }

    #[cfg(not(any(unix, windows)))]
    pub(crate) mod codes {
        #[cfg(test)]
        pub(crate) const DISK_FULL: &[i32] = &[];
        #[cfg(test)]
        pub(crate) const BUSY: &[i32] = &[];
        pub(crate) const FOLDER_NOT_WRITABLE: &[i32] = &[];
        pub(crate) const METADATA_NOT_COPIED: &[i32] = &[];
        pub(crate) const NO_SYNC: &[i32] = &[];
        pub(crate) const NO_HARD_LINK: &[i32] = &[];
    }

    fn has_code(err: &io::Error, codes: &[i32]) -> bool {
        err.raw_os_error().is_some_and(|raw| codes.contains(&raw))
    }

    pub(crate) fn folder_not_writable(err: &io::Error) -> bool {
        has_code(err, codes::FOLDER_NOT_WRITABLE)
            || matches!(err.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem)
    }

    pub(crate) fn cannot_preserve_metadata(err: &io::Error) -> bool {
        has_code(err, codes::METADATA_NOT_COPIED)
            || matches!(
                err.kind(),
                io::ErrorKind::PermissionDenied
                    | io::ErrorKind::Unsupported
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::ReadOnlyFilesystem
            )
    }

    #[cfg(any(windows, test))]
    pub(crate) fn is_disk_full(err: &io::Error) -> bool {
        has_code(err, codes::DISK_FULL) || matches!(err.kind(), io::ErrorKind::StorageFull)
    }

    /// An error with one of `codes` counts as done, with nothing to show for it.
    pub(crate) fn or_default<T: Default>(done: io::Result<T>, codes: &[i32]) -> io::Result<T> {
        match done {
            Err(e) if has_code(&e, codes) => Ok(T::default()),
            done => done,
        }
    }

    pub(crate) fn hard_link_unsupported(err: &io::Error) -> bool {
        has_code(err, codes::NO_HARD_LINK) || matches!(err.kind(), io::ErrorKind::Unsupported)
    }

    #[cfg(unix)]
    fn symlink_loop_error() -> io::Error {
        io::Error::from_raw_os_error(libc::ELOOP)
    }

    #[cfg(not(unix))]
    fn symlink_loop_error() -> io::Error {
        io::Error::other("too many levels of symbolic links")
    }

    #[cfg(unix)]
    fn has_multiple_links(_file: &File, meta: &fs::Metadata) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        Ok(meta.nlink() > 1)
    }

    #[cfg(windows)]
    fn has_multiple_links(file: &File, _meta: &fs::Metadata) -> io::Result<bool> {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};

        // SAFETY: BY_HANDLE_FILE_INFORMATION is a plain C struct of integers.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: file holds an open handle for the duration of this call and info is writable.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.nNumberOfLinks > 1)
    }

    #[cfg(not(any(unix, windows)))]
    fn has_multiple_links(_file: &File, _meta: &fs::Metadata) -> io::Result<bool> {
        Ok(false)
    }

    /// The answer of a system call: a count, or a negative number and the reason in `errno`.
    #[cfg(unix)]
    fn answer(rc: isize) -> io::Result<usize> {
        usize::try_from(rc).map_err(|_| io::Error::last_os_error())
    }

    /// What `fchown` needs to give a file of `now` the user and group of `wanted`; `!0` keeps one.
    #[cfg(unix)]
    pub(crate) fn owner_change(wanted: (u32, u32), now: (u32, u32)) -> Option<(u32, u32)> {
        let one = |wanted: u32, now: u32| if wanted == now { !0 } else { wanted };
        (wanted != now).then(|| (one(wanted.0, now.0), one(wanted.1, now.1)))
    }

    #[cfg(unix)]
    fn mode_of(meta: &fs::Metadata) -> u32 {
        use std::os::unix::fs::MetadataExt;
        meta.mode() & 0o7777
    }

    #[cfg(unix)]
    fn copy_unix_metadata(target_file: &File, target_meta: &fs::Metadata, temp_file: &File) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;

        let temp_meta = temp_file.metadata()?;
        let temp_fd = temp_file.as_raw_fd();

        if let Some((uid, gid)) =
            owner_change((target_meta.uid(), target_meta.gid()), (temp_meta.uid(), temp_meta.gid()))
        {
            // SAFETY: temp_fd is an open file descriptor owned by temp_file for this call.
            answer(unsafe { libc::fchown(temp_fd, uid as libc::uid_t, gid as libc::gid_t) } as isize)?;
        }

        // A default ACL of the folder is on the temporary file already. It goes before the mode is
        // set: the target may have none, and then nobody but the mode's owner, group and others may
        // read the text.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        remove_acl(temp_fd)?;
        // Before the mode as well: while a file has an ACL its group bits are the mask of the ACL,
        // and without the ACL they would let the whole group in.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        copy_xattrs(target_file.as_raw_fd(), temp_fd)?;

        let mode = mode_of(target_meta);
        // Not when the mode is right already: some servers drop an ACL at every chmod.
        if mode_of(&temp_file.metadata()?) != mode {
            // SAFETY: temp_fd is an open file descriptor owned by temp_file for this call.
            answer(unsafe { libc::fchmod(temp_fd, mode as libc::mode_t) } as isize)?;
            // The system may leave out the set-user and set-group bits without an error.
            if mode_of(&temp_file.metadata()?) != mode {
                return Err(io::Error::from_raw_os_error(libc::EPERM));
            }
        }

        #[cfg(not(any(target_os = "linux", target_os = "android")))]
        let _ = target_file;

        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn remove_acl(fd: std::os::fd::RawFd) -> io::Result<()> {
        // SAFETY: fd is an open descriptor and the name is a NUL-terminated literal.
        let removed = answer(unsafe { libc::fremovexattr(fd, c"system.posix_acl_access".as_ptr()) } as isize);
        or_default(removed.map(drop), codes::NO_ACL)
    }

    /// The kernel's own bookkeeping, which a write in place changes or drops as well.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(crate) fn belongs_to_the_kernel(xattr: &[u8]) -> bool {
        xattr.starts_with(b"trusted.") || matches!(xattr, b"security.capability" | b"security.ima" | b"security.evm")
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn copy_xattrs(target_fd: std::os::fd::RawFd, temp_fd: std::os::fd::RawFd) -> io::Result<()> {
        use std::ffi::CString;

        let names = or_default(list_xattrs(target_fd), codes::NO_XATTR)?;
        for name in names.split(|&b| b == 0).filter(|s| !s.is_empty()) {
            if belongs_to_the_kernel(name) {
                continue;
            }
            let Ok(c_name) = CString::new(name) else { continue };
            let Some(value) = get_xattr(target_fd, &c_name)? else { continue };
            // A label or an ACL of a network file system that the new file has by itself.
            if get_xattr(temp_fd, &c_name).ok().flatten().as_ref() == Some(&value) {
                continue;
            }
            // SAFETY: temp_fd is open, c_name is NUL-terminated, and value holds value.len() initialized bytes.
            let rc = unsafe { libc::fsetxattr(temp_fd, c_name.as_ptr(), value.as_ptr().cast(), value.len(), 0) };
            answer(rc as isize)?;
        }
        Ok(())
    }

    /// Reads something whose size `call` tells when it gets an empty buffer. It may grow in between, and
    /// then `call` fails with ERANGE.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub(crate) fn read_sized(mut call: impl FnMut(&mut [u8]) -> io::Result<usize>) -> io::Result<Vec<u8>> {
        for _ in 0..4 {
            let mut buf = vec![0u8; call(&mut [])?];
            if buf.is_empty() {
                return Ok(buf);
            }
            match call(&mut buf) {
                Err(e) if has_code(&e, &[libc::ERANGE]) => {}
                Err(e) => return Err(e),
                Ok(got) => {
                    buf.truncate(got);
                    return Ok(buf);
                }
            }
        }
        Err(io::Error::from_raw_os_error(libc::ERANGE))
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn list_xattrs(fd: std::os::fd::RawFd) -> io::Result<Vec<u8>> {
        // SAFETY: fd is an open descriptor and buf has buf.len() writable bytes.
        read_sized(|buf| answer(unsafe { libc::flistxattr(fd, buf.as_mut_ptr().cast(), buf.len()) }))
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn get_xattr(fd: std::os::fd::RawFd, name: &std::ffi::CStr) -> io::Result<Option<Vec<u8>>> {
        // SAFETY: fd is open, name is NUL-terminated, and buf has buf.len() writable bytes.
        let value =
            read_sized(|buf| answer(unsafe { libc::fgetxattr(fd, name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) }));
        or_default(value.map(Some), &[libc::ENODATA])
    }

    #[cfg(unix)]
    fn sync_dir(dir: &Path) {
        if let Ok(d) = File::open(dir) {
            let _ = d.sync_all();
        }
    }

    #[cfg(not(unix))]
    fn sync_dir(_dir: &Path) {}

    #[cfg(not(windows))]
    fn swap_into_place(
        temp_path: &Path,
        target: &Path,
        dir: &Path,
        had_target: bool,
        contents: &[u8],
        hooks: &mut impl Hooks,
    ) -> io::Result<()> {
        if let Err(e) = hooks.rename(temp_path, target) {
            // A file that is a mount point of its own (EBUSY, EXDEV), or a folder that lets nobody
            // replace the files of others: the file can still be written.
            if had_target
                && cannot_replace(&e)
                && let Ok(mut file) = OpenOptions::new().write(true).open(target)
            {
                return finish_in_place(&mut file, contents, temp_path, hooks);
            }
            let _ = fs::remove_file(temp_path);
            return Err(e);
        }
        sync_dir(dir);
        Ok(())
    }

    #[cfg(unix)]
    fn cannot_replace(err: &io::Error) -> bool {
        matches!(err.raw_os_error(), Some(libc::EBUSY | libc::EXDEV | libc::EPERM | libc::EACCES))
    }

    #[cfg(not(any(unix, windows)))]
    fn cannot_replace(_err: &io::Error) -> bool {
        false
    }

    #[cfg(windows)]
    fn swap_into_place(
        temp_path: &Path,
        target: &Path,
        _dir: &Path,
        had_target: bool,
        contents: &[u8],
        hooks: &mut impl Hooks,
    ) -> io::Result<()> {
        if !had_target {
            return match with_retries(|| fs::rename(temp_path, target)) {
                Ok(()) => Ok(()),
                Err(e) => {
                    let _ = fs::remove_file(temp_path);
                    Err(e)
                }
            };
        }

        match swap_with_backup(temp_path, target, hooks) {
            Ok(()) => Ok(()),
            Err(ReplaceFail::Gone(e)) => Err(kept_temp_error(e, temp_path)),
            Err(ReplaceFail::DiskFull(e)) => {
                let _ = fs::remove_file(temp_path);
                Err(e)
            }
            Err(ReplaceFail::WriteInPlace) => match OpenOptions::new().write(true).open(target) {
                Ok(mut f) => finish_in_place(&mut f, contents, temp_path, hooks),
                Err(e) => Err(kept_temp_error(e, temp_path)),
            },
        }
    }

    #[cfg(any(windows, test))]
    #[derive(Debug)]
    pub(crate) enum ReplaceFail {
        /// Nothing may be left under the target's name.
        Gone(io::Error),
        /// The target is whole.
        DiskFull(io::Error),
        /// The target is whole and can still be written.
        WriteInPlace,
    }

    #[cfg(windows)]
    fn to_wide(path: &Path) -> Vec<u16> {
        use std::os::windows::ffi::OsStrExt;
        // `canonicalize` gives the long form of the folder. Without it the calls stop at 260 characters.
        let long = parent_dir(path)
            .and_then(fs::canonicalize)
            .ok()
            .and_then(|dir| path.file_name().map(|name| dir.join(name)))
            .unwrap_or_else(|| path.to_path_buf());
        long.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
    }

    #[cfg(any(windows, test))]
    fn target_known_present(target: &Path) -> bool {
        fs::symlink_metadata(target).is_ok_and(|m| m.is_file())
    }

    #[cfg(any(windows, test))]
    pub(crate) fn is_busy(err: &io::Error) -> bool {
        has_code(err, codes::BUSY) || matches!(err.kind(), io::ErrorKind::PermissionDenied)
    }

    /// Calls again for up to a fifth of a second while another program is in the way.
    #[cfg(any(windows, test))]
    pub(crate) fn with_retries(mut call: impl FnMut() -> io::Result<()>) -> io::Result<()> {
        for _ in 0..10 {
            match call() {
                Err(e) if is_busy(&e) => std::thread::sleep(std::time::Duration::from_millis(20)),
                done => return done,
            }
        }
        call()
    }

    /// `ReplaceFileW` keeps the access list, the attributes and the other streams of the target.
    #[cfg(windows)]
    pub(crate) fn replace_file(target: &Path, temp: &Path, backup: &Path) -> io::Result<()> {
        use windows_sys::Win32::Storage::FileSystem::ReplaceFileW;

        let (target_w, temp_w, backup_w) = (to_wide(target), to_wide(temp), to_wide(backup));
        // SAFETY: the three names are NUL-terminated UTF-16 strings that outlive this call; the
        // reserved pointers are null.
        let ok = unsafe {
            ReplaceFileW(target_w.as_ptr(), temp_w.as_ptr(), backup_w.as_ptr(), 0, std::ptr::null(), std::ptr::null())
        };
        if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    /// What `ReplaceFileW` does, for the tests of [`swap_with_backup`] on the other systems.
    #[cfg(all(test, not(windows)))]
    pub(crate) fn replace_file(target: &Path, temp: &Path, backup: &Path) -> io::Result<()> {
        fs::rename(target, backup)?;
        fs::rename(temp, target)
    }

    /// Swaps with a backup name, so that the old file is there under a known name whatever fails:
    /// without one, ERROR_UNABLE_TO_MOVE_REPLACEMENT means that the old file is gone already.
    #[cfg(any(windows, test))]
    pub(crate) fn swap_with_backup(temp: &Path, target: &Path, hooks: &mut impl Hooks) -> Result<(), ReplaceFail> {
        let backup = temp.with_file_name(next_temp_name());
        for _ in 0..=10 {
            let Err(err) = hooks.replace(target, temp, &backup) else {
                remove_with_retries(&backup);
                return Ok(());
            };
            if !target_known_present(target) {
                // The old file has the backup's name (ERROR_UNABLE_TO_MOVE_REPLACEMENT_2). Back with
                // it: it has the right access list. When it is not there, another save of the same
                // file is in the middle of its own swap, or somebody deleted the file.
                if with_retries(|| move_back(&backup, target)).is_err()
                    && !target_known_present(target)
                    && with_retries(|| fs::rename(temp, target)).is_ok()
                {
                    remove_with_retries(&backup);
                    return Ok(());
                }
                if !target_known_present(target) {
                    return Err(ReplaceFail::Gone(err));
                }
            }
            // The target is whole, maybe with the text of another save that came in between.
            remove_with_retries(&backup);
            if is_disk_full(&err) {
                return Err(ReplaceFail::DiskFull(err));
            }
            if !is_busy(&err) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Err(ReplaceFail::WriteInPlace)
    }

    /// A rename that leaves a file alone that got the name meanwhile: it is a newer save.
    #[cfg(windows)]
    pub(crate) fn move_back(backup: &Path, target: &Path) -> io::Result<()> {
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

        let (from, to) = (to_wide(backup), to_wide(target));
        // SAFETY: both names are NUL-terminated UTF-16 strings that outlive the call.
        let ok = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) };
        if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    #[cfg(all(test, not(windows)))]
    pub(crate) fn move_back(backup: &Path, target: &Path) -> io::Result<()> {
        fs::hard_link(backup, target)?;
        fs::remove_file(backup)
    }

    #[cfg(any(windows, test))]
    fn remove_with_retries(path: &Path) {
        let _ = with_retries(|| fs::remove_file(path));
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, File};
    #[cfg(unix)]
    use std::io::Read;
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};

    use super::imp::{
        Hooks, RealHooks, ReplaceFail, cannot_preserve_metadata, codes, folder_not_writable, hard_link_unsupported,
        is_busy, is_disk_full, move_back, or_default, parent_dir, resolve_symlinks, save_new_with, save_with,
        swap_with_backup, with_retries,
    };
    use super::{is_temporary, save, save_new};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!("taco-fs-{tag}-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn temp_files_in(dir: &Path) -> Vec<PathBuf> {
        fs::read_dir(dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(is_temporary))
            .collect()
    }

    #[test]
    fn temporary_names_match_step_three_pattern_only() {
        assert!(is_temporary(".taco-save-1234-0-987654321.tmp"));
        assert!(is_temporary(".taco-save-1-42-0.tmp"));
        assert!(!is_temporary("taco-save-1-2-3.tmp"));
        assert!(!is_temporary(".taco-save-1-2.tmp"));
        assert!(!is_temporary(".taco-save-1-2-3-4.tmp"));
        assert!(!is_temporary(".taco-save--2-3.tmp"));
        assert!(!is_temporary(".taco-save-1-a-3.tmp"));
        assert!(!is_temporary(".taco-save-1-2-3.txt"));
        assert!(!is_temporary("main.rs"));
    }

    #[test]
    fn new_file_longer_shorter_empty_and_missing_folder() {
        let dir = TempDir::new("basic");
        let file = dir.0.join("note.txt");

        save(&file, b"first text").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"first text");

        let long = vec![b'L'; 64 * 1024 + 17];
        save(&file, &long).unwrap();
        assert_eq!(fs::read(&file).unwrap(), long);

        save(&file, b"short").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"short");

        save(&file, b"").unwrap();
        assert!(fs::read(&file).unwrap().is_empty());

        let empty_new = dir.0.join("empty.txt");
        save(&empty_new, b"").unwrap();
        assert!(fs::read(&empty_new).unwrap().is_empty());

        let missing_dir = dir.0.join("no-such-folder").join("file.txt");
        assert_eq!(save(&missing_dir, b"x").unwrap_err().kind(), io::ErrorKind::NotFound);
        assert!(!dir.0.join("no-such-folder").exists());
        assert!(temp_files_in(&dir.0).is_empty());
    }

    #[test]
    fn save_new_refuses_existing_and_falls_back_without_hard_links() {
        let dir = TempDir::new("save-new");
        let file = dir.0.join("created.txt");

        save_new(&file, b"original").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"original");

        let err = save_new(&file, b"replacement").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&file).unwrap(), b"original");
        assert!(temp_files_in(&dir.0).is_empty());

        struct NoHardLink {
            fail_write: bool,
        }
        impl Hooks for NoHardLink {
            fn hard_link(&mut self, _original: &Path, _link: &Path) -> io::Result<()> {
                Err(io::Error::from(io::ErrorKind::Unsupported))
            }
            fn write_bytes(&mut self, file: &mut File, contents: &[u8], _in_place: bool) -> io::Result<()> {
                if self.fail_write && contents == b"boom" {
                    file.write_all(b"bo")?;
                    return Err(io::Error::from(io::ErrorKind::StorageFull));
                }
                file.write_all(contents)
            }
        }

        let fallback = dir.0.join("fallback.txt");
        save_new_with(&fallback, b"via-create-new", &mut NoHardLink { fail_write: false }).unwrap();
        assert_eq!(fs::read(&fallback).unwrap(), b"via-create-new");

        let failed = dir.0.join("failed-fallback.txt");
        let err = save_new_with(&failed, b"boom", &mut NoHardLink { fail_write: true }).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        assert!(!failed.exists(), "failed fallback must remove the half-written target");
        assert!(temp_files_in(&dir.0).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn modes_kept_new_file_follows_umask_and_read_only_is_refused() {
        use std::os::unix::fs::PermissionsExt;

        if let Some(child_dir) = std::env::var_os("TACO_FS_CHILD_UMASK_DIR") {
            let d = PathBuf::from(child_dir);
            // SAFETY: umask sets this child process's file creation mask and cannot fail.
            unsafe {
                libc::umask(0o027);
            }
            save(&d.join("u027.txt"), b"one").unwrap();
            // SAFETY: umask sets this child process's file creation mask and cannot fail.
            unsafe {
                libc::umask(0o077);
            }
            save(&d.join("u077.txt"), b"two").unwrap();
            std::process::exit(0);
        }

        let dir = TempDir::new("modes");
        for &mode in &[0o755u32, 0o600u32] {
            let f = dir.0.join(format!("m-{mode:o}.sh"));
            fs::write(&f, "old").unwrap();
            fs::set_permissions(&f, fs::Permissions::from_mode(mode)).unwrap();
            save(&f, b"new script").unwrap();
            assert_eq!(fs::read(&f).unwrap(), b"new script");
            assert_eq!(fs::metadata(&f).unwrap().permissions().mode() & 0o7777, mode);
        }

        let ro = dir.0.join("readonly.txt");
        fs::write(&ro, "locked").unwrap();
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o444)).unwrap();
        // Root may write any file, as with `std::fs::write`.
        // SAFETY: geteuid takes no arguments and is always safe to call.
        if unsafe { libc::geteuid() } != 0 {
            let err = save(&ro, b"changed").unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(fs::read(&ro).unwrap(), b"locked");
        }
        assert!(temp_files_in(&dir.0).is_empty());
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o644)).unwrap();

        let umask_dir = dir.0.join("umask");
        fs::create_dir_all(&umask_dir).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::modes_kept_new_file_follows_umask_and_read_only_is_refused", "--nocapture"])
            .env("TACO_FS_CHILD_UMASK_DIR", &umask_dir)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::metadata(umask_dir.join("u027.txt")).unwrap().permissions().mode() & 0o777, 0o640);
        assert_eq!(fs::metadata(umask_dir.join("u077.txt")).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_kept_relative_chain_dangling_and_loop() {
        use std::os::unix::fs::{PermissionsExt, symlink};

        let dir = TempDir::new("links");
        let real = dir.0.join("real.txt");
        fs::write(&real, "before").unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).unwrap();

        let direct = dir.0.join("direct.txt");
        symlink("real.txt", &direct).unwrap();
        save(&direct, b"through direct").unwrap();
        assert!(fs::symlink_metadata(&direct).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&real).unwrap(), b"through direct");
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o755);

        // Relative link in another folder.
        let sub_a = dir.0.join("a");
        let sub_b = dir.0.join("b");
        fs::create_dir_all(&sub_a).unwrap();
        fs::create_dir_all(&sub_b).unwrap();
        let target_b = sub_b.join("target.txt");
        fs::write(&target_b, "in b").unwrap();
        let rel_link = sub_a.join("rel.txt");
        symlink("../b/target.txt", &rel_link).unwrap();
        save(&rel_link, b"updated via relative link").unwrap();
        assert!(fs::symlink_metadata(&rel_link).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(&rel_link).unwrap(), Path::new("../b/target.txt"));
        assert_eq!(fs::read(&target_b).unwrap(), b"updated via relative link");
        assert!(temp_files_in(&sub_a).is_empty());
        assert!(temp_files_in(&sub_b).is_empty());

        // Chain of 40 links succeeds; 41 links fails.
        let chain_dir = dir.0.join("chain");
        fs::create_dir_all(&chain_dir).unwrap();
        let leaf = chain_dir.join("leaf.txt");
        fs::write(&leaf, "start").unwrap();
        let mut prev = PathBuf::from("leaf.txt");
        for i in 1..=41 {
            let link_name = format!("l{i}");
            symlink(&prev, chain_dir.join(&link_name)).unwrap();
            prev = PathBuf::from(link_name);
        }
        save(&chain_dir.join("l40"), b"forty steps").unwrap();
        assert_eq!(fs::read(&leaf).unwrap(), b"forty steps");
        assert!(save(&chain_dir.join("l41"), b"too far").is_err());
        assert_eq!(fs::read(&leaf).unwrap(), b"forty steps");

        // Dangling link creates its target and stays a link.
        let dangling = dir.0.join("dangling.txt");
        let created = dir.0.join("born.txt");
        symlink("born.txt", &dangling).unwrap();
        save(&dangling, b"now here").unwrap();
        assert!(fs::symlink_metadata(&dangling).unwrap().file_type().is_symlink());
        assert_eq!(fs::read(&created).unwrap(), b"now here");

        // Link loop fails cleanly.
        let loop_a = dir.0.join("loop_a");
        let loop_b = dir.0.join("loop_b");
        symlink("loop_b", &loop_a).unwrap();
        symlink("loop_a", &loop_b).unwrap();
        assert!(save(&loop_a, b"never").is_err());
        assert!(temp_files_in(&dir.0).is_empty());
    }

    #[test]
    fn hard_link_updates_both_names_and_keeps_same_inode() {
        let dir = TempDir::new("hardlink");
        let first = dir.0.join("first.txt");
        let second = dir.0.join("second.txt");
        fs::write(&first, "initial longer content").unwrap();
        fs::hard_link(&first, &second).unwrap();

        save(&first, b"short").unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"short");
        assert_eq!(fs::read(&second).unwrap(), b"short");

        save(&second, b"grown back into a longer string").unwrap();
        assert_eq!(fs::read(&first).unwrap(), b"grown back into a longer string");
        assert_eq!(fs::read(&second).unwrap(), b"grown back into a longer string");
        assert!(temp_files_in(&dir.0).is_empty());

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let ma = fs::metadata(&first).unwrap();
            let mb = fs::metadata(&second).unwrap();
            assert_eq!(ma.ino(), mb.ino());
            assert_eq!(ma.nlink(), 2);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn user_xattr_is_kept() {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let dir = TempDir::new("xattr");
        let file = dir.0.join("tagged.txt");
        fs::write(&file, "before").unwrap();

        let c_path = CString::new(file.as_os_str().as_bytes()).unwrap();
        let c_name = CString::new("user.taco_test").unwrap();
        let val = b"kept-attribute-bytes";
        // SAFETY: c_path and c_name are NUL-terminated C strings and val has val.len() initialized bytes.
        let rc = unsafe { libc::setxattr(c_path.as_ptr(), c_name.as_ptr(), val.as_ptr().cast(), val.len(), 0) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if matches!(
                err.raw_os_error(),
                Some(code) if code == libc::ENOTSUP || code == libc::EOPNOTSUPP || code == libc::ENOSYS
            ) {
                eprintln!("skipping user_xattr_is_kept: file system does not support user xattrs ({err})");
                return;
            }
            panic!("setxattr failed unexpectedly: {err}");
        }

        save(&file, b"after atomic save").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"after atomic save");

        let mut buf = [0u8; 64];
        // SAFETY: c_path and c_name are NUL-terminated and buf has buf.len() writable bytes.
        let got = unsafe { libc::getxattr(c_path.as_ptr(), c_name.as_ptr(), buf.as_mut_ptr().cast(), buf.len()) };
        assert!(got >= 0, "getxattr failed: {}", io::Error::last_os_error());
        assert_eq!(&buf[..got as usize], val);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_default_acl_of_the_folder_does_not_open_a_file_that_has_none() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;

        // The kernel's format: version 2, then tag, permissions and id of each entry. User 12345
        // may read and write everything that is created in the folder.
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in
            [(1u16, 7u16, u32::MAX), (2, 6, 12345), (4, 5, u32::MAX), (16, 7, u32::MAX), (32, 5, u32::MAX)]
        {
            acl.extend(tag.to_le_bytes());
            acl.extend(perm.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        let dir = TempDir::new("acl");
        let c_path = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        let folder = c_path(&dir.0);
        let file = dir.0.join("shared.txt");
        fs::write(&file, "old").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o640)).unwrap();
        // SAFETY: the path and the name are NUL-terminated and acl has acl.len() initialized bytes.
        let rc = unsafe {
            libc::setxattr(folder.as_ptr(), c"system.posix_acl_default".as_ptr(), acl.as_ptr().cast(), acl.len(), 0)
        };
        if rc < 0 {
            eprintln!("skipping: the file system has no ACLs ({})", io::Error::last_os_error());
            return;
        }

        save(&file, b"new").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o640);
        let path = c_path(&file);
        // SAFETY: the path and the name are NUL-terminated; a null buffer of size 0 asks for the size.
        let len =
            unsafe { libc::getxattr(path.as_ptr(), c"system.posix_acl_access".as_ptr(), std::ptr::null_mut(), 0) };
        assert!(len < 0, "the file got the folder's ACL");
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn an_acl_of_the_file_is_kept_with_its_mask() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::PermissionsExt;

        // Owner rw, user 12345 rw, the group nothing, mask rw, others nothing.
        let mut acl = 2u32.to_le_bytes().to_vec();
        for (tag, perm, id) in
            [(1u16, 6u16, u32::MAX), (2, 6, 12345), (4, 0, u32::MAX), (16, 6, u32::MAX), (32, 0, u32::MAX)]
        {
            acl.extend(tag.to_le_bytes());
            acl.extend(perm.to_le_bytes());
            acl.extend(id.to_le_bytes());
        }
        let dir = TempDir::new("own-acl");
        let file = dir.0.join("team.txt");
        fs::write(&file, "old").unwrap();
        let path = std::ffi::CString::new(file.as_os_str().as_bytes()).unwrap();
        let name = c"system.posix_acl_access";
        // SAFETY: the path and the name are NUL-terminated and acl has acl.len() initialized bytes.
        let rc = unsafe { libc::setxattr(path.as_ptr(), name.as_ptr(), acl.as_ptr().cast(), acl.len(), 0) };
        if rc < 0 {
            eprintln!("skipping: the file system has no ACLs ({})", io::Error::last_os_error());
            return;
        }
        save(&file, b"new").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o660);
        let mut now = [0u8; 128];
        // SAFETY: the path and the name are NUL-terminated and now has now.len() writable bytes.
        let got = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), now.as_mut_ptr().cast(), now.len()) };
        assert_eq!(&now[..got.max(0) as usize], &acl[..]);
    }

    #[cfg(unix)]
    #[test]
    fn a_file_that_cannot_be_replaced_is_written_in_place() {
        struct Mounted(i32);
        impl Hooks for Mounted {
            fn rename(&mut self, _from: &Path, _to: &Path) -> io::Result<()> {
                Err(io::Error::from_raw_os_error(self.0))
            }
        }
        let dir = TempDir::new("mounted");
        let file = dir.0.join("mounted.conf");
        fs::write(&file, "the old text").unwrap();
        save_with(&file, b"new", &mut Mounted(libc::EBUSY)).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert_eq!(
            save_with(&file, b"newer", &mut Mounted(libc::ENOSPC)).unwrap_err().raw_os_error(),
            Some(libc::ENOSPC)
        );
        assert_eq!(fs::read(&file).unwrap(), b"new");
        assert!(temp_files_in(&dir.0).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn read_only_folder_with_writable_file_saves_directly() {
        use std::os::unix::fs::PermissionsExt;

        // SAFETY: geteuid takes no arguments and is always safe to call.
        if unsafe { libc::geteuid() == 0 } {
            eprintln!("skipping read_only_folder_with_writable_file_saves_directly when run as root");
            return;
        }

        struct RestorePerm(PathBuf);
        impl Drop for RestorePerm {
            fn drop(&mut self) {
                let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            }
        }

        let dir = TempDir::new("ro-dir");
        let sub = dir.0.join("locked");
        fs::create_dir_all(&sub).unwrap();
        let file = sub.join("editable.txt");
        fs::write(&file, "initial longer contents").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();

        let _guard = RestorePerm(sub.clone());
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o555)).unwrap();

        save(&file, b"tiny").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"tiny");

        save(&file, b"longer replacement in a read-only folder").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"longer replacement in a read-only folder");

        assert_eq!(save(&sub.join("missing.txt"), b"x").unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn interrupted_save_at_every_step_keeps_old_file_and_never_uses_second_way_for_full_disk() {
        #[derive(Clone, Copy, Debug)]
        enum Step {
            Create,
            Metadata,
            HalfBytes,
            Sync,
            Swap,
        }

        struct Fault {
            step: Step,
        }

        impl Hooks for Fault {
            fn before_create(&mut self) -> io::Result<()> {
                if matches!(self.step, Step::Create) {
                    return Err(io::Error::from(io::ErrorKind::StorageFull));
                }
                Ok(())
            }

            fn after_metadata(&mut self) -> io::Result<()> {
                if matches!(self.step, Step::Metadata) {
                    return Err(io::Error::from(io::ErrorKind::StorageFull));
                }
                Ok(())
            }

            fn write_bytes(&mut self, file: &mut File, contents: &[u8], in_place: bool) -> io::Result<()> {
                assert!(!in_place, "second way must not be entered on StorageFull (step {:?})", self.step);
                if matches!(self.step, Step::HalfBytes) {
                    let half = contents.len() / 2;
                    file.write_all(&contents[..half])?;
                    return Err(io::Error::from(io::ErrorKind::StorageFull));
                }
                file.write_all(contents)
            }

            fn sync_file(&mut self, file: &File, in_place: bool) -> io::Result<()> {
                assert!(!in_place, "second way must not be entered on StorageFull (step {:?})", self.step);
                if matches!(self.step, Step::Sync) {
                    return Err(io::Error::from(io::ErrorKind::StorageFull));
                }
                file.sync_all()
            }

            fn before_swap(&mut self) -> io::Result<()> {
                if matches!(self.step, Step::Swap) {
                    return Err(io::Error::from(io::ErrorKind::StorageFull));
                }
                Ok(())
            }
        }

        let dir = TempDir::new("faults");
        let file = dir.0.join("doc.txt");
        let old = b"the complete old text that must stay whole".to_vec();
        let new = b"a brand new text that gets interrupted midway through saving".to_vec();
        fs::write(&file, &old).unwrap();

        for step in [Step::Create, Step::Metadata, Step::HalfBytes, Step::Sync, Step::Swap] {
            let err = save_with(&file, &new, &mut Fault { step }).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::StorageFull, "wrong error at {step:?}: {err}");
            assert_eq!(fs::read(&file).unwrap(), old, "old file damaged at {step:?}");
            assert!(temp_files_in(&dir.0).is_empty(), "temporary file leaked at {step:?}");
        }

        // Second way: failing while writing the temp file leaves the target whole and removes temp;
        // failing while overwriting the target keeps the synced temporary file and names it.
        struct SecondWayFault {
            fail_in_place_write: bool,
            fail_in_place_sync: bool,
            fail_temp_write: bool,
        }

        impl Hooks for SecondWayFault {
            fn after_metadata(&mut self) -> io::Result<()> {
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            }

            fn write_bytes(&mut self, file: &mut File, contents: &[u8], in_place: bool) -> io::Result<()> {
                if !in_place && self.fail_temp_write {
                    file.write_all(&contents[..contents.len() / 2])?;
                    return Err(io::Error::from(io::ErrorKind::StorageFull));
                }
                if in_place && self.fail_in_place_write {
                    file.write_all(&contents[..contents.len() / 2])?;
                    return Err(io::Error::from(io::ErrorKind::StorageFull));
                }
                file.write_all(contents)
            }

            fn sync_file(&mut self, file: &File, in_place: bool) -> io::Result<()> {
                if in_place && self.fail_in_place_sync {
                    return Err(io::Error::from(io::ErrorKind::StorageFull));
                }
                file.sync_all()
            }
        }

        let err = save_with(
            &file,
            &new,
            &mut SecondWayFault { fail_in_place_write: false, fail_in_place_sync: false, fail_temp_write: true },
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
        assert_eq!(fs::read(&file).unwrap(), old);
        assert!(temp_files_in(&dir.0).is_empty());

        for (fail_write, fail_sync) in [(true, false), (false, true)] {
            fs::write(&file, &old).unwrap();
            let err = save_with(
                &file,
                &new,
                &mut SecondWayFault {
                    fail_in_place_write: fail_write,
                    fail_in_place_sync: fail_sync,
                    fail_temp_write: false,
                },
            )
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::StorageFull);
            let kept = temp_files_in(&dir.0);
            assert_eq!(kept.len(), 1, "the synced temporary file must be kept when in-place write fails");
            let msg = err.to_string();
            assert!(
                msg.contains("the complete new text is in") && msg.contains(&kept[0].display().to_string()),
                "error should point to kept file: {msg}"
            );
            assert_eq!(fs::read(&kept[0]).unwrap(), new);
            fs::remove_file(&kept[0]).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn killed_process_never_leaves_half_a_file() {
        use std::process::{Command, Stdio};
        use std::time::Duration;

        let mut text_a = vec![b'A'; 192 * 1024];
        text_a[..8].copy_from_slice(b"HEAD-A--");
        let len_a = text_a.len();
        text_a[len_a - 8..].copy_from_slice(b"--TAIL-A");

        let mut text_b = vec![b'B'; 256 * 1024 + 31];
        text_b[..8].copy_from_slice(b"HEAD-B--");
        let len_b = text_b.len();
        text_b[len_b - 8..].copy_from_slice(b"--TAIL-B");

        if let Some(target) = std::env::var_os("TACO_FS_CHILD_KILL_TARGET") {
            let path = PathBuf::from(target);
            loop {
                save(&path, &text_a).unwrap();
                save(&path, &text_b).unwrap();
                // Not `println!`: the parent waits for this byte, which the test runner never prints.
                let mut out = io::stdout().lock();
                let _ = out.write_all(b"!");
                let _ = out.flush();
            }
        }

        let dir = TempDir::new("sigkill");
        let target = dir.0.join("shared.txt");
        save(&target, &text_a).unwrap();

        let exe = std::env::current_exe().unwrap();
        for round in 0..35u64 {
            let mut child = Command::new(&exe)
                .args(["--exact", "tests::killed_process_never_leaves_half_a_file", "--nocapture"])
                .env("TACO_FS_CHILD_KILL_TARGET", &target)
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();

            // Open until the kill, or the child would stop at a closed pipe.
            let mut out = child.stdout.take().unwrap();
            let mut byte = [0u8; 1];
            while byte != *b"!" {
                out.read_exact(&mut byte).expect("the child saves");
            }
            std::thread::sleep(Duration::from_micros((round * 430) % 7000));
            // SAFETY: child.id() is a live child process not yet waited on; SIGKILL terminates it.
            unsafe {
                libc::kill(child.id() as libc::pid_t, libc::SIGKILL);
            }
            let _ = child.wait();

            let on_disk = fs::read(&target).unwrap();
            assert!(
                on_disk == text_a || on_disk == text_b,
                "round {round}: file had length {} (neither text_a {} nor text_b {})",
                on_disk.len(),
                text_a.len(),
                text_b.len()
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn rlimit_fsize_fails_and_keeps_old_file_whole() {
        if let Some(target) = std::env::var_os("TACO_FS_CHILD_RLIMIT_TARGET") {
            let path = PathBuf::from(target);
            // SAFETY: ignoring SIGXFSZ lets write(2) return EFBIG instead of killing the process.
            unsafe {
                libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
            }
            let limit = libc::rlimit { rlim_cur: 4096, rlim_max: 4096 };
            // SAFETY: limit points to a valid rlimit struct for RLIMIT_FSIZE.
            let rc = unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &limit) };
            assert_eq!(rc, 0);
            let huge = vec![b'N'; 32 * 1024];
            assert!(save(&path, &huge).is_err());
            std::process::exit(0);
        }

        let dir = TempDir::new("rlimit");
        let target = dir.0.join("important.txt");
        let old = vec![b'O'; 12 * 1024];
        save(&target, &old).unwrap();

        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "tests::rlimit_fsize_fails_and_keeps_old_file_whole", "--nocapture"])
            .env("TACO_FS_CHILD_RLIMIT_TARGET", &target)
            .status()
            .unwrap();
        assert!(status.success());
        assert_eq!(fs::read(&target).unwrap(), old);
        assert!(temp_files_in(&dir.0).is_empty());
    }

    #[test]
    fn two_threads_saving_the_same_path_leave_one_whole_text() {
        let dir = TempDir::new("threads");
        let target = Arc::new(dir.0.join("race.txt"));
        let text_a = Arc::new(vec![b'1'; 128 * 1024 + 7]);
        let text_b = Arc::new(vec![b'2'; 170 * 1024 + 13]);
        save(&target, &text_a).unwrap();

        let barrier = Arc::new(Barrier::new(2));
        let spawn_writer = |path: Arc<PathBuf>, data: Arc<Vec<u8>>, bar: Arc<Barrier>| {
            std::thread::spawn(move || {
                bar.wait();
                for _ in 0..25 {
                    save(&path, &data).unwrap();
                }
            })
        };

        let t1 = spawn_writer(target.clone(), text_a.clone(), barrier.clone());
        let t2 = spawn_writer(target.clone(), text_b.clone(), barrier);
        t1.join().unwrap();
        t2.join().unwrap();

        let final_bytes = fs::read(&*target).unwrap();
        assert!(final_bytes == *text_a || final_bytes == *text_b);
        assert!(temp_files_in(&dir.0).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn windows_read_only_attribute_is_refused() {
        let dir = TempDir::new("win-ro");
        let file = dir.0.join("ro.txt");
        fs::write(&file, "unchanged").unwrap();
        let mut perms = fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        fs::set_permissions(&file, perms.clone()).unwrap();

        let err = save(&file, b"attempted").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&file).unwrap(), b"unchanged");
        assert!(temp_files_in(&dir.0).is_empty());

        #[allow(clippy::permissions_set_readonly_false)] // Windows only: the attribute, not Unix modes
        perms.set_readonly(false);
        let _ = fs::set_permissions(&file, perms);
    }

    #[cfg(windows)]
    fn icacls(path: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("icacls").arg(path).args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// Whether the access list is cut off from the folder's.
    #[cfg(windows)]
    fn protected(path: &Path) -> bool {
        let script = format!("(Get-Acl -LiteralPath '{}').AreAccessRulesProtected", path.display());
        // Without the variable, or a PowerShell 7 further up would hand over its own modules.
        let mut shell = std::process::Command::new("powershell");
        shell.env_remove("PSModulePath").args(["-NoProfile", "-Command", &script]);
        let out = shell.output().unwrap();
        match String::from_utf8_lossy(&out.stdout).trim() {
            "True" => true,
            "False" => false,
            other => panic!("{other} {}", String::from_utf8_lossy(&out.stderr)),
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_access_list_is_kept_and_the_temporary_file_has_it_too() {
        struct Look {
            dir: PathBuf,
            seen: String,
        }
        impl Hooks for Look {
            fn before_swap(&mut self) -> io::Result<()> {
                let temp = &temp_files_in(&self.dir)[0];
                self.seen = icacls(temp, &[]).replace(&temp.display().to_string(), "");
                Ok(())
            }
        }

        let dir = TempDir::new("win-acl");
        let file = dir.0.join("key.txt");
        fs::write(&file, "old").unwrap();
        let me = std::process::Command::new("whoami").output().unwrap();
        let me = String::from_utf8_lossy(&me.stdout).trim().to_owned();
        // No inherited entries, only the owner: S-1-1-0 (everyone) has no entry here.
        icacls(&file, &["/inheritance:r", "/grant:r", &format!("{me}:F")]);
        let words = |text: &str| text.split_whitespace().map(str::to_owned).collect::<Vec<_>>();
        let list = |path: &Path| words(&icacls(path, &[]).replace(&path.display().to_string(), ""));
        let before = list(&file);

        let mut look = Look { dir: dir.0.clone(), seen: String::new() };
        save_with(&file, b"new secret", &mut look).unwrap();
        assert_eq!(words(&look.seen), before, "the temporary file was open to others");
        assert_eq!(list(&file), before);
        assert_eq!(fs::read(&file).unwrap(), b"new secret");
        assert!(temp_files_in(&dir.0).is_empty());

        // Moved here from a folder that lets in nobody else: its list is not protected, and the
        // folder it is in now would add to it.
        let private = dir.0.join("private");
        fs::create_dir_all(&private).unwrap();
        icacls(&private, &["/inheritance:r", "/grant:r", &format!("{me}:(OI)(CI)F")]);
        fs::write(private.join("moved.txt"), "old").unwrap();
        icacls(&dir.0, &["/grant", "*S-1-1-0:(OI)(CI)R"]);
        let moved = dir.0.join("moved.txt");
        fs::rename(private.join("moved.txt"), &moved).unwrap();
        // A move keeps the list of the old folder, unprotected; everyone is not in it.
        assert!(!protected(&moved));
        assert_eq!(list(&moved).iter().filter(|w| w.contains(":(")).count(), 1, "{:?}", list(&moved));
        let mut look = Look { dir: dir.0.clone(), seen: String::new() };
        save_with(&moved, b"new", &mut look).unwrap();
        assert_eq!(words(&look.seen), list(&moved), "the folder's readers got in");

        // An ordinary file, with what it inherits from the folder.
        let plain = dir.0.join("plain.txt");
        fs::write(&plain, "old").unwrap();
        let before = list(&plain);
        assert!(!protected(&plain));
        save(&plain, b"new").unwrap();
        assert_eq!(list(&plain), before);
        assert!(!protected(&plain), "the file no longer follows the folder's permissions");
        assert!(protected(&file), "the protected list became an inheriting one");
    }

    #[cfg(windows)]
    #[test]
    fn windows_a_swap_that_stops_halfway_loses_nothing() {
        /// The error, and whether the target was moved to the backup's name before it.
        struct Halfway(i32, bool);
        impl Hooks for Halfway {
            fn replace(&mut self, target: &Path, _temp: &Path, backup: &Path) -> io::Result<()> {
                if self.1 {
                    fs::rename(target, backup)?;
                }
                Err(io::Error::from_raw_os_error(self.0))
            }
        }
        let dir = TempDir::new("win-halfway");
        let file = dir.0.join("doc.txt");
        for (code, moved) in [(1175, false), (1176, false), (1177, true)] {
            fs::write(&file, "the old text").unwrap();
            save_with(&file, b"new", &mut Halfway(code, moved)).unwrap();
            assert_eq!(fs::read(&file).unwrap(), b"new", "error {code}");
            assert!(temp_files_in(&dir.0).is_empty(), "error {code}");
        }
        fs::write(&file, "the old text").unwrap();
        assert!(save_with(&file, b"new", &mut Halfway(112, false)).is_err(), "disk full");
        assert_eq!(fs::read(&file).unwrap(), b"the old text");
        assert!(temp_files_in(&dir.0).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn windows_another_save_in_the_middle_of_the_swap_is_not_undone() {
        /// The old file has the backup's name, and another save puts its text at the target.
        struct Meets;
        impl Hooks for Meets {
            fn replace(&mut self, target: &Path, _temp: &Path, backup: &Path) -> io::Result<()> {
                fs::rename(target, backup)?;
                fs::write(target, "the other save")?;
                Err(io::Error::from_raw_os_error(112))
            }
        }
        let dir = TempDir::new("win-meets");
        let file = dir.0.join("doc.txt");
        fs::write(&file, "the old text").unwrap();
        assert!(save_with(&file, b"mine", &mut Meets).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"the other save");
        assert!(temp_files_in(&dir.0).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn windows_a_path_over_260_characters_is_saved() {
        let dir = TempDir::new("win-long");
        struct Swapped(bool);
        impl Hooks for Swapped {
            fn replace(&mut self, target: &Path, temp: &Path, backup: &Path) -> io::Result<()> {
                super::imp::replace_file(target, temp, backup)?;
                self.0 = true;
                Ok(())
            }
        }
        let deep = (0..6).fold(dir.0.clone(), |d, _| d.join("a".repeat(50)));
        fs::create_dir_all(&deep).unwrap();
        let file = deep.join("note.txt");
        save(&file, b"first").unwrap();
        let mut hooks = Swapped(false);
        save_with(&file, b"second", &mut hooks).unwrap();
        assert!(hooks.0, "written in place instead");
        assert_eq!(fs::read(&file).unwrap(), b"second");
        assert!(temp_files_in(&deep).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn windows_alternate_stream_is_kept() {
        let dir = TempDir::new("win-ads");
        let file = dir.0.join("with_stream.txt");
        fs::write(&file, "main-before").unwrap();
        let ads = PathBuf::from(format!("{}:meta", file.display()));
        if let Err(e) = fs::write(&ads, "stream-payload") {
            eprintln!("skipping alternate stream test: file system rejected stream ({e})");
            return;
        }

        save(&file, b"main-after").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"main-after");
        assert_eq!(fs::read(&ads).unwrap(), b"stream-payload");
    }

    #[cfg(windows)]
    #[test]
    fn windows_file_held_open_by_reader_without_delete_sharing_is_saved() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = TempDir::new("win-share");
        let file = dir.0.join("shared.txt");
        fs::write(&file, "initial contents").unwrap();

        // FILE_SHARE_READ (1) | FILE_SHARE_WRITE (2), omitting FILE_SHARE_DELETE (4).
        let _reader = fs::OpenOptions::new().read(true).share_mode(1 | 2).open(&file).unwrap();

        save(&file, b"saved while reader holds handle").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"saved while reader holds handle");
        assert!(temp_files_in(&dir.0).is_empty());
    }

    #[test]
    fn an_error_is_put_into_the_right_group_by_its_code_or_its_kind() {
        type Group = (&'static str, fn(&io::Error) -> bool, &'static [i32], &'static [io::ErrorKind]);
        use io::ErrorKind::{InvalidInput, PermissionDenied, ReadOnlyFilesystem, StorageFull, Unsupported};
        let groups: [Group; 5] = [
            ("disk full", is_disk_full, codes::DISK_FULL, &[StorageFull]),
            ("folder", folder_not_writable, codes::FOLDER_NOT_WRITABLE, &[PermissionDenied, ReadOnlyFilesystem]),
            (
                "metadata",
                cannot_preserve_metadata,
                codes::METADATA_NOT_COPIED,
                &[PermissionDenied, Unsupported, InvalidInput, ReadOnlyFilesystem],
            ),
            ("hard link", hard_link_unsupported, codes::NO_HARD_LINK, &[Unsupported]),
            ("busy", is_busy, codes::BUSY, &[PermissionDenied]),
        ];
        let kinds =
            [InvalidInput, PermissionDenied, ReadOnlyFilesystem, StorageFull, Unsupported, io::ErrorKind::Other];
        for (name, is_in, codes, own) in groups {
            for &code in codes {
                assert!(is_in(&io::Error::from_raw_os_error(code)), "{name}: code {code}");
            }
            for kind in kinds {
                assert_eq!(is_in(&io::Error::from(kind)), own.contains(&kind), "{name}: {kind:?}");
            }
            // A full disk must never lead to a second way of writing: that would cut the old text.
            for &code in codes::DISK_FULL {
                assert_eq!(is_in(&io::Error::from_raw_os_error(code)), name == "disk full", "{name}: code {code}");
            }
        }
    }

    #[test]
    fn a_call_is_repeated_only_while_another_program_is_in_the_way() {
        let mut calls = 0;
        let done = with_retries(|| {
            calls += 1;
            if calls < 4 { Err(io::ErrorKind::PermissionDenied.into()) } else { Ok(()) }
        });
        assert!(done.is_ok());
        assert_eq!(calls, 4);

        calls = 0;
        let other = with_retries(|| {
            calls += 1;
            Err(io::ErrorKind::NotFound.into())
        });
        assert_eq!((other.unwrap_err().kind(), calls), (io::ErrorKind::NotFound, 1));

        calls = 0;
        let busy = with_retries(|| {
            calls += 1;
            Err(io::ErrorKind::PermissionDenied.into())
        });
        assert_eq!((busy.unwrap_err().kind(), calls), (io::ErrorKind::PermissionDenied, 11));
    }

    /// `replace` fails with `error` for the first `times` calls, after doing `before` to the files.
    struct FailingReplace<F> {
        times: usize,
        error: io::ErrorKind,
        before: F,
        calls: usize,
    }

    impl<F: FnMut(&Path, &Path, &Path)> Hooks for FailingReplace<F> {
        fn replace(&mut self, target: &Path, temp: &Path, backup: &Path) -> io::Result<()> {
            self.calls += 1;
            if self.calls > self.times {
                return RealHooks.replace(target, temp, backup);
            }
            (self.before)(target, temp, backup);
            Err(self.error.into())
        }
    }

    /// Runs the swap in a folder with `old` in the target and `new` in the temporary file.
    fn swap(
        tag: &str,
        times: usize,
        error: io::ErrorKind,
        before: impl FnMut(&Path, &Path, &Path),
    ) -> (TempDir, Result<(), ReplaceFail>, usize) {
        let dir = TempDir::new(tag);
        fs::write(dir.0.join("a.txt"), "old").unwrap();
        fs::write(dir.0.join(".taco-save-1-1-1.tmp"), "new").unwrap();
        let mut hooks = FailingReplace { times, error, before, calls: 0 };
        let done = swap_with_backup(&dir.0.join(".taco-save-1-1-1.tmp"), &dir.0.join("a.txt"), &mut hooks);
        (dir, done, hooks.calls)
    }

    #[test]
    fn the_swap_with_a_backup_waits_for_other_programs_and_leaves_nothing_behind() {
        for times in [0, 3] {
            let (dir, done, calls) = swap("swap-busy", times, io::ErrorKind::PermissionDenied, |_, _, _| {});
            assert!(done.is_ok());
            assert!(calls > times, "{calls}");
            assert_eq!(fs::read(dir.0.join("a.txt")).unwrap(), b"new");
            assert!(temp_files_in(&dir.0).is_empty(), "the backup is gone too");
        }
    }

    #[test]
    fn a_swap_that_never_works_leaves_the_old_text_and_says_what_can_still_be_done() {
        for (error, expected_calls) in
            [(io::ErrorKind::PermissionDenied, 11), (io::ErrorKind::Other, 1), (io::ErrorKind::StorageFull, 1)]
        {
            // The system may have made the backup already.
            let backup = |target: &Path, _: &Path, backup: &Path| {
                fs::copy(target, backup).unwrap();
            };
            let (dir, done, calls) = swap("swap-never", usize::MAX, error, backup);
            match done {
                Err(ReplaceFail::DiskFull(e)) => assert_eq!((error, e.kind()), (io::ErrorKind::StorageFull, error)),
                Err(ReplaceFail::WriteInPlace) => assert_ne!(error, io::ErrorKind::StorageFull),
                other => panic!("{error:?}: {other:?}"),
            }
            assert_eq!(calls, expected_calls, "{error:?}");
            assert_eq!(fs::read(dir.0.join("a.txt")).unwrap(), b"old");
            assert_eq!(temp_files_in(&dir.0).len(), 1, "only the new text is beside it");
        }
    }

    #[test]
    fn a_swap_that_stops_halfway_puts_a_whole_file_back() {
        // The old file has the backup's name: it comes back, and the next try works.
        let (dir, done, calls) = swap("swap-half", 1, io::ErrorKind::PermissionDenied, |target, _, backup| {
            fs::rename(target, backup).unwrap();
        });
        assert!(done.is_ok());
        assert!(calls > 1, "{calls}");
        assert_eq!(fs::read(dir.0.join("a.txt")).unwrap(), b"new");
        assert!(temp_files_in(&dir.0).is_empty());

        // The same with an error that is not repeated: the old text is back under its name.
        let (dir, done, _) = swap("swap-half-other", 1, io::ErrorKind::Other, |target, _, backup| {
            fs::rename(target, backup).unwrap();
        });
        assert!(matches!(done, Err(ReplaceFail::WriteInPlace)), "{done:?}");
        assert_eq!(fs::read(dir.0.join("a.txt")).unwrap(), b"old");

        // Deleted by somebody: the new text takes the free name.
        let (dir, done, calls) = swap("swap-deleted", 1, io::ErrorKind::Other, |target, _, _| {
            fs::remove_file(target).unwrap();
        });
        assert!(done.is_ok());
        assert_eq!(calls, 1);
        assert_eq!(fs::read(dir.0.join("a.txt")).unwrap(), b"new");

        // Neither the old nor the new file can get the name.
        let (dir, done, _) = swap("swap-gone", 1, io::ErrorKind::Other, |target, temp, _| {
            fs::remove_file(target).unwrap();
            fs::remove_file(temp).unwrap();
        });
        assert!(matches!(&done, Err(ReplaceFail::Gone(e)) if e.kind() == io::ErrorKind::Other), "{done:?}");
        assert!(!dir.0.join("a.txt").exists());
    }

    #[test]
    fn moving_the_old_file_back_never_replaces_a_newer_one() {
        let dir = TempDir::new("move-back");
        let (backup, target) = (dir.0.join("backup"), dir.0.join("a.txt"));
        fs::write(&backup, "old").unwrap();
        fs::write(&target, "newer").unwrap();
        assert!(move_back(&backup, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"newer");
        fs::remove_file(&target).unwrap();
        move_back(&backup, &target).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"old");
        assert!(!backup.exists());
    }

    #[test]
    fn only_the_named_codes_count_as_done() {
        let (code, codes) = (22, &[5, 22]);
        let failed = |code| Err::<Vec<u8>, _>(io::Error::from_raw_os_error(code));
        assert_eq!(or_default(failed(code), codes).unwrap(), b"");
        assert!(or_default(failed(code), &[]).is_err());
        assert_eq!(or_default(Ok(vec![1]), codes).unwrap(), [1]);
    }

    #[test]
    fn a_name_without_a_folder_is_in_the_current_one_and_a_path_through_a_file_is_an_error() {
        assert_eq!(parent_dir(Path::new("a.txt")).unwrap(), Path::new("."));
        assert_eq!(parent_dir(Path::new("b/a.txt")).unwrap(), Path::new("b"));
        let dir = TempDir::new("through-file");
        fs::write(dir.0.join("file"), "x").unwrap();
        // Windows calls this one "not found".
        #[cfg(unix)]
        assert!(resolve_symlinks(&dir.0.join("file/x")).is_err());
        let (path, meta) = resolve_symlinks(&dir.0.join("missing")).unwrap();
        assert!(path.ends_with("missing") && meta.is_none());
    }

    #[test]
    fn a_new_file_is_not_written_when_the_link_fails_and_takes_another_temporary_name_when_one_is_taken() {
        struct NoLink;
        impl Hooks for NoLink {
            fn hard_link(&mut self, _: &Path, _: &Path) -> io::Result<()> {
                Err(io::ErrorKind::Other.into())
            }
        }
        let dir = TempDir::new("new-link-fails");
        let path = dir.0.join("a.txt");
        assert_eq!(save_new_with(&path, b"new", &mut NoLink).unwrap_err().kind(), io::ErrorKind::Other);
        assert!(!path.exists());
        assert!(temp_files_in(&dir.0).is_empty());

        struct Taken(usize);
        impl Hooks for Taken {
            fn temp_name(&mut self) -> String {
                self.0 += 1;
                format!(".taco-save-1-{}-1.tmp", self.0)
            }
        }
        fs::write(dir.0.join(".taco-save-1-1-1.tmp"), "of another save").unwrap();
        save_new_with(&path, b"new", &mut Taken(0)).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::read(dir.0.join(".taco-save-1-1-1.tmp")).unwrap(), b"of another save");
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_that_differs_is_changed() {
        assert_eq!(super::imp::owner_change((1, 2), (1, 2)), None);
        assert_eq!(super::imp::owner_change((1, 2), (3, 2)), Some((1, !0)));
        assert_eq!(super::imp::owner_change((1, 2), (1, 3)), Some((!0, 2)));
        assert_eq!(super::imp::owner_change((1, 2), (3, 4)), Some((1, 2)));
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn attributes_that_grow_while_they_are_read_are_read_again_and_the_kernels_own_are_left_out() {
        use super::imp::{belongs_to_the_kernel, read_sized};

        let range = || io::Error::from_raw_os_error(libc::ERANGE);
        let mut fills = 0;
        let read = read_sized(|buf| {
            if buf.is_empty() {
                return Ok(4 + fills);
            }
            fills += 1;
            if fills < 3 {
                return Err(range());
            }
            buf[..2].copy_from_slice(b"ab");
            Ok(2)
        });
        assert_eq!((read.unwrap().as_slice(), fills), (&b"ab"[..], 3));

        let always = read_sized(|buf| if buf.is_empty() { Ok(1) } else { Err(range()) });
        assert_eq!(always.unwrap_err().raw_os_error(), Some(libc::ERANGE));
        let mut calls = 0;
        let other = read_sized(|buf| {
            calls += 1;
            if buf.is_empty() { Ok(1) } else { Err(io::Error::from_raw_os_error(libc::EIO)) }
        });
        assert_eq!((other.unwrap_err().raw_os_error(), calls), (Some(libc::EIO), 2));

        for name in ["trusted.overlay", "security.capability", "security.ima", "security.evm"] {
            assert!(belongs_to_the_kernel(name.as_bytes()), "{name}");
        }
        assert!(!belongs_to_the_kernel(b"user.note"));
        assert!(!belongs_to_the_kernel(b"system.posix_acl_access"));
    }
}
