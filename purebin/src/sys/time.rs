//! Clocks, from the ARM generic timer (CNTVCT_EL0).
//!
//! Shortcut: wall-clock time starts at [`BOOT_EPOCH`] (2026-01-01 00:00:00 UTC)
//! when the kernel boots. CPU-time clocks report time since boot.

use crate::syscall::{Ctx, Errno, SysResult};
use core::arch::asm;

/// Unix time the wall clock reads at boot.
pub const BOOT_EPOCH: u64 = 1_767_225_600;

/// Nanoseconds since boot.
pub fn uptime_ns() -> u64 {
    let (count, freq): (u64, u64);
    unsafe {
        asm!("isb", "mrs {}, cntvct_el0", out(reg) count, options(nomem, nostack));
        asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack));
    }
    ((count as u128) * 1_000_000_000 / freq as u128) as u64
}

/// `clock_gettime(clockid, tp)` for the standard clocks.
pub fn clock_gettime(ctx: &mut Ctx, [clock, tp, ..]: [u64; 6]) -> SysResult {
    let ns = match clock {
        0 | 5 => BOOT_EPOCH * 1_000_000_000 + uptime_ns(), // REALTIME, REALTIME_COARSE
        1 | 2 | 3 | 4 | 6 | 7 => uptime_ns(),              // MONOTONIC*, *CPUTIME, BOOTTIME
        _ => return Err(Errno::EINVAL),
    };
    // struct timespec { i64 tv_sec; i64 tv_nsec; }
    ctx.write_user(tp, [ns / 1_000_000_000, ns % 1_000_000_000])?;
    Ok(0)
}
