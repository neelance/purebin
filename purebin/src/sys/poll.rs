//! `eventfd` and `epoll`, enough for an event loop that sleeps until a timer
//! is due or another thread pokes it (Go's network poller does exactly this,
//! even in programs without network I/O: its timers rely on it).
//!
//! Readiness: an eventfd is readable when its counter is non-zero; stdin is
//! always readable (data or end of file, like a pipe); everything is always
//! writable. Regular files can't be watched (`EPERM`, as on Linux). A thread in
//! `epoll_pwait` with nothing ready blocks until a write to any eventfd (or
//! its timeout), then checks again.
//!
//! Shortcuts: eventfds must be created with `EFD_NONBLOCK` (a read of a zero
//! counter fails with `EAGAIN`; blocking eventfds are UNSUPPORTED), and
//! `EFD_SEMAPHORE` is UNSUPPORTED. `EPOLLET`/`EPOLLONESHOT` are treated as
//! level-triggered. At most [`MAX_EPOLL`] epoll instances are ever created
//! (closing one doesn't free its slot), each watching at most
//! [`MAX_INTEREST`] descriptors.

use crate::args::{FdNum, UserPtr};
use crate::fs::{Fd, ready_key};
use crate::handler;
use crate::syscall::{Ctx, Errno};
use crate::sys::time::uptime_ns;
use crate::thread::OnWake;

pub const MAX_EPOLL: usize = 8;
pub const MAX_INTEREST: usize = 16;

const EPOLLIN: u32 = 0x1;
const EPOLLOUT: u32 = 0x4;
const EPOLLERR: u32 = 0x8;
const EPOLLHUP: u32 = 0x10;

/// `struct epoll_event` on AArch64 (not packed): events, padding, data.
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct EpollEvent {
    pub events: u32,
    pub pad: u32,
    pub data: u64,
}

#[derive(Clone, Copy)]
struct Interest {
    fd: u64,
    events: u32,
    data: u64,
}

struct Epolls {
    used: usize,
    lists: [[Option<Interest>; MAX_INTEREST]; MAX_EPOLL],
}

static mut EPOLLS: Epolls = Epolls { used: 0, lists: [[None; MAX_INTEREST]; MAX_EPOLL] };

#[allow(static_mut_refs)]
fn epolls() -> &'static mut Epolls {
    // Single core; only the kernel touches it.
    unsafe { &mut EPOLLS }
}

handler! {
    /// `eventfd2(initval, flags)`: a counter descriptor (see module docs).
    pub fn eventfd2(ctx, initval: u32, flags: u32) -> SysResult {
        const EFD_SEMAPHORE: u32 = 1;
        const EFD_NONBLOCK: u32 = 0o4000;
        if flags & EFD_SEMAPHORE != 0 || flags & EFD_NONBLOCK == 0 {
            return Err(ctx.unsupported(Errno::EINVAL, format_args!("only non-blocking, non-semaphore eventfds")));
        }
        ctx.fs().alloc(Fd::EventFd { count: initval as u64 })
    }
}

handler! {
    /// `epoll_create1(flags)`: a new, empty epoll instance.
    pub fn epoll_create1(ctx, _flags: u32) -> SysResult {
        let e = epolls();
        if e.used == MAX_EPOLL {
            return Err(ctx.unsupported(Errno::EMFILE, format_args!("too many epoll instances (MAX_EPOLL = {MAX_EPOLL})")));
        }
        let id = e.used;
        let fd = ctx.fs().alloc(Fd::Epoll { id })?;
        e.used += 1;
        Ok(fd)
    }
}

fn epoll_id(ctx: &mut Ctx, epfd: FdNum) -> Result<usize, Errno> {
    match *ctx.fs().get(epfd.raw())? {
        Fd::Epoll { id } => Ok(id),
        _ => Err(Errno::EINVAL),
    }
}

handler! {
    /// `epoll_ctl(epfd, op, fd, event)`: add, modify or remove a watched descriptor.
    pub fn epoll_ctl(ctx, epfd: FdNum, op: u32, fd: FdNum, event: UserPtr<EpollEvent>) -> SysResult {
        const ADD: u32 = 1;
        const DEL: u32 = 2;
        const MOD: u32 = 3;
        let list = &mut epolls().lists[epoll_id(ctx, epfd)?];
        // Like Linux, regular files can't be watched. Go relies on this
        // EPERM to fall back to plain reads for every file it opens.
        if matches!(ctx.fs().get(fd.raw())?, Fd::File { .. }) {
            return Err(Errno::EPERM);
        }
        let pos = list.iter().position(|i| i.is_some_and(|i| i.fd == fd.raw()));
        match (op, pos) {
            (ADD, Some(_)) => Err(Errno::EEXIST),
            (MOD | DEL, None) => Err(Errno::ENOENT),
            (DEL, Some(p)) => {
                list[p] = None;
                Ok(0)
            }
            (ADD | MOD, _) => {
                let ev = event.read(ctx)?;
                let interest = Interest { fd: fd.raw(), events: ev.events, data: ev.data };
                let Some(slot) = pos.or_else(|| list.iter().position(|i| i.is_none())) else {
                    return Err(ctx.unsupported(Errno::ENOSPC, format_args!("too many watched fds (MAX_INTEREST = {MAX_INTEREST})")));
                };
                list[slot] = Some(interest);
                Ok(0)
            }
            _ => Err(Errno::EINVAL),
        }
    }
}

/// Which of IN/OUT descriptor `fd` is ready for right now (see module docs).
fn readiness(ctx: &mut Ctx, fd: u64) -> u32 {
    match ctx.fs().get(fd) {
        Ok(Fd::EventFd { count }) => EPOLLOUT | if *count > 0 { EPOLLIN } else { 0 },
        Ok(Fd::Stdin { .. }) => EPOLLIN | EPOLLOUT,
        Ok(Fd::File { .. }) => 0, // never watched (epoll_ctl refuses files)
        Ok(Fd::Stdout | Fd::Stderr) => EPOLLOUT,
        Ok(Fd::Epoll { .. }) | Err(_) => 0,
    }
}

handler! {
    /// `epoll_pwait(epfd, events, maxevents, timeout_ms, sigmask)`: reports
    /// ready descriptors; with none, blocks the thread until an eventfd is
    /// written or `timeout_ms` passes (-1: no timeout; the deadline holds
    /// across wake-ups that find nothing ready). The signal mask is ignored
    /// (no signals are delivered).
    pub fn epoll_pwait(ctx, epfd: FdNum, events: UserPtr<EpollEvent>, maxevents: i32, timeout_ms: i32) -> SysResult {
        if maxevents <= 0 {
            return Err(Errno::EINVAL);
        }
        let list = epolls().lists[epoll_id(ctx, epfd)?];
        let mut n = 0;
        for i in list.iter().flatten() {
            if n == maxevents as usize {
                break;
            }
            let ready = readiness(ctx, i.fd) & (i.events | EPOLLERR | EPOLLHUP);
            if ready != 0 {
                events.add(n).write(ctx, EpollEvent { events: ready, pad: 0, data: i.data })?;
                n += 1;
            }
        }
        if n > 0 || timeout_ms == 0 {
            return Ok(n as u64);
        }
        let deadline = (timeout_ms > 0).then(|| uptime_ns() + timeout_ms as u64 * 1_000_000);
        ctx.block(ready_key(), deadline, OnWake::Restart);
        Ok(0)
    }
}
