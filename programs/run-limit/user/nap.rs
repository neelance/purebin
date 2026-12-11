//! Sleeps 20 ms (its thread blocks, so the kernel may start another
//! execution meanwhile), then writes out/<argv[1]> (in its working
//! directory).

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_long, c_uint};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[repr(C)]
struct timespec {
    tv_sec: i64,
    tv_nsec: c_long,
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn snprintf(s: *mut c_char, n: usize, format: *const c_char, ...) -> c_int;
    fn nanosleep(req: *const timespec, rem: *mut timespec) -> c_int;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn write(fd: c_int, buf: *const c_char, n: usize) -> isize;
    fn close(fd: c_int) -> c_int;
}

const O_WRONLY: c_int = 0o1;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        if argc != 2 {
            return 2;
        }
        let nap = timespec {
            tv_sec: 0,
            tv_nsec: 20 * 1000 * 1000,
        };
        nanosleep(&nap, core::ptr::null_mut());
        mkdir(c"out".as_ptr(), 0o755);
        let mut path = [0 as c_char; 64];
        snprintf(
            path.as_mut_ptr(),
            path.len(),
            c"out/%s".as_ptr(),
            *argv.add(1),
        );
        let fd = open(path.as_ptr(), O_WRONLY | O_CREAT | O_TRUNC, 0o644);
        if fd < 0 {
            return 1;
        }
        write(fd, c"done\n".as_ptr(), 5);
        c_int::from(close(fd) != 0)
    }
}
