//! x86_64's syscalls that AArch64 doesn't have, as the call AArch64 makes
//! instead: `open(path, flags, mode)` is `openat(AT_FDCWD, path, flags,
//! mode)`, `poll` is `ppoll`, `fork` is `clone`. Dispatch translates
//! before it looks up the handler (`syscall::dispatch`), so a harness
//! registers the same syscalls on both architectures, and one handler
//! serves both forms. The summary and stop reports name the call made.
//!
//! `clone` itself is translated too: x86_64 takes its last two arguments
//! in the other order (`child_tid`, then `tls`).
//!
//! `arch_prctl`, which sets the thread pointer, is answered here: on
//! AArch64 a program sets it without a syscall.
//!
//! `time` is `clock_gettime(CLOCK_REALTIME)`, its result the seconds;
//! `alarm` is `setitimer(ITIMER_REAL)`, its result the old timer's.
//!
//! A structure the AArch64 call takes and the x86_64 one doesn't (a
//! timeout given as milliseconds or a `timeval` (`poll`, `select`), the
//! timers of `alarm`) is written below the program's stack, under its red
//! zone, where the thread doesn't keep anything; if that can't be
//! written, the call gets a pointer that faults (`EFAULT`).

use super::trap::TrapFrame;
use crate::mmu::{UserAddr, copy_in, copy_out};
use crate::nr;
use crate::syscall::{Errno, Native};
use crate::thread::ThreadPointer;

const AT_FDCWD: u64 = -100i64 as u64;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const SIGCHLD: u64 = 17;
const CLONE_VM: u64 = 0x100;
const CLONE_VFORK: u64 = 0x4000;
const F_GETFD: u64 = 1;
const CLOCK_REALTIME: u64 = 0;
const ITIMER_REAL: u64 = 0;
/// `O_WRONLY | O_CREAT | O_TRUNC`: `creat`.
const CREAT_FLAGS: u64 = 0o1101;
/// A pointer that faults, for a timeout that couldn't be written.
const BAD: u64 = u64::MAX;

/// The call `frame` makes, as AArch64 would make it; `None` if it was a
/// call AArch64 makes no syscall for, answered here ([`arch_prctl`]).
pub(crate) fn translate(frame: &mut TrapFrame) -> Option<Native> {
    let n = frame.syscall_nr();
    let a = frame.syscall_args();
    if n == nr::ARCH_PRCTL {
        let result = arch_prctl(a[0] as u32, a[1]);
        frame.set_result(result);
        return None;
    }
    let call = |nr: usize, args: [u64; 6]| Native { nr, args, finish: None };
    Some(match n {
        nr::OPEN => call(nr::OPENAT, [AT_FDCWD, a[0], a[1], a[2], 0, 0]),
        nr::CREAT => call(nr::OPENAT, [AT_FDCWD, a[0], CREAT_FLAGS, a[1], 0, 0]),
        nr::STAT => call(nr::NEWFSTATAT, [AT_FDCWD, a[0], a[1], 0, 0, 0]),
        nr::LSTAT => call(nr::NEWFSTATAT, [AT_FDCWD, a[0], a[1], AT_SYMLINK_NOFOLLOW, 0, 0]),
        nr::ACCESS => call(nr::FACCESSAT, [AT_FDCWD, a[0], a[1], 0, 0, 0]),
        nr::READLINK => call(nr::READLINKAT, [AT_FDCWD, a[0], a[1], a[2], 0, 0]),
        nr::MKDIR => call(nr::MKDIRAT, [AT_FDCWD, a[0], a[1], 0, 0, 0]),
        nr::RMDIR => call(nr::UNLINKAT, [AT_FDCWD, a[0], AT_REMOVEDIR, 0, 0, 0]),
        nr::UNLINK => call(nr::UNLINKAT, [AT_FDCWD, a[0], 0, 0, 0, 0]),
        nr::RENAME => call(nr::RENAMEAT, [AT_FDCWD, a[0], AT_FDCWD, a[1], 0, 0]),
        nr::LINK => call(nr::LINKAT, [AT_FDCWD, a[0], AT_FDCWD, a[1], 0, 0]),
        nr::SYMLINK => call(nr::SYMLINKAT, [a[0], AT_FDCWD, a[1], 0, 0, 0]),
        nr::CHMOD => call(nr::FCHMODAT, [AT_FDCWD, a[0], a[1], 0, 0, 0]),
        nr::CHOWN => call(nr::FCHOWNAT, [AT_FDCWD, a[0], a[1], a[2], 0, 0]),
        nr::LCHOWN => call(nr::FCHOWNAT, [AT_FDCWD, a[0], a[1], a[2], AT_SYMLINK_NOFOLLOW, 0]),
        nr::MKNOD => call(nr::MKNODAT, [AT_FDCWD, a[0], a[1], a[2], 0, 0]),
        nr::PIPE => call(nr::PIPE2, [a[0], 0, 0, 0, 0, 0]),
        // dup2 of a descriptor onto itself returns it if it's open.
        nr::DUP2 if a[0] as u32 == a[1] as u32 => Native {
            nr: nr::FCNTL,
            args: [a[0], F_GETFD, 0, 0, 0, 0],
            finish: Some(|frame, _| Ok(frame.syscall_args()[1] as u32 as u64)),
        },
        nr::DUP2 => call(nr::DUP3, [a[0], a[1], 0, 0, 0, 0]),
        nr::FORK => call(nr::CLONE, [SIGCHLD, 0, 0, 0, 0, 0]),
        nr::VFORK => call(nr::CLONE, [CLONE_VM | CLONE_VFORK | SIGCHLD, 0, 0, 0, 0, 0]),
        nr::CLONE => call(nr::CLONE, [a[0], a[1], a[2], a[4], a[3], 0]),
        nr::GETPGRP => call(nr::GETPGID, [0; 6]),
        nr::GETRLIMIT => call(nr::PRLIMIT64, [0, a[0], 0, a[1], 0, 0]),
        nr::SETRLIMIT => call(nr::PRLIMIT64, [0, a[0], a[1], 0, 0, 0]),
        nr::EPOLL_CREATE => call(nr::EPOLL_CREATE1, [0; 6]),
        nr::EPOLL_WAIT => call(nr::EPOLL_PWAIT, [a[0], a[1], a[2], a[3], 0, 8]),
        nr::EVENTFD => call(nr::EVENTFD2, [a[0], 0, 0, 0, 0, 0]),
        nr::SIGNALFD => call(nr::SIGNALFD4, [a[0], a[1], a[2], 0, 0, 0]),
        nr::INOTIFY_INIT => call(nr::INOTIFY_INIT1, [0; 6]),
        // The harness's clock_gettime answers: the vDSO has no time (the
        // wall clock is the harness's), so glibc makes this call.
        nr::TIME => Native {
            nr: nr::CLOCK_GETTIME,
            args: [CLOCK_REALTIME, timespec(frame, 0, 0), 0, 0, 0, 0],
            finish: Some(time),
        },
        // The old timer goes 32 bytes above the new one, zeroed first: a
        // handler that doesn't write it reports none.
        nr::ALARM => {
            let new = scratch(frame);
            let ok = put(new, &[0, 0, a[0] as u32 as u64, 0, 0, 0, 0, 0]);
            let new = if ok { new } else { UserAddr::new(BAD) };
            Native {
                nr: nr::SETITIMER,
                args: [ITIMER_REAL, new.get(), new.above(32).get(), 0, 0, 0],
                finish: Some(alarm),
            }
        }
        nr::POLL => {
            let ms = a[2] as i32;
            let ts = if ms < 0 {
                0
            } else {
                timespec(frame, ms as u64 / 1000, (ms as u64 % 1000) * 1_000_000)
            };
            call(nr::PPOLL, [a[0], a[1], ts, 0, 8, 0])
        }
        nr::SELECT => {
            let ts = if a[4] == 0 {
                0
            } else {
                let mut tv = [0u8; 16];
                if copy_in(UserAddr::new(a[4]), &mut tv) {
                    let sec = u64::from_ne_bytes(tv[..8].try_into().unwrap());
                    let usec = u64::from_ne_bytes(tv[8..].try_into().unwrap());
                    timespec(frame, sec, usec.saturating_mul(1000))
                } else {
                    BAD
                }
            };
            call(nr::PSELECT6, [a[0], a[1], a[2], a[3], ts, 0])
        }
        _ => call(n, a),
    })
}

/// `arch_prctl(code, addr)`: sets or reads the thread's FS base, its
/// thread pointer (libc's TLS), as an AArch64 program writes or reads
/// `TPIDR_EL0` without the kernel. Other codes (GS, CPUID faulting,
/// shadow stacks) are `EINVAL`, as for a CPU without them.
fn arch_prctl(code: u32, addr: u64) -> u64 {
    const ARCH_SET_FS: u32 = 0x1002;
    const ARCH_GET_FS: u32 = 0x1003;
    const EINVAL: u64 = -22i64 as u64;
    const EFAULT: u64 = -14i64 as u64;
    const EPERM: u64 = -1i64 as u64;
    match code {
        ARCH_SET_FS => match ThreadPointer::new(addr) {
            Some(t) => {
                super::set_thread_pointer(t);
                0
            }
            None => EPERM, // as Linux
        },
        ARCH_GET_FS if copy_out(UserAddr::new(addr), &super::thread_pointer().to_ne_bytes()) => 0,
        ARCH_GET_FS => EFAULT,
        _ => EINVAL,
    }
}

/// `time(tloc)`'s result, from `clock_gettime`'s `timespec`: the
/// seconds, also written to `*tloc` unless it's null.
fn time(frame: &TrapFrame, _: u64) -> Result<u64, Errno> {
    let mut sec = [0u8; 8];
    if !copy_in(scratch(frame), &mut sec) {
        return Err(Errno::EFAULT);
    }
    let tloc = UserAddr::new(frame.syscall_args()[0]);
    if !tloc.is_null() && !copy_out(tloc, &sec) {
        return Err(Errno::EFAULT);
    }
    Ok(u64::from_ne_bytes(sec))
}

/// `alarm(seconds)`'s result, from `setitimer`'s old timer: the seconds
/// it had left, rounded up (0: none).
fn alarm(frame: &TrapFrame, _: u64) -> Result<u64, Errno> {
    let mut old = [0u8; 16];
    if !copy_in(scratch(frame).above(32 + 16), &mut old) {
        return Err(Errno::EFAULT);
    }
    let sec = u64::from_ne_bytes(old[..8].try_into().unwrap());
    let usec = u64::from_ne_bytes(old[8..].try_into().unwrap());
    Ok(sec + (usec > 0) as u64)
}

/// Where a translated call's structures go (64 bytes): below the
/// program's stack, under its 128-byte red zone, where the thread keeps
/// nothing.
fn scratch(frame: &TrapFrame) -> UserAddr {
    UserAddr::new(frame.sp()).below(128 + 64).align_down(16)
}

/// Writes `words` at `at`; false if that faults.
fn put(at: UserAddr, words: &[u64]) -> bool {
    let mut bytes = [0u8; 64];
    for (b, w) in bytes.chunks_mut(8).zip(words) {
        b.copy_from_slice(&w.to_ne_bytes());
    }
    copy_out(at, &bytes[..words.len() * 8])
}

/// Writes a `timespec` at [`scratch`]: its address, or [`BAD`].
fn timespec(frame: &TrapFrame, sec: u64, nsec: u64) -> u64 {
    let at = scratch(frame);
    if put(at, &[sec, nsec]) { at.get() } else { BAD }
}
