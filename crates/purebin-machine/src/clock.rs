//! The kernel's clock: the ARM generic timer (CNTVCT_EL0).

use core::arch::asm;
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering::Relaxed;

/// The wall clock at boot, ns since 1970.
static BOOT_UNIX_NS: AtomicU64 = AtomicU64::new(0);

/// Reads the host's real time from QEMU's PL031 real-time clock (`virt`'s
/// at 0x0901_0000), to the second. At boot, before setup.
pub(crate) fn init() {
    // SAFETY: the PL031's data register, device memory the kernel maps.
    let secs = unsafe { core::ptr::read_volatile(0x0901_0000 as *const u32) } as u64;
    BOOT_UNIX_NS.store((secs * 1_000_000_000).saturating_sub(uptime_ns()), Relaxed);
}

/// The wall clock (`CLOCK_REALTIME`) at boot: the host's real time, in ns
/// since 1970 (to the second the PL031 gives).
pub fn boot_unix_ns() -> u64 {
    BOOT_UNIX_NS.load(Relaxed)
}

/// The wall clock now, ns since 1970: [`boot_unix_ns`] advanced by the
/// uptime.
pub fn unix_ns() -> u64 {
    boot_unix_ns() + uptime_ns()
}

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
