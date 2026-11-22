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
//! Shortcuts: a blocking write that only partly fits returns a short count
//! (Linux would block until it all fit; libc's stdio retries the rest
//! anyway); `SIGPIPE` isn't delivered (writes just fail with `EPIPE`);
//! `O_NONBLOCK` is ignored (reads and writes block).

use alloc::collections::VecDeque;
use alloc::rc::Rc;
use core::cell::{Cell, RefCell};

use crate::sys::fd::{EPOLLIN, EPOLLOUT, OpenFile, Stat, ready_key};
use crate::syscall::{Ctx, Errno};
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
    let mut stat = crate::sys::fd::anon_stat();
    stat.mode = S_IFIFO | 0o600;
    let pipe = Rc::new(Pipe { buf: RefCell::new(VecDeque::new()), readers: Cell::new(1), writers: Cell::new(1), stat });
    (Rc::new(ReadEnd(pipe.clone())), Rc::new(WriteEnd(pipe)))
}

struct ReadEnd(Rc<Pipe>);
struct WriteEnd(Rc<Pipe>);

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
        0 // O_RDONLY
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
        1 // O_WRONLY
    }

    fn readiness(&self) -> Option<u32> {
        let p = &self.0;
        Some(if p.buf.borrow().len() < CAPACITY || p.readers.get() == 0 { EPOLLOUT } else { 0 })
    }
}
