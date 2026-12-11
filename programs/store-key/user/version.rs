//! The tool "version": the "version" line of /src/package.json, into
//! /result.txt.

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
    fn fgets(s: *mut c_char, n: c_int, f: *mut FILE) -> *mut c_char;
    fn fclose(f: *mut FILE) -> c_int;
    fn fprintf(f: *mut FILE, format: *const c_char, ...) -> c_int;
    fn snprintf(s: *mut c_char, n: usize, format: *const c_char, ...) -> c_int;
    fn strspn(s: *const c_char, accept: *const c_char) -> usize;
    fn strcspn(s: *const c_char, reject: *const c_char) -> usize;
    fn strncmp(a: *const c_char, b: *const c_char, n: usize) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let mut line = [0 as c_char; 1024];
        let mut version = [0 as c_char; 256];
        for (v, &c) in version.iter_mut().zip(b"missing") {
            *v = c as c_char;
        }
        let f = fopen(c"/src/package.json".as_ptr(), c"r".as_ptr());
        while !f.is_null() && !fgets(line.as_mut_ptr(), line.len() as c_int, f).is_null() {
            let mut p = line.as_ptr().add(strspn(line.as_ptr(), c" \t".as_ptr()));
            if strncmp(p, c"\"version\":".as_ptr(), 10) != 0 {
                continue;
            }
            p = p.add(10);
            p = p.add(strspn(p, c" \t".as_ptr()));
            if *p != b'"' as c_char {
                continue;
            }
            p = p.add(1);
            snprintf(
                version.as_mut_ptr(),
                version.len(),
                c"%.*s".as_ptr(),
                strcspn(p, c"\"".as_ptr()) as c_int,
                p,
            );
            break;
        }
        if !f.is_null() {
            fclose(f);
        }
        let out = fopen(c"/result.txt".as_ptr(), c"w".as_ptr());
        fprintf(out, c"npm %s\n".as_ptr(), version.as_ptr());
        fclose(out);
        0
    }
}
