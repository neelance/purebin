//! Pipes: a buffer with a read end and a write end, each an open file in
//! a descriptor table ([`purebin_posix::fd`](crate::fd)). A program makes
//! one with `pipe2` (`fds.pipe2()`). A pipe connects the parent that made
//! it with the children it starts with an end as their stdin or stdout
//! ([`purebin_posix::spawn`](crate::spawn); `programs/spawn` reads a
//! child's stdout).
//!
//! As on Linux, reading an empty pipe blocks until data comes, or returns
//! 0 (end of file) once no write end is open. Writing blocks while the
//! buffer is full, and fails with `EPIPE` once no read end is open. A
//! program's descriptors close when it exits, so the reader of a pipe
//! from an exited writer sees end of file. For epoll, the read end has
//! `EPOLLIN` with data and `EPOLLHUP` once no writer is left; the write
//! end has `EPOLLOUT` with room and `EPOLLERR` once no reader is left.
//!
//! With `O_NONBLOCK` (from `pipe2` or `fcntl(F_SETFL)`), a read of an
//! empty pipe and a write to a full one fail with `EAGAIN` instead of
//! blocking.
//!
//! Shortcuts: a blocking write that only partly fits returns a short count.
//! Linux would block until it all fit, but libc's stdio retries the rest
//! anyway. `SIGPIPE` isn't delivered; writes just fail with `EPIPE`.

use alloc::collections::VecDeque;
use alloc::rc::Rc;
use core::cell::{Cell, RefCell};

use purebin_machine::args::UserPtr;
use purebin_machine::handler;
use purebin_machine::syscall::{Ctx, Errno};

use crate::fd;
use crate::fd::{
    Copies, EPOLLERR, EPOLLHUP, EPOLLIN, EPOLLOUT, Fds, O_CLOEXEC, O_NONBLOCK, O_RDONLY, O_WRONLY,
    Open, OpenFile, S_IFIFO, Stat,
};

/// How many bytes a pipe holds before writers block (Linux's default).
pub const CAPACITY: usize = 64 << 10;

/// A one-way byte channel: a pipe, or one direction of a connection
/// ([`purebin_net`]). Readers and writers don't block here: they get
/// `EAGAIN`, and the descriptor layer decides whether to wait
/// ([`Open::or_wait`]). Every change wakes [`ready_key`].
#[doc(hidden)]
pub struct Chan {
    pub buf: RefCell<VecDeque<u8>>,
    capacity: usize,
    /// The writing end is open and not shut down.
    pub writing: Cell<bool>,
    /// The reading end may still read.
    pub reading: Cell<bool>,
    /// A pipe's: only its domain reaches it, so changes wake only that
    /// domain ([`fd::domain_readiness_changed`]). A connection's wake all.
    domain_only: bool,
}

impl Chan {
    #[doc(hidden)]
    pub fn new(capacity: usize) -> Rc<Chan> {
        Rc::new(Chan {
            buf: RefCell::new(VecDeque::new()),
            capacity,
            writing: Cell::new(true),
            reading: Cell::new(true),
            domain_only: false,
        })
    }

    /// Wakes whoever waits, after data, room or an end changed.
    #[doc(hidden)]
    pub fn changed(&self) {
        if self.domain_only {
            fd::domain_readiness_changed();
        } else {
            fd::readiness_changed();
        }
    }

    /// Takes up to `out.len()` bytes. Returns 0 at end of file (no writer,
    /// or reading shut down), `EAGAIN` while empty.
    #[doc(hidden)]
    pub fn recv(&self, out: &mut [u8]) -> Result<usize, Errno> {
        let mut buf = self.buf.borrow_mut();
        if buf.is_empty() {
            if !self.writing.get() || !self.reading.get() || out.is_empty() {
                return Ok(0); // end of file
            }
            return Err(Errno::EAGAIN);
        }
        let n = out.len().min(buf.len());
        for (o, b) in out.iter_mut().zip(buf.drain(..n)) {
            *o = b;
        }
        drop(buf);
        self.changed(); // room for the writer
        Ok(n)
    }

    /// Like [`recv`](Chan::recv), but the bytes stay (`MSG_PEEK`).
    #[doc(hidden)]
    pub fn peek(&self, out: &mut [u8]) -> Result<usize, Errno> {
        let buf = self.buf.borrow();
        if buf.is_empty() {
            if !self.writing.get() || !self.reading.get() || out.is_empty() {
                return Ok(0);
            }
            return Err(Errno::EAGAIN);
        }
        let n = out.len().min(buf.len());
        for (o, b) in out.iter_mut().zip(buf.iter()) {
            *o = *b;
        }
        Ok(n)
    }

    /// Queues as much of `data` as fits, returning a short count if only
    /// part does. `EPIPE` once nobody reads, `EAGAIN` while full.
    #[doc(hidden)]
    pub fn send(&self, data: &[u8]) -> Result<usize, Errno> {
        if data.is_empty() {
            return Ok(0);
        }
        if !self.writing.get() || !self.reading.get() {
            return Err(Errno::EPIPE);
        }
        let mut buf = self.buf.borrow_mut();
        let n = data.len().min(self.capacity - buf.len());
        if n == 0 {
            return Err(Errno::EAGAIN);
        }
        buf.extend(&data[..n]);
        drop(buf);
        self.changed(); // data for the reader
        Ok(n)
    }

    /// A copy with the same contents and open ends, for copies of a
    /// process's pipe ends ([`OpenFile::copied`]). An end outside the
    /// process isn't copied, so the copy's stays open with nobody using it.
    fn copy(&self) -> Rc<Chan> {
        Rc::new(Chan {
            buf: self.buf.clone(),
            capacity: self.capacity,
            writing: self.writing.clone(),
            reading: self.reading.clone(),
            domain_only: self.domain_only,
        })
    }

    /// Readiness of a pipe's read end, as on Linux.
    pub(crate) fn read_readiness(&self) -> u32 {
        let mut r = 0;
        if !self.buf.borrow().is_empty() {
            r |= EPOLLIN;
        }
        if !self.writing.get() {
            r |= EPOLLHUP;
        }
        r
    }

    /// Readiness of a pipe's write end, as on Linux.
    #[doc(hidden)]
    pub fn write_readiness(&self) -> u32 {
        let mut r = 0;
        if self.buf.borrow().len() < self.capacity {
            r |= EPOLLOUT;
        }
        if !self.reading.get() {
            r |= EPOLLERR;
        }
        r
    }
}

/// A new pipe's ends, with `flags` (`O_NONBLOCK`) on both.
fn ends(flags: u32) -> (Rc<Open>, Rc<Open>) {
    let stat = fd::new_anon_inode(S_IFIFO | 0o600);
    let chan = Rc::new(Chan {
        buf: RefCell::new(VecDeque::new()),
        capacity: CAPACITY,
        writing: Cell::new(true),
        reading: Cell::new(true),
        domain_only: true,
    });
    (
        Open::new(Rc::new(ReadEnd(chan.clone(), stat)), O_RDONLY | flags),
        Open::new(Rc::new(WriteEnd(chan, stat)), O_WRONLY | flags),
    )
}

/// The `pipe2` syscall (`fds.pipe2()`).
pub mod handlers {
    use super::*;

    handler! {
        /// `pipe2(fds, flags)`: a new pipe. Its read end's descriptor goes to
        /// `fds[0]`, the write end's to `fds[1]`. Flags `O_CLOEXEC` and
        /// `O_NONBLOCK` work; others (`O_DIRECT`) are UNSUPPORTED.
        pub fn pipe2(this: &Fds, ctx, out: UserPtr<[i32; 2]>, flags: u32) -> SysResult {
            if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("pipe2 flags {flags:#o}")));
            }
            let (r, w) = ends(flags & O_NONBLOCK);
            let cloexec = flags & O_CLOEXEC != 0;
            let rfd = this.install(r, cloexec)?;
            let wfd = match this.install(w, cloexec) {
                Ok(fd) => fd,
                Err(e) => {
                    let _ = this.remove(rfd);
                    return Err(e);
                }
            };
            out.write(ctx, [rfd as i32, wfd as i32])?;
            Ok(0)
        }
    }
}

struct ReadEnd(Rc<Chan>, Stat);
struct WriteEnd(Rc<Chan>, Stat);

impl Drop for ReadEnd {
    fn drop(&mut self) {
        self.0.reading.set(false);
        self.0.changed();
    }
}

impl Drop for WriteEnd {
    fn drop(&mut self) {
        self.0.writing.set(false);
        self.0.changed();
    }
}

impl OpenFile for ReadEnd {
    fn read(&self, out: &mut [u8], _off: usize) -> Result<usize, Errno> {
        self.0.recv(out)
    }
    fn stat(&self) -> Stat {
        self.1
    }
    fn readiness(&self) -> Option<u32> {
        Some(self.0.read_readiness())
    }
    fn copied(self: Rc<Self>, copies: &mut Copies) -> Option<Rc<dyn OpenFile>> {
        Some(Rc::new(ReadEnd(
            copies.of(&self.0, || self.0.copy()),
            self.1,
        )))
    }
    fn local(&self) -> bool {
        true
    }
}

impl OpenFile for WriteEnd {
    fn write(&self, _ctx: &mut Ctx<'_>, data: &[u8], _off: usize) -> Result<usize, Errno> {
        self.0.send(data)
    }
    fn stat(&self) -> Stat {
        self.1
    }
    fn readiness(&self) -> Option<u32> {
        Some(self.0.write_readiness())
    }
    fn copied(self: Rc<Self>, copies: &mut Copies) -> Option<Rc<dyn OpenFile>> {
        Some(Rc::new(WriteEnd(
            copies.of(&self.0, || self.0.copy()),
            self.1,
        )))
    }
    fn local(&self) -> bool {
        true
    }
}
