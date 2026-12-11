//! The tool "echo": its argument into /said.txt.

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
    fn abort() -> !;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fprintf(f: *mut FILE, format: *const c_char, ...) -> c_int;
    fn fclose(f: *mut FILE) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        let out = fopen(c"/said.txt".as_ptr(), c"w".as_ptr());
        fprintf(
            out,
            c"%s\n".as_ptr(),
            if argc > 1 { *argv.add(1) } else { c"".as_ptr() },
        );
        fclose(out);
        0
    }
}
