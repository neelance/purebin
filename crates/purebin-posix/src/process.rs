//! Process lifetime and identity.

use purebin_machine::args::UserPtr;
use purebin_machine::handler;
use purebin_machine::syscall::Errno;

/// Registers on `p` what a static musl program does to start and exit,
/// whatever else it does: `set_tid_address`, `sched_getaffinity` (one
/// CPU), `ioctl` (whether stdout is a terminal: it isn't), `exit_group`.
/// None reaches beyond the process. With [`mem::heap`](crate::mem::heap)
/// and [`fd::io`](crate::fd::io), a harness's own table then lists only
/// what says something about the program (files, writes, pipes,
/// processes, the network, time), and none of theirs (a syscall
/// registered twice panics).
pub fn startup(p: &purebin_machine::Process) {
    purebin_machine::syscalls!(p, {
        SET_TID_ADDRESS   => set_tid_address,
        SCHED_GETAFFINITY => sched_getaffinity_one_cpu,
        IOCTL             => crate::console::ioctl_not_a_tty,
        EXIT_GROUP        => exit,
    });
}

/// Registers on `p` what a static Rust program (std, on musl) needs
/// whatever else it does: [`startup`], [`mem::heap`](crate::mem::heap),
/// [`fd::io`](crate::fd::io) on `fds`; std's start (`ppoll` on its
/// stdio: none ready; the signal handlers and masks it sets up and its
/// stack-overflow handler's stack, accepted: signals are never
/// delivered); and memory (`mremap`, a large `realloc`: copied).
/// Shortcut: `mprotect` does nothing (every page stays accessible).
/// None reaches beyond the process: a harness's table adds only what
/// says something about the program.
pub fn rust_std(p: &purebin_machine::Process, fds: &'static crate::fd::Fds) {
    startup(p);
    crate::mem::heap(p);
    crate::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        PPOLL          => crate::console::ppoll_none_ready,
        RT_SIGACTION   => crate::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK => crate::signal::rt_sigprocmask_ignore,
        SIGALTSTACK    => crate::signal::sigaltstack_ignore,
        MREMAP         => crate::mem::mremap_copy,
        MPROTECT       => crate::ignore,
    });
}

handler! {
    /// `exit_group(status)`: ends the calling program (all its threads)
    /// with `status` (low 8 bits): the kernel's exit code, and so xtask's,
    /// if the harness says so (`k.exit_code(p)`). Also fine for `exit` in a single-threaded program; with
    /// threads, use [`purebin_posix::thread::exit_thread`](crate::thread::exit_thread) for `exit`.
    pub fn exit(_ctx, status: i32) -> SysResult {
        purebin_machine::process::end_current_process((status & 0xff) as u32);
        Ok(0)
    }
}

handler! {
    /// `set_tid_address(tidptr)`: returns the thread id and remembers
    /// `tidptr`, which is zeroed and futex-woken when the thread exits (see
    /// [`purebin_posix::thread`](crate::thread)).
    pub fn set_tid_address(ctx, tidptr: u64) -> SysResult {
        purebin_machine::thread::set_clear_child_tid(tidptr);
        Ok(ctx.tid())
    }
}

handler! {
    /// `sched_getaffinity(pid, len, mask)`: the program may run on CPU 0 only.
    /// Returns the number of mask bytes written, like the raw Linux syscall.
    pub fn sched_getaffinity_one_cpu(ctx, _pid: i32, len: usize, mask: UserPtr<u64>) -> SysResult {
        if len < 8 {
            return Err(Errno::EINVAL);
        }
        mask.write(ctx, 1)?;
        Ok(8)
    }
}

handler! {
    /// `sched_getparam(pid, param)`: priority 0, every thread's: they all
    /// run under `SCHED_OTHER` (time slices, [`sched_getscheduler_other`]).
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
    /// `getpid()`: the calling program's pid ([`PID`](purebin_machine::process::PID) for the first). (Also
    /// right for `gettid()` in a single-threaded program; see
    /// [`purebin_posix::thread::gettid`](crate::thread::gettid).)
    pub fn getpid(_ctx) -> SysResult {
        Ok(purebin_machine::process::current_process().pid())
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
    /// `getpgid(pid)`, `getsid(pid)` (and `getpgrp`): no process groups or
    /// sessions; every process leads its own, so the answer is `pid` (0:
    /// the caller's).
    pub fn getpgid_own(_ctx, pid: i32) -> SysResult {
        Ok(if pid == 0 { purebin_machine::process::current_process().pid() } else { pid as u64 })
    }
}

handler! {
    /// `setpgid(pid, pgid)`, `setsid()`: accepted, nothing changes (no
    /// process groups or sessions: no job control, no terminal).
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
        const FIELDS: [&[u8]; 6] = [b"Linux", b"purebin", b"6.1.0-purebin", b"#1", b"aarch64", b"(none)"];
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
    /// read back as unlimited, except `RLIMIT_NOFILE` = the fd table size
    /// (soft = hard, so nothing tries to raise it) and `RLIMIT_STACK`, whose
    /// soft limit is the stack size (`p.stack_size`). Shortcut: setting a
    /// limit does nothing (nothing enforces limits anyway).
    pub fn prlimit64(ctx, pid: i32, resource: u32, _new: UserPtr<Rlimit>, old: UserPtr<Rlimit>) -> SysResult {
        const RLIMIT_STACK: u32 = 3;
        const RLIMIT_NOFILE: u32 = 7;
        const RLIM_INFINITY: u64 = u64::MAX;
        if pid != 0 && pid as u64 != purebin_machine::process::current_process().pid() {
            return Err(Errno(3)); // ESRCH
        }
        if resource > 15 {
            return Err(Errno::EINVAL);
        }
        if !old.is_null() {
            let n = crate::fd::MAX_FDS as u64;
            let stack = (purebin_machine::process::STACK_TOP - ctx.process().stack_bottom) as u64;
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
    /// sets empty), like an ordinary user's process; Node then trusts its
    /// environment variables. `data` (two 12-byte entries for the 64-bit
    /// header versions) may be NULL to just probe the header.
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
const _: () = assert!(core::mem::size_of::<SysInfo>() == 112);

handler! {
    /// `sysinfo(info)`: uptime since boot, the kernel's RAM (total and free,
    /// in bytes), no swap, load 0, and the number of threads as `procs`.
    pub fn sysinfo(ctx, info: UserPtr<SysInfo>) -> SysResult {
        let s = SysInfo {
            uptime: (purebin_machine::clock::uptime_ns() / 1_000_000_000) as i64,
            totalram: purebin_machine::mmu::RAM_SIZE as u64,
            freeram: purebin_machine::mmu::free_memory() as u64,
            procs: purebin_machine::thread::count() as u16,
            mem_unit: 1,
            ..SysInfo::default()
        };
        info.write(ctx, s)?;
        Ok(0)
    }
}

handler! {
    /// `getppid()`: 0, no parent (like Linux's first process). For a
    /// program whose children ask, use `procs.getppid()`
    /// ([`Processes`](crate::spawn::Processes)).
    pub fn getppid(_ctx) -> SysResult {
        Ok(0)
    }
}

handler! {
    /// `umask(mask)`: sets the file mode creation mask and returns the old
    /// one (022 at start). Shortcut: kept for programs that read it back
    /// (Node's `process.umask()`), but the file systems here ignore modes on
    /// creation.
    pub fn umask(_ctx, mask: u32) -> SysResult {
        static UMASK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0o022);
        Ok(UMASK.swap(mask & 0o777, core::sync::atomic::Ordering::Relaxed) as u64)
    }
}

handler! {
    /// `getrusage(who, usage)`: user CPU time = time since boot (one CPU,
    /// nothing else runs), system time 0, maximum resident size = the RAM
    /// in use (KiB), all other counters 0. Shortcut: the same for
    /// `RUSAGE_SELF`, `RUSAGE_THREAD` and `RUSAGE_CHILDREN`.
    pub fn getrusage(ctx, _who: i32, usage: UserPtr<[u64; 18]>) -> SysResult {
        let ns = purebin_machine::clock::uptime_ns();
        let mut r = [0u64; 18];
        r[0] = ns / 1_000_000_000; // ru_utime.tv_sec
        r[1] = ns % 1_000_000_000 / 1000; // ru_utime.tv_usec
        r[4] = ((purebin_machine::mmu::RAM_SIZE - purebin_machine::mmu::free_memory()) >> 10) as u64; // ru_maxrss (KiB)
        usage.write(ctx, r)?;
        Ok(0)
    }
}
