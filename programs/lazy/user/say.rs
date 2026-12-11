//! Prints argv[1] and exits with argv[2] (0 if not given).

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
    fn puts(s: *const c_char) -> c_int;
    fn atoi(s: *const c_char) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        puts(if argc > 1 { *argv.add(1) } else { c"".as_ptr() });
        if argc > 2 { atoi(*argv.add(2)) } else { 0 }
    }
}
