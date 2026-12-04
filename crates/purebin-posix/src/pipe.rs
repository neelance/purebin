//! Pipes: a buffer with a read end and a write end, each an open file in
//! a descriptor table ([`purebin_posix::fd`](crate::fd)), made by a program with
//! `pipe2` (`pipes.pipe2()`, from a [`Pipes`] bound to its descriptor
//! table). Processes connected by a pipe are a parent that made it and
//! the children it starts with its ends as their stdin or stdout
//! ([`purebin_posix::spawn`](crate::spawn); `programs/spawn`: a child's stdout,
//! read by its parent).
//!
//! As on Linux: reading an empty pipe blocks until data comes, or returns
//! 0 (end of file) once no write end is open; writing blocks while the
//! buffer (64 KiB) is full, and fails with `EPIPE` once no read end is
//! open. A program's descriptors close when it exits, so the reader of a
//! pipe from an exited writer sees end of file. Readiness for epoll: the
//! read end has `EPOLLIN` with data and `EPOLLHUP` once no writer is
//! left; the write end `EPOLLOUT` with room and `EPOLLERR` once no reader
//! is left.
//!
//! With `O_NONBLOCK` (from `pipe2` or `fcntl(F_SETFL)`), a read of an empty pipe and a write to a
//! full one fail with `EAGAIN` instead of blocking.
//!
//! Shortcuts: a blocking write that only partly fits returns a short count
//! (Linux would block until it all fit; libc's stdio retries the rest
//! anyway); `SIGPIPE` isn't delivered (writes just fail with `EPIPE`).

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::rc::Rc;
use core::cell::{Cell, RefCell};

use purebin_machine::args::UserPtr;
use purebin_machine::handler;
use crate::fd::{EPOLLERR, EPOLLHUP, EPOLLIN, EPOLLOUT, Fds, O_CLOEXEC, O_NONBLOCK, O_RDONLY, O_WRONLY, Open, OpenFile, S_IFIFO, Stat};
use purebin_machine::syscall::{Ctx, Errno};

/// How many bytes a pipe holds before writers block (Linux's default).
pub const CAPACITY: usize = 64 << 10;


/// A one-way byte channel: a pipe, or one direction of a connection
/// ([`purebin_net`](purebin_net)). Readers and writers don't block here:
/// they get `EAGAIN`, and the descriptor layer decides
/// ([`Open::or_wait`]). Every change wakes [`ready_key`].
#[doc(hidden)]
pub struct Chan {
    pub buf: RefCell<VecDeque<u8>>,
    capacity: usize,
    /// The writing end may still write (open, not shut down).
    pub writing: Cell<bool>,
    /// The reading end may still read.
    pub reading: Cell<bool>,
}

impl Chan {
    #[doc(hidden)]
    pub fn new(capacity: usize) -> Rc<Chan> {
        Rc::new(Chan { buf: RefCell::new(VecDeque::new()), capacity, writing: Cell::new(true), reading: Cell::new(true) })
    }

    /// Something changed (data, room, an end closed): wake whoever waits.
    #[doc(hidden)]
    pub fn changed(&self) {
        crate::fd::readiness_changed();
    }

    /// Takes up to `out.len()` bytes: 0 at end of file (no writer, or
    /// reading shut down), `EAGAIN` while empty.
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

    /// Queues as much of `data` as fits: `EPIPE` once nobody reads,
    /// `EAGAIN` while full. A short count if only part fits.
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

    /// A copy of it, for copies of a process's pipe ends
    /// ([`OpenFile::copied`]): what's in it now, which ends are open. An
    /// end outside the process isn't copied: the copy's stays open with
    /// nobody using it.
    fn copy(&self) -> Rc<Chan> {
        Rc::new(Chan { buf: self.buf.clone(), capacity: self.capacity, writing: self.writing.clone(), reading: self.reading.clone() })
    }

    /// Readiness of a pipe's read end, as Linux has it: `EPOLLIN` with
    /// data, `EPOLLHUP` once the writer is gone.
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

    /// Readiness of a pipe's write end: `EPOLLOUT` with room, `EPOLLERR`
    /// once the reader is gone.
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
    let stat = crate::fd::new_anon_inode(S_IFIFO | 0o600);
    let chan = Chan::new(CAPACITY);
    (Open::new(Rc::new(ReadEnd(chan.clone(), stat)), O_RDONLY | flags), Open::new(Rc::new(WriteEnd(chan, stat)), O_WRONLY | flags))
}

/// The `pipe2` syscall, putting new pipes into a program's descriptor table.
pub struct Pipes {
    fds: &'static Fds,
}

impl Pipes {
    /// Lives for the rest of the run.
    pub fn new(fds: &'static Fds) -> &'static Pipes {
        Box::leak(Box::new(Pipes { fds }))
    }

}

/// The handlers behind [`Pipes`]' methods.
pub mod handlers {
    use super::*;

    handler! {
        /// `pipe2(fds, flags)`: a new pipe; its read end's descriptor goes to
        /// `fds[0]`, the write end's to `fds[1]`. Flags: `O_CLOEXEC`,
        /// `O_NONBLOCK`; others (`O_DIRECT`) are UNSUPPORTED.
        pub fn pipe2(this: &Pipes, ctx, out: UserPtr<[i32; 2]>, flags: u32) -> SysResult {
            if flags & !(O_CLOEXEC | O_NONBLOCK) != 0 {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("pipe2 flags {flags:#o}")));
            }
            let (r, w) = ends(flags & O_NONBLOCK);
            let cloexec = flags & O_CLOEXEC != 0;
            let rfd = this.fds.install(r, cloexec)?;
            let wfd = match this.fds.install(w, cloexec) {
                Ok(fd) => fd,
                Err(e) => {
                    let _ = this.fds.remove(rfd);
                    return Err(e);
                }
            };
            out.write(ctx, [rfd as i32, wfd as i32])?;
            Ok(0)
        }
    }
}

/// The read end.
struct ReadEnd(Rc<Chan>, Stat);
/// The write end.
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
    fn copied(self: Rc<Self>, copies: &mut crate::fd::Copies) -> Option<Rc<dyn OpenFile>> {
        Some(Rc::new(ReadEnd(copies.of(&self.0, || self.0.copy()), self.1)))
    }
}

impl OpenFile for WriteEnd {
    fn write(&self, _ctx: &mut Ctx, data: &[u8], _off: usize) -> Result<usize, Errno> {
        self.0.send(data)
    }
    fn stat(&self) -> Stat {
        self.1
    }
    fn readiness(&self) -> Option<u32> {
        Some(self.0.write_readiness())
    }
    fn copied(self: Rc<Self>, copies: &mut crate::fd::Copies) -> Option<Rc<dyn OpenFile>> {
        Some(Rc::new(WriteEnd(copies.of(&self.0, || self.0.copy()), self.1)))
    }
}
