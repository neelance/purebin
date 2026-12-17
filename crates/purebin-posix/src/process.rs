//! Process lifetime and identity.

use core::sync::atomic::{AtomicU32, Ordering};

use purebin_machine::args::UserPtr;
use purebin_machine::syscall::Errno;
use purebin_machine::{Process, clock, handler, mmu, process, thread};

use crate::fd::Fds;
use crate::poll::Poll;
use crate::{console, fd, mem, random, signal, time};

/// Registers on `p` what a static musl program does to start and exit,
/// whatever else it does: `set_tid_address`, `sched_getaffinity` (every
/// core the kernel uses), `ioctl` (whether stdout is a terminal: it isn't) and
/// `exit_group`. None reaches beyond the process. With [`mem::heap`] and
/// [`fd::io`], a harness's own table then lists only what says something
/// about the program: files, writes, pipes, processes, the network, time.
/// It must list none of theirs, as a syscall registered twice panics.
pub fn startup(p: &Process) {
    start(p);
    purebin_machine::syscalls!(p, {
        IOCTL => console::ioctl_not_a_tty,
    });
}

/// [`startup`] without `ioctl`, for a table that has one on its
/// descriptors ([`fs::glibc`](crate::fs::glibc)).
pub(crate) fn start(p: &Process) {
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => set_tid_address,
        SCHED_GETAFFINITY => sched_getaffinity_all_cpus,
        EXIT_GROUP        => exit,
    });
}

/// Registers on `p` what a static Rust program (std, on musl) needs
/// whatever else it does: [`startup`], [`mem::heap`] and [`fd::io`] on
/// `fds`, std's start, and `mremap` (a large `realloc`), which copies.
/// At its start std `ppoll`s its stdio (none is ready), and sets up
/// signal handlers, masks and its stack-overflow handler's stack, all
/// accepted, as signals are never delivered. Shortcut: `mprotect` does
/// nothing, so every page stays accessible. None reaches beyond the
/// process.
pub fn rust_std(p: &Process, fds: &'static Fds) {
    rust_start(p, fds);
    purebin_machine::syscalls!(p, {
        PPOLL          => console::ppoll_none_ready,
    });
}

/// [`rust_std`] for a program on tokio's reactor (an async server): its
/// `ppoll` waits, and the reactor's eventfd and epoll are there, on
/// `fds`, in the returned [`Poll`]; random keys for its hash maps, its
/// thread's id and the clock.
pub fn rust_tokio(p: &Process, fds: &'static Fds) -> &'static Poll {
    rust_start(p, fds);
    let poll = Poll::new(fds);
    purebin_machine::syscalls!(p, {
        PPOLL          => poll.ppoll(),
        EVENTFD2       => poll.eventfd2(),
        EPOLL_CREATE1  => poll.epoll_create1(),
        EPOLL_CTL      => poll.epoll_ctl(),
        EPOLL_PWAIT    => poll.epoll_pwait(),
        GETRANDOM      => random::getrandom,
        GETTID         => crate::thread::gettid,
        CLOCK_GETTIME  => time::clock_gettime,
    });
    poll
}

/// Registers on `p` what a dynamically linked glibc program with threads
/// needs besides [`fs::glibc`](crate::fs::glibc), whatever else it does:
/// starting threads (`clone3`, as glibc's `pthread_create` does), their
/// basics (`futex`, `exit`, `gettid`, `getpid`), their scheduling
/// (`sched_getparam`, `sched_getscheduler`, `sched_yield`), a thread
/// sleeping a moment (`clock_nanosleep`), randomness (`getrandom`), and
/// malloc's `madvise` and `mremap`. None reaches beyond the process.
///
/// Shortcuts: `mremap` copies to a new region; `prctl` (thread names)
/// does nothing; signal masks are accepted (`rt_sigprocmask`), as signals
/// are never delivered. Handlers (`rt_sigaction`) are the harness's: kept
/// for a program that learns of a child's end from `SIGCHLD`.
pub fn glibc_threads(p: &Process) {
    purebin_machine::syscalls!(p, {
        CLONE3             => crate::thread::clone3,
        FUTEX              => crate::thread::futex,
        EXIT               => crate::thread::exit_thread,
        GETTID             => crate::thread::gettid,
        GETPID             => getpid,
        SCHED_GETPARAM     => sched_getparam_other,
        SCHED_GETSCHEDULER => sched_getscheduler_other,
        SCHED_YIELD        => crate::thread::sched_yield,
        CLOCK_NANOSLEEP    => crate::thread::clock_nanosleep,
        GETRANDOM          => random::getrandom,
        MADVISE            => mem::madvise,
        MREMAP             => mem::mremap_copy,
        PRCTL              => crate::ignore,
        RT_SIGPROCMASK     => signal::rt_sigprocmask_ignore,
    });
}

/// Registers on `p` who the program is: `getuid`, `geteuid`, `getgid`
/// and `getegid` all 0 ([`getuid_root`]). Shortcut: it runs as root.
pub fn root(p: &Process) {
    purebin_machine::syscalls!(p, {
        GETUID  => getuid_root,
        GETEUID => getuid_root,
        GETGID  => getuid_root,
        GETEGID => getuid_root,
    });
}

/// [`rust_std`] without `ppoll`.
fn rust_start(p: &Process, fds: &'static Fds) {
    startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        RT_SIGACTION   => signal::rt_sigaction_ignore,
        RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
        SIGALTSTACK    => signal::sigaltstack_ignore,
        MREMAP         => mem::mremap_copy,
        MPROTECT       => crate::ignore,
    });
}

handler! {
    /// `exit_group(status)`: ends the calling program, all its threads,
    /// with the low 8 bits of `status`. That's the kernel's exit code, and
    /// so xtask's, if setup returns `p`. Also fine
    /// for `exit` in a single-threaded program; with threads, use
    /// [`purebin_posix::thread::exit_thread`](crate::thread::exit_thread)
    /// for `exit`.
    pub fn exit(_ctx, status: i32) -> SysResult {
        process::end_current_process((status & 0xff) as u32);
        Ok(0)
    }
}

handler! {
    /// `set_tid_address(tidptr)`: returns the thread id and remembers
    /// `tidptr`, which is zeroed and futex-woken when the thread exits.
    pub fn set_tid_address(ctx, tidptr: u64) -> SysResult {
        thread::set_clear_child_tid(tidptr);
        Ok(ctx.tid())
    }
}

handler! {
    /// `sched_getaffinity(pid, len, mask)`: the program may run on every
    /// core the kernel uses, as its threads do: Go and Node size their
    /// thread pools by it. Returns the number of mask bytes written, like
    /// the raw Linux syscall.
    pub fn sched_getaffinity_all_cpus(ctx, _pid: i32, len: usize, mask: UserPtr<u64>) -> SysResult {
        if len < 8 {
            return Err(Errno::EINVAL);
        }
        let n = purebin_machine::cores::count();
        mask.write(ctx, if n >= 64 { u64::MAX } else { (1u64 << n) - 1 })?;
        Ok(8)
    }
}

handler! {
    /// `sched_getparam(pid, param)`: priority 0. Every thread runs under
    /// `SCHED_OTHER`, in time slices ([`sched_getscheduler_other`]).
    /// Shortcut: `pid` isn't checked.
    pub fn sched_getparam_other(ctx, _pid: i32, param: UserPtr<u32>) -> SysResult {
        param.write(ctx, 0)?;
        Ok(0)
    }
}

handler! {
    /// `sched_getscheduler(pid)`: `SCHED_OTHER` (0), every thread's.
    /// Shortcut: `pid` isn't checked.
    pub fn sched_getscheduler_other(_ctx, _pid: i32) -> SysResult {
        Ok(0)
    }
}

handler! {
    /// `getpid()`: the calling program's pid
    /// ([`PID`](purebin_machine::process::PID) for the first). Also right
    /// for `gettid()` in a single-threaded program; with threads, use
    /// [`purebin_posix::thread::gettid`](crate::thread::gettid).
    pub fn getpid(_ctx) -> SysResult {
        Ok(process::current_process().pid())
    }
}

handler! {
    /// `getuid()`, `geteuid()`, `getgid()`, `getegid()`: always 0. Shortcut:
    /// the program runs as root.
    pub fn getuid_root(_ctx) -> SysResult {
        Ok(0)
    }
}

handler! {
    /// `getpgid(pid)`, `getsid(pid)` and `getpgrp()`: there are no process
    /// groups or sessions. Every process leads its own, so the answer is
    /// `pid`, or the caller's for 0.
    pub fn getpgid_own(_ctx, pid: i32) -> SysResult {
        Ok(if pid == 0 { process::current_process().pid() } else { pid as u64 })
    }
}

handler! {
    /// `setpgid(pid, pgid)`, `setsid()`: accepted, and nothing changes.
    /// There are no process groups or sessions, as there's no job control
    /// and no terminal.
    pub fn setpgid_ignore(_ctx) -> SysResult {
        Ok(0)
    }
}

handler! {
    /// `getgroups(size, list)`: no supplementary groups (0).
    pub fn getgroups_none(_ctx) -> SysResult {
        Ok(0)
    }
}

handler! {
    /// `getresuid(ruid, euid, suid)` and `getresgid(...)`: all 0 (root), as
    /// [`getuid_root`].
    pub fn getresuid_root(ctx, r: UserPtr<u32>, e: UserPtr<u32>, s: UserPtr<u32>) -> SysResult {
        for p in [r, e, s] {
            p.write(ctx, 0)?;
        }
        Ok(0)
    }
}

/// `struct utsname`: six NUL-terminated `char[65]` fields.
pub type Utsname = [[u8; 65]; 6];

handler! {
    /// `uname(buf)`: `Linux purebin 6.1.0-purebin #1 aarch64`, domain `(none)`.
    /// Shortcut: fixed strings; `release` is plausible for glibc/musl version
    /// checks.
    pub fn uname(ctx, buf: UserPtr<Utsname>) -> SysResult {
        const FIELDS: [&[u8]; 6] = [b"Linux", b"purebin", b"6.1.0-purebin", b"#1", purebin_machine::arch::PLATFORM.as_bytes(), b"(none)"];
        let mut u: Utsname = [[0; 65]; 6];
        for (field, value) in u.iter_mut().zip(FIELDS) {
            field[..value.len()].copy_from_slice(value);
        }
        buf.write(ctx, u)?;
        Ok(0)
    }
}

/// `struct rlimit { rlim_t cur, max; }`
pub type Rlimit = [u64; 2];

handler! {
    /// `prlimit64(pid, resource, new, old)` for the calling process: limits
    /// read back as unlimited, with two exceptions. `RLIMIT_NOFILE` is the
    /// fd table size, soft and hard, so nothing tries to raise it.
    /// `RLIMIT_STACK`'s soft limit is the stack size (`p.stack_size`).
    /// Shortcut: setting a limit does nothing; nothing enforces limits
    /// anyway.
    pub fn prlimit64(ctx, pid: i32, resource: u32, _new: UserPtr<Rlimit>, old: UserPtr<Rlimit>) -> SysResult {
        const RLIMIT_STACK: u32 = 3;
        const RLIMIT_NOFILE: u32 = 7;
        const RLIM_INFINITY: u64 = u64::MAX;
        if pid != 0 && pid as u64 != process::current_process().pid() {
            return Err(Errno::ESRCH);
        }
        if resource > 15 {
            return Err(Errno::EINVAL);
        }
        if !old.is_null() {
            let n = fd::MAX_FDS as u64;
            let stack = (process::STACK_TOP - ctx.process().stack_bottom) as u64;
            let limit = match resource {
                RLIMIT_NOFILE => [n, n],
                RLIMIT_STACK => [stack, RLIM_INFINITY],
                _ => [RLIM_INFINITY; 2],
            };
            old.write(ctx, limit)?;
        }
        Ok(0)
    }
}

handler! {
    /// `capget(header, data)`: the program has no capabilities (all three
    /// sets empty), like an ordinary user's process, so Node trusts its
    /// environment variables. `data` holds two 12-byte entries for the
    /// 64-bit header versions; it may be NULL to just probe the header.
    pub fn capget_none(ctx, _header: UserPtr<[u32; 2]>, data: UserPtr<[u32; 6]>) -> SysResult {
        if !data.is_null() {
            data.write(ctx, [0; 6])?;
        }
        Ok(0)
    }
}

/// `struct sysinfo` on 64-bit Linux (112 bytes).
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct SysInfo {
    pub uptime: i64,
    pub loads: [u64; 3],
    pub totalram: u64,
    pub freeram: u64,
    pub sharedram: u64,
    pub bufferram: u64,
    pub totalswap: u64,
    pub freeswap: u64,
    pub procs: u16,
    pub pad: [u16; 3],
    pub totalhigh: u64,
    pub freehigh: u64,
    pub mem_unit: u32,
    pub reserved: [u32; 1],
}

// SAFETY: integers only, `#[repr(C)]`: any bytes are a value.
unsafe impl purebin_machine::Plain for SysInfo {}
const _: () = assert!(size_of::<SysInfo>() == 112);

handler! {
    /// `sysinfo(info)`: uptime since boot, the kernel's RAM (total and free,
    /// in bytes), no swap, load 0, and the number of threads as `procs`.
    pub fn sysinfo(ctx, info: UserPtr<SysInfo>) -> SysResult {
        let s = SysInfo {
            uptime: (clock::uptime_ns() / 1_000_000_000) as i64,
            totalram: mmu::RAM_SIZE as u64,
            freeram: mmu::free_memory() as u64,
            procs: thread::count() as u16,
            mem_unit: 1,
            ..SysInfo::default()
        };
        info.write(ctx, s)?;
        Ok(0)
    }
}

handler! {
    /// `getppid()`: 0, no parent, like Linux's first process. For a program
    /// whose children ask, use `procs.getppid()`
    /// ([`Processes`](crate::spawn::Processes)).
    pub fn getppid(_ctx) -> SysResult {
        Ok(0)
    }
}

handler! {
    /// `umask(mask)`: sets the file mode creation mask and returns the old
    /// one (022 at start). Shortcut: it's kept for programs that read it
    /// back (Node's `process.umask()`), but the file systems here ignore
    /// modes on creation, and the mask is one for all processes.
    pub fn umask(_ctx, mask: u32) -> SysResult {
        static UMASK: AtomicU32 = AtomicU32::new(0o022);
        Ok(UMASK.swap(mask & 0o777, Ordering::Relaxed) as u64)
    }
}

handler! {
    /// `getrusage(who, usage)`: the user CPU time is the time since boot
    /// (a shortcut: as if nothing else ran), the maximum resident size the RAM in
    /// use, and every other counter 0. Shortcut: the same for
    /// `RUSAGE_SELF`, `RUSAGE_THREAD` and `RUSAGE_CHILDREN`.
    pub fn getrusage(ctx, _who: i32, usage: UserPtr<[u64; 18]>) -> SysResult {
        let ns = clock::uptime_ns();
        let mut r = [0u64; 18];
        r[0] = ns / 1_000_000_000; // ru_utime.tv_sec
        r[1] = ns % 1_000_000_000 / 1000; // ru_utime.tv_usec
        r[4] = ((mmu::RAM_SIZE - mmu::free_memory()) >> 10) as u64; // ru_maxrss (KiB)
        usage.write(ctx, r)?;
        Ok(0)
    }
}
