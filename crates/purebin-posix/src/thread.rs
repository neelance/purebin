//! Threads, futexes and sleeping (see [`thread`](purebin::thread) for how
//! threads are scheduled). For programs that start threads: Go's runtime,
//! Rust `std::thread`, musl `pthread_create`.

use purebin::args::UserPtr;
use purebin::handler;
use purebin::syscall::Errno;
use crate::time::{Timespec, uptime_ns};
use purebin::thread::{self, OnWake};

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
        spawn_thread(ctx, flags, stack, parent_tid, tls, child_tid)
    }
}

/// `struct clone_args` (the first version, 64 bytes; later fields unused).
#[derive(Clone, Copy)]
#[repr(C)]
pub struct CloneArgs {
    pub flags: u64,
    pub pidfd: u64,
    pub child_tid: u64,
    pub parent_tid: u64,
    pub exit_signal: u64,
    pub stack: u64,
    pub stack_size: u64,
    pub tls: u64,
}

handler! {
    /// `clone3(args, size)`: [`clone`] with its arguments in a struct, which
    /// glibc 2.34+ uses for `pthread_create`. Threads only, as for `clone`;
    /// the new thread's stack pointer is `stack + stack_size`. `set_tid`
    /// and `cgroup` (arguments past the first 64 bytes) are UNSUPPORTED if
    /// given; the exit signal is ignored.
    pub fn clone3(ctx, args: UserPtr<CloneArgs>, size: usize) -> SysResult {
        const CLONE_ARGS_SIZE_VER0: usize = 64;
        if size < CLONE_ARGS_SIZE_VER0 || size > 4096 {
            return Err(Errno::EINVAL);
        }
        let a = args.read(ctx)?;
        // Fields after the first version (set_tid, set_tid_size, cgroup) must be zero.
        let extra = UserPtr::<u8>::new(args.addr() + CLONE_ARGS_SIZE_VER0 as u64).bytes(ctx, size - CLONE_ARGS_SIZE_VER0)?;
        if extra.iter().any(|&b| b != 0) {
            return Err(ctx.unsupported(Errno::EINVAL, format_args!("clone3 set_tid or cgroup")));
        }
        let sp = if a.stack != 0 { a.stack + a.stack_size } else { 0 };
        spawn_thread(ctx, a.flags, sp, UserPtr::new(a.parent_tid), a.tls, UserPtr::new(a.child_tid))
    }
}

/// What `clone` and `clone3` share: a new thread with the caller's
/// registers, x0 = 0, and sp = `stack` (if not 0).
pub(crate) fn spawn_thread(ctx: &mut purebin::Ctx, flags: u64, stack: u64, parent_tid: UserPtr<u32>, tls: u64, child_tid: UserPtr<u32>) -> purebin::SysResult {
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

handler! {
    /// `exit(status)`: ends the calling thread. Its `CLONE_CHILD_CLEARTID`
    /// word is zeroed and futex-woken. The last thread to exit ends the
    /// program with its status. (`exit_group` is [`sys::process::exit`](crate::process::exit).)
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

/// Absolute timeout → deadline in ns since boot. `realtime`: `t` is on the
/// wall clock the program sees (`CLOCK_REALTIME`, see
/// [`realtime_base_ns`](crate::time::realtime_base_ns)), otherwise on
/// `CLOCK_MONOTONIC` (= time since boot).
fn deadline_at(ctx: &mut purebin::Ctx, t: Timespec, realtime: bool) -> Result<u64, Errno> {
    let (sec, nsec) = (t[0] as i64, t[1] as i64);
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return Err(Errno::EINVAL);
    }
    let ns = (sec as u64).saturating_mul(1_000_000_000).saturating_add(nsec as u64);
    let epoch = if realtime { crate::time::realtime_base_ns(ctx.process().host_clock) } else { 0 };
    Ok(ns.saturating_sub(epoch))
}

handler! {
    /// `futex(addr, op, val, timeout, addr2, val3)`, private or not:
    /// - `FUTEX_WAIT` (relative timeout) and `FUTEX_WAIT_BITSET` (absolute
    ///   timeout on `CLOCK_MONOTONIC`, or `CLOCK_REALTIME` with
    ///   `FUTEX_CLOCK_REALTIME`; Rust std and glibc use it),
    /// - `FUTEX_WAKE` and `FUTEX_WAKE_BITSET`,
    /// - `FUTEX_REQUEUE` and `FUTEX_CMP_REQUEUE` (musl's
    ///   `pthread_cond_broadcast` moves waiters to the mutex with them).
    ///
    /// Bitsets must be `FUTEX_BITSET_MATCH_ANY`; others, and the remaining
    /// operations (PI futexes, `FUTEX_WAKE_OP`), are UNSUPPORTED. Shortcut:
    /// one address space, so private and shared futexes are the same.
    pub fn futex(ctx, addr: UserPtr<u32>, op: u32, val: u32, timeout: UserPtr<Timespec>, addr2: UserPtr<u32>, val3: u32) -> SysResult {
        const FUTEX_WAIT: u32 = 0;
        const FUTEX_WAKE: u32 = 1;
        const FUTEX_REQUEUE: u32 = 3;
        const FUTEX_CMP_REQUEUE: u32 = 4;
        const FUTEX_WAIT_BITSET: u32 = 9;
        const FUTEX_WAKE_BITSET: u32 = 10;
        const FUTEX_PRIVATE_FLAG: u32 = 128;
        const FUTEX_CLOCK_REALTIME: u32 = 256;
        const MATCH_ANY: u32 = u32::MAX;
        let cmd = op & !(FUTEX_PRIVATE_FLAG | FUTEX_CLOCK_REALTIME);
        if matches!(cmd, FUTEX_WAIT_BITSET | FUTEX_WAKE_BITSET) && val3 != MATCH_ANY {
            if val3 == 0 {
                return Err(Errno::EINVAL);
            }
            return Err(ctx.unsupported(Errno::EINVAL, format_args!("futex bitset {val3:#x} (only FUTEX_BITSET_MATCH_ANY)")));
        }
        // Like Linux, a wake or requeue of 0 threads still wakes one.
        let count = |n: u32| (n as i32).max(1) as usize;
        match cmd {
            FUTEX_WAIT | FUTEX_WAIT_BITSET => {
                if addr.read(ctx)? != val {
                    return Err(Errno::EAGAIN);
                }
                let deadline = match (timeout.is_null(), cmd) {
                    (true, _) => None,
                    (false, FUTEX_WAIT) => Some(deadline_after(timeout.read(ctx)?)?),
                    (false, _) => Some(deadline_at(ctx, timeout.read(ctx)?, op & FUTEX_CLOCK_REALTIME != 0)?),
                };
                ctx.block(addr.addr(), deadline, OnWake::Return(0));
                Err(Errno::ETIMEDOUT)
            }
            FUTEX_WAKE | FUTEX_WAKE_BITSET => {
                addr.read(ctx)?; // EFAULT check
                Ok(thread::wake(addr.addr(), count(val)) as u64)
            }
            FUTEX_REQUEUE | FUTEX_CMP_REQUEUE => {
                if cmd == FUTEX_CMP_REQUEUE && addr.read(ctx)? != val3 {
                    return Err(Errno::EAGAIN);
                }
                addr2.read(ctx)?; // EFAULT check
                // The 4th argument is a count here, not a timeout pointer.
                let max_requeue = timeout.addr() as u32 as i32;
                if max_requeue < 0 {
                    return Err(Errno::EINVAL);
                }
                let woken = thread::wake(addr.addr(), count(val));
                let moved = thread::requeue(addr.addr(), addr2.addr(), max_requeue as usize);
                // Linux returns woken + requeued for CMP_REQUEUE, woken for REQUEUE.
                Ok(if cmd == FUTEX_CMP_REQUEUE { woken + moved } else { woken } as u64)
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
    /// `clock_nanosleep(clock, flags, req, rem)`: as `nanosleep` for a
    /// relative time; with `TIMER_ABSTIME`, until `req` on a monotonic
    /// clock or on `CLOCK_REALTIME` (as the program's `clock_gettime`
    /// reads it). Never interrupted, so `rem` is untouched.
    pub fn clock_nanosleep(ctx, clock: i32, flags: u32, req: UserPtr<Timespec>) -> SysResult {
        const TIMER_ABSTIME: u32 = 1;
        let t = req.read(ctx)?;
        let deadline = if flags & TIMER_ABSTIME == 0 {
            deadline_after(t)?
        } else {
            if t[1] >= 1_000_000_000 {
                return Err(Errno::EINVAL);
            }
            let at = t[0].saturating_mul(1_000_000_000).saturating_add(t[1]);
            match clock {
                0 => at.saturating_sub(crate::time::realtime_base_ns(ctx.process().host_clock)),
                1 | 7 => at,
                _ => return Err(Errno::EINVAL),
            }
        };
        if !matches!(clock, 0 | 1 | 7) {
            return Err(Errno::EINVAL);
        }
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
    /// dropped: the kernel preempts threads, but a goroutine is preempted
    /// only at function calls then (cooperatively). Other signals are
    /// UNSUPPORTED (no signal delivery).
    pub fn tgkill_drop_sigurg(ctx, a: i32, b: i32, c: i32) -> SysResult {
        const SIGURG: i32 = 23;
        let sig = if ctx.nr == purebin::nr::TKILL { b } else { c };
        let _ = a;
        if sig == SIGURG {
            return Ok(0);
        }
        Err(ctx.unsupported(Errno::ENOSYS, format_args!("signal {sig}: signals are never delivered")))
    }
}

handler! {
    /// `set_robust_list(head, len)`: checks `len` (`EINVAL` unless 24, as on
    /// Linux) and forgets the list. glibc registers one per thread at start.
    /// Shortcut: the list would only be walked when a thread exits holding a
    /// robust mutex (`PTHREAD_MUTEX_ROBUST`), to let the next locker know.
    pub fn set_robust_list(_ctx, _head: u64, len: usize) -> SysResult {
        if len != 24 { Err(Errno::EINVAL) } else { Ok(0) }
    }
}

handler! {
    /// `rseq(...)`: restartable sequences are not available (`ENOSYS`, as on a
    /// kernel before 4.18). glibc registers one per thread and works without;
    /// `sched_getcpu` then makes a syscall instead.
    pub fn rseq_unavailable(_ctx) -> SysResult {
        Err(Errno::ENOSYS)
    }
}
