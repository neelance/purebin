//! `start PROGRAM ARGS...` execs the program, and says so if it can't.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int};
use core::ptr;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn execve(path: *const c_char, argv: *const *const c_char, envp: *const *const c_char)
    -> c_int;
    fn perror(text: *const c_char);
}

#[unsafe(no_mangle)]
extern "C" fn main(_argc: c_int, argv: *const *const c_char) -> c_int {
    let none: *const c_char = ptr::null();
    unsafe {
        let args = argv.add(1);
        execve(*args, args, &none);
        perror(*args);
    }
    1
}
