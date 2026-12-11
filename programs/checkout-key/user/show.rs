//! The tool "show": the first lines of /src/README and
//! /src/CONTRIBUTING.md ("missing" if absent), into /result.txt.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[repr(C)]
struct FILE {
    _private: [u8; 0],
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fgets(s: *mut c_char, n: c_int, f: *mut FILE) -> *mut c_char;
    fn fprintf(f: *mut FILE, format: *const c_char, ...) -> c_int;
    fn fclose(f: *mut FILE) -> c_int;
    fn strcspn(s: *const c_char, reject: *const c_char) -> usize;
}

unsafe fn first_line(path: *const c_char, buf: *mut c_char, len: c_int) -> *const c_char {
    unsafe {
        let f = fopen(path, c"r".as_ptr());
        if f.is_null() {
            return c"missing".as_ptr();
        }
        if fgets(buf, len, f).is_null() {
            *buf = 0;
        }
        fclose(f);
        *buf.add(strcspn(buf, c"\n".as_ptr())) = 0;
        buf
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    let mut a = [0 as c_char; 256];
    let mut b = [0 as c_char; 256];
    unsafe {
        let out = fopen(c"/result.txt".as_ptr(), c"w".as_ptr());
        fprintf(
            out,
            c"README: %s\n".as_ptr(),
            first_line(c"/src/README".as_ptr(), a.as_mut_ptr(), a.len() as c_int),
        );
        fprintf(
            out,
            c"CONTRIBUTING.md: %s\n".as_ptr(),
            first_line(
                c"/src/CONTRIBUTING.md".as_ptr(),
                b.as_mut_ptr(),
                b.len() as c_int,
            ),
        );
        fclose(out);
        0
    }
}
