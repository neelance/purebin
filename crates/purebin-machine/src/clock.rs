//! The kernel's clock: the architecture's counter (`arch::counter`).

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
    let (count, freq) = crate::arch::counter();
    ((count as u128) * 1_000_000_000 / freq as u128) as u64
}

/// One tick of the counter every clock reads, in ns (rounded up).
pub fn resolution_ns() -> u64 {
    1_000_000_000u64.div_ceil(crate::arch::counter().1)
}
