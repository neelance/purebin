//! Writes 20 KiB to /data, a link /link to it and a copy of
//! /in/n to /n, and exits: a tool's run, executed again whenever the
//! harness changes /in/n.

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
    fn open(path: *const c_char, flags: c_int, ...) -> c_int;
    fn read(fd: c_int, buf: *mut u8, count: usize) -> isize;
    fn write(fd: c_int, buf: *const u8, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn memset(p: *mut c_void, c: c_int, n: usize) -> *mut c_void;
    fn symlink(target: *const c_char, path: *const c_char) -> c_int;
}

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 0o1;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;

const BUF: usize = 20 << 10;
static mut BUF_: [u8; BUF] = [0; BUF];

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let buf = (&raw mut BUF_).cast::<u8>();
        let mut n = [0u8; 16];
        let r#in = open(c"/in/n".as_ptr(), O_RDONLY);
        if r#in < 0 {
            return 5;
        }
        let len = read(r#in, n.as_mut_ptr(), n.len());
        if len < 0 || close(r#in) != 0 {
            return 6;
        }
        let copy = open(
            c"/n".as_ptr(),
            O_WRONLY | O_CREAT | O_TRUNC,
            0o644 as c_uint,
        );
        if copy < 0 || write(copy, n.as_ptr(), len as usize) != len || close(copy) != 0 {
            return 7;
        }
        memset(buf.cast(), c_int::from(b'x'), BUF);
        let fd = open(
            c"/data".as_ptr(),
            O_WRONLY | O_CREAT | O_TRUNC,
            0o644 as c_uint,
        );
        if fd < 0 {
            return 1;
        }
        if write(fd, buf, BUF) != BUF as isize {
            return 2;
        }
        if close(fd) != 0 {
            return 3;
        }
        if symlink(c"data".as_ptr(), c"/link".as_ptr()) == 0 {
            0
        } else {
            4
        }
    }
}
