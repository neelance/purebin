//! A run that changes its input at / in every way: appends to /a.txt,
//! deletes /b.txt, makes an empty directory and a file in /tmp, and
//! writes its result into /out.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_uint};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn write(fd: c_int, buf: *const c_char, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn strlen(s: *const c_char) -> usize;
    fn unlink(path: *const c_char) -> c_int;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
}

const O_WRONLY: c_int = 0o1;
const O_CREAT: c_int = 0o100;
const O_APPEND: c_int = 0o2000;

unsafe fn put(path: *const c_char, flags: c_int, s: *const c_char) {
    unsafe {
        let fd = open(path, flags, 0o644 as c_uint);
        write(fd, s, strlen(s));
        close(fd);
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        put(
            c"/a.txt".as_ptr(),
            O_WRONLY | O_APPEND,
            c"and more\n".as_ptr(),
        );
        unlink(c"/b.txt".as_ptr());
        mkdir(c"/empty".as_ptr(), 0o755);
        put(
            c"/tmp/scratch.txt".as_ptr(),
            O_WRONLY | O_CREAT,
            c"scratch\n".as_ptr(),
        );
        put(
            c"/out/result.txt".as_ptr(),
            O_WRONLY | O_CREAT,
            c"result\n".as_ptr(),
        );
        0
    }
}
