//! Prints what /made/made.txt says (the failed run's output, which it
//! should never get to see).

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_void};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[repr(C)]
struct FILE {
    _opaque: [u8; 0],
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fread(p: *mut c_void, size: usize, n: usize, f: *mut FILE) -> usize;
    fn printf(format: *const c_char, ...) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let mut s = [0u8; 64];
        let f = fopen(c"/made/made.txt".as_ptr(), c"r".as_ptr());
        let n = if f.is_null() {
            0
        } else {
            fread(s.as_mut_ptr().cast(), 1, s.len(), f)
        };
        printf(c"show started: %.*s".as_ptr(), n as c_int, s.as_ptr());
        0
    }
}
