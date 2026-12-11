//! Shows what b published (/b/copy.txt).

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_void};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

/// musl's `FILE`, opaque.
#[repr(C)]
struct FILE {
    _private: [u8; 0],
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fread(p: *mut c_void, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fclose(f: *mut FILE) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let mut s = [0 as c_char; 256];
        let f = fopen(c"/b/copy.txt".as_ptr(), c"r".as_ptr());
        let n = fread(s.as_mut_ptr().cast(), 1, s.len(), f);
        fclose(f);
        printf(c"b published: %.*s".as_ptr(), n as c_int, s.as_ptr());
        0
    }
}
