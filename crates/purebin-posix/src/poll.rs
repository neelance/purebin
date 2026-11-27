//! `eventfd` and `epoll`, enough for an event loop that sleeps until a timer
//! is due or another thread pokes it (Go's network poller does exactly this,
//! even in programs without network I/O: its timers rely on it).
//!
//! ```ignore
//! let fds = sys::fd::Fds::new(p);
//! let poll = sys::poll::Poll::new(fds);
//! p.syscall(nr::EVENTFD2, poll.eventfd2());
//! p.syscall(nr::EPOLL_PWAIT, poll.epoll_pwait());
//! ```
//!
//! Eventfds and epoll instances are open files in the descriptor table
//! ([`sys::fd`](crate::fd)), so `read`, `write` and `close` on them
//! are `fds`' handlers.
//!
//! Readiness comes from each open file ([`OpenFile::readiness`]): an
//! eventfd is readable when its counter is non-zero; stdin is always
//! readable (data or end of file, like a pipe); pipes and sockets as their
//! buffers say. Regular files can't be watched (`EPERM`, as on Linux). A
//! thread in `epoll_pwait` with nothing ready blocks until any descriptor's
//! readiness changes (or its timeout), then checks again. A read of an
//! eventfd whose counter is 0 blocks the same way (`EAGAIN` with
//! `EFD_NONBLOCK`).
//!
//! Edge-triggered watches (`EPOLLET`, as tokio and mio use them) are
//! reported once per readiness change anywhere ([`readiness_generation`]):
//! after a report, again only once some descriptor's readiness changed (a
//! few more reports than Linux, never fewer). `EPOLLONESHOT` disables a
//! watch after one report until `EPOLL_CTL_MOD`.
//!
//! Shortcuts: `EFD_SEMAPHORE` is UNSUPPORTED. An epoll instance watches descriptor numbers: closing a
//! watched fd doesn't remove it (Linux removes it once the open file is
//! gone), it just stops being reported.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::args::{FdNum, UserPtr};
use purebin::handler;
use crate::fd::{EPOLLERR, EPOLLHUP, EPOLLIN, EPOLLOUT, Fds, O_CLOEXEC, O_NONBLOCK, O_RDWR, Open, OpenFile, Stat, anon_stat, ready_key};
use crate::console::PollFd;
use crate::time::{Timespec, uptime_ns};
use purebin::syscall::{Ctx, Errno, HandlerFn};
use purebin::thread::OnWake;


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
    /// Registers the epoll syscalls of program `p` with this instance:
    /// `epoll_create1`, `epoll_ctl`, `epoll_pwait` (useless one without
    /// the others). `eventfd2`, `ppoll` and `pselect6` stay separate
    /// lines: programs use them without epoll.
    #[track_caller]
    pub fn register_epoll(&'static self, p: &purebin::Program) {
        purebin::syscalls!(p, {
            EPOLL_CREATE1 => self.epoll_create1(),
            EPOLL_CTL     => self.epoll_ctl(),
            EPOLL_PWAIT   => self.epoll_pwait(),
        });
    }

    pub fn eventfd2(&'static self) -> impl HandlerFn { move |ctx, args| handlers::eventfd2(self, ctx, args) }
    pub fn epoll_create1(&'static self) -> impl HandlerFn { move |ctx, args| handlers::epoll_create1(self, ctx, args) }
    pub fn epoll_ctl(&'static self) -> impl HandlerFn { move |ctx, args| handlers::epoll_ctl(self, ctx, args) }
    pub fn epoll_pwait(&'static self) -> impl HandlerFn { move |ctx, args| handlers::epoll_pwait(self, ctx, args) }
    pub fn ppoll(&'static self) -> impl HandlerFn { move |ctx, args| handlers::ppoll(self, ctx, args) }
    pub fn pselect6(&'static self) -> impl HandlerFn { move |ctx, args| handlers::pselect6(self, ctx, args) }
}

/// The handlers behind [`Poll`]'s methods.
pub mod handlers {
    use super::*;

    handler! {
        /// `eventfd2(initval, flags)`: a counter descriptor (see module docs).
        pub fn eventfd2(this: &Poll, ctx, initval: u32, flags: u32) -> SysResult {
            const EFD_SEMAPHORE: u32 = 1;
            if flags & EFD_SEMAPHORE != 0 {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("EFD_SEMAPHORE")));
            }
            let file = Rc::new(EventFd { count: Cell::new(initval as u64), stat: anon_stat() });
            this.fds.install(Open::new(file, O_RDWR | flags & O_NONBLOCK), flags & O_CLOEXEC != 0)
        }
    }

    handler! {
        /// `epoll_create1(flags)`: a new, empty epoll instance.
        pub fn epoll_create1(this: &Poll, _ctx, flags: u32) -> SysResult {
            let file = Rc::new(Epoll { interests: RefCell::new(Vec::new()), stat: anon_stat() });
            this.fds.install(Open::new(file, O_RDWR), flags & O_CLOEXEC != 0)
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
            let ep = (&*ep.file as &dyn core::any::Any).downcast_ref::<Epoll>().ok_or(Errno::EINVAL)?;
            // An instance can't watch itself (Linux: EINVAL).
            if core::ptr::addr_eq(ep, Rc::as_ptr(&target.file)) {
                return Err(Errno::EINVAL);
            }
            // Like Linux, regular files can't be watched. Go relies on this
            // EPERM to fall back to plain reads for every file it opens.
            if target.file.readiness().is_none() {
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
                    let interest = Interest { fd: fd.raw(), events: ev.events, data: ev.data, reported: None, disabled: false };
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
            let ep = (&*ep.file as &dyn core::any::Any).downcast_ref::<Epoll>().ok_or(Errno::EINVAL)?;
            if maxevents <= 0 {
                return Err(Errno::EINVAL);
            }
            let list = ep.interests.borrow().clone();
            let generation = crate::fd::readiness_generation();
            let mut n = 0;
            for i in &list {
                if n == maxevents as usize {
                    break;
                }
                // Edge-triggered and nothing changed since its last report.
                if i.disabled || i.events & EPOLLET != 0 && i.reported == Some(generation) {
                    continue;
                }
                let now = this.fds.get(i.fd).ok().and_then(|f| f.file.readiness()).unwrap_or(0);
                let ready = now & (i.events | EPOLLERR | EPOLLHUP);
                if ready != 0 {
                    events.add(n).write(ctx, EpollEvent { events: ready, pad: 0, data: i.data })?;
                    n += 1;
                    if let Some(w) = ep.interests.borrow_mut().iter_mut().find(|w| w.fd == i.fd) {
                        w.reported = Some(generation);
                        w.disabled = i.events & EPOLLONESHOT != 0;
                    }
                }
            }
            if n > 0 || timeout_ms == 0 {
                return Ok(n as u64);
            }
            let deadline = (timeout_ms > 0).then(|| uptime_ns() + timeout_ms as u64 * 1_000_000);
            if list.iter().any(|i| this.fds.get(i.fd).is_ok_and(|f| f.file.readied_by_host())) {
                ctx.block_for_host(ready_key(), deadline, OnWake::Restart);
            } else {
                ctx.block(ready_key(), deadline, OnWake::Restart);
            }
            Ok(0)
        }
    }

    handler! {
        /// `ppoll(fds, nfds, timeout, sigmask, sigsetsize)`: which of the
        /// descriptors are ready, as for epoll (`POLLIN`, `POLLOUT`,
        /// `POLLERR`, `POLLHUP`; files that can't be watched, like regular
        /// files, are always ready; a closed one gets `POLLNVAL`; negative
        /// ones are skipped). With none ready, blocks until a descriptor's
        /// readiness changes or `timeout` passes (null: no timeout). The
        /// signal mask is ignored (no signals are delivered).
        pub fn ppoll(this: &Poll, ctx, fds: UserPtr<PollFd>, nfds: usize, timeout: UserPtr<Timespec>) -> SysResult {
            if nfds > crate::fd::MAX_FDS {
                return Err(Errno::EINVAL);
            }
            let (mut n, mut host) = (0, false);
            for i in 0..nfds {
                let mut p = fds.add(i).read(ctx)?;
                p.revents = 0;
                if p.fd >= 0 {
                    let ready = match this.fds.get(p.fd as u64) {
                        Ok(f) => {
                            host |= f.file.readied_by_host();
                            f.file.readiness().unwrap_or(EPOLLIN | EPOLLOUT) & (p.events as u16 as u32 | EPOLLERR | EPOLLHUP)
                        }
                        Err(_) => POLLNVAL,
                    };
                    p.revents = ready as i16;
                }
                n += (p.revents != 0) as u64;
                fds.add(i).write(ctx, p)?;
            }
            if n > 0 {
                return Ok(n);
            }
            let deadline = if timeout.is_null() {
                None
            } else {
                let [sec, nsec] = timeout.read(ctx)?;
                if (sec as i64) < 0 || nsec >= 1_000_000_000 {
                    return Err(Errno::EINVAL);
                }
                if sec == 0 && nsec == 0 {
                    return Ok(0);
                }
                Some(uptime_ns().saturating_add(sec.saturating_mul(1_000_000_000)).saturating_add(nsec))
            };
            if host {
                ctx.block_for_host(ready_key(), deadline, OnWake::Restart);
            } else {
                ctx.block(ready_key(), deadline, OnWake::Restart);
            }
            Ok(0)
        }
    }
    handler! {
        /// `pselect6(nfds, readfds, writefds, exceptfds, timeout, sigmask)`:
        /// as [`ppoll`], with descriptor bitmaps (`fd_set`): a descriptor is
        /// readable for `POLLIN`/`POLLHUP`/`POLLERR`, writable for
        /// `POLLOUT`/`POLLERR`; none is ever exceptional (`exceptfds`
        /// comes back empty); a closed one is `EBADF`. Returns how many
        /// bits are set. The signal mask is ignored.
        pub fn pselect6(this: &Poll, ctx, nfds: usize, readfds: UserPtr<u64>, writefds: UserPtr<u64>, exceptfds: UserPtr<u64>, timeout: UserPtr<Timespec>) -> SysResult {
            if nfds > crate::fd::MAX_FDS {
                return Err(Errno::EINVAL);
            }
            let words = nfds.div_ceil(64);
            let read_set = |set: UserPtr<u64>, ctx: &Ctx| -> Result<Vec<u64>, Errno> {
                (0..words).map(|i| if set.is_null() { Ok(0) } else { set.add(i).read(ctx) }).collect()
            };
            let (want_r, want_w) = (read_set(readfds, ctx)?, read_set(writefds, ctx)?);
            let (mut got_r, mut got_w) = (alloc::vec![0u64; words], alloc::vec![0u64; words]);
            let (mut n, mut host) = (0, false);
            for fd in 0..nfds {
                let (w, bit) = (fd / 64, 1u64 << (fd % 64));
                if (want_r[w] | want_w[w]) & bit == 0 {
                    continue;
                }
                let f = this.fds.get(fd as u64).map_err(|_| Errno::EBADF)?;
                host |= f.file.readied_by_host();
                let ready = f.file.readiness().unwrap_or(EPOLLIN | EPOLLOUT);
                if want_r[w] & bit != 0 && ready & (EPOLLIN | EPOLLHUP | EPOLLERR) != 0 {
                    got_r[w] |= bit;
                    n += 1;
                }
                if want_w[w] & bit != 0 && ready & (EPOLLOUT | EPOLLERR) != 0 {
                    got_w[w] |= bit;
                    n += 1;
                }
            }
            let deadline = if timeout.is_null() {
                None
            } else {
                let [sec, nsec] = timeout.read(ctx)?;
                if (sec as i64) < 0 || nsec >= 1_000_000_000 {
                    return Err(Errno::EINVAL);
                }
                Some(uptime_ns().saturating_add(sec.saturating_mul(1_000_000_000)).saturating_add(nsec))
            };
            if n == 0 && deadline.is_none_or(|d| d > uptime_ns()) {
                if host {
                    ctx.block_for_host(ready_key(), deadline, OnWake::Restart);
                } else {
                    ctx.block(ready_key(), deadline, OnWake::Restart);
                }
                return Ok(0);
            }
            for i in 0..words {
                if !readfds.is_null() {
                    readfds.add(i).write(ctx, got_r[i])?;
                }
                if !writefds.is_null() {
                    writefds.add(i).write(ctx, got_w[i])?;
                }
                if !exceptfds.is_null() {
                    exceptfds.add(i).write(ctx, 0)?;
                }
            }
            Ok(n)
        }
    }

}

/// `revents` for a closed descriptor.
const POLLNVAL: u32 = 0x20;

/// An eventfd: a counter that writes add to and a read takes (and resets).
struct EventFd {
    count: Cell<u64>,
    stat: Stat,
}

impl OpenFile for EventFd {
    fn read(&self, buf: &mut [u8], _off: usize) -> Result<usize, Errno> {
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

    fn write(&self, _ctx: &mut Ctx, buf: &[u8], _off: usize) -> Result<usize, Errno> {
        let add = u64::from_le_bytes(buf.get(..8).ok_or(Errno::EINVAL)?.try_into().unwrap());
        if add == u64::MAX {
            return Err(Errno::EINVAL);
        }
        // Shortcut: a counter that would overflow saturates instead of blocking.
        self.count.set(self.count.get().saturating_add(add).min(u64::MAX - 1));
        crate::fd::readiness_changed();
        Ok(8)
    }

    fn stat(&self) -> Stat {
        self.stat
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
    /// `EPOLLET`: the readiness generation of its last report.
    reported: Option<u64>,
    /// `EPOLLONESHOT`, reported: off until modified.
    disabled: bool,
}

const EPOLLET: u32 = 1 << 31;
const EPOLLONESHOT: u32 = 1 << 30;

/// An epoll instance: the watched descriptors.
struct Epoll {
    interests: RefCell<Vec<Interest>>,
    stat: Stat,
}

impl OpenFile for Epoll {
    fn stat(&self) -> Stat {
        self.stat
    }

    /// Never ready itself (nobody here watches an epoll instance).
    fn readiness(&self) -> Option<u32> {
        Some(0)
    }
}
