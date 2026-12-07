//! The vDSO the kernel maps into each process (`AT_SYSINFO_EHDR`), as
//! Linux's. libc's `clock_gettime` and `clock_getres` call these instead of
//! making the syscall, and a signal handler without a restorer (glibc's)
//! returns to [`__kernel_rt_sigreturn`]. The monotonic and CPU-time clocks read the counter
//! (`CNTVCT_EL0`, which programs may read) exactly as the kernel's
//! `clock_gettime` handler does. `CLOCK_REALTIME` and anything else are
//! the syscall's, so which wall clock a program sees stays its harness's
//! choice (a fixed boot date, or the host's).
//!
//! Code only: no data, nothing to relocate, a small stack (Go calls it on
//! its own).

#![no_std]

use core::arch::asm;

const CLOCK_GETTIME: u64 = 113;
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __kernel_clock_gettime(clock: i32, tp: *mut Timespec) -> i64 {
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __kernel_clock_getres(clock: i32, res: *mut Timespec) -> i64 {
    if !(0..=7).contains(&clock) {
        return -EINVAL;
    }
    if res.is_null() {
        return 0;
    }
    let freq: u64;
    // SAFETY: reading a system register has no effect.
    unsafe { asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack)) };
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
    let (count, freq): (u64, u64);
    // SAFETY: barrier and counter reads only.
    unsafe {
        asm!("isb", "mrs {}, cntvct_el0", out(reg) count, options(nomem, nostack));
        asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack));
    }
    let (Some(q), Some(r)) = (count.checked_div(freq), count.checked_rem(freq)) else {
        return 0;
    };
    q.wrapping_mul(1_000_000_000)
        .wrapping_add((r * 1_000_000_000).checked_div(freq).unwrap_or(0))
}

fn syscall(nr: u64, a: u64, b: u64) -> i64 {
    let ret: i64;
    // SAFETY: a syscall with two arguments; the kernel checks them.
    unsafe {
        asm!("svc #0", in("x8") nr, inlateout("x0") a as i64 => ret, in("x1") b, options(nostack))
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
