//! `eventfd` and `epoll`, enough for an event loop that sleeps until a timer
//! is due or another thread pokes it (Go's network poller does exactly this,
//! even in programs without network I/O: its timers rely on it).
//!
//! ```ignore
//! let fds = sys::fd::Fds::new();
//! let poll = sys::poll::Poll::new(fds);
//! p.syscall(nr::EVENTFD2, poll.eventfd2());
//! p.syscall(nr::EPOLL_PWAIT, poll.epoll_pwait());
//! ```
//!
//! Eventfds and epoll instances are open files in the descriptor table
//! ([`sys::fd`](crate::sys::fd)), so `read`, `write` and `close` on them
//! are `fds`' handlers.
//!
//! Readiness comes from each open file ([`OpenFile::readiness`]): an
//! eventfd is readable when its counter is non-zero; stdin is always
//! readable (data or end of file, like a pipe); everything is always
//! writable. Regular files can't be watched (`EPERM`, as on Linux). A thread
//! in `epoll_pwait` with nothing ready blocks until a write to any eventfd
//! (or its timeout), then checks again.
//!
//! Shortcuts: eventfds must be created with `EFD_NONBLOCK` (a read of a zero
//! counter fails with `EAGAIN`; blocking eventfds are UNSUPPORTED), and
//! `EFD_SEMAPHORE` is UNSUPPORTED. `EPOLLET`/`EPOLLONESHOT` are treated as
//! level-triggered. An epoll instance watches descriptor numbers: closing a
//! watched fd doesn't remove it (Linux removes it once the open file is
//! gone), it just stops being reported.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use crate::args::{FdNum, UserPtr};
use crate::handler;
use crate::sys::fd::{EPOLLIN, EPOLLOUT, Fds, O_CLOEXEC, O_NONBLOCK, OpenFile, Stat, anon_stat, ready_key};
use crate::sys::time::uptime_ns;
use crate::syscall::{Ctx, Errno, HandlerFn};
use crate::thread::OnWake;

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

/// eventfd and epoll syscalls, creating their descriptors in `fds` (see
/// the [module docs](self)).
pub struct Poll {
    fds: &'static Fds,
}

impl Poll {
    /// Lives for the rest of the run.
    pub fn new(fds: &'static Fds) -> &'static Poll {
        Box::leak(Box::new(Poll { fds }))
    }
}

// The bound handlers, one per syscall; see `handlers` for what each does.
#[allow(missing_docs)]
impl Poll {
    pub fn eventfd2(&'static self) -> impl HandlerFn { move |ctx, args| handlers::eventfd2(self, ctx, args) }
    pub fn epoll_create1(&'static self) -> impl HandlerFn { move |ctx, args| handlers::epoll_create1(self, ctx, args) }
    pub fn epoll_ctl(&'static self) -> impl HandlerFn { move |ctx, args| handlers::epoll_ctl(self, ctx, args) }
    pub fn epoll_pwait(&'static self) -> impl HandlerFn { move |ctx, args| handlers::epoll_pwait(self, ctx, args) }
}

/// The handlers behind [`Poll`]'s methods.
pub mod handlers {
    use super::*;

    handler! {
        /// `eventfd2(initval, flags)`: a counter descriptor (see module docs).
        pub fn eventfd2(this: &Poll, ctx, initval: u32, flags: u32) -> SysResult {
            const EFD_SEMAPHORE: u32 = 1;
            if flags & EFD_SEMAPHORE != 0 || flags & O_NONBLOCK == 0 {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("only non-blocking, non-semaphore eventfds")));
            }
            let file = Rc::new(EventFd { count: Cell::new(initval as u64), stat: anon_stat() });
            this.fds.install(file, flags & O_CLOEXEC != 0)
        }
    }

    handler! {
        /// `epoll_create1(flags)`: a new, empty epoll instance.
        pub fn epoll_create1(this: &Poll, _ctx, flags: u32) -> SysResult {
            let file = Rc::new(Epoll { interests: RefCell::new(Vec::new()), stat: anon_stat() });
            this.fds.install(file, flags & O_CLOEXEC != 0)
        }
    }

    handler! {
        /// `epoll_ctl(epfd, op, fd, event)`: add, modify or remove a watched
        /// descriptor.
        pub fn epoll_ctl(this: &Poll, ctx, epfd: FdNum, op: u32, fd: FdNum, event: UserPtr<EpollEvent>) -> SysResult {
            const ADD: u32 = 1;
            const DEL: u32 = 2;
            const MOD: u32 = 3;
            let ep = this.fds.get(epfd.raw())?;
            let target = this.fds.get(fd.raw())?;
            let ep = (&*ep as &dyn core::any::Any).downcast_ref::<Epoll>().ok_or(Errno::EINVAL)?;
            // An instance can't watch itself (Linux: EINVAL).
            if core::ptr::addr_eq(ep, Rc::as_ptr(&target)) {
                return Err(Errno::EINVAL);
            }
            // Like Linux, regular files can't be watched. Go relies on this
            // EPERM to fall back to plain reads for every file it opens.
            if target.readiness().is_none() {
                return Err(Errno::EPERM);
            }
            let mut list = ep.interests.borrow_mut();
            let pos = list.iter().position(|i| i.fd == fd.raw());
            match (op, pos) {
                (ADD, Some(_)) => Err(Errno::EEXIST),
                (MOD | DEL, None) => Err(Errno::ENOENT),
                (DEL, Some(p)) => {
                    list.remove(p);
                    Ok(0)
                }
                (ADD | MOD, _) => {
                    let ev = event.read(ctx)?;
                    let interest = Interest { fd: fd.raw(), events: ev.events, data: ev.data };
                    match pos {
                        Some(p) => list[p] = interest,
                        None => list.push(interest),
                    }
                    Ok(0)
                }
                _ => Err(Errno::EINVAL),
            }
        }
    }

    handler! {
        /// `epoll_pwait(epfd, events, maxevents, timeout_ms, sigmask)`:
        /// reports ready descriptors; with none, blocks the thread until an
        /// eventfd is written or `timeout_ms` passes (-1: no timeout; the
        /// deadline holds across wake-ups that find nothing ready). The
        /// signal mask is ignored (no signals are delivered).
        pub fn epoll_pwait(this: &Poll, ctx, epfd: FdNum, events: UserPtr<EpollEvent>, maxevents: i32, timeout_ms: i32) -> SysResult {
            let ep = this.fds.get(epfd.raw())?;
            let ep = (&*ep as &dyn core::any::Any).downcast_ref::<Epoll>().ok_or(Errno::EINVAL)?;
            if maxevents <= 0 {
                return Err(Errno::EINVAL);
            }
            let list = ep.interests.borrow().clone();
            let mut n = 0;
            for i in &list {
                if n == maxevents as usize {
                    break;
                }
                let now = this.fds.get(i.fd).ok().and_then(|f| f.readiness()).unwrap_or(0);
                let ready = now & (i.events | EPOLLERR | EPOLLHUP);
                if ready != 0 {
                    events.add(n).write(ctx, EpollEvent { events: ready, pad: 0, data: i.data })?;
                    n += 1;
                }
            }
            if n > 0 || timeout_ms == 0 {
                return Ok(n as u64);
            }
            let deadline = (timeout_ms > 0).then(|| uptime_ns() + timeout_ms as u64 * 1_000_000);
            if list.iter().any(|i| this.fds.get(i.fd).is_ok_and(|f| f.readied_by_host())) {
                ctx.block_for_host(ready_key(), deadline, OnWake::Restart);
            } else {
                ctx.block(ready_key(), deadline, OnWake::Restart);
            }
            Ok(0)
        }
    }
}

/// An eventfd: a counter that writes add to and a read takes (and resets).
struct EventFd {
    count: Cell<u64>,
    stat: Stat,
}

impl OpenFile for EventFd {
    // Shortcut: always non-blocking (`EFD_NONBLOCK` is required at creation).
    fn read(&self, _ctx: &mut Ctx, buf: &mut [u8]) -> Result<usize, Errno> {
        if buf.len() < 8 {
            return Err(Errno::EINVAL);
        }
        let count = self.count.get();
        if count == 0 {
            return Err(Errno::EAGAIN);
        }
        buf[..8].copy_from_slice(&count.to_le_bytes());
        self.count.set(0);
        Ok(8)
    }

    fn write(&self, _ctx: &mut Ctx, buf: &[u8]) -> Result<usize, Errno> {
        let add = u64::from_le_bytes(buf.get(..8).ok_or(Errno::EINVAL)?.try_into().unwrap());
        if add == u64::MAX {
            return Err(Errno::EINVAL);
        }
        // Shortcut: a counter that would overflow saturates instead of blocking.
        self.count.set(self.count.get().saturating_add(add).min(u64::MAX - 1));
        crate::thread::wake(ready_key(), usize::MAX);
        Ok(8)
    }

    fn stat(&self) -> Stat {
        self.stat
    }

    fn status_flags(&self) -> u32 {
        2 | O_NONBLOCK // O_RDWR
    }

    fn readiness(&self) -> Option<u32> {
        Some(EPOLLOUT | if self.count.get() > 0 { EPOLLIN } else { 0 })
    }
}

#[derive(Clone, Copy)]
struct Interest {
    fd: u64,
    events: u32,
    data: u64,
}

/// An epoll instance: the watched descriptors.
struct Epoll {
    interests: RefCell<Vec<Interest>>,
    stat: Stat,
}

impl OpenFile for Epoll {
    fn stat(&self) -> Stat {
        self.stat
    }

    fn status_flags(&self) -> u32 {
        2 // O_RDWR
    }

    /// Never ready itself (nobody here watches an epoll instance).
    fn readiness(&self) -> Option<u32> {
        Some(0)
    }
}
