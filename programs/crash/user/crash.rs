//! With the argument "crash", a null write: the process is killed by
//! SIGSEGV. With "sp0", a SIGUSR1 handler, then the stack pointer near 0
//! and SIGUSR1 raised: no frame fits below it, so it's killed by SIGSEGV.
//! With "ctid", a misaligned clear-child-tid address, then the thread
//! exits: nothing is written there, and it exits 0. With "rip", a
//! SIGUSR1 handler that sets the interrupted pc to an address that isn't
//! canonical on x86_64 (and unmapped on AArch64), then returns: killed
//! by SIGSEGV. With "fs" (x86_64), `arch_prctl(ARCH_SET_FS)` to such an
//! address: it exits with the errno, 1 (EPERM). With "dit" (AArch64), it
//! sets PSTATE.DIT, runs a SIGUSR1 handler, and exits 0 if DIT is still
//! set after it (or the CPU has none), 1 if not. With "spinner", a
//! thread that spins forever without a syscall, then the main thread
//! exits 0 while it does. Without, it exits 0.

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
    fn sigaction(sig: c_int, act: *const SigAction, old: *mut SigAction) -> c_int;
    fn kill(pid: c_int, sig: c_int) -> c_int;
    #[cfg(target_arch = "aarch64")]
    fn getauxval(t: core::ffi::c_ulong) -> core::ffi::c_ulong;
}

/// Does nothing: returning through `rt_sigreturn` is the test.
extern "C" fn nothing(_: c_int) {}

#[cfg(target_arch = "aarch64")]
const SYS_SET_TID_ADDRESS: c_long = 96;
#[cfg(target_arch = "aarch64")]
const SYS_EXIT: c_long = 93;
#[cfg(target_arch = "x86_64")]
const SYS_SET_TID_ADDRESS: c_long = 218;
#[cfg(target_arch = "x86_64")]
const SYS_EXIT: c_long = 60;

const SIGUSR1: c_int = 10;
const SA_SIGINFO: c_int = 4;

/// musl's `struct sigaction`.
#[repr(C)]
struct SigAction {
    handler: usize,
    mask: [u64; 16],
    flags: c_int,
    restorer: usize,
}

/// Where the interrupted pc is in the `ucontext` (its `uc_mcontext`).
#[cfg(target_arch = "aarch64")]
const UC_PC: usize = 176 + 264;
#[cfg(target_arch = "x86_64")]
const UC_PC: usize = 40 + 128;

/// Bit 47 alone: not canonical on x86_64, above every mapping on AArch64.
const BAD_ADDR: u64 = 1 << 47;

/// Returns to [`BAD_ADDR`].
extern "C" fn to_bad_pc(_: c_int, _info: *mut u8, uc: *mut u8) {
    unsafe { (uc.add(UC_PC) as *mut u64).write_unaligned(BAD_ADDR) };
}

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
        if is(arg, c"spinner") {
            const FLAGS: usize = 0x100 | 0x800 | 0x10000; // CLONE_VM | CLONE_SIGHAND | CLONE_THREAD
            let stack = [0u64; 64];
            let top = stack.as_ptr() as usize + 512;
            // Raw clone: the child spins on its return, touching no memory.
            #[cfg(target_arch = "aarch64")]
            asm!("svc #0", "cbnz x0, 3f", "2: b 2b", "3:", in("x8") 220usize, inlateout("x0") FLAGS => _, in("x1") top, in("x2") 0usize, in("x3") 0usize, in("x4") 0usize);
            #[cfg(target_arch = "x86_64")]
            asm!("syscall", "test rax, rax", "jnz 3f", "2: jmp 2b", "3:", inlateout("rax") 56usize => _, in("rdi") FLAGS, in("rsi") top, in("rdx") 0usize, in("r10") 0usize, in("r8") 0usize, out("rcx") _, out("r11") _);
            // Long enough for the spinner to be on a core of its own.
            for i in 0..300_000_000u64 {
                core::hint::black_box(i);
            }
            return 0;
        }
        if is(arg, c"rip") {
            let act = SigAction {
                handler: to_bad_pc as usize,
                mask: [0; 16],
                flags: SA_SIGINFO,
                restorer: 0,
            };
            sigaction(SIGUSR1, &act, core::ptr::null_mut());
            kill(0, SIGUSR1);
            abort(); // not reached: the handler returns elsewhere
        }
        #[cfg(target_arch = "x86_64")]
        if is(arg, c"fs") {
            const ARCH_PRCTL: c_long = 158;
            const ARCH_SET_FS: c_long = 0x1002;
            // Raw: the thread pointer is musl's, so not through libc.
            let r: c_long;
            asm!("syscall", inlateout("rax") ARCH_PRCTL => r, in("rdi") ARCH_SET_FS, in("rsi") BAD_ADDR, out("rcx") _, out("r11") _);
            return -r as c_int;
        }
        #[cfg(target_arch = "aarch64")]
        if is(arg, c"dit") {
            const AT_HWCAP: core::ffi::c_ulong = 16;
            if getauxval(AT_HWCAP) & (1 << 24) == 0 {
                return 0; // no DIT to keep
            }
            signal(SIGUSR1, nothing);
            // DIT by its encoding: the assembler knows the name only with
            // the feature enabled.
            asm!("msr s3_3_c4_c2_5, {}", in(reg) 1u64 << 24);
            kill(0, SIGUSR1);
            let dit: u64;
            asm!("mrs {}, s3_3_c4_c2_5", out(reg) dit);
            return if dit & (1 << 24) != 0 { 0 } else { 1 };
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
