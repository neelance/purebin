//! Minimal static AArch64 Linux program: write a message, exit with code 3.
//! musl's start runs first (`set_tid_address`); then two syscalls.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int, c_void};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { _exit(101) }
}

#[link(name = "c")]
unsafe extern "C" {
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
    fn _exit(status: c_int) -> !;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(_argc: c_int, _argv: *const *const c_char) -> c_int {
    let msg = b"Hello from Linux user space!\n";
    unsafe {
        write(1, msg.as_ptr().cast(), msg.len());
        _exit(3)
    }
}
