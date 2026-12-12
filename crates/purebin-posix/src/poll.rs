//! `eventfd` and `epoll`, enough for an event loop that sleeps until a timer
//! is due or another thread pokes it. Go's network poller does exactly
//! this, even in programs without network I/O, because its timers rely on
//! it.
//!
//! ```ignore
//! let fds = purebin_posix::fd::Fds::new(p);
//! let poll = purebin_posix::poll::Poll::new(fds);
//! p.syscall(nr::EVENTFD2, poll.eventfd2());
//! p.syscall(nr::EPOLL_PWAIT, poll.epoll_pwait());
//! ```
//!
//! Eventfds and epoll instances are open files in the descriptor table
//! ([`purebin_posix::fd`](crate::fd)), so `read`, `write` and `close` on them
//! are `fds`' handlers.
//!
//! Readiness comes from each open file ([`OpenFile::readiness`]). An
//! eventfd is readable when its counter is non-zero. Stdin is always
//! readable (data or end of file, like a pipe). Pipes and sockets are
//! ready as their buffers say. Regular files can't be watched (`EPERM`, as
//! on Linux). A thread in `epoll_pwait` with nothing ready blocks until
//! any descriptor's readiness changes or its timeout passes, then checks
//! again. A read of an eventfd whose counter is 0 blocks the same way
//! (`EAGAIN` with `EFD_NONBLOCK`).
//!
//! An edge-triggered watch (`EPOLLET`, as tokio and mio use it) is
//! reported once per readiness change anywhere
//! ([`readiness_generation`](crate::fd::readiness_generation)): after a
//! report, it is reported again only once some descriptor's readiness
//! changed. That gives a few more reports than Linux, never fewer.
//! `EPOLLONESHOT` disables a watch after one report until `EPOLL_CTL_MOD`.
//!
//! A watch names a descriptor number and the open file description
//! behind it ([`Open::id`]), as on Linux. Once the number is closed or
//! holds another file, the watch is gone: never reported, and the number's
//! new file can be added.
//!
//! Shortcuts: `EFD_SEMAPHORE` is UNSUPPORTED. A watch goes with its
//! number, even while a `dup` of the number keeps its file open; Linux
//! keeps reporting it until the file's last descriptor is closed.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::{Cell, RefCell};
use core::ptr;

use purebin_machine::args::{FdNum, UserPtr};
use purebin_machine::clock::uptime_ns;
use purebin_machine::syscall::{Ctx, Errno};
use purebin_machine::{Process, handler};

use crate::console::PollFd;
use crate::fd;
use crate::fd::{
    Copies, EPOLLERR, EPOLLHUP, EPOLLIN, EPOLLOUT, Fds, O_CLOEXEC, O_NONBLOCK, O_RDWR, Open,
    OpenFile, Stat, block_until_ready, new_anon_inode,
};
use crate::time::{Timespec, deadline_after};

/// `struct epoll_event` on AArch64 (not packed): events, padding, data.
#[cfg(not(target_arch = "x86_64"))]
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct EpollEvent {
    pub events: u32,
    pub pad: u32,
    pub data: u64,
}

/// `struct epoll_event` on x86_64: packed, 12 bytes.
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy, Default)]
#[repr(C, packed)]
pub struct EpollEvent {
    pub events: u32,
    pub data: u64,
}

impl EpollEvent {
    #[allow(clippy::needless_update)] // x86_64's has no padding
    pub fn new(events: u32, data: u64) -> EpollEvent {
        EpollEvent {
            events,
            data,
            ..Default::default()
        }
    }
}

// SAFETY: integers only, `#[repr(C)]`: any bytes are a value.
unsafe impl purebin_machine::Plain for EpollEvent {}

/// The eventfd and epoll syscalls, creating their descriptors in `fds`.
pub struct Poll {
    fds: &'static Fds,
}

impl Poll {
    /// Lives for the rest of the boot.
    pub fn new(fds: &'static Fds) -> &'static Poll {
        Box::leak(Box::new(Poll { fds }))
    }
}

impl Poll {
    /// Registers `epoll_create1`, `epoll_ctl` and `epoll_pwait` for program
    /// `p`, as each is useless without the others. `eventfd2`, `ppoll` and
    /// `pselect6` are registered on their own, since programs use them
    /// without epoll.
    #[track_caller]
    pub fn register_epoll(&'static self, p: &Process) {
        purebin_machine::syscalls!(p, {
            EPOLL_CREATE1 => self.epoll_create1(),
            EPOLL_CTL     => self.epoll_ctl(),
            EPOLL_PWAIT   => self.epoll_pwait(),
        });
    }
}

/// The handlers behind [`Poll`]'s methods.
pub mod handlers {
    use super::*;

    handler! {
        /// `eventfd2(initval, flags)`: a counter descriptor.
        pub fn eventfd2(this: &Poll, ctx, initval: u32, flags: u32) -> SysResult {
            const EFD_SEMAPHORE: u32 = 1;
            if flags & EFD_SEMAPHORE != 0 {
                return Err(ctx.unsupported(format_args!("EFD_SEMAPHORE")));
            }
            let file = Rc::new(EventFd { count: Cell::new(initval as u64), stat: new_anon_inode(0o600) });
            this.fds.install(Open::new(file, O_RDWR | flags & O_NONBLOCK), flags & O_CLOEXEC != 0)
        }
    }

    handler! {
        /// `epoll_create1(flags)`: a new, empty epoll instance.
        pub fn epoll_create1(this: &Poll, _ctx, flags: u32) -> SysResult {
            let file = Rc::new(Epoll { interests: RefCell::new(Vec::new()), stat: new_anon_inode(0o600) });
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
            let ep = (&*ep.file as &dyn Any).downcast_ref::<Epoll>().ok_or(Errno::EINVAL)?;
            // An instance can't watch itself (Linux: EINVAL).
            if ptr::addr_eq(ep, Rc::as_ptr(&target.file)) {
                return Err(Errno::EINVAL);
            }
            // Like Linux, regular files can't be watched. Go relies on this
            // EPERM to fall back to plain reads for every file it opens.
            if target.file.readiness().is_none() {
                return Err(Errno::EPERM);
            }
            let mut list = ep.interests.borrow_mut();
            // A watch of the file the number held before is gone.
            list.retain(|i| i.fd != fd.raw() || i.file == target.id());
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
                    let interest = Interest { fd: fd.raw(), file: target.id(), events: ev.events, data: ev.data, reported: None, disabled: false };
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
        /// reports ready descriptors. With none, blocks the thread until a
        /// descriptor's readiness changes or `timeout_ms` passes (-1: no
        /// timeout); the deadline holds across wake-ups that find nothing
        /// ready. The signal mask is ignored, as no signals are delivered.
        pub fn epoll_pwait(this: &Poll, ctx, epfd: FdNum, events: UserPtr<EpollEvent>, maxevents: i32, timeout_ms: i32) -> SysResult {
            let ep = this.fds.get(epfd.raw())?;
            let ep = (&*ep.file as &dyn Any).downcast_ref::<Epoll>().ok_or(Errno::EINVAL)?;
            if maxevents <= 0 {
                return Err(Errno::EINVAL);
            }
            let list = ep.interests.borrow().clone();
            // The watched files first, before anything changes: one a local
            // handler can't use has it run again with the kernel lock.
            let files = list.iter().map(|i| watched(this.fds.get(i.fd), i)).collect::<Result<Vec<_>, _>>()?;
            let gone = |w: &Interest| {
                list.iter().zip(&files).any(|(i, f)| f.is_none() && (i.fd, i.file) == (w.fd, w.file))
            };
            ep.interests.borrow_mut().retain(|w| !gone(w));
            let generation = fd::readiness_generation();
            let mut n = 0;
            for (i, file) in list.iter().zip(&files) {
                if n == maxevents as usize {
                    break;
                }
                let Some(file) = file else { continue };
                // Edge-triggered and nothing changed since its last report.
                if i.disabled || i.events & EPOLLET != 0 && i.reported == Some(generation) {
                    continue;
                }
                let now = file.file.readiness().unwrap_or(0);
                let ready = now & (i.events | EPOLLERR | EPOLLHUP);
                if ready != 0 {
                    events.add(n).write(ctx, EpollEvent::new(ready, i.data))?;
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
            let host = files.iter().flatten().any(|f| f.file.readied_by_host());
            block_until_ready(ctx, deadline, host);
            Ok(0)
        }
    }

    handler! {
        /// `ppoll(fds, nfds, timeout, sigmask, sigsetsize)`: which of the
        /// descriptors are ready, as for epoll (`POLLIN`, `POLLOUT`,
        /// `POLLERR`, `POLLHUP`). Files that can't be watched, like regular
        /// files, are always ready. A closed one gets `POLLNVAL`; negative
        /// ones are skipped. With none ready, blocks until a descriptor's
        /// readiness changes or `timeout` passes (null: no timeout). The
        /// signal mask is ignored.
        pub fn ppoll(this: &Poll, ctx, fds: UserPtr<PollFd>, nfds: usize, timeout: UserPtr<Timespec>) -> SysResult {
            if nfds > fd::MAX_FDS {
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
            let deadline = if timeout.is_null() { None } else { Some(deadline_after(timeout.read(ctx)?)?) };
            if deadline.is_none_or(|d| d > uptime_ns()) {
                block_until_ready(ctx, deadline, host);
            }
            Ok(0)
        }
    }
    handler! {
        /// `pselect6(nfds, readfds, writefds, exceptfds, timeout, sigmask)`:
        /// as [`ppoll`], with descriptor bitmaps (`fd_set`). A descriptor is
        /// readable for `POLLIN`, `POLLHUP` or `POLLERR`, and writable for
        /// `POLLOUT` or `POLLERR`. None is ever exceptional: `exceptfds`
        /// comes back empty. A closed one is `EBADF`. Returns how many bits
        /// are set. The signal mask is ignored.
        pub fn pselect6(this: &Poll, ctx, nfds: usize, readfds: UserPtr<u64>, writefds: UserPtr<u64>, exceptfds: UserPtr<u64>, timeout: UserPtr<Timespec>) -> SysResult {
            if nfds > fd::MAX_FDS {
                return Err(Errno::EINVAL);
            }
            let words = nfds.div_ceil(64);
            let read_set = |set: UserPtr<u64>, ctx: &Ctx<'_>| -> Result<Vec<u64>, Errno> {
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
                Some(deadline_after(timeout.read(ctx)?)?)
            };
            if n == 0 && deadline.is_none_or(|d| d > uptime_ns()) {
                block_until_ready(ctx, deadline, host);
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

/// The open file `i` watches, from its number's lookup `r`: `None` if the
/// number was closed or holds another file (the watch is gone). Other
/// errors (the kernel lock needed) stay.
fn watched(r: Result<Rc<Open>, Errno>, i: &Interest) -> Result<Option<Rc<Open>>, Errno> {
    match r {
        Ok(f) => Ok((f.id() == i.file).then_some(f)),
        Err(Errno::EBADF) => Ok(None),
        Err(e) => Err(e),
    }
}

/// `revents` for a closed descriptor.
const POLLNVAL: u32 = 0x20;

/// An eventfd: a counter that writes add to and a read takes and resets.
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

    fn write(&self, _ctx: &mut Ctx<'_>, buf: &[u8], _off: usize) -> Result<usize, Errno> {
        let add = u64::from_le_bytes(buf.get(..8).ok_or(Errno::EINVAL)?.try_into().unwrap());
        if add == u64::MAX {
            return Err(Errno::EINVAL);
        }
        // Shortcut: a counter that would overflow saturates instead of blocking.
        self.count
            .set(self.count.get().saturating_add(add).min(u64::MAX - 1));
        fd::domain_readiness_changed();
        Ok(8)
    }

    fn stat(&self) -> Stat {
        self.stat
    }

    fn readiness(&self) -> Option<u32> {
        Some(EPOLLOUT | if self.count.get() > 0 { EPOLLIN } else { 0 })
    }

    fn local(&self) -> bool {
        true
    }

    fn copied(self: Rc<Self>, _: &mut Copies) -> Option<Rc<dyn OpenFile>> {
        Some(Rc::new(EventFd {
            count: self.count.clone(),
            stat: self.stat,
        }))
    }
}

#[derive(Clone, Copy)]
struct Interest {
    fd: u64,
    /// The open file description it watches ([`Open::id`]).
    file: u64,
    events: u32,
    data: u64,
    /// The readiness generation of its last report, for `EPOLLET`.
    reported: Option<u64>,
    /// Reported under `EPOLLONESHOT`: off until modified.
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

    /// Never ready: nothing here watches an epoll instance.
    fn readiness(&self) -> Option<u32> {
        Some(0)
    }

    fn local(&self) -> bool {
        true
    }

    /// Watches the same descriptor numbers, which are the copy's: the
    /// copies of the watched files keep their ids ([`Open::id`]).
    fn copied(self: Rc<Self>, _: &mut Copies) -> Option<Rc<dyn OpenFile>> {
        Some(Rc::new(Epoll {
            interests: self.interests.clone(),
            stat: self.stat,
        }))
    }
}
