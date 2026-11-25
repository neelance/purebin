//! Clocks, from the ARM generic timer (CNTVCT_EL0).
//!
//! Shortcut: wall-clock time starts at [`BOOT_EPOCH`] (2026-01-01 00:00:00 UTC)
//! when the kernel boots. CPU-time clocks report time since boot.

use crate::args::UserPtr;
use crate::handler;
use crate::syscall::Errno;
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

/// `struct timespec { i64 tv_sec; i64 tv_nsec; }`
pub type Timespec = [u64; 2];

handler! {
    /// `clock_gettime(clockid, tp)` for the standard clocks.
    pub fn clock_gettime(ctx, clock: i32, tp: UserPtr<Timespec>) -> SysResult {
        let ns = match clock {
            0 | 5 => BOOT_EPOCH * 1_000_000_000 + uptime_ns(), // REALTIME, REALTIME_COARSE
            1 | 2 | 3 | 4 | 6 | 7 => uptime_ns(),              // MONOTONIC*, *CPUTIME, BOOTTIME
            _ => return Err(Errno::EINVAL),
        };
        tp.write(ctx, [ns / 1_000_000_000, ns % 1_000_000_000])?;
        Ok(0)
    }
}

handler! {
    /// `gettimeofday(tv, tz)`: the wall clock (as `CLOCK_REALTIME`) in
    /// seconds and microseconds. The time zone, if asked for, is UTC.
    pub fn gettimeofday(ctx, tv: UserPtr<Timespec>, tz: UserPtr<[i32; 2]>) -> SysResult {
        let ns = BOOT_EPOCH * 1_000_000_000 + uptime_ns();
        if !tv.is_null() {
            tv.write(ctx, [ns / 1_000_000_000, ns % 1_000_000_000 / 1000])?;
        }
        if !tz.is_null() {
            tz.write(ctx, [0, 0])?;
        }
        Ok(0)
    }
}

handler! {
    /// `clock_getres(clockid, res)`: one tick of the hardware counter that
    /// every clock here reads (the coarse clocks included), rounded up to
    /// whole nanoseconds.
    pub fn clock_getres(ctx, clock: i32, res: UserPtr<Timespec>) -> SysResult {
        if !(0..=7).contains(&clock) {
            return Err(Errno::EINVAL);
        }
        if !res.is_null() {
            let freq: u64;
            unsafe { asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack)) };
            res.write(ctx, [0, 1_000_000_000u64.div_ceil(freq)])?;
        }
        Ok(0)
    }
}

/// Where `CLOCK_REALTIME` starts (ns since 1970 at boot) for a program:
/// the host's real time if it read it (`clock_gettime_host`), else
/// [`BOOT_EPOCH`].
pub fn realtime_base_ns(host_clock: bool) -> u64 {
    if host_clock { host_unix_ns() - uptime_ns() } else { BOOT_EPOCH * 1_000_000_000 }
}

/// The host's real time (ns since 1970) from QEMU's PL031 real-time clock
/// (`virt`'s at 0x0901_0000), read once and advanced by the uptime.
pub fn host_unix_ns() -> u64 {
    use core::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static BASE: AtomicU64 = AtomicU64::new(0);
    if BASE.load(Relaxed) == 0 {
        let secs = unsafe { core::ptr::read_volatile(0x0901_0000 as *const u32) } as u64;
        BASE.store((secs * 1_000_000_000).saturating_sub(uptime_ns()).max(1), Relaxed);
    }
    BASE.load(Relaxed) + uptime_ns()
}

handler! {
    /// `clock_gettime(clock, tp)` with the host's real time for
    /// `CLOCK_REALTIME`: for programs that must know the date (checking
    /// a TLS certificate's validity). Grant it only to those: other
    /// programs' output shouldn't depend on when they ran.
    pub fn clock_gettime_host(ctx, clock: i32, tp: UserPtr<Timespec>) -> SysResult {
        let ns = match clock {
            0 | 5 => {
                ctx.process().host_clock = true;
                host_unix_ns() // REALTIME, REALTIME_COARSE
            }
            1 | 2 | 3 | 4 | 6 | 7 => uptime_ns(),    // MONOTONIC*, *CPUTIME, BOOTTIME
            _ => return Err(Errno::EINVAL),
        };
        tp.write(ctx, [ns / 1_000_000_000, ns % 1_000_000_000])?;
        Ok(0)
    }
}

handler! {
    /// `gettimeofday(tv, tz)` on the host's real time (as
    /// `clock_gettime_host`: certificate dates); time zone UTC.
    pub fn gettimeofday_host(ctx, tv: UserPtr<Timespec>, tz: UserPtr<[i32; 2]>) -> SysResult {
        ctx.process().host_clock = true;
        let ns = host_unix_ns();
        if !tv.is_null() {
            tv.write(ctx, [ns / 1_000_000_000, ns % 1_000_000_000 / 1000])?;
        }
        if !tz.is_null() {
            tz.write(ctx, [0, 0])?;
        }
        Ok(0)
    }
}
