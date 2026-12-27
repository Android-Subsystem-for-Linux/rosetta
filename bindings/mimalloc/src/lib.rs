//! Shared dynamic-library `mimalloc` allocator adapter for host Rust binaries.
#![no_std]

use core::alloc::{GlobalAlloc, Layout};
use core::ffi::c_void;

// GNU ld drops `--as-needed` libraries named before their first user; binding the library to this
// block makes rustc emit `-lmimalloc` after every rlib that references these symbols.
#[link(name = "mimalloc")]
unsafe extern "C" {
    fn mi_malloc_aligned(size: usize, alignment: usize) -> *mut c_void;
    fn mi_zalloc_aligned(size: usize, alignment: usize) -> *mut c_void;
    fn mi_realloc_aligned(p: *mut c_void, newsize: usize, alignment: usize) -> *mut c_void;
    fn mi_free_sized_aligned(p: *mut c_void, size: usize, alignment: usize);
    fn mi_collect(force: bool);
}

/// Process-shared `mimalloc` global allocator dynamically linked against `libmimalloc`.
pub struct MiMalloc;

// SAFETY: `mi_malloc_aligned`, `mi_zalloc_aligned`, `mi_realloc_aligned`, and `mi_free_sized_aligned`
// satisfy Rust's `GlobalAlloc` layout, alignment, null-pointer, and thread-safety contracts.
unsafe impl GlobalAlloc for MiMalloc {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::alloc` non-zero size and power-of-two alignment.
        unsafe { mi_malloc_aligned(layout.size(), layout.align()).cast() }
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::alloc_zeroed` non-zero size and power-of-two alignment.
        unsafe { mi_zalloc_aligned(layout.size(), layout.align()).cast() }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Caller upholds `GlobalAlloc::dealloc` ownership of `ptr` with matching `layout`.
        unsafe { mi_free_sized_aligned(ptr.cast(), layout.size(), layout.align()) };
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: Caller upholds `GlobalAlloc::realloc` preconditions for `ptr`, `layout`, and `new_size`.
        unsafe { mi_realloc_aligned(ptr.cast(), new_size, layout.align()).cast() }
    }
}

/// Reclaims idle pages in the calling thread's mimalloc heap and returns free segments to the OS.
#[inline]
pub fn collect(force: bool) {
    // SAFETY: `mi_collect` is safe and reentrant on any thread.
    unsafe { mi_collect(force) };
}
