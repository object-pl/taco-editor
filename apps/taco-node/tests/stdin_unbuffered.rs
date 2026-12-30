//! Review 3 of PR 132, point 17: the code read from standard input leaves no copy in the 8 KiB
//! buffer the standard library keeps for standard input, which nothing overwrites. This binary has
//! one test, which puts a pipe on descriptor 0 of its own process; the code is invented here.
#![cfg(unix)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use taco_identity::RecoveryCode;
use taco_node_runner::secret_input;

struct Counting;

static ON: AtomicBool = AtomicBool::new(false);
static LARGE: AtomicUsize = AtomicUsize::new(0);

// SAFETY: every call goes to the system allocator unchanged; the counter is an atomic.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if ON.load(Ordering::Relaxed) && layout.size() >= 8 * 1024 {
            LARGE.fetch_add(1, Ordering::Relaxed);
        }
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

#[test]
fn standard_input_is_read_without_the_buffer_of_the_standard_library() {
    let code = RecoveryCode::from_entropy([4; 16]);
    let shown = secret_input::show(&code);
    let (reader, mut writer) = std::io::pipe().unwrap();
    // SAFETY: dup2 onto descriptor 0 of this process, which only this test reads.
    assert!(unsafe { libc::dup2(reader.as_raw_fd(), 0) } == 0);
    drop(reader);
    writer.write_all(b"yes\n").unwrap();
    writer.write_all(shown.as_bytes()).unwrap();
    drop(writer);

    ON.store(true, Ordering::Relaxed);
    // A line is read up to its end and no further, so what follows stays in the pipe for the code.
    let line = secret_input::read_line_stdin().unwrap();
    let text = secret_input::read_code_stdin().unwrap();
    ON.store(false, Ordering::Relaxed);
    assert_eq!(line.as_str(), "yes\n");
    assert_eq!(text.as_str(), shown.as_str(), "the rest of the input was not taken into another buffer");
    assert_eq!(RecoveryCode::parse(&text).unwrap().key().id(), code.key().id());
    assert_eq!(LARGE.load(Ordering::Relaxed), 0, "no buffer of 8 KiB was made for standard input");
}
