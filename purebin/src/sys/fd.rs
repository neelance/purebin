//! File descriptors: a table from descriptor numbers to open files, and the
//! syscalls that work on descriptors (`read`, `write`, `close`, `fstat`,
//! `lseek`, `fcntl`, `dup`, `mmap` of a file, ...).
//!
//! ```ignore
//! let fds = sys::fd::Fds::new();        // stdin, stdout, stderr at 0, 1, 2
//! fds.stdin(b"input");                  // what fd 0 reads (default: nothing)
//! p.syscall(nr::READ, fds.read());
//! p.syscall(nr::WRITE, fds.write());
//! ```
//!
//! What a descriptor refers to is an [`OpenFile`]: stdin and the console
//! (here), files ([`sys::fs`](crate::sys::fs)), eventfds and epoll
//! instances ([`sys::poll`](crate::sys::poll)), or your own type. Several
//! descriptors can share one open file (after `dup`), and with it the
//! offset, as on Linux.
//!
//! [`Fds`] is a subsystem instance: its handlers are bound to it
//! (`fds.read()` returns a closure that captures it), other subsystems take it as a
//! dependency (`sys::fs::Files::new(fds, root)`), and custom handlers can use its
//! methods ([`get`](Fds::get), [`install`](Fds::install), [`remove`](Fds::remove)). A kernel that
//! never creates one doesn't contain this module; programs that only print
//! can use [`sys::console`](crate::sys::console).
//!
//! Shortcuts: one process, so no close-on-exec takes effect (the flag is
//! kept and reported); at most [`MAX_FDS`] descriptors.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use crate::args::{FdNum, UserPtr};
use crate::handler;
use crate::syscall::{Ctx, Errno, HandlerFn};
use crate::sys::console::{IoVec, check_iovecs, partial};

/// Most descriptors a program can have open (Linux's usual soft limit).
pub const MAX_FDS: usize = 1024;

/// `O_RDONLY`, `O_WRONLY`, `O_RDWR`: the access mode in [`OpenFile::status_flags`].
pub const O_ACCMODE: u32 = 3;
pub const O_APPEND: u32 = 0o2000;
pub const O_NONBLOCK: u32 = 0o4000;
pub const O_CLOEXEC: u32 = 0o2000000;

/// Readiness bits for [`OpenFile::readiness`] (the epoll values).
pub const EPOLLIN: u32 = 0x1;
pub const EPOLLOUT: u32 = 0x4;

/// What a file descriptor refers to. Every method has a default that
/// fails the way Linux does for a descriptor that can't do it, so an
/// implementation only writes what it supports.
pub trait OpenFile: core::any::Any {
    /// Reads at the current offset and advances it.
    fn read(&self, _ctx: &mut Ctx, _buf: &mut [u8]) -> Result<usize, Errno> {
        Err(Errno::EBADF)
    }
    /// Writes at the current offset (or the end, for `O_APPEND`) and advances it.
    fn write(&self, _ctx: &mut Ctx, _buf: &[u8]) -> Result<usize, Errno> {
        Err(Errno::EBADF)
    }
    /// Reads at `off` without moving the offset (`pread64`, file `mmap`).
    fn read_at(&self, _buf: &mut [u8], _off: usize) -> Result<usize, Errno> {
        Err(Errno::ESPIPE)
    }
    /// Writes at `off` without moving the offset (`pwrite64`).
    fn write_at(&self, _ctx: &mut Ctx, _buf: &[u8], _off: usize) -> Result<usize, Errno> {
        Err(Errno::ESPIPE)
    }
    /// `lseek`: returns the new offset.
    fn seek(&self, _off: i64, _whence: u32) -> Result<u64, Errno> {
        Err(Errno::ESPIPE)
    }
    fn stat(&self) -> Stat;
    /// The access mode ([`O_ACCMODE`]) plus `O_APPEND`/`O_NONBLOCK`, for `F_GETFL`.
    fn status_flags(&self) -> u32;
    /// `F_SETFL`: the new status flags (`O_APPEND`, `O_NONBLOCK`; the access
    /// mode and creation flags are already masked out). Each kind of file
    /// keeps the ones it supports. Default: ignored.
    fn set_status_flags(&self, _flags: u32) {}
    fn truncate(&self, _ctx: &mut Ctx, _len: usize) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }
    /// Fills `out` with `linux_dirent64` records from the current position
    /// and advances it (`getdents64`).
    fn getdents(&self, _ctx: &mut Ctx, _out: &mut [u8]) -> Result<usize, Errno> {
        Err(Errno::ENOTDIR)
    }
    /// Which of `EPOLLIN`/`EPOLLOUT` it is ready for now; `None` if it can't
    /// be watched at all (regular files: `epoll_ctl` says `EPERM`).
    fn readiness(&self) -> Option<u32> {
        None
    }
    /// True if only the host can change its [`readiness`](Self::readiness)
    /// (a connection to the host): `epoll_pwait` then waits for the host.
    fn readied_by_host(&self) -> bool {
        false
    }
    /// The path it was opened by, for reports (e.g. code mapped from it).
    fn path(&self) -> Option<Vec<u8>> {
        None
    }
    /// Its contents, if they are bytes that never change (embedded in the
    /// kernel image): `mmap` then maps page-aligned ones directly instead
    /// of copying them (copy-on-write).
    fn fixed_contents(&self) -> Option<&'static [u8]> {
        None
    }
}

#[derive(Clone)]
struct Entry {
    file: Rc<dyn OpenFile>,
    cloexec: bool,
}

/// A file descriptor table (see the [module docs](self)). One program's:
/// the first program whose handlers use it owns it, and when that program
/// exits, all its descriptors are closed (so a pipe it wrote to reaches end
/// of file). Give each program its own `Fds`.
pub struct Fds {
    table: RefCell<Vec<Option<Entry>>>,
    /// What fd 0 reads ([`stdin`](Fds::stdin)), restored on a restart.
    stdin_data: Cell<&'static [u8]>,
    /// The owning program's index + 1 (0: not used yet).
    owner: Cell<usize>,
}

impl Fds {
    /// A new table with stdin (empty: reads give end of file) at fd 0,
    /// stdout (the UART, QEMU stdout) at 1 and stderr (QEMU stderr) at 2.
    /// It lives for the rest of the run.
    pub fn new() -> &'static Fds {
        let stdio: [Rc<dyn OpenFile>; 3] = [Rc::new(Stdin::new(&[])), Rc::new(Stdout), Rc::new(Stderr)];
        let table = stdio.into_iter().map(|file| Some(Entry { file, cloexec: false })).collect();
        let fds = Box::leak(Box::new(Fds { table: RefCell::new(table), stdin_data: Cell::new(&[]), owner: Cell::new(0) }));
        crate::kernel::register_subsystem(fds);
        fds
    }

    /// Makes `fd` refer to `file`, closing what was there: wires a program's
    /// descriptors in `setup`, e.g. `fds.set(1, writer)` for a pipe
    /// ([`sys::pipe::new`](crate::sys::pipe::new)).
    pub fn set(&self, fd: usize, file: Rc<dyn OpenFile>) -> &Self {
        self.replace(fd, file, false).expect("fd number too large (MAX_FDS)");
        self
    }

    /// Records the calling program as the owner on first use; a second
    /// program using the same table is a kernel configuration mistake.
    fn claim(&self) {
        let Some(p) = crate::kernel::try_current_program() else { return };
        let me = p.state().index + 1;
        match self.owner.get() {
            0 => self.owner.set(me),
            o if o == me => {}
            _ => panic!("two programs use the same sys::fd::Fds: create one per program"),
        }
    }

    /// What the program reads from fd 0. Default: nothing (end of file).
    pub fn stdin(&self, data: &'static [u8]) -> &Self {
        self.stdin_data.set(data);
        self.table.borrow_mut()[0] = Some(Entry { file: Rc::new(Stdin::new(data)), cloexec: false });
        self
    }

    /// The open file behind `fd`, or `EBADF`.
    pub fn get(&self, fd: u64) -> Result<Rc<dyn OpenFile>, Errno> {
        self.entry(fd).map(|e| e.file)
    }

    fn entry(&self, fd: u64) -> Result<Entry, Errno> {
        self.claim();
        self.table.borrow().get(fd as usize).cloned().flatten().ok_or(Errno::EBADF)
    }

    /// Puts `file` at the lowest free descriptor number, like Linux.
    pub fn install(&self, file: Rc<dyn OpenFile>, cloexec: bool) -> Result<u64, Errno> {
        self.install_from(0, file, cloexec)
    }

    /// Puts `file` at the lowest free descriptor number `>= min`.
    fn install_from(&self, min: usize, file: Rc<dyn OpenFile>, cloexec: bool) -> Result<u64, Errno> {
        self.claim();
        let mut t = self.table.borrow_mut();
        let n = (min..MAX_FDS).find(|&n| t.get(n).is_none_or(|e| e.is_none())).ok_or(Errno::EMFILE)?;
        if n >= t.len() {
            t.resize(n + 1, None);
        }
        t[n] = Some(Entry { file, cloexec });
        Ok(n as u64)
    }

    /// Closes `fd` (removes it from the table). The open file goes away
    /// with its last descriptor.
    pub fn remove(&self, fd: u64) -> Result<(), Errno> {
        self.claim();
        let old = self.table.borrow_mut().get_mut(fd as usize).and_then(|e| e.take()).ok_or(Errno::EBADF)?;
        drop(old); // outside the borrow: dropping a file may run code
        Ok(())
    }

    /// Puts `file` at exactly `fd`, closing what was there (`dup3`).
    fn replace(&self, fd: usize, file: Rc<dyn OpenFile>, cloexec: bool) -> Result<(), Errno> {
        if fd >= MAX_FDS {
            return Err(Errno::EBADF);
        }
        let old = {
            let mut t = self.table.borrow_mut();
            if fd >= t.len() {
                t.resize(fd + 1, None);
            }
            t[fd].replace(Entry { file, cloexec })
        };
        drop(old);
        Ok(())
    }
}

impl crate::kernel::Subsystem for Fds {
    /// Its program exited: close every descriptor, as Linux does.
    fn program_exited(&self, program: &'static crate::Program) {
        if self.owner.get() == program.state().index + 1 {
            let old = core::mem::take(&mut *self.table.borrow_mut());
            drop(old); // outside the borrow: dropping a file may run code
        }
    }

    /// Its program restarts: stdin (from the start), stdout and stderr
    /// again. Files wired with [`set`](Fds::set) (pipes) are not restored:
    /// they were closed when the program ended (so readers saw end of file).
    fn program_started(&self, program: &'static crate::Program) {
        if self.owner.get() == program.state().index + 1 {
            let stdio: [Rc<dyn OpenFile>; 3] = [Rc::new(Stdin::new(self.stdin_data.get())), Rc::new(Stdout), Rc::new(Stderr)];
            *self.table.borrow_mut() = stdio.into_iter().map(|file| Some(Entry { file, cloexec: false })).collect();
        }
    }
}

// The bound handlers, one per syscall; see `handlers` for what each does.
#[allow(missing_docs)]
impl Fds {
    pub fn read(&'static self) -> impl HandlerFn { move |ctx, args| handlers::read(self, ctx, args) }
    pub fn write(&'static self) -> impl HandlerFn { move |ctx, args| handlers::write(self, ctx, args) }
    pub fn readv(&'static self) -> impl HandlerFn { move |ctx, args| handlers::readv(self, ctx, args) }
    pub fn writev(&'static self) -> impl HandlerFn { move |ctx, args| handlers::writev(self, ctx, args) }
    pub fn preadv(&'static self) -> impl HandlerFn { move |ctx, args| handlers::preadv(self, ctx, args) }
    pub fn pwritev(&'static self) -> impl HandlerFn { move |ctx, args| handlers::pwritev(self, ctx, args) }
    pub fn pread64(&'static self) -> impl HandlerFn { move |ctx, args| handlers::pread64(self, ctx, args) }
    pub fn pwrite64(&'static self) -> impl HandlerFn { move |ctx, args| handlers::pwrite64(self, ctx, args) }
    pub fn lseek(&'static self) -> impl HandlerFn { move |ctx, args| handlers::lseek(self, ctx, args) }
    pub fn close(&'static self) -> impl HandlerFn { move |ctx, args| handlers::close(self, ctx, args) }
    pub fn fcntl(&'static self) -> impl HandlerFn { move |ctx, args| handlers::fcntl(self, ctx, args) }
    pub fn fstat(&'static self) -> impl HandlerFn { move |ctx, args| handlers::fstat(self, ctx, args) }
    pub fn ftruncate(&'static self) -> impl HandlerFn { move |ctx, args| handlers::ftruncate(self, ctx, args) }
    pub fn fsync(&'static self) -> impl HandlerFn { move |ctx, args| handlers::fsync(self, ctx, args) }
    pub fn fchown_fchmod_ignore(&'static self) -> impl HandlerFn { move |ctx, args| handlers::fchown_fchmod_ignore(self, ctx, args) }
    pub fn getdents64(&'static self) -> impl HandlerFn { move |ctx, args| handlers::getdents64(self, ctx, args) }
    pub fn dup(&'static self) -> impl HandlerFn { move |ctx, args| handlers::dup(self, ctx, args) }
    pub fn dup3(&'static self) -> impl HandlerFn { move |ctx, args| handlers::dup3(self, ctx, args) }
    pub fn mmap(&'static self) -> impl HandlerFn { move |ctx, args| handlers::mmap(self, ctx, args) }
}

/// The handlers behind [`Fds`]' methods. Like Linux, each checks the
/// descriptor before the buffer: a bad fd is `EBADF` even if the buffer is
/// bad too.
pub mod handlers {
    use super::*;

    handler! {
        /// `read(fd, buf, count)`
        pub fn read(this: &Fds, ctx, fd: FdNum, buf: UserPtr<u8>, count: usize) -> SysResult {
            let f = this.get(fd.raw())?;
            let out = buf.bytes_mut(ctx, count)?;
            Ok(f.read(ctx, out)? as u64)
        }
    }

    handler! {
        /// `write(fd, buf, count)`
        pub fn write(this: &Fds, ctx, fd: FdNum, buf: UserPtr<u8>, count: usize) -> SysResult {
            let f = this.get(fd.raw())?;
            let bytes = buf.bytes(ctx, count)?;
            Ok(f.write(ctx, bytes)? as u64)
        }
    }

    handler! {
        /// `readv(fd, iov, iovcnt)`: fills buffers in order until the data
        /// runs out. If a buffer is bad after others were filled, returns
        /// the bytes read so far.
        pub fn readv(this: &Fds, ctx, fd: FdNum, iov: UserPtr<IoVec>, iovcnt: usize) -> SysResult {
            let f = this.get(fd.raw())?;
            check_iovecs(ctx, iov, iovcnt)?;
            let mut total = 0;
            for i in 0..iovcnt {
                let v = iov.add(i).read(ctx)?;
                let out = match UserPtr::<u8>::new(v.base).bytes_mut(ctx, v.len as usize) {
                    Ok(b) => b,
                    Err(e) => return partial(total, e),
                };
                let n = match f.read(ctx, out) {
                    Ok(n) => n,
                    Err(e) => return partial(total, e),
                };
                // A later buffer would block (an empty pipe): return what
                // was read; blocking would restart the call and lose it.
                if ctx.blocked() && total > 0 {
                    ctx.cancel_block();
                    return Ok(total);
                }
                total += n as u64;
                if n < out.len() {
                    break;
                }
            }
            Ok(total)
        }
    }

    handler! {
        /// `writev(fd, iov, iovcnt)`: writes the buffers in order. If one is
        /// bad (or the write fails) after others were written, returns the
        /// bytes written so far.
        pub fn writev(this: &Fds, ctx, fd: FdNum, iov: UserPtr<IoVec>, iovcnt: usize) -> SysResult {
            let f = this.get(fd.raw())?;
            check_iovecs(ctx, iov, iovcnt)?;
            let mut total = 0;
            for i in 0..iovcnt {
                let v = iov.add(i).read(ctx)?;
                let bytes = match UserPtr::<u8>::new(v.base).bytes(ctx, v.len as usize) {
                    Ok(b) => b,
                    Err(e) => return partial(total, e),
                };
                match f.write(ctx, bytes) {
                    Ok(n) => total += n as u64,
                    Err(e) => return partial(total, e),
                }
                // A later buffer would block (a full pipe): return what was
                // written; blocking would restart the call and repeat it.
                if ctx.blocked() {
                    if total > 0 {
                        ctx.cancel_block();
                    }
                    return Ok(total);
                }
            }
            Ok(total)
        }
    }

    handler! {
        /// `pread64(fd, buf, count, offset)`: reads at `offset` without moving
        /// the offset. A negative offset is `EINVAL`.
        pub fn pread64(this: &Fds, ctx, fd: FdNum, buf: UserPtr<u8>, count: usize, offset: i64) -> SysResult {
            let f = this.get(fd.raw())?;
            if offset < 0 {
                return Err(Errno::EINVAL);
            }
            let out = buf.bytes_mut(ctx, count)?;
            Ok(f.read_at(out, offset as usize)? as u64)
        }
    }

    handler! {
        /// `pwrite64(fd, buf, count, offset)`: writes at `offset` without
        /// moving the offset. A negative offset is `EINVAL`. On an `O_APPEND`
        /// descriptor the data goes to the end, as on Linux.
        pub fn pwrite64(this: &Fds, ctx, fd: FdNum, buf: UserPtr<u8>, count: usize, offset: i64) -> SysResult {
            let f = this.get(fd.raw())?;
            if offset < 0 {
                return Err(Errno::EINVAL);
            }
            let bytes = buf.bytes(ctx, count)?;
            Ok(f.write_at(ctx, bytes, offset as usize)? as u64)
        }
    }

    handler! {
        /// `preadv(fd, iov, iovcnt, offset)`: `readv` at `offset`, without
        /// moving the offset. A negative offset is `EINVAL`.
        pub fn preadv(this: &Fds, ctx, fd: FdNum, iov: UserPtr<IoVec>, iovcnt: usize, offset: i64) -> SysResult {
            let f = this.get(fd.raw())?;
            if offset < 0 {
                return Err(Errno::EINVAL);
            }
            check_iovecs(ctx, iov, iovcnt)?;
            let mut total = 0;
            for i in 0..iovcnt {
                let v = iov.add(i).read(ctx)?;
                let out = match UserPtr::<u8>::new(v.base).bytes_mut(ctx, v.len as usize) {
                    Ok(b) => b,
                    Err(e) => return partial(total, e),
                };
                let n = match f.read_at(out, offset as usize + total as usize) {
                    Ok(n) => n,
                    Err(e) => return partial(total, e),
                };
                total += n as u64;
                if n < out.len() {
                    break;
                }
            }
            Ok(total)
        }
    }

    handler! {
        /// `pwritev(fd, iov, iovcnt, offset)`: `writev` at `offset`, without
        /// moving the offset (on `O_APPEND` it appends, as Linux does). A
        /// negative offset is `EINVAL`.
        pub fn pwritev(this: &Fds, ctx, fd: FdNum, iov: UserPtr<IoVec>, iovcnt: usize, offset: i64) -> SysResult {
            let f = this.get(fd.raw())?;
            if offset < 0 {
                return Err(Errno::EINVAL);
            }
            check_iovecs(ctx, iov, iovcnt)?;
            let mut total = 0;
            for i in 0..iovcnt {
                let v = iov.add(i).read(ctx)?;
                let bytes = match UserPtr::<u8>::new(v.base).bytes(ctx, v.len as usize) {
                    Ok(b) => b,
                    Err(e) => return partial(total, e),
                };
                match f.write_at(ctx, bytes, offset as usize + total as usize) {
                    Ok(n) => total += n as u64,
                    Err(e) => return partial(total, e),
                }
            }
            Ok(total)
        }
    }

    handler! {
        /// `lseek(fd, offset, whence)`: stdin and files; others `ESPIPE`.
        pub fn lseek(this: &Fds, _ctx, fd: FdNum, offset: i64, whence: u32) -> SysResult {
            this.get(fd.raw())?.seek(offset, whence)
        }
    }

    handler! {
        /// `close(fd)`
        pub fn close(this: &Fds, _ctx, fd: FdNum) -> SysResult {
            this.remove(fd.raw())?;
            Ok(0)
        }
    }

    handler! {
        /// `fstat(fd, statbuf)`
        pub fn fstat(this: &Fds, ctx, fd: FdNum, buf: UserPtr<Stat>) -> SysResult {
            let st = this.get(fd.raw())?.stat();
            buf.write(ctx, st)?;
            Ok(0)
        }
    }

    handler! {
        /// `ftruncate(fd, length)`: needs a file open for writing.
        pub fn ftruncate(this: &Fds, ctx, fd: FdNum, length: i64) -> SysResult {
            let f = this.get(fd.raw())?;
            if length < 0 {
                return Err(Errno::EINVAL);
            }
            f.truncate(ctx, length as usize)?;
            Ok(0)
        }
    }

    handler! {
        /// `fsync(fd)`, `fdatasync(fd)`: everything is in RAM, so there is
        /// nothing to flush; checks only that `fd` is open.
        pub fn fsync(this: &Fds, _ctx, fd: FdNum) -> SysResult {
            this.get(fd.raw())?;
            Ok(0)
        }
    }

    handler! {
        /// `fchown(fd, owner, group)` and `fchmod(fd, mode)`: checks `fd` and
        /// does nothing. Shortcut: every file is owned by root with mode 0644.
        pub fn fchown_fchmod_ignore(this: &Fds, _ctx, fd: FdNum) -> SysResult {
            this.get(fd.raw())?;
            Ok(0)
        }
    }

    handler! {
        /// `getdents64(fd, dirp, count)`: lists an open directory as
        /// `linux_dirent64` records; returns 0 at the end, `EINVAL` if not
        /// even one record fits, `ENOTDIR` for anything but a directory.
        pub fn getdents64(this: &Fds, ctx, fd: FdNum, dirp: UserPtr<u8>, count: usize) -> SysResult {
            let f = this.get(fd.raw())?;
            let out = dirp.bytes_mut(ctx, count)?;
            Ok(f.getdents(ctx, out)? as u64)
        }
    }

    handler! {
        /// `dup(fd)`: a new descriptor (the lowest free) for the same open
        /// file, sharing its offset. Close-on-exec is off on the new one.
        pub fn dup(this: &Fds, _ctx, fd: FdNum) -> SysResult {
            let f = this.get(fd.raw())?;
            this.install(f, false)
        }
    }

    handler! {
        /// `dup3(oldfd, newfd, flags)` (`dup2` on AArch64): makes `newfd`
        /// refer to `oldfd`'s open file, silently closing what `newfd` had.
        /// `flags` may only be `O_CLOEXEC`; `oldfd == newfd` is `EINVAL`.
        pub fn dup3(this: &Fds, _ctx, oldfd: FdNum, newfd: FdNum, flags: u32) -> SysResult {
            if flags & !O_CLOEXEC != 0 {
                return Err(Errno::EINVAL);
            }
            // Linux checks this first: `dup3(bad, bad)` is EINVAL too.
            if oldfd == newfd {
                return Err(Errno::EINVAL);
            }
            let f = this.get(oldfd.raw())?;
            if newfd.0 < 0 {
                return Err(Errno::EBADF);
            }
            this.replace(newfd.0 as usize, f, flags & O_CLOEXEC != 0)?;
            Ok(newfd.0 as u64)
        }
    }

    handler! {
        /// `fcntl(fd, cmd, arg)` for a single process:
        /// - `F_DUPFD`/`F_DUPFD_CLOEXEC`: like `dup`, at the lowest free
        ///   descriptor `>= arg`.
        /// - `F_GETFD`/`F_SETFD`: the close-on-exec flag (kept, but there is
        ///   no `exec`).
        /// - `F_GETFL`: the access mode plus `O_APPEND`/`O_NONBLOCK`.
        /// - `F_SETFL`: turns `O_APPEND` on or off for files and `O_NONBLOCK`
        ///   for pipes (elsewhere it is accepted and changes nothing: files
        ///   never block). As on Linux, the access mode and creation flags in
        ///   `arg` are ignored.
        ///   `O_ASYNC` and `O_DIRECT` are UNSUPPORTED.
        /// - Locks (`F_SETLK`, `F_SETLKW`, OFD locks): always granted;
        ///   `F_GETLK` reports the region unlocked. Shortcut: no other process
        ///   can hold a lock.
        ///
        /// Other commands are reported as unsupported (`EINVAL`).
        pub fn fcntl(this: &Fds, ctx, fd: FdNum, cmd: u32, arg: u64) -> SysResult {
            const F_DUPFD: u32 = 0;
            const F_GETFD: u32 = 1;
            const F_SETFD: u32 = 2;
            const F_GETFL: u32 = 3;
            const F_SETFL: u32 = 4;
            const F_GETLK: u32 = 5;
            const F_SETLK: u32 = 6;
            const F_SETLKW: u32 = 7;
            const F_OFD_GETLK: u32 = 36;
            const F_OFD_SETLK: u32 = 37;
            const F_OFD_SETLKW: u32 = 38;
            const F_DUPFD_CLOEXEC: u32 = 1030;
            const FD_CLOEXEC: u64 = 1;
            const F_UNLCK: i16 = 2;
            let e = this.entry(fd.raw())?;
            match cmd {
                F_DUPFD | F_DUPFD_CLOEXEC => {
                    if arg >= MAX_FDS as u64 {
                        return Err(Errno::EINVAL);
                    }
                    this.install_from(arg as usize, e.file, cmd == F_DUPFD_CLOEXEC)
                }
                F_GETFD => Ok(if e.cloexec { FD_CLOEXEC } else { 0 }),
                F_SETFD => {
                    if let Some(Some(entry)) = this.table.borrow_mut().get_mut(fd.raw() as usize) {
                        entry.cloexec = arg & FD_CLOEXEC != 0;
                    }
                    Ok(0)
                }
                F_SETLK | F_SETLKW | F_OFD_SETLK | F_OFD_SETLKW => Ok(0),
                F_SETFL => {
                    const O_ASYNC: u64 = 0o20000;
                    const O_DIRECT: u64 = 0o200000; // AArch64 value
                    if arg & (O_ASYNC | O_DIRECT) != 0 {
                        return Err(ctx.unsupported(Errno::EINVAL, format_args!("F_SETFL flags {:#o}", arg & (O_ASYNC | O_DIRECT))));
                    }
                    e.file.set_status_flags(arg as u32 & (O_APPEND | O_NONBLOCK));
                    Ok(0)
                }
                F_GETFL => Ok(e.file.status_flags() as u64),
                F_GETLK | F_OFD_GETLK => {
                    // struct flock starts with `short l_type`; `arg` points at it.
                    UserPtr::<i16>::new(arg).write(ctx, F_UNLCK)?;
                    Ok(0)
                }
                _ => Err(ctx.unsupported(Errno::EINVAL, format_args!("fcntl command {cmd}"))),
            }
        }
    }

    handler! {
        /// `mmap(addr, len, prot, flags, fd, offset)`: anonymous memory (as
        /// [`sys::mem::mmap`](crate::sys::mem::mmap)), or a copy of a file's
        /// bytes from `offset`; the rest of the last page stays zero, as on
        /// Linux. Later writes to the file don't show up in the mapping, nor
        /// the other way round: exactly a private mapping (`MAP_PRIVATE`).
        /// `MAP_SHARED` is accepted read-only and UNSUPPORTED with
        /// `PROT_WRITE`. Code mapped from a file (`PROT_EXEC`, e.g. a shared
        /// library) is named in reports by the file's name.
        pub fn mmap(this: &Fds, ctx, addr: usize, len: usize, prot: u32, flags: u32, fd: FdNum, offset: u64) -> SysResult {
            use crate::sys::mem::{MAP_ANONYMOUS, map_anonymous};
            const MAP_SHARED: u32 = 0x01;
            const PROT_WRITE: u32 = 0x2;
            const PROT_EXEC: u32 = 0x4;
            if flags & MAP_ANONYMOUS != 0 {
                return Ok(map_anonymous(ctx, addr, len, prot, flags)? as u64);
            }
            let f = this.get(fd.raw())?;
            if f.status_flags() & O_ACCMODE == 1 {
                return Err(Errno::EACCES); // write-only
            }
            let st = f.stat();
            const S_IFMT: u32 = 0o170000;
            if st.mode & S_IFMT != S_IFREG {
                return Err(Errno::ENODEV);
            }
            if len == 0 || offset as usize % crate::mmu::PAGE_SIZE != 0 {
                return Err(Errno::EINVAL);
            }
            if flags & MAP_SHARED != 0 && prot & PROT_WRITE != 0 {
                return Err(ctx.unsupported(Errno::ENODEV, format_args!("shared writable file mapping (fd {})", fd.0)));
            }
            let at = map_anonymous(ctx, addr, len, prot, flags)?;
            // Only what the file has: pages past its end stay untouched.
            let n = (st.size as usize).saturating_sub(offset as usize).min(len);
            // Whole pages of embedded, page-aligned contents are mapped in
            // place (copy-on-write); the rest is copied.
            let mut copied_from = 0;
            if let Some(data) = f.fixed_contents().filter(|d| d.as_ptr() as usize % crate::mmu::PAGE_SIZE == 0) {
                let whole = n / crate::mmu::PAGE_SIZE * crate::mmu::PAGE_SIZE;
                for p in (0..whole).step_by(crate::mmu::PAGE_SIZE) {
                    crate::mmu::map_user_shared(at + p, data.as_ptr() as usize + offset as usize + p);
                }
                crate::mmu::sync();
                copied_from = whole;
            }
            if copied_from < n {
                let dst = UserPtr::<u8>::new((at + copied_from) as u64).bytes_mut(ctx, n - copied_from)?;
                f.read_at(dst, offset as usize + copied_from)?;
            }
            crate::mmu::sync_icache(at, at + n);
            if prot & PROT_EXEC != 0
                && let Some(path) = f.path()
            {
                crate::process::add_module(&path, at - offset as usize, at, at + len);
            }
            Ok(at as u64)
        }
    }
}

/// Linux `struct stat` on AArch64 (asm-generic layout).
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct Stat {
    pub dev: u64,
    pub ino: u64,
    pub mode: u32,
    pub nlink: u32,
    pub uid: u32,
    pub gid: u32,
    pub rdev: u64,
    pub pad1: u64,
    pub size: i64,
    pub blksize: i32,
    pub pad2: i32,
    pub blocks: i64,
    pub atime: i64,
    pub atime_nsec: i64,
    pub mtime: i64,
    pub mtime_nsec: i64,
    pub ctime: i64,
    pub ctime_nsec: i64,
    pub unused: [u32; 2],
}
const _: () = assert!(core::mem::size_of::<Stat>() == 128);

pub const S_IFREG: u32 = 0o100000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFLNK: u32 = 0o120000;

/// stdin, stdout and stderr look like a terminal's character device.
fn tty_stat(ino: u64) -> Stat {
    Stat { dev: 1, ino, mode: S_IFCHR | 0o620, nlink: 1, rdev: 0x8800, blksize: 4096, ..Stat::default() }
}

/// An anonymous inode (eventfd, epoll): neither a file nor a terminal.
/// Each call gives a new inode number.
pub fn anon_stat() -> Stat {
    static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1000);
    let ino = NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    Stat { dev: 2, ino, mode: 0o600, nlink: 1, blksize: 4096, ..Stat::default() }
}

/// The new offset for `lseek(off, whence)` on something `len` bytes long
/// whose offset is `cur`; `EINVAL` for a bad `whence` or a negative result.
pub fn seek_to(cur: usize, len: usize, off: i64, whence: u32) -> Result<usize, Errno> {
    let base = match whence {
        0 => 0,            // SEEK_SET
        1 => cur as i64,   // SEEK_CUR
        2 => len as i64,   // SEEK_END
        _ => return Err(Errno::EINVAL),
    };
    let new = base.checked_add(off).filter(|&p| p >= 0).ok_or(Errno::EINVAL)?;
    Ok(new as usize)
}

/// Copies `data[pos..]` into `buf`; returns the number of bytes copied.
pub fn copy_at(data: &[u8], pos: usize, buf: &mut [u8]) -> usize {
    let avail = data.get(pos..).unwrap_or(&[]);
    let n = avail.len().min(buf.len());
    buf[..n].copy_from_slice(&avail[..n]);
    n
}

/// Wait key for "some descriptor may have become ready": epoll waiters
/// block on it, and whatever makes a descriptor ready (an eventfd write)
/// wakes it (see [`thread::wake`](crate::thread::wake)).
pub fn ready_key() -> u64 {
    static READY: u8 = 0;
    &raw const READY as u64
}

/// fd 0: reads the bytes given to [`Fds::stdin`], then end of file.
struct Stdin {
    data: &'static [u8],
    pos: Cell<usize>,
}

impl Stdin {
    fn new(data: &'static [u8]) -> Self {
        Stdin { data, pos: Cell::new(0) }
    }
}

impl OpenFile for Stdin {
    fn read(&self, _ctx: &mut Ctx, buf: &mut [u8]) -> Result<usize, Errno> {
        let n = copy_at(self.data, self.pos.get(), buf);
        self.pos.set(self.pos.get() + n);
        Ok(n)
    }
    fn seek(&self, off: i64, whence: u32) -> Result<u64, Errno> {
        let new = seek_to(self.pos.get(), self.data.len(), off, whence)?;
        self.pos.set(new);
        Ok(new as u64)
    }
    fn stat(&self) -> Stat {
        tty_stat(1)
    }
    fn status_flags(&self) -> u32 {
        0 // O_RDONLY
    }
    /// Always readable: data, or end of file (like a pipe whose writer is gone).
    fn readiness(&self) -> Option<u32> {
        Some(EPOLLIN)
    }
}

/// fd 1: the UART (QEMU stdout).
struct Stdout;

impl OpenFile for Stdout {
    fn write(&self, _ctx: &mut Ctx, buf: &[u8]) -> Result<usize, Errno> {
        crate::uart::write_bytes(buf);
        Ok(buf.len())
    }
    fn stat(&self) -> Stat {
        tty_stat(2)
    }
    fn status_flags(&self) -> u32 {
        1 // O_WRONLY
    }
    fn readiness(&self) -> Option<u32> {
        Some(EPOLLOUT)
    }
}

/// fd 2: the second UART (QEMU stderr).
struct Stderr;

impl OpenFile for Stderr {
    fn write(&self, _ctx: &mut Ctx, buf: &[u8]) -> Result<usize, Errno> {
        crate::console::write_stderr(buf);
        Ok(buf.len())
    }
    fn stat(&self) -> Stat {
        tty_stat(3)
    }
    fn status_flags(&self) -> u32 {
        1 // O_WRONLY
    }
    fn readiness(&self) -> Option<u32> {
        Some(EPOLLOUT)
    }
}
