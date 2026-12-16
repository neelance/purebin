//! Prints files of the mounted tree, a file mounted and an empty directory
//! mounted, then reads /src/a.txt twice with an edit of the source in
//! between: the harness edits it in this program's
//! unlinkat of /edit-the-source, and the run keeps the tree it was given.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int};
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

#[link(name = "c")]
unsafe extern "C" {
    static mut stdout: *mut FILE;
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn setvbuf(f: *mut FILE, buf: *mut c_char, mode: c_int, size: usize) -> c_int;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fread(ptr: *mut u8, size: usize, n: usize, f: *mut FILE) -> usize;
    fn ferror(f: *mut FILE) -> c_int;
    fn fclose(f: *mut FILE) -> c_int;
    fn unlink(path: *const c_char) -> c_int;
}

const _IONBF: c_int = 2;

unsafe fn show(p: *const c_char) {
    unsafe {
        let mut s = [0u8; 256];
        let f = fopen(p, c"r".as_ptr());
        if f.is_null() {
            printf(c"%s: missing\n".as_ptr(), p);
            return;
        }
        let n = fread(s.as_mut_ptr(), 1, s.len(), f);
        let failed = ferror(f) != 0;
        fclose(f);
        if failed {
            printf(c"%s: a directory\n".as_ptr(), p);
            return;
        }
        printf(c"%s: %.*s".as_ptr(), p, n as c_int, s.as_ptr());
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        setvbuf(stdout, null_mut(), _IONBF, 0); // in order with the harness's prints
        let paths = [
            c"/data/src/a.txt",
            c"/data/src/b.txt",
            c"/data/link",
            c"/data/src/c.txt",
            c"/one.txt",
            c"/none",
        ];
        for p in paths {
            show(p.as_ptr());
        }
        show(c"/src/a.txt".as_ptr());
        unlink(c"/edit-the-source".as_ptr());
        show(c"/src/a.txt".as_ptr());
        0
    }
}
