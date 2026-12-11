//! Clocks, from the ARM generic timer (CNTVCT_EL0).
//!
//! `CLOCK_REALTIME` is the host's real time (to the second it had at boot,
//! [`clock::unix_ns`](purebin_machine::clock::unix_ns)), as on Linux.
//! Output that must not depend on when a program ran is the harness's to
//! arrange (`purebin_machine`'s principles). Shortcut: CPU-time clocks
//! report time since boot.
//!
//! A program with the vDSO (the default: `Process::no_vdso`) reads the
//! monotonic and CPU-time clocks there, as these handlers would, without a
//! syscall; `CLOCK_REALTIME` always comes here.

use core::arch::asm;

use purebin_machine::args::UserPtr;
use purebin_machine::clock::{boot_unix_ns, unix_ns, uptime_ns};
use purebin_machine::handler;
use purebin_machine::syscall::Errno;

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
        let ns = match clock {
            0 | 5 => unix_ns(),                   // REALTIME, REALTIME_COARSE
            1 | 2 | 3 | 4 | 6 | 7 => uptime_ns(), // MONOTONIC*, *CPUTIME, BOOTTIME
            _ => return Err(Errno::EINVAL),
        };
        tp.write(ctx, [ns / 1_000_000_000, ns % 1_000_000_000])?;
        Ok(0)
    }
}

handler! {
    /// `gettimeofday(tv, tz)`: `CLOCK_REALTIME` in seconds and
    /// microseconds. The time zone, if asked for, is UTC.
    pub fn gettimeofday(ctx, tv: UserPtr<Timespec>, tz: UserPtr<[i32; 2]>) -> SysResult {
        let ns = unix_ns();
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

/// `CLOCK_REALTIME` at boot (ns since 1970), the base of absolute
/// timeouts on it.
pub fn realtime_base_ns() -> u64 {
    boot_unix_ns()
}
