//! Review point 8 of PR 132: `taco-node init` lays out the recovery code for the terminal and the
//! code file in one buffer that is overwritten when dropped, with no other copy of a word on the
//! heap. This test binary counts the allocations of the thread that lays the code out. The code is
//! invented here.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use taco_identity::RecoveryCode;
use taco_node_runner::secret_input;

struct Counting;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static COUNT: Cell<usize> = const { Cell::new(0) };
}

fn note() {
    let _ = COUNTING.try_with(|on| {
        if on.get() {
            let _ = COUNT.try_with(|n| n.set(n.get() + 1));
        }
    });
}

// SAFETY: every call goes to the system allocator unchanged; the counter only reads and writes
// thread-local cells that need no allocation.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note();
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting;

#[test]
fn the_code_is_laid_out_in_one_buffer() {
    let code = RecoveryCode::from_entropy([3; 16]);
    COUNT.with(|n| n.set(0));
    COUNTING.with(|on| on.set(true));
    let shown = secret_input::show(&code);
    COUNTING.with(|on| on.set(false));
    let n = COUNT.with(|n| n.get());
    assert_eq!(n, 1, "show allocated {n} times: the one buffer, never grown, is all");
    assert_eq!(shown.lines().count(), 3);
    for word in code.words() {
        assert!(shown.contains(word));
    }
}
