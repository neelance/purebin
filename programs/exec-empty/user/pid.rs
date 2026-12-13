//! Static test program: exits with its pid.

#![no_std]
#![no_main]

use core::ffi::c_int;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn getpid() -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main() -> c_int {
    unsafe { getpid() }
}
