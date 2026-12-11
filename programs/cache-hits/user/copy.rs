//! The cached action: copies /src/in.txt to /copy.txt, after sleeping
//! 50 ms (its run is in flight meanwhile: the kernel is idle and the
//! scheduler takes steps; a sleep under 10 ms isn't idle).

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_void};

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
    fn abort() -> !;
    fn nanosleep(req: *const timespec, rem: *mut timespec) -> c_int;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fread(p: *mut c_void, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fwrite(p: *const c_void, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fclose(f: *mut FILE) -> c_int;
    fn printf(format: *const c_char, ...) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let ms50 = timespec {
            tv_sec: 0,
            tv_nsec: 50 * 1000 * 1000,
        };
        nanosleep(&ms50, core::ptr::null_mut());
        let mut s = [0 as c_char; 256];
        let r#in = fopen(c"/src/in.txt".as_ptr(), c"r".as_ptr());
        let n = fread(s.as_mut_ptr().cast(), 1, s.len(), r#in);
        fclose(r#in);
        let out = fopen(c"/copy.txt".as_ptr(), c"w".as_ptr());
        fwrite(s.as_ptr().cast(), 1, n, out);
        fclose(out);
        printf(c"copied: %.*s".as_ptr(), n as c_int, s.as_ptr());
        0
    }
}
