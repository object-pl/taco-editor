//! The recovery code on the command line: shown only on a terminal, typed without echo.
//!
//! `taco-node init` prints the code only when its standard output is a terminal, so that it does
//! not end up in a log or a pipe. Otherwise it needs `--recovery-code-file FILE`, a new file only
//! the owner can read, which the person deletes after writing the words down.
//!
//! `taco-node group remove` reads the code from the terminal with echo off, or all of standard
//! input up to 4 KiB with `--recovery-code-stdin` (scripts and tests), so the file of `init` works
//! as it is: the reader of the code leaves its numbers out. The text is overwritten when it is
//! dropped. Standard input is read through a duplicate of its descriptor, never through
//! `io::stdin()`, whose buffer would keep a copy for the life of the process.

use std::fs::File;
#[cfg(unix)]
use std::fs::OpenOptions;
use std::io::{self, IsTerminal, Write};
use std::path::Path;

use taco_identity::RecoveryCode;
use zeroize::Zeroizing;

/// Whether standard output is a terminal a person reads.
pub fn stdout_is_terminal() -> bool {
    io::stdout().is_terminal()
}

/// The code as the terminal shows it: three lines of four numbered words. It is written straight
/// into one buffer, large enough from the start (twelve entries of at most 14 bytes and three line
/// ends), so no other copy of a word is left on the heap; the buffer is overwritten when dropped.
pub fn show(code: &RecoveryCode) -> Zeroizing<String> {
    use std::fmt::Write as _;
    let mut out = Zeroizing::new(String::with_capacity(192));
    for (i, word) in code.words().iter().enumerate() {
        let _ = write!(out, "{:>2}. {word:<10}", i + 1);
        if i % 4 == 3 {
            out.push('\n');
        }
    }
    out
}

/// Makes the new file for the code, which only the owner can read (mode 0600). `init` calls it
/// before it makes the group, so that a file that cannot be made leaves no group whose code nobody
/// saw. Fails when the file exists, also as a link.
#[cfg(unix)]
pub fn create_code_file(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
}

/// On Windows a new file takes the permissions of its folder, which other accounts may read, and
/// this build sets no owner-only access list; the code is shown on a terminal only.
#[cfg(not(unix))]
pub fn create_code_file(path: &Path) -> io::Result<File> {
    Err(io::Error::other(format!(
        "{}: this system gets the recovery code on a terminal only, since a new file here may be readable by other \
         accounts; run init on a terminal",
        path.display()
    )))
}

/// Writes the code to the file `create_code_file` made.
pub fn write_code(file: &mut File, code: &RecoveryCode) -> io::Result<()> {
    file.write_all(show(code).as_bytes())?;
    file.sync_all()
}

/// The most `--recovery-code-stdin` reads: the file of `init` takes about 170 bytes.
pub const MAX_CODE_INPUT: usize = 4096;

/// All of standard input up to its end, for `--recovery-code-stdin`: a code typed on one line, or
/// the file `init` wrote, numbers and lines as they are. At most [`MAX_CODE_INPUT`] bytes, read
/// into one buffer that never grows and is overwritten when dropped.
pub fn read_code_stdin() -> io::Result<Zeroizing<String>> {
    read_code_from(stdin_file()?)
}

/// Standard input as a file of its own: a duplicate of descriptor 0 (of the standard input handle
/// on Windows), read with no buffer between it and the caller's. `io::stdin()` is never called, since
/// it reads through a buffer of 8 KiB that lives as long as the process and is never overwritten.
#[cfg(unix)]
fn stdin_file() -> io::Result<File> {
    use std::os::fd::BorrowedFd;
    // SAFETY: descriptor 0 stays open for the life of the process; it is borrowed only to duplicate it.
    let fd = unsafe { BorrowedFd::borrow_raw(0) };
    Ok(File::from(fd.try_clone_to_owned()?))
}

#[cfg(windows)]
fn stdin_file() -> io::Result<File> {
    use std::os::windows::io::BorrowedHandle;
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE};
    // SAFETY: GetStdHandle returns the standard input handle of this process, which stays open for its
    // life; it is borrowed only to duplicate it.
    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::other("this process has no standard input"));
    }
    // SAFETY: the handle checked above is open for the life of the process; it is only duplicated.
    let borrowed = unsafe { BorrowedHandle::borrow_raw(handle) };
    Ok(File::from(borrowed.try_clone_to_owned()?))
}

#[cfg(not(any(unix, windows)))]
fn stdin_file() -> io::Result<File> {
    Err(io::Error::other("this system cannot read the recovery code from standard input"))
}

fn read_code_from(input: impl io::Read) -> io::Result<Zeroizing<String>> {
    use std::io::Read as _;
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_CODE_INPUT + 64));
    input.take(MAX_CODE_INPUT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_CODE_INPUT {
        return Err(io::Error::other("the recovery code on standard input is longer than 4 KiB"));
    }
    into_text(bytes)
}

/// One line of standard input, at most [`MAX_CODE_INPUT`] bytes, overwritten when dropped. It is read
/// a byte at a time from [`stdin_file`], so nothing after the line is taken from the input and no
/// other buffer holds it; a terminal gives the line in one read anyway.
pub fn read_line_stdin() -> io::Result<Zeroizing<String>> {
    use std::io::Read as _;
    let mut input = stdin_file()?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(MAX_CODE_INPUT));
    let mut byte = Zeroizing::new([0u8; 1]);
    while bytes.len() < MAX_CODE_INPUT && input.read(&mut *byte)? == 1 {
        bytes.push(byte[0]);
        if byte[0] == b'\n' {
            break;
        }
    }
    into_text(bytes)
}

/// The bytes as text, with no copy left: the vector becomes the string, or is overwritten.
fn into_text(mut bytes: Zeroizing<Vec<u8>>) -> io::Result<Zeroizing<String>> {
    match String::from_utf8(std::mem::take(&mut *bytes)) {
        Ok(text) => Ok(Zeroizing::new(text)),
        Err(e) => {
            drop(Zeroizing::new(e.into_bytes()));
            Err(io::Error::other("the recovery code on standard input is not UTF-8 text"))
        }
    }
}

/// Reads a line from the terminal with echo off. Fails when standard input is not a terminal.
pub fn read_hidden(prompt: &str) -> io::Result<Zeroizing<String>> {
    if !stdin_file()?.is_terminal() {
        return Err(io::Error::other(
            "the recovery code is typed on a terminal; a script gives it with --recovery-code-stdin",
        ));
    }
    eprint!("{prompt}");
    io::stderr().flush()?;
    let restore = EchoOff::new()?;
    let line = read_line_stdin();
    drop(restore);
    eprintln!();
    line
}

/// Echo of the terminal off until dropped.
struct EchoOff {
    #[cfg(unix)]
    saved: libc::termios,
    #[cfg(windows)]
    saved: u32,
}

#[cfg(unix)]
impl EchoOff {
    fn new() -> io::Result<Self> {
        // SAFETY: tcgetattr and tcsetattr on the standard input descriptor with a termios this
        // function owns; the descriptor stays open for the life of the process.
        unsafe {
            let mut term: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(libc::STDIN_FILENO, &mut term) != 0 {
                return Err(io::Error::last_os_error());
            }
            let saved = term;
            term.c_lflag &= !libc::ECHO;
            term.c_lflag |= libc::ECHONL;
            if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &term) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { saved })
        }
    }
}

#[cfg(unix)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        // SAFETY: restores the settings read in `new` on the same descriptor.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &self.saved);
        }
    }
}

#[cfg(windows)]
impl EchoOff {
    fn new() -> io::Result<Self> {
        use windows_sys::Win32::System::Console::{
            ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
        };
        // SAFETY: console calls on the standard input handle of this process.
        unsafe {
            let handle = GetStdHandle(STD_INPUT_HANDLE);
            let mut mode = 0u32;
            if GetConsoleMode(handle, &mut mode) == 0 {
                return Err(io::Error::last_os_error());
            }
            if SetConsoleMode(handle, mode & !ENABLE_ECHO_INPUT) == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { saved: mode })
        }
    }
}

#[cfg(windows)]
impl Drop for EchoOff {
    fn drop(&mut self) {
        use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode};
        // SAFETY: restores the mode read in `new` on the same handle.
        unsafe {
            SetConsoleMode(GetStdHandle(STD_INPUT_HANDLE), self.saved);
        }
    }
}

#[cfg(not(any(unix, windows)))]
impl EchoOff {
    fn new() -> io::Result<Self> {
        Err(io::Error::other("this system cannot hide what is typed; use --recovery-code-stdin"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Point 10: standard input is read to its end, lines and all, up to 4 KiB.
    #[test]
    fn the_code_on_standard_input_is_read_whole_up_to_4_kib() {
        let code = RecoveryCode::from_entropy([9; 16]);
        let shown = show(&code);
        let read = read_code_from(shown.as_bytes()).unwrap();
        assert_eq!(read.as_str(), shown.as_str());
        assert_eq!(RecoveryCode::parse(&read).unwrap().key().id(), code.key().id());
        let long = vec![b' '; MAX_CODE_INPUT + 1];
        assert!(read_code_from(&long[..]).unwrap_err().to_string().contains("4 KiB"));
        assert_eq!(read_code_from(&vec![b'a'; MAX_CODE_INPUT][..]).unwrap().len(), MAX_CODE_INPUT);
        assert!(read_code_from(&[0xff, 0xfe][..]).is_err());
    }

    #[test]
    fn the_code_is_shown_numbered_and_written_to_a_private_file_once() {
        let code = RecoveryCode::from_entropy([0; 16]);
        let shown = show(&code);
        assert!(shown.starts_with(" 1. abandon"), "{}", shown.as_str());
        assert!(shown.contains("12. about"));
        assert_eq!(shown.lines().count(), 3);
        let dir = std::env::temp_dir().join(format!("taco-node-code-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("code.txt");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            write_code(&mut create_code_file(&file).unwrap(), &code).unwrap();
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), shown.as_str());
            // Point 10: the file, numbers and all, reads back as the same code.
            let back = RecoveryCode::parse(&std::fs::read_to_string(&file).unwrap()).expect("the file reads back");
            assert_eq!(back.key().id(), code.key().id());
            assert!(create_code_file(&file).is_err(), "an existing file is not overwritten");
            let link = dir.join("link.txt");
            std::os::unix::fs::symlink(dir.join("elsewhere.txt"), &link).unwrap();
            assert!(create_code_file(&link).is_err(), "a link is not followed");
            assert!(!dir.join("elsewhere.txt").exists());
        }
        #[cfg(not(unix))]
        assert!(create_code_file(&file).is_err(), "refused where the file cannot be made private");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
