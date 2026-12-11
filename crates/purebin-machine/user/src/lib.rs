//! The vDSO the kernel maps into each process (`AT_SYSINFO_EHDR`), as
//! Linux's. libc's `clock_gettime` and `clock_getres` call these instead of
//! making the syscall (AArch64's `__kernel_clock_gettime`, x86_64's
//! `__vdso_clock_gettime`, as Linux names them), and on AArch64 a signal
//! handler without a restorer (glibc's) returns to
//! `__kernel_rt_sigreturn`. The monotonic and CPU-time clocks read the
//! counter (`CNTVCT_EL0`, the TSC: programs may read both) exactly as the
//! kernel's `clock_gettime` handler does. `CLOCK_REALTIME` and anything
//! else are the syscall's, so which wall clock a program sees stays its
//! harness's choice (a fixed boot date, or the host's).
//!
//! Nothing to relocate, a small stack (Go calls it on its own). AArch64's
//! is code only: programs read the counter's rate too. The TSC's rate
//! is the kernel's measurement at boot, which the loader writes into each
//! process's copy at `__purebin_counter_hz` (x86_64).

#![no_std]

use core::arch::asm;

#[cfg(target_arch = "aarch64")]
const CLOCK_GETTIME: u64 = 113;
#[cfg(target_arch = "x86_64")]
const CLOCK_GETTIME: u64 = 228;
const EINVAL: i64 = 22;

/// `struct timespec`.
#[repr(C)]
pub struct Timespec {
    sec: u64,
    nsec: u64,
}

/// `clock_gettime(clock, tp)`.
///
/// # Safety
/// `tp` must be valid for a write, as for the syscall.
#[cfg_attr(target_arch = "aarch64", unsafe(export_name = "__kernel_clock_gettime"))]
#[cfg_attr(target_arch = "x86_64", unsafe(export_name = "__vdso_clock_gettime"))]
pub unsafe extern "C" fn clock_gettime(clock: i32, tp: *mut Timespec) -> i64 {
    match clock {
        // MONOTONIC, PROCESS_CPUTIME, THREAD_CPUTIME, MONOTONIC_RAW,
        // MONOTONIC_COARSE, BOOTTIME: the time since boot.
        1 | 2 | 3 | 4 | 6 | 7 => {
            let ns = uptime_ns();
            // SAFETY: the caller's promise.
            unsafe {
                tp.write(Timespec {
                    sec: ns / 1_000_000_000,
                    nsec: ns % 1_000_000_000,
                })
            };
            0
        }
        _ => syscall(CLOCK_GETTIME, clock as u64, tp as u64),
    }
}

/// `clock_getres(clock, res)`: one tick of the counter, rounded up to whole
/// nanoseconds, for every clock.
///
/// # Safety
/// `res` must be null or valid for a write.
#[cfg_attr(target_arch = "aarch64", unsafe(export_name = "__kernel_clock_getres"))]
#[cfg_attr(target_arch = "x86_64", unsafe(export_name = "__vdso_clock_getres"))]
pub unsafe extern "C" fn clock_getres(clock: i32, res: *mut Timespec) -> i64 {
    if !(0..=7).contains(&clock) {
        return -EINVAL;
    }
    if res.is_null() {
        return 0;
    }
    let freq = counter().1;
    // SAFETY: the caller's promise.
    unsafe {
        res.write(Timespec {
            sec: 0,
            nsec: (1_000_000_000 + freq.saturating_sub(1))
                .checked_div(freq)
                .unwrap_or(0),
        })
    };
    0
}

/// Nanoseconds since boot, exactly as the kernel counts them
/// (`purebin_machine::clock::uptime_ns`: `count * 10^9 / freq` in 128
/// bits), in 64-bit divisions: with `count = q * freq + r`, that is
/// `q * 10^9 + r * 10^9 / freq`, and `r * 10^9` fits (for any frequency
/// below 18 GHz). A 128-bit division would bring in code that needs
/// relocating, which nothing does for a vDSO.
fn uptime_ns() -> u64 {
    let (count, freq) = counter();
    let (Some(q), Some(r)) = (count.checked_div(freq), count.checked_rem(freq)) else {
        return 0;
    };
    q.wrapping_mul(1_000_000_000)
        .wrapping_add((r * 1_000_000_000).checked_div(freq).unwrap_or(0))
}

/// The counter and its rate (Hz), as the kernel's `arch::counter`.
#[cfg(target_arch = "aarch64")]
fn counter() -> (u64, u64) {
    let (count, freq): (u64, u64);
    // SAFETY: barrier and counter reads only.
    unsafe {
        asm!("isb", "mrs {}, cntvct_el0", out(reg) count, options(nomem, nostack));
        asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack));
    }
    (count, freq)
}

/// The counter and its rate (Hz), as the kernel's `arch::counter`: the
/// TSC, and the rate the loader wrote at `__purebin_counter_hz` (read by
/// the assembly, so the compiler doesn't take the 0 it's built with).
#[cfg(target_arch = "x86_64")]
fn counter() -> (u64, u64) {
    let (lo, hi, freq): (u32, u32, u64);
    // SAFETY: a barrier, the TSC, and a read of this vDSO's own constant.
    unsafe {
        asm!("lfence", "rdtsc", out("eax") lo, out("edx") hi, options(nomem, nostack));
        asm!("mov {}, qword ptr [rip + __purebin_counter_hz]", out(reg) freq, options(readonly, nostack));
    }
    ((hi as u64) << 32 | lo as u64, freq)
}

// `__purebin_counter_hz`: the TSC's rate, 0 until the loader writes the
// kernel's (`purebin_machine`'s `process::load`).
#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    ".section .rodata",
    ".balign 8",
    ".globl __purebin_counter_hz",
    ".type __purebin_counter_hz, @object",
    ".size __purebin_counter_hz, 8",
    "__purebin_counter_hz:",
    ".quad 0",
);

#[cfg(target_arch = "aarch64")]
fn syscall(nr: u64, a: u64, b: u64) -> i64 {
    let ret: i64;
    // SAFETY: a syscall with two arguments; the kernel checks them.
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a as i64 => ret, in("x1") b, options(nostack))
    };
    ret
}

#[cfg(target_arch = "x86_64")]
fn syscall(nr: u64, a: u64, b: u64) -> i64 {
    let ret: i64;
    // SAFETY: a syscall with two arguments; the kernel checks them.
    unsafe {
        asm!(
            "syscall",
            inlateout("rax") nr as i64 => ret,
            in("rdi") a,
            in("rsi") b,
            lateout("rcx") _,
            lateout("r11") _,
            options(nostack),
        )
    };
    ret
}

// `__kernel_rt_sigreturn`: where a handler returns, as on Linux
// (`arch/arm64/kernel/vdso/sigreturn.S`). The instructions are the ones
// unwinders (libgcc, libunwind, GDB) recognize as a signal return, with no
// landing pad before them. The unwind table marks it a signal frame whose
// caller's x29 and x30 are in the frame record x29 points at (the kernel
// writes them there, `purebin_machine::signal`). The `nop` comes first:
// some unwinders look up the instruction before a return address.
#[cfg(target_arch = "aarch64")]
core::arch::global_asm!(
    ".text",
    ".globl __kernel_rt_sigreturn",
    ".type __kernel_rt_sigreturn, %function",
    ".cfi_startproc",
    ".cfi_signal_frame",
    ".cfi_def_cfa x29, 0",
    ".cfi_offset x29, 0",
    ".cfi_offset x30, 8",
    "nop",
    "__kernel_rt_sigreturn:",
    "mov x8, #139",
    "svc #0",
    ".cfi_endproc",
    ".size __kernel_rt_sigreturn, . - __kernel_rt_sigreturn",
);

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
