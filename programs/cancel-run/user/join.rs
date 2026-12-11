//! The tool "join": reads /src/a.txt, says so on stderr, sleeps 500 ms (the
//! harness edits an input meanwhile; long enough for an emulated kernel on a
//! busy host), then reads
//! /src/b.txt and writes both to /out.txt.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long};
use core::ptr::null_mut;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

/// musl's `FILE`, opaque.
#[repr(C)]
struct FILE {
    _private: [u8; 0],
}

#[repr(C)]
struct timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

#[link(name = "c")]
unsafe extern "C" {
    static mut stderr: *mut FILE;
    fn abort() -> !;
    fn fprintf(f: *mut FILE, format: *const c_char, ...) -> c_int;
    fn nanosleep(req: *const timespec, rem: *mut timespec) -> c_int;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fread(ptr: *mut u8, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fwrite(ptr: *const u8, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fclose(f: *mut FILE) -> c_int;
}

unsafe fn slurp(path: *const c_char, s: *mut u8, len: usize) -> usize {
    unsafe {
        let f = fopen(path, c"r".as_ptr());
        let n = fread(s, 1, len, f);
        fclose(f);
        n
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let mut a = [0u8; 64];
        let mut b = [0u8; 64];
        let na = slurp(c"/src/a.txt".as_ptr(), a.as_mut_ptr(), a.len());
        fprintf(stderr, c"read a\n".as_ptr());
        let ms500 = timespec {
            tv_sec: 0,
            tv_nsec: 500 * 1000 * 1000,
        };
        nanosleep(&ms500, null_mut());
        let nb = slurp(c"/src/b.txt".as_ptr(), b.as_mut_ptr(), b.len());
        let out = fopen(c"/out.txt".as_ptr(), c"w".as_ptr());
        fwrite(a.as_ptr(), 1, na, out);
        fwrite(b.as_ptr(), 1, nb, out);
        fclose(out);
        0
    }
}
