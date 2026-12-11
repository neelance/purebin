//! With the argument "crash", a null write: the process is killed by
//! SIGSEGV. Without, it exits 0.

#![no_std]
#![no_main]

use core::arch::asm;
use core::ffi::{c_char, c_int};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn strcmp(a: *const c_char, b: *const c_char) -> c_int;
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        if argc > 1 && strcmp(*argv.add(1), c"crash".as_ptr()) == 0 {
            // A store to address 0 (in asm: Rust would call it undefined).
            #[cfg(target_arch = "aarch64")]
            asm!("str {v:w}, [{p}]", p = in(reg) 0usize, v = in(reg) 1u32);
            #[cfg(target_arch = "x86_64")]
            asm!("mov dword ptr [{p}], {v:e}", p = in(reg) 0usize, v = in(reg) 1u32);
        }
        0
    }
}
