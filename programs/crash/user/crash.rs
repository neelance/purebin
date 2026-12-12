//! With the argument "crash", a null write: the process is killed by
//! SIGSEGV. With "sp0", a SIGUSR1 handler, then the stack pointer near 0
//! and SIGUSR1 raised: no frame fits below it, so it's killed by SIGSEGV.
//! With "ctid", a misaligned clear-child-tid address, then the thread
//! exits: nothing is written there, and it exits 0. Without, it exits 0.

#![no_std]
#![no_main]

use core::arch::asm;
use core::ffi::{c_char, c_int, c_long};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    unsafe { abort() }
}

#[link(name = "c")]
unsafe extern "C" {
    fn abort() -> !;
    fn strcmp(a: *const c_char, b: *const c_char) -> c_int;
    fn signal(sig: c_int, handler: extern "C" fn(c_int)) -> usize;
    fn syscall(nr: c_long, ...) -> c_long;
}

#[cfg(target_arch = "aarch64")]
const SYS_SET_TID_ADDRESS: c_long = 96;
#[cfg(target_arch = "aarch64")]
const SYS_EXIT: c_long = 93;
#[cfg(target_arch = "x86_64")]
const SYS_SET_TID_ADDRESS: c_long = 218;
#[cfg(target_arch = "x86_64")]
const SYS_EXIT: c_long = 60;

const SIGUSR1: c_int = 10;

/// Never runs: the kernel can't write its frame.
extern "C" fn on_usr1(_: c_int) {
    unsafe { abort() }
}

fn is(arg: *const c_char, s: &core::ffi::CStr) -> bool {
    unsafe { strcmp(arg, s.as_ptr()) == 0 }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn main(argc: c_int, argv: *const *const c_char) -> c_int {
    unsafe {
        let arg = if argc > 1 { *argv.add(1) } else { c"".as_ptr() };
        if is(arg, c"ctid") {
            // Odd, so not a u32's address; exit (not exit_group) clears it.
            let word = [0u32; 2];
            syscall(SYS_SET_TID_ADDRESS, (word.as_ptr() as usize) + 1);
            syscall(SYS_EXIT, 0);
        }
        if is(arg, c"sp0") {
            signal(SIGUSR1, on_usr1);
            // kill(0, SIGUSR1) with sp 16, raw: the handler is entered on
            // the way back.
            #[cfg(target_arch = "aarch64")]
            asm!("mov sp, {s}", "svc #0", s = in(reg) 16usize, in("x8") 129usize, in("x0") 0usize, in("x1") SIGUSR1 as usize);
            #[cfg(target_arch = "x86_64")]
            asm!("mov rsp, {s}", "syscall", s = in(reg) 16usize, in("rax") 62usize, in("rdi") 0usize, in("rsi") SIGUSR1 as usize, out("rcx") _, out("r11") _);
        }
        if is(arg, c"crash") {
            // A store to address 0 (in asm: Rust would call it undefined).
            #[cfg(target_arch = "aarch64")]
            asm!("str {v:w}, [{p}]", p = in(reg) 0usize, v = in(reg) 1u32);
            #[cfg(target_arch = "x86_64")]
            asm!("mov dword ptr [{p}], {v:e}", p = in(reg) 0usize, v = in(reg) 1u32);
        }
        0
    }
}
