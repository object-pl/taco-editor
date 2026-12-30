//! Review point 8 of PR 132: reading a typed recovery code makes no copy of its words. A copy on
//! the heap is freed without being overwritten, so the words would stay in freed memory. This test
//! binary counts the allocations of the thread that reads the code; reading it must make none.
//! The code is invented here.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

use taco_identity::RecoveryCode;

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

/// The allocations `f` makes on this thread.
fn allocations(f: impl FnOnce()) -> usize {
    COUNT.with(|n| n.set(0));
    COUNTING.with(|on| on.set(true));
    f();
    COUNTING.with(|on| on.set(false));
    COUNT.with(|n| n.get())
}

#[test]
fn reading_a_typed_code_copies_no_word() {
    let code = RecoveryCode::from_entropy([7; 16]);
    let group = code.key().id();
    // Upper case, cut words and extra space: the forms a person types.
    let words = code.words();
    let mut typed = String::new();
    for (i, w) in words.iter().enumerate() {
        let w = if i % 2 == 0 { w.to_uppercase() } else { w[..w.len().min(4)].to_owned() };
        typed.push_str(&w);
        typed.push_str("  ");
    }
    let partial: String = typed.split_whitespace().take(5).collect::<Vec<_>>().join(" ");

    let n = allocations(|| {
        let key = RecoveryCode::parse_for(&typed, &group).expect("the typed code is read");
        assert_eq!(key.id(), group);
    });
    assert_eq!(n, 0, "parse_for allocated {n} times");
    let n = allocations(|| {
        let (count, problem) = RecoveryCode::check_partial(&typed, &group);
        assert_eq!((count, problem), (12, None));
    });
    assert_eq!(n, 0, "check_partial allocated {n} times");
    let n = allocations(|| {
        let (count, problem) = RecoveryCode::check_partial(&partial, &group);
        assert_eq!((count, problem), (5, None));
    });
    assert_eq!(n, 0, "check_partial of a code being typed allocated {n} times");
}

#[test]
fn letters_outside_ascii_are_no_word() {
    // The Kelvin sign lowercases to an ASCII k; a word is matched by its ASCII letters only.
    let code = RecoveryCode::from_entropy([1; 16]);
    let group = code.key().id();
    assert_eq!(RecoveryCode::check_partial("\u{212A}ey ", &group), (1, Some(taco_identity::CodeError::UnknownWord(1))));
    assert_eq!(RecoveryCode::check_partial("KEY ", &group), (1, None));
    let typed = code.to_text();
    assert!(RecoveryCode::parse_for(&typed.to_uppercase(), &group).is_ok());
}
