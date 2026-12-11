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
//! A timeout given as milliseconds or a `timeval` (`poll`, `select`) is
//! written as a `timespec` below the program's stack, under its red zone,
//! where the thread doesn't keep anything; if that can't be written, the
//! call gets a pointer that faults (`EFAULT`).

use super::trap::TrapFrame;
use crate::nr;
use crate::signal::{copy_in, copy_out};
use crate::syscall::Native;

const AT_FDCWD: u64 = -100i64 as u64;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_REMOVEDIR: u64 = 0x200;
const SIGCHLD: u64 = 17;
const CLONE_VM: u64 = 0x100;
const CLONE_VFORK: u64 = 0x4000;
const F_GETFD: u64 = 1;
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
    let call = |nr: usize, args: [u64; 6]| Native { nr, args, result: None };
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
            result: Some(a[1] as u32 as u64),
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
                if copy_in(a[4], &mut tv) {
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
    match code {
        ARCH_SET_FS => {
            super::set_thread_pointer(addr);
            0
        }
        ARCH_GET_FS if copy_out(addr, &super::thread_pointer().to_ne_bytes()) => 0,
        ARCH_GET_FS => EFAULT,
        _ => EINVAL,
    }
}

/// Writes a `timespec` below the program's stack (under its 128-byte red
/// zone): its address, or [`BAD`].
fn timespec(frame: &TrapFrame, sec: u64, nsec: u64) -> u64 {
    let at = (frame.sp() - 128 - 16) & !15;
    let mut ts = [0u8; 16];
    ts[..8].copy_from_slice(&sec.to_ne_bytes());
    ts[8..].copy_from_slice(&nsec.to_ne_bytes());
    if copy_out(at, &ts) { at } else { BAD }
}
