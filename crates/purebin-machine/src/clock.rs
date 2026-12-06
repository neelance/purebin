//! The kernel's clock: the ARM generic timer (CNTVCT_EL0).

use core::arch::asm;

/// Unix time the wall clock reads at boot (2026-01-01 00:00:00 UTC).
pub const BOOT_EPOCH: u64 = 1_767_225_600;

/// Nanoseconds since boot.
pub fn uptime_ns() -> u64 {
    let (count, freq): (u64, u64);
    // SAFETY: barrier and counter reads only.
    unsafe {
        asm!("isb", "mrs {}, cntvct_el0", out(reg) count, options(nomem, nostack));
        asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack));
    }
    ((count as u128) * 1_000_000_000 / freq as u128) as u64
}
