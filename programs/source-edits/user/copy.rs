//! The tool "copy": the file argv[1] to /copy.txt.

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
    fn fwrite(p: *const c_void, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fclose(f: *mut FILE) -> c_int;
    fn perror(s: *const c_char);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(_argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        let mut s = [0u8; 4096];
        let f = fopen(*argv.add(1), c"r".as_ptr());
        if f.is_null() {
            perror(*argv.add(1));
            return 2;
        }
        let n = fread(s.as_mut_ptr().cast(), 1, s.len(), f);
        fclose(f);
        let o = fopen(c"/copy.txt".as_ptr(), c"w".as_ptr());
        fwrite(s.as_ptr().cast(), 1, n, o);
        fclose(o);
        0
    }
}
