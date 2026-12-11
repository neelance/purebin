//! Writes an empty file and a line, then reads from a pipe whose write end
//! it holds itself: nothing can ever wake it (a deadlock, on purpose).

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
    static mut stdout: *mut FILE;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn printf(format: *const c_char, ...) -> c_int;
    fn fflush(f: *mut FILE) -> c_int;
    fn pipe(fds: *mut c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, n: usize) -> isize;
}

const O_WRONLY: c_int = 0o1;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let fd = open(c"/empty".as_ptr(), O_WRONLY | O_CREAT | O_TRUNC, 0o644);
        close(fd);
        printf(c"waiting forever\n".as_ptr());
        fflush(stdout);
        let mut p = [0 as c_int; 2];
        pipe(p.as_mut_ptr());
        let mut c: c_char = 0;
        read(p[0], (&raw mut c).cast(), 1);
        printf(c"woken?\n".as_ptr());
        0
    }
}
