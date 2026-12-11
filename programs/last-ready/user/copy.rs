//! The tool "copy": the file argv[1] to /in.txt; fails (exit 1) if it
//! says "fail".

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
    static mut stderr: *mut FILE;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fread(p: *mut c_void, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fwrite(p: *const c_void, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fputs(s: *const c_char, f: *mut FILE) -> c_int;
    fn fclose(f: *mut FILE) -> c_int;
    fn perror(s: *const c_char);
    fn strstr(haystack: *const c_char, needle: *const c_char) -> *mut c_char;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(_argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        let mut s = [0 as c_char; 4096];
        let f = fopen(*argv.add(1), c"r".as_ptr());
        if f.is_null() {
            perror(*argv.add(1));
            return 2;
        }
        let n = fread(s.as_mut_ptr().cast(), 1, s.len() - 1, f);
        fclose(f);
        s[n] = 0;
        if !strstr(s.as_ptr(), c"fail".as_ptr()).is_null() {
            fputs(c"copy: failing on purpose\n".as_ptr(), stderr);
            return 1;
        }
        let o = fopen(c"/in.txt".as_ptr(), c"w".as_ptr());
        fwrite(s.as_ptr().cast(), 1, n, o);
        fclose(o);
        0
    }
}
