//! Clocks, from the ARM generic timer (CNTVCT_EL0).
//!
//! Shortcut: wall-clock time starts at [`BOOT_EPOCH`] (2026-01-01 00:00:00
//! UTC) when the kernel boots. CPU-time clocks report time since boot.
//!
//! A program with the vDSO (the default: `Process::no_vdso`) reads the
//! monotonic and CPU-time clocks there, as these handlers would, without a
//! syscall; `CLOCK_REALTIME` always comes here.

use core::arch::asm;
use core::ptr;

use purebin_machine::args::UserPtr;
use purebin_machine::clock::{BOOT_EPOCH, uptime_ns};
use purebin_machine::syscall::{Errno, SysResult};
use purebin_machine::{Ctx, handler};

/// `struct timespec { i64 tv_sec; i64 tv_nsec; }`
pub type Timespec = [u64; 2];

/// `t` in nanoseconds, a timeout or a time on a clock. `EINVAL` if it's
/// negative or its nanoseconds aren't below a second.
pub fn timespec_ns(t: Timespec) -> Result<u64, Errno> {
    let (sec, nsec) = (t[0] as i64, t[1] as i64);
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return Err(Errno::EINVAL);
    }
    Ok((sec as u64)
        .saturating_mul(1_000_000_000)
        .saturating_add(nsec as u64))
}

/// A relative timeout `t` as a deadline in ns since boot.
pub fn deadline_after(t: Timespec) -> Result<u64, Errno> {
    Ok(uptime_ns().saturating_add(timespec_ns(t)?))
}

handler! {
    /// `clock_gettime(clockid, tp)` for the standard clocks.
    pub fn clock_gettime(ctx, clock: i32, tp: UserPtr<Timespec>) -> SysResult {
        get_time(ctx, clock, tp, false)
    }
}

handler! {
    /// `gettimeofday(tv, tz)`: `CLOCK_REALTIME` in seconds and
    /// microseconds. The time zone, if asked for, is UTC.
    pub fn gettimeofday(ctx, tv: UserPtr<Timespec>, tz: UserPtr<[i32; 2]>) -> SysResult {
        time_of_day(ctx, tv, tz, false)
    }
}

/// `clock_gettime`, with `CLOCK_REALTIME` from the host if `host`.
fn get_time(ctx: &mut Ctx<'_>, clock: i32, tp: UserPtr<Timespec>, host: bool) -> SysResult {
    let ns = match clock {
        0 | 5 => realtime_ns(ctx, host),      // REALTIME, REALTIME_COARSE
        1 | 2 | 3 | 4 | 6 | 7 => uptime_ns(), // MONOTONIC*, *CPUTIME, BOOTTIME
        _ => return Err(Errno::EINVAL),
    };
    tp.write(ctx, [ns / 1_000_000_000, ns % 1_000_000_000])?;
    Ok(0)
}

/// `gettimeofday`, from the host if `host`.
fn time_of_day(
    ctx: &mut Ctx<'_>,
    tv: UserPtr<Timespec>,
    tz: UserPtr<[i32; 2]>,
    host: bool,
) -> SysResult {
    let ns = realtime_ns(ctx, host);
    if !tv.is_null() {
        tv.write(ctx, [ns / 1_000_000_000, ns % 1_000_000_000 / 1000])?;
    }
    if !tz.is_null() {
        tz.write(ctx, [0, 0])?;
    }
    Ok(0)
}

/// `CLOCK_REALTIME` now (ns since 1970): the host's real time if `host`,
/// else from [`BOOT_EPOCH`]. Reading the host's marks the process as one
/// that does, for [`realtime_base_ns`].
fn realtime_ns(ctx: &mut Ctx<'_>, host: bool) -> u64 {
    if host {
        ctx.process().host_clock = true;
        host_unix_ns()
    } else {
        BOOT_EPOCH * 1_000_000_000 + uptime_ns()
    }
}

handler! {
    /// `clock_getres(clockid, res)`: one tick of the hardware counter,
    /// rounded up to whole nanoseconds. Every clock here reads it, the
    /// coarse ones too.
    pub fn clock_getres(ctx, clock: i32, res: UserPtr<Timespec>) -> SysResult {
        if !(0..=7).contains(&clock) {
            return Err(Errno::EINVAL);
        }
        if !res.is_null() {
            let freq: u64;
            // SAFETY: reading a system register has no effect.
            unsafe { asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack)) };
            res.write(ctx, [0, 1_000_000_000u64.div_ceil(freq)])?;
        }
        Ok(0)
    }
}

/// `CLOCK_REALTIME` at boot (ns since 1970) for a program: from the host's
/// real time if it read it (`clock_gettime_host`), else [`BOOT_EPOCH`].
pub fn realtime_base_ns(host_clock: bool) -> u64 {
    if host_clock {
        host_unix_ns() - uptime_ns()
    } else {
        BOOT_EPOCH * 1_000_000_000
    }
}

/// The host's real time (ns since 1970) from QEMU's PL031 real-time clock
/// (`virt`'s at 0x0901_0000), read once and advanced by the uptime.
pub fn host_unix_ns() -> u64 {
    use core::sync::atomic::AtomicU64;
    use core::sync::atomic::Ordering::Relaxed;
    static BASE: AtomicU64 = AtomicU64::new(0);
    if BASE.load(Relaxed) == 0 {
        // SAFETY: the PL031 real-time clock's data register, device memory
        // the kernel maps.
        let secs = unsafe { ptr::read_volatile(0x0901_0000 as *const u32) } as u64;
        BASE.store(
            (secs * 1_000_000_000).saturating_sub(uptime_ns()).max(1),
            Relaxed,
        );
    }
    BASE.load(Relaxed) + uptime_ns()
}

handler! {
    /// `clock_gettime(clock, tp)` with the host's real time for
    /// `CLOCK_REALTIME`, for programs that must know the date, e.g. to
    /// check a TLS certificate's validity. Grant it only to those: other
    /// programs' output shouldn't depend on when they ran.
    pub fn clock_gettime_host(ctx, clock: i32, tp: UserPtr<Timespec>) -> SysResult {
        get_time(ctx, clock, tp, true)
    }
}

handler! {
    /// `gettimeofday(tv, tz)` on the host's real time, as
    /// [`clock_gettime_host`]. The time zone is UTC.
    pub fn gettimeofday_host(ctx, tv: UserPtr<Timespec>, tz: UserPtr<[i32; 2]>) -> SysResult {
        time_of_day(ctx, tv, tz, true)
    }
}
