//! Prints its arguments, an environment variable and whether its parent
//! is the one that started it, then exits with 3.

#![no_std]
#![no_main]

use core::ffi::{c_char, c_int};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn printf(format: *const c_char, ...) -> c_int;
    fn getenv(name: *const c_char) -> *const c_char;
    fn getpid() -> c_int;
    fn getppid() -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        printf(
            c"child %d of %d: %s, GREETING=%s\n".as_ptr(),
            getpid(),
            getppid(),
            if argc > 1 {
                *argv.add(1)
            } else {
                c"-".as_ptr()
            },
            getenv(c"GREETING".as_ptr()),
        );
        3
    }
}
