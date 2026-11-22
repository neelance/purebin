//! Pipes: a buffer with a read end and a write end, each an open file for
//! a descriptor table ([`sys::fd`](crate::sys::fd)). Connecting two
//! programs is wiring in `setup`:
//!
//! ```ignore
//! let (r, w) = sys::pipe::new();
//! fds_a.set(1, w); // a's stdout feeds...
//! fds_b.set(0, r); // ...b's stdin
//! ```
//!
//! As on Linux: reading an empty pipe blocks until data comes, or returns
//! 0 (end of file) once no write end is open; writing blocks while the
//! buffer (64 KiB) is full, and fails with `EPIPE` once no read end is
//! open. A program's descriptors close when it exits, so the reader of a
//! pipe from an exited writer sees end of file. Readiness for epoll: the
//! read end when there is data or no writer, the write end when there is
//! room or no reader.
//!
//! A program can make pipes itself with `pipe2` (`pipes.pipe2()`, from a
//! [`Pipes`] bound to its descriptor table). With `O_NONBLOCK` (from
//! `pipe2` or `fcntl(F_SETFL)`), a read of an empty pipe and a write to a
//! full one fail with `EAGAIN` instead of blocking.
//!
//! Shortcuts: a blocking write that only partly fits returns a short count
//! (Linux would block until it all fit; libc's stdio retries the rest
//! anyway); `SIGPIPE` isn't delivered (writes just fail with `EPIPE`).

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::rc::Rc;
use core::cell::{Cell, RefCell};

use crate::args::UserPtr;
use crate::handler;
use crate::sys::fd::{EPOLLIN, EPOLLOUT, Fds, O_CLOEXEC, O_NONBLOCK, OpenFile, Stat, ready_key};
use crate::syscall::{Ctx, Errno, HandlerFn};
use crate::thread::OnWake;

/// How many bytes a pipe holds before writers block (Linux's default).
pub const CAPACITY: usize = 64 << 10;

const EPIPE: Errno = Errno(32);
const S_IFIFO: u32 = 0o010000;

struct Pipe {
    buf: RefCell<VecDeque<u8>>,
    readers: Cell<usize>,
    writers: Cell<usize>,
    stat: Stat,
}

impl Pipe {
    /// Wait key: readers and writers of this pipe block on its address.
    fn key(&self) -> u64 {
        self as *const Pipe as u64
    }

    /// Something changed (data, room, an end closed): wake whoever waits.
    fn changed(&self) {
        crate::thread::wake(self.key(), usize::MAX);
        crate::thread::wake(ready_key(), usize::MAX);
    }
}

/// A new pipe: its read end and its write end. Put them in descriptor
/// tables with [`Fds::set`](crate::sys::fd::Fds::set) (or `install`).
pub fn new() -> (Rc<dyn OpenFile>, Rc<dyn OpenFile>) {
    let (r, w) = ends(false);
    (r, w)
}

fn ends(nonblock: bool) -> (Rc<ReadEnd>, Rc<WriteEnd>) {
    let mut stat = crate::sys::fd::anon_stat();
    stat.mode = S_IFIFO | 0o600;
    let pipe = Rc::new(Pipe { buf: RefCell::new(VecDeque::new()), readers: Cell::new(1), writers: Cell::new(1), stat });
    (Rc::new(ReadEnd(pipe.clone(), Cell::new(nonblock))), Rc::new(WriteEnd(pipe, Cell::new(nonblock))))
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

    /// The bound `pipe2` handler (see [`handlers::pipe2`]).
    pub fn pipe2(&'static self) -> impl HandlerFn {
        move |ctx, args| handlers::pipe2(self, ctx, args)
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
            let (r, w) = ends(flags & O_NONBLOCK != 0);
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

/// The read end; the flag is `O_NONBLOCK`.
struct ReadEnd(Rc<Pipe>, Cell<bool>);
/// The write end; the flag is `O_NONBLOCK`.
struct WriteEnd(Rc<Pipe>, Cell<bool>);

impl Drop for ReadEnd {
    fn drop(&mut self) {
        self.0.readers.set(self.0.readers.get() - 1);
        self.0.changed();
    }
}

impl Drop for WriteEnd {
    fn drop(&mut self) {
        self.0.writers.set(self.0.writers.get() - 1);
        self.0.changed();
    }
}

impl OpenFile for ReadEnd {
    fn read(&self, ctx: &mut Ctx, out: &mut [u8]) -> Result<usize, Errno> {
        let p = &self.0;
        let mut buf = p.buf.borrow_mut();
        if buf.is_empty() {
            if p.writers.get() == 0 || out.is_empty() {
                return Ok(0); // end of file
            }
            if self.1.get() {
                return Err(Errno::EAGAIN);
            }
            drop(buf);
            ctx.block(p.key(), None, OnWake::Restart);
            return Ok(0);
        }
        let n = out.len().min(buf.len());
        for (o, b) in out.iter_mut().zip(buf.drain(..n)) {
            *o = b;
        }
        drop(buf);
        p.changed(); // room for writers
        Ok(n)
    }

    fn stat(&self) -> Stat {
        self.0.stat
    }

    fn status_flags(&self) -> u32 {
        if self.1.get() { O_NONBLOCK } else { 0 } // O_RDONLY
    }

    fn set_status_flags(&self, flags: u32) {
        self.1.set(flags & O_NONBLOCK != 0);
    }

    fn readiness(&self) -> Option<u32> {
        let p = &self.0;
        Some(if !p.buf.borrow().is_empty() || p.writers.get() == 0 { EPOLLIN } else { 0 })
    }
}

impl OpenFile for WriteEnd {
    fn write(&self, ctx: &mut Ctx, data: &[u8]) -> Result<usize, Errno> {
        let p = &self.0;
        if p.readers.get() == 0 {
            return Err(EPIPE);
        }
        let mut buf = p.buf.borrow_mut();
        let room = CAPACITY - buf.len();
        if room == 0 && !data.is_empty() {
            if self.1.get() {
                return Err(Errno::EAGAIN);
            }
            drop(buf);
            ctx.block(p.key(), None, OnWake::Restart);
            return Ok(0);
        }
        let n = data.len().min(room);
        buf.extend(&data[..n]);
        drop(buf);
        p.changed(); // data for readers
        Ok(n)
    }

    fn stat(&self) -> Stat {
        self.0.stat
    }

    fn status_flags(&self) -> u32 {
        1 | if self.1.get() { O_NONBLOCK } else { 0 } // O_WRONLY
    }

    fn set_status_flags(&self, flags: u32) {
        self.1.set(flags & O_NONBLOCK != 0);
    }

    fn readiness(&self) -> Option<u32> {
        let p = &self.0;
        Some(if p.buf.borrow().len() < CAPACITY || p.readers.get() == 0 { EPOLLOUT } else { 0 })
    }
}
