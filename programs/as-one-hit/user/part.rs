//! Copies /src/part.txt (its input) to /outside.txt, then writes
//! /out/big.bin (1.5 MiB: byte i is i % 251), the same for every input.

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
    fn read(fd: c_int, buf: *mut u8, count: usize) -> isize;
    fn write(fd: c_int, buf: *const u8, count: usize) -> isize;
    fn close(fd: c_int) -> c_int;
    fn mkdir(path: *const c_char, mode: c_uint) -> c_int;
}

const O_RDONLY: c_int = 0;
const O_WRONLY: c_int = 0o1;
const O_CREAT: c_int = 0o100;
const O_TRUNC: c_int = 0o1000;

const BIG: usize = 1536 << 10;
static mut BIG_BUF: [u8; BIG] = [0; BIG];

/// Writes a new file; false if it can't.
unsafe fn create(path: *const c_char, bytes: *const u8, len: usize) -> bool {
    unsafe {
        let fd = open(path, O_WRONLY | O_CREAT | O_TRUNC, 0o644 as c_uint);
        fd >= 0 && write(fd, bytes, len) == len as isize && close(fd) == 0
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe {
        let mut text = [0u8; 64];
        let fd = open(c"/src/part.txt".as_ptr(), O_RDONLY);
        let len = read(fd, text.as_mut_ptr(), text.len());
        if fd < 0 || len < 0 || close(fd) < 0 {
            return 1;
        }
        let big = (&raw mut BIG_BUF).cast::<u8>();
        for i in 0..BIG {
            *big.add(i) = (i % 251) as u8;
        }
        if !create(c"/outside.txt".as_ptr(), text.as_ptr(), len as usize)
            || mkdir(c"/out".as_ptr(), 0o755) < 0
            || !create(c"/out/big.bin".as_ptr(), big, BIG)
        {
            return 1;
        }
        0
    }
}
