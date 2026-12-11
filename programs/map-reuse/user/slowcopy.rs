//! slowcopy <label> <ms> <src> <dst>: sleeps <ms> milliseconds (the run is
//! in flight meanwhile: the scheduler takes steps), then copies <src> to
//! <dst>. <label> only orders the runs (the map keeps its jobs sorted
//! by their arguments).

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
    fn atol(s: *const c_char) -> c_long;
    fn nanosleep(req: *const timespec, rem: *mut timespec) -> c_int;
    fn fopen(path: *const c_char, mode: *const c_char) -> *mut FILE;
    fn fread(ptr: *mut u8, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fwrite(ptr: *const u8, size: usize, n: usize, f: *mut FILE) -> usize;
    fn fclose(f: *mut FILE) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        if argc != 5 {
            fprintf(
                stderr,
                c"usage: slowcopy <label> <ms> <src> <dst>\n".as_ptr(),
            );
            return 2;
        }
        let ms = atol(*argv.add(2));
        let t = timespec {
            tv_sec: ms / 1000,
            tv_nsec: (ms % 1000) * 1000 * 1000,
        };
        nanosleep(&t, null_mut());
        let mut s = [0u8; 256];
        let r#in = fopen(*argv.add(3), c"r".as_ptr());
        if r#in.is_null() {
            return 1;
        }
        let n = fread(s.as_mut_ptr(), 1, s.len(), r#in);
        fclose(r#in);
        let out = fopen(*argv.add(4), c"w".as_ptr());
        if out.is_null() {
            return 1;
        }
        fwrite(s.as_ptr(), 1, n, out);
        fclose(out);
        0
    }
}
