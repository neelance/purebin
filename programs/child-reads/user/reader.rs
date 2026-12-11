//! Prints in.txt of its working directory (inherited from the parent).

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int};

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
    static mut stdout: *mut FILE;
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn perror(s: *const c_char);
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fread(ptr: *mut u8, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fflush(f: *mut FILE) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let f = fopen(c"in.txt".as_ptr(), c"r".as_ptr());
        if f.is_null() {
            perror(c"in.txt".as_ptr());
            return 1;
        }
        let mut buf = [0u8; 64];
        let n = fread(buf.as_mut_ptr(), 1, buf.len() - 1, f);
        buf[n] = 0;
        printf(c"reader: %s".as_ptr(), buf.as_ptr());
        fflush(stdout);
        0
    }
}
