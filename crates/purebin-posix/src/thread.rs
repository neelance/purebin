//! Threads, futexes and sleeping, for programs that start threads: Go's
//! runtime, Rust `std::thread`, musl `pthread_create`. How threads are
//! scheduled: [`purebin_machine::thread`].

use purebin_machine::args::UserPtr;
use purebin_machine::syscall::Errno;
use purebin_machine::thread::{self, Key, OnWake};
use purebin_machine::process;
use purebin_machine::trap::TrapFrame;
use purebin_machine::{Ctx, SysResult, handler, nr};

use crate::time;
use crate::time::{Timespec, deadline_after, timespec_ns};

pub(crate) const CLONE_VM: u64 = 0x100;
pub(crate) const CLONE_VFORK: u64 = 0x4000;
const CLONE_SETTLS: u64 = 0x80000;
pub(crate) const CLONE_PARENT_SETTID: u64 = 0x100000;
pub(crate) const CLONE_CHILD_CLEARTID: u64 = 0x200000;
pub(crate) const CLONE_CHILD_SETTID: u64 = 0x1000000;
pub(crate) const CLONE_THREAD: u64 = 0x10000;
/// Ignored by Linux since 2.6; musl still passes it.
const CLONE_DETACHED: u64 = 0x400000;
/// Flags a thread may share with its creator. All of them are implied here:
/// one address space, one file table, one set of signal handlers.
const CLONE_SHARED: u64 = CLONE_VM | 0x200 | 0x400 | 0x800 | CLONE_THREAD | 0x40000; // FS FILES SIGHAND SYSVSEM

handler! {
    /// `clone(flags, stack, parent_tid, tls, child_tid)` for threads only
    /// (`CLONE_VM | CLONE_THREAD`): the new thread starts after the `svc`
    /// with the caller's registers, x0 = 0 and sp = `stack`. Honors
    /// `CLONE_SETTLS`, `CLONE_PARENT_SETTID`, `CLONE_CHILD_SETTID` and
    /// `CLONE_CHILD_CLEARTID`. Processes (`fork`) are UNSUPPORTED here:
    /// they need [`Processes`](crate::spawn::Processes). Shortcuts: the
    /// sharing flags (`CLONE_FS`, `CLONE_FILES`, ...) are implied, and the
    /// exit signal is ignored.
    pub fn clone(ctx, flags: u64, stack: u64, parent_tid: UserPtr<u32>, tls: u64, child_tid: UserPtr<u32>) -> SysResult {
        spawn_thread(ctx, flags, stack, parent_tid, tls, child_tid)
    }
}

/// `struct clone_args`, its first version (64 bytes).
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

// SAFETY: integers only, `#[repr(C)]`: any bytes are a value.
unsafe impl purebin_machine::Plain for CloneArgs {}

handler! {
    /// `clone3(args, size)`: [`clone`] with its arguments in a struct, which
    /// glibc 2.34+ uses for `pthread_create`. Threads only: anything else
    /// (glibc's `posix_spawn`, a vfork) is `ENOSYS`, so glibc makes that
    /// call with `clone` instead, which a kernel with child processes
    /// serves (`purebin_posix::spawn::Processes`).
    /// The new thread's stack pointer is `stack + stack_size`. `set_tid`
    /// and `cgroup`, past the first 64 bytes, are UNSUPPORTED if given. The
    /// exit signal is ignored.
    pub fn clone3(ctx, args: UserPtr<CloneArgs>, size: usize) -> SysResult {
        const CLONE_ARGS_SIZE_VER0: usize = 64;
        if !(CLONE_ARGS_SIZE_VER0..=4096).contains(&size) {
            return Err(Errno::EINVAL);
        }
        let a = args.read(ctx)?;
        if a.flags & CLONE_THREAD == 0 {
            return Err(Errno::ENOSYS);
        }
        // Fields after the first version (set_tid, set_tid_size, cgroup) must be zero.
        let extra = UserPtr::<u8>::new(args.addr() + CLONE_ARGS_SIZE_VER0 as u64).to_vec(ctx, size - CLONE_ARGS_SIZE_VER0)?;
        if extra.iter().any(|&b| b != 0) {
            return Err(ctx.unsupported(format_args!("clone3 set_tid or cgroup")));
        }
        let sp = if a.stack != 0 { a.stack + a.stack_size } else { 0 };
        spawn_thread(ctx, a.flags, sp, UserPtr::new(a.parent_tid), a.tls, UserPtr::new(a.child_tid))
    }
}

/// A new thread's or child's registers: the caller's, with the result 0
/// (what `clone` returns there) and the stack pointer `stack` (if not 0).
pub(crate) fn child_frame(ctx: &Ctx<'_>, stack: u64) -> TrapFrame {
    let mut frame = *ctx.frame;
    frame.set_result(0);
    if stack != 0 {
        frame.set_sp(stack);
    }
    frame
}

/// What `clone` and `clone3` share: a new thread with the registers of
/// [`child_frame`].
pub(crate) fn spawn_thread(
    ctx: &mut Ctx<'_>,
    flags: u64,
    stack: u64,
    parent_tid: UserPtr<u32>,
    tls: u64,
    child_tid: UserPtr<u32>,
) -> SysResult {
    if flags & (CLONE_VM | CLONE_THREAD) != CLONE_VM | CLONE_THREAD {
        return Err(ctx.unsupported(format_args!(
            "only threads (CLONE_VM | CLONE_THREAD), no new processes (flags {flags:#x})"
        )));
    }
    let unknown = flags
        & !(CLONE_SHARED
            | CLONE_SETTLS
            | CLONE_PARENT_SETTID
            | CLONE_CHILD_CLEARTID
            | CLONE_CHILD_SETTID
            | CLONE_DETACHED
            | 0xff);
    if unknown != 0 {
        return Err(ctx.unsupported(format_args!("clone flags {unknown:#x}")));
    }
    let tls = if flags & CLONE_SETTLS != 0 {
        Some(thread::ThreadPointer::new(tls).ok_or(Errno::EPERM)?) // as Linux
    } else {
        None
    };
    let frame = child_frame(ctx, stack);
    let ctid = if flags & CLONE_CHILD_CLEARTID != 0 {
        child_tid.addr()
    } else {
        0
    };
    let Some(tid) = thread::spawn(frame, tls, ctid) else {
        // RAM ran out: not the program's doing, so not its result.
        ctx.kernel_lock()?;
        purebin_machine::klog!(
            "{}no memory for another thread",
            process::Label
        );
        ctx.caller().abort("no memory for another thread", true);
        return Err(Errno::EAGAIN);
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
    /// program with its status. `exit_group` is
    /// [`purebin_posix::process::exit`](crate::process::exit).
    pub fn exit_thread(ctx, status: i32) -> SysResult {
        if thread::is_last() {
            ctx.kernel_lock()?; // the process ends: its subsystems' hooks
        }
        thread::exit_current((status & 0xff) as u32);
        Ok(0)
    }
}

handler! {
    /// `gettid()`: the calling thread's id. The main thread's is 1, its pid.
    pub fn gettid(ctx) -> SysResult {
        Ok(ctx.tid())
    }
}

/// The deadline (ns since boot) of an absolute timeout. With `realtime`,
/// `t` is on the wall clock the program sees (`CLOCK_REALTIME`, from
/// [`realtime_base_ns`](crate::time::realtime_base_ns)); otherwise it's on
/// `CLOCK_MONOTONIC`, the time since boot.
fn deadline_at(t: Timespec, realtime: bool) -> Result<u64, Errno> {
    let ns = timespec_ns(t)?;
    let epoch = if realtime {
        time::realtime_base_ns()
    } else {
        0
    };
    Ok(ns.saturating_sub(epoch))
}

handler! {
    /// `futex(addr, op, val, timeout, addr2, val3)`, private or not:
    /// - `FUTEX_WAIT`, with a relative timeout, and `FUTEX_WAIT_BITSET`,
    ///   with an absolute one on `CLOCK_MONOTONIC`, or on `CLOCK_REALTIME`
    ///   with `FUTEX_CLOCK_REALTIME` (Rust std and glibc use it);
    /// - `FUTEX_WAKE` and `FUTEX_WAKE_BITSET`;
    /// - `FUTEX_REQUEUE` and `FUTEX_CMP_REQUEUE`: musl's
    ///   `pthread_cond_broadcast` moves waiters to the mutex with them.
    ///
    /// Bitsets must be `FUTEX_BITSET_MATCH_ANY`. Other bitsets and the
    /// remaining operations (PI futexes, `FUTEX_WAKE_OP`) are UNSUPPORTED.
    /// Shortcut: private and shared futexes are the same, as if there were
    /// one address space.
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
            return Err(ctx.unsupported(format_args!("futex bitset {val3:#x} (only FUTEX_BITSET_MATCH_ANY)")));
        }
        match cmd {
            FUTEX_WAIT | FUTEX_WAIT_BITSET => {
                if addr.read(ctx)? != val {
                    return Err(Errno::EAGAIN);
                }
                let deadline = match (timeout.is_null(), cmd) {
                    (true, _) => None,
                    (false, FUTEX_WAIT) => Some(deadline_after(timeout.read(ctx)?)?),
                    (false, _) => Some(deadline_at(timeout.read(ctx)?, op & FUTEX_CLOCK_REALTIME != 0)?),
                };
                ctx.block(Key::Futex(addr.addr()), deadline, OnWake::Return(0));
                Err(Errno::ETIMEDOUT)
            }
            FUTEX_WAKE | FUTEX_WAKE_BITSET => {
                addr.read(ctx)?; // EFAULT check
                // Like Linux's futex_wake, a wake of 0 (or < 0) threads wakes one.
                let me = process::current_process();
                Ok(thread::wake_futex(me, addr.addr(), (val as i32).max(1) as usize) as u64)
            }
            FUTEX_REQUEUE | FUTEX_CMP_REQUEUE => {
                if cmd == FUTEX_CMP_REQUEUE && addr.read(ctx)? != val3 {
                    return Err(Errno::EAGAIN);
                }
                addr2.read(ctx)?; // EFAULT check
                // The 4th argument is a count here, not a timeout pointer.
                let max_requeue = timeout.addr() as u32 as i32;
                if max_requeue < 0 || (val as i32) < 0 {
                    return Err(Errno::EINVAL);
                }
                // Unlike a wake, a requeue wakes exactly `val`: musl passes 0.
                let me = process::current_process();
                let woken = thread::wake_futex(me, addr.addr(), val as usize);
                let max = max_requeue as usize;
                let moved = thread::requeue_futex(me, addr.addr(), addr2.addr(), max);
                // Linux returns woken + requeued for CMP_REQUEUE, woken for REQUEUE.
                Ok(if cmd == FUTEX_CMP_REQUEUE { woken + moved } else { woken } as u64)
            }
            other => Err(ctx.unsupported(format_args!("futex operation {other}"))),
        }
    }
}

handler! {
    /// `nanosleep(req, rem)`: blocks the thread for `req` while other
    /// threads run. A signal never interrupts it, so `rem` is untouched.
    pub fn nanosleep(ctx, req: UserPtr<Timespec>) -> SysResult {
        let deadline = deadline_after(req.read(ctx)?)?;
        ctx.block(Key::Timeout, Some(deadline), OnWake::Return(0));
        Ok(0)
    }
}

handler! {
    /// `clock_nanosleep(clock, flags, req, rem)`: as `nanosleep` for a
    /// relative time. With `TIMER_ABSTIME`, it sleeps until `req` on a
    /// monotonic clock, or on `CLOCK_REALTIME` as the program's
    /// `clock_gettime` reads it. Never interrupted, so `rem` is untouched.
    pub fn clock_nanosleep(ctx, clock: i32, flags: u32, req: UserPtr<Timespec>) -> SysResult {
        const TIMER_ABSTIME: u32 = 1;
        let realtime = match clock {
            0 => true,
            1 | 7 => false,
            _ => return Err(Errno::EINVAL),
        };
        let t = req.read(ctx)?;
        let deadline = if flags & TIMER_ABSTIME == 0 { deadline_after(t)? } else { deadline_at(t, realtime)? };
        ctx.block(Key::Timeout, Some(deadline), OnWake::Return(0));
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
    /// `tgkill(tgid, tid, sig)` and `tkill(tid, sig)`, for `SIGURG` only,
    /// which Go's runtime sends to preempt a long-running goroutine.
    /// Shortcut: it's dropped. The kernel preempts threads, but goroutines
    /// are then preempted only cooperatively, at function calls. Other
    /// signals are UNSUPPORTED, as signals aren't delivered to threads.
    pub fn tgkill_drop_sigurg(ctx, a: i32, b: i32, c: i32) -> SysResult {
        const SIGURG: i32 = 23;
        let sig = if ctx.nr == nr::TKILL { b } else { c };
        let _ = a;
        if sig == SIGURG {
            return Ok(0);
        }
        Err(ctx.unsupported(format_args!("signal {sig}: signals are never delivered")))
    }
}

handler! {
    /// `set_robust_list(head, len)`: checks `len` (`EINVAL` unless 24, as on
    /// Linux) and forgets the list. glibc registers one per thread at start.
    /// Shortcut: Linux walks the list only when a thread exits holding a
    /// robust mutex (`PTHREAD_MUTEX_ROBUST`), to let the next locker know.
    pub fn set_robust_list(_ctx, _head: u64, len: usize) -> SysResult {
        if len != 24 { Err(Errno::EINVAL) } else { Ok(0) }
    }
}
