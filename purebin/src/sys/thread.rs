//! Threads, futexes and sleeping (see [`thread`](crate::thread) for how
//! threads are scheduled). For programs that start threads: Go's runtime,
//! Rust `std::thread`, musl `pthread_create`.

use crate::args::UserPtr;
use crate::handler;
use crate::syscall::Errno;
use crate::sys::time::{Timespec, uptime_ns};
use crate::thread::{self, OnWake};

const CLONE_VM: u64 = 0x100;
const CLONE_SETTLS: u64 = 0x80000;
const CLONE_PARENT_SETTID: u64 = 0x100000;
const CLONE_CHILD_CLEARTID: u64 = 0x200000;
const CLONE_CHILD_SETTID: u64 = 0x1000000;
const CLONE_THREAD: u64 = 0x10000;
/// Ignored by Linux since 2.6; musl still passes it.
const CLONE_DETACHED: u64 = 0x400000;
/// Flags a thread may share with its creator; all of them are implied here
/// (one address space, one file table, one set of signal handlers).
const CLONE_SHARED: u64 = CLONE_VM | 0x200 | 0x400 | 0x800 | CLONE_THREAD | 0x40000; // FS FILES SIGHAND SYSVSEM

/// Relative timeout → absolute deadline in ns since boot.
fn deadline_after(t: Timespec) -> Result<u64, Errno> {
    let (sec, nsec) = (t[0] as i64, t[1] as i64);
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return Err(Errno::EINVAL);
    }
    let ns = (sec as u64).saturating_mul(1_000_000_000).saturating_add(nsec as u64);
    Ok(uptime_ns().saturating_add(ns))
}

handler! {
    /// `clone(flags, stack, parent_tid, tls, child_tid)` for threads only
    /// (`CLONE_VM | CLONE_THREAD`): the new thread starts after the `svc`
    /// with the caller's registers, x0 = 0 and sp = `stack`. Honors
    /// `CLONE_SETTLS`, `CLONE_PARENT_SETTID`, `CLONE_CHILD_SETTID` and
    /// `CLONE_CHILD_CLEARTID`. Processes (`fork`) are UNSUPPORTED.
    /// Shortcuts: the sharing flags (`CLONE_FS`, `CLONE_FILES`, ...) are
    /// implied, and the exit signal is ignored.
    pub fn clone(ctx, flags: u64, stack: u64, parent_tid: UserPtr<u32>, tls: u64, child_tid: UserPtr<u32>) -> SysResult {
        if flags & (CLONE_VM | CLONE_THREAD) != CLONE_VM | CLONE_THREAD {
            return Err(ctx.unsupported(Errno::ENOSYS, format_args!("only threads (CLONE_VM | CLONE_THREAD), no new processes")));
        }
        let unknown = flags & !(CLONE_SHARED | CLONE_SETTLS | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID | CLONE_CHILD_SETTID | CLONE_DETACHED | 0xff);
        if unknown != 0 {
            return Err(ctx.unsupported(Errno::EINVAL, format_args!("clone flags {unknown:#x}")));
        }
        let mut frame = *ctx.frame;
        frame.x[0] = 0;
        if stack != 0 {
            frame.sp = stack;
        }
        let tls = (flags & CLONE_SETTLS != 0).then_some(tls);
        let ctid = if flags & CLONE_CHILD_CLEARTID != 0 { child_tid.addr() } else { 0 };
        let Some(tid) = thread::spawn(frame, tls, ctid) else {
            return Err(ctx.unsupported(Errno::EAGAIN, format_args!("too many threads (MAX_THREADS = {})", thread::MAX_THREADS)));
        };
        if flags & CLONE_PARENT_SETTID != 0 {
            parent_tid.write(ctx, tid as u32)?;
        }
        if flags & CLONE_CHILD_SETTID != 0 {
            child_tid.write(ctx, tid as u32)?;
        }
        Ok(tid)
    }
}

handler! {
    /// `exit(status)`: ends the calling thread. Its `CLONE_CHILD_CLEARTID`
    /// word is zeroed and futex-woken. The last thread to exit ends the
    /// program with its status. (`exit_group` is [`sys::process::exit`](crate::sys::process::exit).)
    pub fn exit_thread(_ctx, status: i32) -> SysResult {
        thread::exit_current((status & 0xff) as u32);
        Ok(0)
    }
}

handler! {
    /// `gettid()`: the calling thread's id (the main thread's is 1, = pid).
    pub fn gettid(ctx) -> SysResult {
        Ok(ctx.tid())
    }
}

handler! {
    /// `futex(addr, op, val, timeout, addr2, val3)`: `FUTEX_WAIT` (relative
    /// timeout) and `FUTEX_WAKE`, private or not. Other operations are
    /// UNSUPPORTED. Shortcut: one address space, so private and shared
    /// futexes are the same.
    pub fn futex(ctx, addr: UserPtr<u32>, op: u32, val: u32, timeout: UserPtr<Timespec>) -> SysResult {
        const FUTEX_WAIT: u32 = 0;
        const FUTEX_WAKE: u32 = 1;
        const FUTEX_PRIVATE_FLAG: u32 = 128;
        const FUTEX_CLOCK_REALTIME: u32 = 256;
        match op & !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME) {
            FUTEX_WAIT => {
                if addr.read(ctx)? != val {
                    return Err(Errno::EAGAIN);
                }
                let deadline = if timeout.is_null() { None } else { Some(deadline_after(timeout.read(ctx)?)?) };
                ctx.block(addr.addr(), deadline, OnWake::Return(0));
                Err(Errno::ETIMEDOUT)
            }
            FUTEX_WAKE => {
                addr.read(ctx)?; // EFAULT check
                Ok(thread::wake(addr.addr(), val as usize) as u64)
            }
            other => Err(ctx.unsupported(Errno::ENOSYS, format_args!("futex operation {other}"))),
        }
    }
}

handler! {
    /// `nanosleep(req, rem)`: blocks the thread for `req`; other threads run
    /// meanwhile. Never interrupted (no signals), so `rem` is untouched.
    pub fn nanosleep(ctx, req: UserPtr<Timespec>) -> SysResult {
        let deadline = deadline_after(req.read(ctx)?)?;
        ctx.block(0, Some(deadline), OnWake::Return(0));
        Ok(0)
    }
}

handler! {
    /// `sched_yield()`: lets other runnable threads run first.
    pub fn sched_yield(ctx) -> SysResult {
        ctx.yield_now();
        Ok(0)
    }
}

handler! {
    /// `tgkill(tgid, tid, sig)` and `tkill(tid, sig)`, for `SIGURG` only:
    /// Go's runtime sends it to preempt a long-running goroutine. Shortcut:
    /// dropped. Threads switch only at syscalls anyway, and Go also preempts
    /// cooperatively at function calls. Other signals are UNSUPPORTED (no
    /// signal delivery).
    pub fn tgkill_drop_sigurg(ctx, a: i32, b: i32, c: i32) -> SysResult {
        const SIGURG: i32 = 23;
        let sig = if ctx.nr == crate::nr::TKILL { b } else { c };
        let _ = a;
        if sig == SIGURG {
            return Ok(0);
        }
        Err(ctx.unsupported(Errno::ENOSYS, format_args!("signal {sig}: signals are never delivered")))
    }
}
