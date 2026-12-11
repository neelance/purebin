//! Writes 1 MiB to /tmp/big, more than its file system may hold: the
//! kernel aborts it (it never sees the error).

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_uint, c_void};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn perror(s: *const c_char);
    fn memset(p: *mut c_void, c: c_int, n: usize) -> *mut c_void;
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn write(fd: c_int, buf: *const c_void, n: usize) -> isize;
}

const O_WRONLY: c_int = 1;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;

const BUF_SIZE: usize = 64 << 10;
static mut BUF: [u8; BUF_SIZE] = [0; BUF_SIZE];

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let buf = (&raw mut BUF).cast::<c_void>();
        memset(buf, b'x' as c_int, BUF_SIZE);
        let fd = open(
            c"/tmp/big".as_ptr(),
            O_CREAT | O_WRONLY | O_TRUNC,
            0o644 as c_uint,
        );
        if fd < 0 {
            perror(c"open".as_ptr());
            return 1;
        }
        for _ in 0..16 {
            if write(fd, buf, BUF_SIZE) != BUF_SIZE as isize {
                perror(c"write".as_ptr());
                return 2;
            }
        }
        printf(c"writer: wrote it all\n".as_ptr());
        0
    }
}
