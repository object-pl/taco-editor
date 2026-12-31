//! What a save does through the Windows API. Nothing here is compiled on another system, so the
//! mutation tests, which run on Linux, leave out this one file (`scripts/mutants-pr.sh`). Whatever
//! can be tested elsewhere belongs in the module above.
#![cfg(windows)]

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

use super::{
    Hooks, ReplaceFail, finish_in_place, is_protected, kept_temp_error, next_temp_name, parent_dir,
    remove_with_retries, swap_with_backup, target_known_present, with_protection, with_retries,
};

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

/// One save of a file at a time: `ReplaceFileW` takes the old file away before the new one has
/// its name, and another save that looks in between finds no file or a busy one.
pub(super) fn lock_for(path: &Path) -> std::sync::MutexGuard<'static, ()> {
    use std::hash::{DefaultHasher, Hash, Hasher};
    use std::sync::{Mutex, PoisonError};

    // Several, so that a slow network drive does not hold up every other file.
    static LOCKS: [Mutex<()>; 64] = [const { Mutex::new(()) }; 64];
    let mut hasher = DefaultHasher::new();
    path.hash(&mut hasher);
    LOCKS[(hasher.finish() % 64) as usize].lock().unwrap_or_else(PoisonError::into_inner)
}

/// The access list of `path` as a security descriptor; `None` on a file system without them.
/// The buffer is of `u64` because the descriptor has to be aligned.
pub(super) fn read_security(path: &Path) -> io::Result<Option<Vec<u64>>> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED};
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, GetFileSecurityW};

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
            return Ok(Some(buf));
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

/// Sets exactly this list; unlike `SetNamedSecurityInfoW` it adds nothing from the folder.
pub(super) fn write_security(path: &Path, security: &[u64]) -> io::Result<()> {
    use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, SetFileSecurityW};

    let path_w = to_wide(path);
    // SAFETY: path_w is NUL-terminated and security holds a whole descriptor.
    let ok =
        unsafe { SetFileSecurityW(path_w.as_ptr(), DACL_SECURITY_INFORMATION, security.as_ptr().cast_mut().cast()) };
    if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

/// `ReplaceFileW` gives the new file the target's list and then adds the folder's entries, so a
/// file moved here from a private folder would open to the folder's readers. A protected list
/// it leaves alone. Returns the list to put back after the swap, if it was not protected.
pub(super) fn protect_for_swap(target: &Path) -> io::Result<Option<Vec<u64>>> {
    let Some(security) = read_security(target)? else { return Ok(None) };
    if is_protected(&security) {
        return Ok(None);
    }
    let before = with_protection(&security, false);
    match write_security(target, &with_protection(&security, true)) {
        Ok(()) => Ok(Some(before)),
        // Somebody else's file: its list may not be changed. No need to, when the folder adds nobody.
        // The swapped file belongs to who saves it, so putting the list back works then.
        Err(_) if same_as_a_new_file(target, &security)? => Ok(Some(before)),
        Err(e) => Err(e),
    }
}

/// Whether a new file in the folder of `target` gets the same entries as `security` has.
fn same_as_a_new_file(target: &Path, security: &[u64]) -> io::Result<bool> {
    let probe = target.with_file_name(next_temp_name());
    OpenOptions::new().write(true).create_new(true).open(&probe)?;
    let fresh = read_security(&probe);
    remove_with_retries(&probe);
    // The control words may differ, for one in the mark that the entries came from the folder.
    let entries = |list: &[u64]| (list[0] >> 32, list[1..].to_vec());
    Ok(fresh?.is_some_and(|fresh| entries(&fresh) == entries(security)))
}

/// Creates a new file that has the access list `security` from its first moment.
pub(super) fn create_new_secured(path: &Path, security: &[u64]) -> io::Result<File> {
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

pub(super) fn has_multiple_links(file: &File, _meta: &fs::Metadata) -> io::Result<bool> {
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

pub(super) fn swap_into_place(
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

    let swapped = match protect_for_swap(target) {
        Ok(before) => {
            let swapped = swap_with_backup(temp_path, target, hooks);
            if let Some(before) = before {
                // When this fails the same people have access; the list is only cut off.
                let _ = write_security(target, &before);
            }
            swapped
        }
        // Another program just took the old file away; the temporary file has its list.
        Err(_) if !target_known_present(target) => swap_with_backup(temp_path, target, hooks),
        // Swapped, the file would open to more people. Written into, it keeps its list.
        Err(_) => Err(ReplaceFail::WriteInPlace),
    };
    match swapped {
        Ok(()) => Ok(()),
        Err(ReplaceFail::Gone(e)) => Err(kept_temp_error(e, temp_path)),
        Err(ReplaceFail::DiskFull(e)) => {
            let _ = fs::remove_file(temp_path);
            Err(e)
        }
        Err(ReplaceFail::WriteInPlace) => {
            let mut opened = None;
            let done = with_retries(|| {
                opened = Some(OpenOptions::new().write(true).open(target)?);
                Ok(())
            });
            match (done, opened) {
                (Ok(()), Some(mut f)) => finish_in_place(&mut f, contents, temp_path, hooks),
                (Err(e), _) => Err(kept_temp_error(e, temp_path)),
                (Ok(()), None) => unreachable!("opened without an error"),
            }
        }
    }
}

pub(super) fn to_wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    // `canonicalize` gives the long form of the folder. Without it the calls stop at 260 characters.
    let long = parent_dir(path)
        .and_then(fs::canonicalize)
        .ok()
        .and_then(|dir| path.file_name().map(|name| dir.join(name)))
        .unwrap_or_else(|| path.to_path_buf());
    long.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

/// `ReplaceFileW` keeps the access list, the attributes and the other streams of the target.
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

/// A rename that leaves a file alone that got the name meanwhile: it is a newer save.
pub(crate) fn move_back(backup: &Path, target: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    let (from, to) = (to_wide(backup), to_wide(target));
    // SAFETY: both names are NUL-terminated UTF-16 strings that outlive the call.
    let ok = unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) };
    if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

pub(super) fn symlink_loop_error() -> io::Error {
    io::Error::other("too many levels of symbolic links")
}
