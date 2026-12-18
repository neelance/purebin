//! File descriptors: a table from descriptor numbers to open files, and the
//! syscalls that work on descriptors (`read`, `write`, `close`, `fstat`,
//! `lseek`, `fcntl`, `dup`, `mmap` of a file, ...).
//!
//! ```ignore
//! let fds = purebin_posix::fd::Fds::new(p);        // stdin, stdout, stderr at 0, 1, 2
//! fds.stdin(b"input");                  // what fd 0 reads (default: nothing)
//! p.syscall(nr::READ, fds.read());
//! p.syscall(nr::WRITE, fds.write());
//! ```
//!
//! What a descriptor refers to is an [`OpenFile`]: stdin and the console
//! (here), files ([`purebin_posix::fs`](crate::fs)), eventfds and epoll
//! instances ([`purebin_posix::poll`](crate::poll)), or your own type.
//! Several descriptors can share one open file (after `dup`), and with it
//! the offset, as on Linux.
//!
//! [`Fds`] is a subsystem instance. Its handlers are bound to it
//! (`fds.read()` returns a closure that captures it). Other subsystems take
//! it as a dependency (`purebin_posix::fs::Files::new(fds, root)`), and
//! custom handlers can use its methods ([`get`](Fds::get),
//! [`install`](Fds::install), [`remove`](Fds::remove)). A kernel that never
//! creates one doesn't contain this module; programs that only print can
//! use [`purebin_posix::console`](crate::console).
//!
//! A process's table starts as a copy of its parent's
//! ([`purebin_posix::spawn`](crate::spawn)). `execve` drops the
//! close-on-exec descriptors.
//!
//! Shortcut: at most [`MAX_FDS`] descriptors.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::{Cell, RefCell};
use core::ptr;
use core::sync::atomic::{AtomicU64, Ordering};

use purebin_machine::args::{CHUNK, FdNum, UserPtr};
use purebin_machine::domain::{self, Domain};
use purebin_machine::subsystem::Subsystem;
use purebin_machine::syscall::{self, Ctx, Errno};
use purebin_machine::thread::{Object, OnWake};
use purebin_machine::{
    Bytes, Process, SysResult, console, handler, mmu, process, subsystem, thread, uart,
};

use crate::console::{IoVec, check_iovecs, partial};
use crate::{fs, mem};

/// Most descriptors a program can have open (Linux's usual soft limit).
pub const MAX_FDS: usize = 1024;

/// `O_RDONLY`, `O_WRONLY`, `O_RDWR`: the access mode in [`Open`]'s flags.
pub const O_ACCMODE: u32 = 3;
pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_APPEND: u32 = 0o2000;
pub const O_NONBLOCK: u32 = 0o4000;
pub const O_CLOEXEC: u32 = 0o2000000;
// The flags whose values differ between the architectures.
#[cfg(not(target_arch = "x86_64"))]
pub const O_DIRECTORY: u32 = 0o40000;
#[cfg(not(target_arch = "x86_64"))]
pub const O_NOFOLLOW: u32 = 0o100000;
#[cfg(not(target_arch = "x86_64"))]
pub const O_DIRECT: u32 = 0o200000;
#[cfg(target_arch = "x86_64")]
pub const O_DIRECTORY: u32 = 0o200000;
#[cfg(target_arch = "x86_64")]
pub const O_NOFOLLOW: u32 = 0o400000;
#[cfg(target_arch = "x86_64")]
pub const O_DIRECT: u32 = 0o40000;

/// Readiness bits for [`OpenFile::readiness`] (the epoll values).
pub const EPOLLIN: u32 = 0x1;
pub const EPOLLOUT: u32 = 0x4;
pub const EPOLLERR: u32 = 0x8;
pub const EPOLLHUP: u32 = 0x10;

/// What an open file refers to: a file, a pipe end, a socket, ... Every
/// method has a default that fails the way Linux does for a file that
/// can't do it, so an implementation only writes what it supports.
///
/// The descriptor layer ([`Open`]) does the rest, the same for every kind:
/// the access mode (reading a write-only descriptor is `EBADF`), the
/// offset of [`seekable`](Self::seekable) files, `O_APPEND`, and blocking.
/// A read or write that can't proceed returns `EAGAIN`. The layer either
/// returns that (`O_NONBLOCK`) or blocks until some file's
/// [`readiness`](Self::readiness) changes ([`ready_key`]), then runs the
/// syscall again.
pub trait OpenFile: Any {
    /// Reads at `off` (a [`seekable`](Self::seekable) file) or from the
    /// stream (`off` is 0). Returns 0 at end of file, `EAGAIN` while there
    /// is nothing yet.
    fn read(&self, _buf: &mut [u8], _off: usize) -> Result<usize, Errno> {
        Err(Errno::EINVAL)
    }
    /// Writes at `off` (a seekable file) or to the stream. For `O_APPEND`
    /// the layer passes the end. `EAGAIN` while there is no room yet.
    fn write(&self, _ctx: &mut Ctx<'_>, _buf: &[u8], _off: usize) -> Result<usize, Errno> {
        Err(Errno::EINVAL)
    }
    /// True if it has an offset (files, directories). Then `lseek`,
    /// `pread64` and `pwrite64` work, and `SEEK_END` is
    /// [`stat`](Self::stat)'s size. Streams (pipes, sockets, terminals)
    /// say `ESPIPE`.
    fn seekable(&self) -> bool {
        false
    }
    fn stat(&self) -> Stat;
    fn truncate(&self, _ctx: &mut Ctx<'_>, _len: usize) -> Result<(), Errno> {
        Err(Errno::EINVAL)
    }
    /// Fills `out` with `linux_dirent64` records from position `pos` in
    /// the listing, which is a directory's offset. Returns the bytes filled
    /// and the position after them.
    fn getdents(&self, _out: &mut [u8], _pos: usize) -> Result<(usize, usize), Errno> {
        Err(Errno::ENOTDIR)
    }
    /// Which of `EPOLLIN`, `EPOLLOUT`, `EPOLLHUP`, ... it is ready for now.
    /// `None` if it can't be watched at all, like a regular file
    /// (`epoll_ctl` says `EPERM`).
    fn readiness(&self) -> Option<u32> {
        None
    }
    /// True if only the host can change its [`readiness`](Self::readiness),
    /// as for a connection to the host. A wait for it keeps the kernel
    /// polling devices instead of reporting a deadlock.
    fn readied_by_host(&self) -> bool {
        false
    }
    /// A copy for a clone of its process, one going on from a stopped one
    /// (`purebin_run::Tool::start`). The copy starts with this one's
    /// state and changes apart from it. What it shares with other open
    /// files of the process (a pipe's ends share their buffer) their
    /// copies share too: `copies` hands out one copy of each shared part.
    /// `None`, the default, means it can't be copied, so neither can its
    /// process.
    fn copied(self: Rc<Self>, _copies: &mut Copies) -> Option<Rc<dyn OpenFile>> {
        None
    }

    /// The path it was opened by, for reports (e.g. code mapped from it).
    fn path(&self) -> Option<Vec<u8>> {
        None
    }
    /// Its contents as they are now, if it has them in memory. `mmap` maps
    /// page-aligned ones directly, copy-on-write, instead of copying them.
    /// The mapping holds them, and the file copies its bytes before a later
    /// write.
    fn contents(&self) -> Option<Bytes> {
        None
    }
    /// True if only its process's domain reaches it: a program's own
    /// eventfd, epoll instance or pipe, its stdio, or a tree's file opened
    /// with its bytes. A local handler
    /// (`purebin_machine`'s `local_list.rs`) then uses it under the
    /// domain's lock alone; [`Fds::get`] asks for the kernel lock for any
    /// other file, which kernel code or other domains may share (a tree's
    /// files, sockets, a run's output). Its methods touch nothing outside
    /// it but the thread table, or ask for the kernel lock themselves
    /// ([`Ctx::kernel_lock`]), as stdout's `write` does. Default: false.
    fn local(&self) -> bool {
        false
    }
}

/// An open file description: an [`OpenFile`] with the status flags
/// (access mode, `O_APPEND`, `O_NONBLOCK`) and the offset. Descriptors
/// share it after `dup`, as on Linux.
pub struct Open {
    pub file: Rc<dyn OpenFile>,
    /// Which open file description it is: unique, kept by its copies
    /// ([`id`](Self::id)).
    id: u64,
    flags: Cell<u32>,
    pos: Cell<usize>,
    /// The absolute path it was opened at (`openat`). Paths relative to a
    /// directory start from its path.
    opened_at: RefCell<Option<Rc<[u8]>>>,
}

impl Open {
    /// `file` opened with `flags`: an access mode ([`O_RDONLY`], ...) plus
    /// `O_APPEND` and `O_NONBLOCK`. Other bits are dropped.
    pub fn new(file: Rc<dyn OpenFile>, flags: u32) -> Rc<Open> {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        Rc::new(Open {
            file,
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            flags: Cell::new(flags & (O_ACCMODE | O_APPEND | O_NONBLOCK)),
            pos: Cell::new(0),
            opened_at: RefCell::new(None),
        })
    }

    pub fn set_opened_at(&self, path: &[u8]) {
        *self.opened_at.borrow_mut() = Some(Rc::from(path));
    }

    /// The absolute path it was opened at, if it was opened by path.
    pub fn opened_at(&self) -> Option<Rc<[u8]>> {
        self.opened_at.borrow().clone()
    }

    /// A copy, with flags, offset and path, for a copy of its process. The
    /// file is copied too ([`OpenFile::copied`]); `None` if it can't be.
    pub fn copied(&self, copies: &mut Copies) -> Option<Rc<Open>> {
        let file = self.file.clone().copied(copies)?;
        Some(Rc::new(Open {
            file,
            id: self.id,
            flags: self.flags.clone(),
            pos: self.pos.clone(),
            opened_at: self.opened_at.clone(),
        }))
    }

    /// Which open file description this is, as an epoll watch names its
    /// file: never the same for two made by [`Open::new`], and the same
    /// for a [copy](Self::copied), which stands for it in its process's
    /// clone. Descriptors sharing it after `dup` share the id.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The status flags (`F_GETFL`).
    pub fn flags(&self) -> u32 {
        self.flags.get()
    }

    pub fn nonblock(&self) -> bool {
        self.flags.get() & O_NONBLOCK != 0
    }

    fn readable(&self) -> Result<(), Errno> {
        if self.flags.get() & O_ACCMODE == O_WRONLY {
            Err(Errno::EBADF)
        } else {
            Ok(())
        }
    }

    fn writable(&self) -> Result<(), Errno> {
        if self.flags.get() & O_ACCMODE == O_RDONLY {
            Err(Errno::EBADF)
        } else {
            Ok(())
        }
    }

    /// `read`, never blocking: `EAGAIN` goes to [`or_wait`](Self::or_wait).
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, Errno> {
        self.readable()?;
        if !self.file.seekable() {
            return self.file.read(buf, 0);
        }
        let n = self.file.read(buf, self.pos.get())?;
        self.pos.set(self.pos.get() + n);
        Ok(n)
    }

    /// `write`, never blocking: `EAGAIN` goes to [`or_wait`](Self::or_wait).
    pub fn write(&self, ctx: &mut Ctx<'_>, buf: &[u8]) -> Result<usize, Errno> {
        self.writable()?;
        if !self.file.seekable() {
            return self.file.write(ctx, buf, 0);
        }
        let at = if self.flags.get() & O_APPEND != 0 {
            self.file.stat().size as usize
        } else {
            self.pos.get()
        };
        let n = self.file.write(ctx, buf, at)?;
        self.pos.set(at + n);
        Ok(n)
    }

    /// `pread64`: at `off`, without moving the offset.
    pub fn read_at(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        self.readable()?;
        if !self.file.seekable() {
            return Err(Errno::ESPIPE);
        }
        self.file.read(buf, off)
    }

    /// `pwrite64`: at `off` (the end, for `O_APPEND`, as on Linux),
    /// without moving the offset.
    pub fn write_at(&self, ctx: &mut Ctx<'_>, buf: &[u8], off: usize) -> Result<usize, Errno> {
        self.writable()?;
        if !self.file.seekable() {
            return Err(Errno::ESPIPE);
        }
        let at = if self.flags.get() & O_APPEND != 0 {
            self.file.stat().size as usize
        } else {
            off
        };
        self.file.write(ctx, buf, at)
    }

    /// `lseek`: returns the new offset. `ESPIPE` for a stream, `EINVAL`
    /// for a bad `whence` or a negative result.
    pub fn seek(&self, off: i64, whence: u32) -> Result<u64, Errno> {
        if !self.file.seekable() {
            return Err(Errno::ESPIPE);
        }
        let base = match whence {
            0 => 0,                     // SEEK_SET
            1 => self.pos.get() as i64, // SEEK_CUR
            2 => self.file.stat().size, // SEEK_END
            _ => return Err(Errno::EINVAL),
        };
        let new = base
            .checked_add(off)
            .filter(|&p| p >= 0)
            .ok_or(Errno::EINVAL)?;
        self.pos.set(new as usize);
        Ok(new as u64)
    }

    /// `getdents64` from the offset. `EINVAL` if not even one record fits.
    pub fn getdents(&self, out: &mut [u8]) -> Result<usize, Errno> {
        let (n, pos) = self.file.getdents(out, self.pos.get())?;
        self.pos.set(pos);
        Ok(n)
    }

    /// `ftruncate`: needs a descriptor open for writing.
    pub fn truncate(&self, ctx: &mut Ctx<'_>, len: usize) -> Result<(), Errno> {
        self.writable().map_err(|_| Errno::EINVAL)?;
        self.file.truncate(ctx, len)
    }

    /// The result of an operation on this file, blocking instead of
    /// returning `EAGAIN` unless the descriptor is `O_NONBLOCK`.
    pub fn or_wait(&self, ctx: &mut Ctx<'_>, r: Result<usize, Errno>) -> Result<usize, Errno> {
        match r {
            Err(Errno::EAGAIN) => wait_ready(ctx, self.nonblock(), self.file.readied_by_host()),
            r => r,
        }
    }
}

/// After an operation said `EAGAIN`: returns that if `nonblock`.
/// Otherwise blocks like [`block_until_ready`]; the `Ok(0)` is never seen,
/// as the syscall runs again.
pub fn wait_ready(ctx: &mut Ctx<'_>, nonblock: bool, host: bool) -> Result<usize, Errno> {
    if nonblock {
        return Err(Errno::EAGAIN);
    }
    block_until_ready(ctx, None, host);
    Ok(0)
}

/// Blocks the thread until a descriptor's readiness changes
/// ([`ready_key`]) or `deadline` passes, then runs the syscall again. With
/// `host`, only the host can end the wait ([`Ctx::block_for_host`]).
pub fn block_until_ready(ctx: &mut Ctx<'_>, deadline: Option<u64>, host: bool) {
    if host {
        ctx.block_for_host(ready_key(), deadline, OnWake::Restart);
    } else {
        ctx.block(ready_key(), deadline, OnWake::Restart);
    }
}

/// The parts copies of open files share ([`OpenFile::copied`]): one copy
/// of each, by the original's address.
#[derive(Default)]
pub struct Copies(Vec<(usize, Rc<dyn Any>)>);

impl Copies {
    /// The copy of `original`, a part open files share. `make` makes it the
    /// first time; later calls return the same one.
    pub fn of<T: 'static>(&mut self, original: &Rc<T>, make: impl FnOnce() -> Rc<T>) -> Rc<T> {
        let key = Rc::as_ptr(original) as usize;
        if let Some((_, c)) = self.0.iter().find(|(k, _)| *k == key) {
            return c.clone().downcast().expect("one copy per part");
        }
        let c = make();
        self.0.push((key, c.clone()));
        c
    }
}

/// Copies of `files` (descriptor number, open file, close-on-exec).
/// Descriptors sharing an open file share its copy. `Err` names one that
/// can't be copied.
fn copy_all(files: &[(usize, Rc<Open>, bool)]) -> Result<Vec<(usize, Rc<Open>, bool)>, String> {
    let mut copies = Copies::default();
    let mut done: Vec<(*const Open, Rc<Open>)> = Vec::new();
    let mut out = Vec::new();
    for (n, file, cloexec) in files {
        let copy = match done.iter().find(|(p, _)| ptr::eq(*p, &**file)) {
            Some((_, c)) => c.clone(),
            None => {
                let what = file.file.path().map_or_else(
                    || alloc::format!("mode {:o}", file.file.stat().mode),
                    |p| String::from_utf8_lossy(&p).into_owned(),
                );
                let c = file
                    .copied(&mut copies)
                    .ok_or_else(|| alloc::format!("fd {n} ({what}) can't be copied"))?;
                done.push((&**file, c.clone()));
                c
            }
        };
        out.push((*n, copy, *cloexec));
    }
    Ok(out)
}

#[derive(Clone)]
struct Entry {
    file: Rc<Open>,
    cloexec: bool,
}

/// Registers on `p` the syscalls on the descriptors `fds` holds: `read`,
/// `readv`, `write`, `writev`, `lseek`, `close`. They reach nothing new,
/// only what was opened or given before. See
/// [`process::startup`](crate::process::startup).
pub fn io(p: &Process, fds: &'static Fds) {
    purebin_machine::syscalls!(p, {
        READ   => fds.read(),
        READV  => fds.readv(),
        WRITE  => fds.write(),
        WRITEV => fds.writev(),
        LSEEK  => fds.lseek(),
        CLOSE  => fds.close(),
    });
}

/// Registers on `p` the memory syscalls of a program that maps files too,
/// as the dynamic loader maps its libraries: `brk`, and `mmap`, `munmap`
/// and `msync` as [`Fds::register_mmap`]. For one that doesn't,
/// [`mem::heap`] has anonymous `mmap` only.
pub fn heap(p: &Process, fds: &'static Fds) {
    purebin_machine::syscalls!(p, { BRK => mem::brk });
    fds.register_mmap(p);
}

/// A process's file descriptor table. When the process exits, all its
/// descriptors are closed, so a pipe it wrote to reaches end of file.
pub struct Fds {
    table: RefCell<Vec<Option<Entry>>>,
    /// Kept for the next process of a pooled image.
    stdin_data: Cell<&'static [u8]>,
    /// None while its image waits in the pool.
    process: Cell<Option<&'static Process>>,
    /// Kept for the next process of a pooled image.
    stdout_file: RefCell<Option<Rc<Open>>>,
    /// Copied from another table ([`inherit_from`](Fds::inherit_from)), so
    /// its process's exit doesn't reset it to stdin, stdout and stderr.
    inherited: Cell<bool>,
    /// Its process's shared writable file mappings ([`handlers::mmap`]):
    /// address, length, file and offset. [`handlers::munmap`] and
    /// [`handlers::msync`] write them back.
    shared: RefCell<Vec<(usize, usize, Rc<Open>, usize)>>,
    /// Set by [`register_mmap`](Fds::register_mmap): `munmap` and `msync`
    /// write shared mappings back, so [`handlers::mmap`] may make them.
    writes_back: Cell<bool>,
    terminal: Rc<Terminal>,
}

/// Where a table's stdout and stderr also go, if set, when they write to
/// the console: the terminal output a tool's run keeps. The open files
/// share it, so a child given them (fork, spawn) writes there too.
#[derive(Default)]
struct Terminal(RefCell<Option<Box<dyn Fn(&[u8])>>>);

impl Terminal {
    fn wrote(&self, bytes: &[u8]) {
        if let Some(echo) = &*self.0.borrow() {
            echo(bytes);
        }
    }
}

impl Fds {
    /// Registers on `p` the syscalls that map files open here: `mmap`,
    /// and `munmap` and `msync`, which write shared writable mappings back
    /// (they keep state with `mmap`, so they are registered together).
    /// [`fd::heap`](heap) registers them with `brk`.
    pub fn register_mmap(&'static self, p: &Process) {
        purebin_machine::syscalls!(p, {
            MMAP   => self.mmap(),
            MUNMAP => self.munmap(),
            MSYNC  => self.msync(),
        });
        self.writes_back.set(true);
    }

    /// Makes this table (a child's, or an image's after `execve`) hold
    /// the same open files as `from` at the same numbers. They are shared,
    /// with their offsets and flags, as on Linux. With `exec`, the
    /// `O_CLOEXEC` ones are left out. See
    /// [`purebin_posix::spawn`](crate::spawn).
    pub fn inherit_from(&self, from: &Fds, exec: bool) {
        let table: Vec<Option<Entry>> = from
            .table
            .borrow()
            .iter()
            .map(|e| e.clone().filter(|e| !(exec && e.cloexec)))
            .collect();
        let old = core::mem::replace(&mut *self.table.borrow_mut(), table);
        drop(old); // outside the borrow: dropping a file may run code
        self.stdin_data.set(from.stdin_data.get());
        *self.stdout_file.borrow_mut() = from.stdout_file.borrow().clone();
        self.inherited.set(true);
    }

    /// A new table for `process`, with stdin at fd 0 (empty: reads give end
    /// of file), stdout at 1 (the UART, QEMU stdout) and stderr at 2 (QEMU
    /// stderr). It lives for the rest of the boot.
    pub fn new(process: &'static Process) -> &'static Fds {
        let terminal = Rc::new(Terminal::default());
        let fds = Box::leak(Box::new(Fds {
            table: RefCell::default(),
            stdin_data: Cell::new(&[]),
            process: Cell::new(Some(process)),
            stdout_file: RefCell::new(None),
            inherited: Cell::new(false),
            shared: RefCell::default(),
            writes_back: Cell::new(false),
            terminal,
        }));
        fds.reset();
        subsystem::register_subsystem_for(process, fds);
        fds
    }

    pub fn process(&self) -> &'static Process {
        self.process
            .get()
            .expect("purebin_posix::fd::Fds: its image waits in the pool (no process)")
    }

    pub fn is_for(&self, process: &Process) -> bool {
        self.process.get().is_some_and(|p| ptr::eq(p, process))
    }

    /// Panics if another process uses this table: a kernel configuration
    /// mistake.
    fn check(&self) {
        if let Some(p) = process::try_current_process() {
            assert!(
                self.is_for(p),
                "{} uses another process's purebin_posix::fd::Fds: create one per process",
                p.name()
            );
        }
    }

    /// What the program reads from fd 0. Default: nothing (end of file).
    /// It stays for the next process of a pooled image.
    pub fn stdin(&self, data: &'static [u8]) -> &Self {
        self.stdin_data.set(data);
        self.refresh(0);
        self
    }

    /// What the program writes to fd 1: `file` instead of the console, e.g.
    /// a file the kernel reads afterwards. It stays for the next process of
    /// a pooled image; set it again for a fresh file.
    pub fn stdout(&self, file: Rc<Open>) -> &Self {
        *self.stdout_file.borrow_mut() = Some(file);
        self.refresh(1);
        self
    }

    /// What fd `n` (0 to 2) is in a fresh table, the one place that
    /// decides it: from the kept settings ([`stdin`](Self::stdin),
    /// [`stdout`](Self::stdout)), else the console.
    fn standard(&self, n: usize) -> Rc<Open> {
        match n {
            0 => Open::new(Rc::new(Stdin(self.stdin_data.get())), O_RDONLY),
            1 => self.stdout_file.borrow().clone().unwrap_or_else(|| {
                Open::new(Rc::new(Stdout(self.terminal.clone())), O_WRONLY)
            }),
            _ => Open::new(Rc::new(Stderr(self.terminal.clone())), O_WRONLY),
        }
    }

    /// Makes the table a fresh one: fd 0 to 2 ([`standard`](Self::standard))
    /// and nothing else, closing what was open.
    fn reset(&self) {
        let fresh = (0..3)
            .map(|n| {
                Some(Entry {
                    file: self.standard(n),
                    cloexec: false,
                })
            })
            .collect();
        let old = core::mem::replace(&mut *self.table.borrow_mut(), fresh);
        drop(old); // outside the borrow: dropping a file may run code
    }

    /// A setter changed what fd `n` is: puts it there now, if the table
    /// has that slot. A table between two processes of a pooled image
    /// (after an inherited table's exit, or a release) is empty: the
    /// next process's [`reset`](Self::reset) puts it there.
    fn refresh(&self, n: usize) {
        let file = self.standard(n);
        let old = match self.table.borrow_mut().get_mut(n) {
            Some(slot) => slot.replace(Entry {
                file,
                cloexec: false,
            }),
            None => None,
        };
        drop(old);
    }

    /// fd 1 writes to stderr (the kernel log, QEMU stderr), for a program's
    /// chatter that isn't the kernel's output (`npm`'s summary). It is still
    /// the program's terminal output, which a tool's run keeps.
    pub fn stdout_to_stderr(&self) -> &Self {
        self.stdout(Open::new(Rc::new(Stderr(self.terminal.clone())), O_WRONLY))
    }

    /// What its stdout and stderr write to the console is also given to
    /// `echo`. A tool's run uses it to keep its executions' terminal
    /// output.
    #[doc(hidden)]
    pub fn echo(&self, echo: impl Fn(&[u8]) + 'static) {
        *self.terminal.0.borrow_mut() = Some(Box::new(echo));
    }

    /// Copies of its descriptors from `from` up, for a clone of its process
    /// ([`place`](Self::place) puts each in the clone's table). Descriptors
    /// sharing an open file share its copy. `Err` says
    /// why the process can't be copied: a file that can't be, or a shared
    /// file mapping.
    #[doc(hidden)]
    pub fn copies(&self, from: usize) -> Result<Vec<(usize, Rc<Open>, bool)>, String> {
        if !self.shared.borrow().is_empty() {
            return Err(String::from("a shared file mapping"));
        }
        let table: Vec<(usize, Rc<Open>, bool)> = self
            .table
            .borrow()
            .iter()
            .enumerate()
            .skip(from)
            .filter_map(|(n, e)| e.as_ref().map(|e| (n, e.file.clone(), e.cloexec)))
            .collect();
        copy_all(&table)
    }

    /// Puts `file` at exactly `fd`, closing what was there.
    #[doc(hidden)]
    pub fn place(&self, fd: usize, file: Rc<Open>, cloexec: bool) {
        self.replace(fd, file, cloexec)
            .expect("a descriptor number in range");
    }

    /// The open file behind `fd`, or `EBADF`.
    pub fn get(&self, fd: u64) -> Result<Rc<Open>, Errno> {
        self.entry(fd).map(|e| e.file)
    }

    /// Its entry, if open. Without the kernel lock (a local handler) only
    /// a [`local`](OpenFile::local) file's: for another, the error that has
    /// the handler run again with it.
    fn entry(&self, fd: u64) -> Result<Entry, Errno> {
        self.check();
        let t = self.table.borrow();
        let e = t
            .get(fd as usize)
            .and_then(|e| e.as_ref())
            .ok_or(Errno::EBADF)?;
        if !e.file.file.local() {
            syscall::kernel_lock()?;
        }
        Ok(e.clone())
    }

    /// Puts `file` at the lowest free descriptor number, like Linux.
    pub fn install(&self, file: Rc<Open>, cloexec: bool) -> Result<u64, Errno> {
        self.install_from(0, file, cloexec)
    }

    /// Puts `file` at the lowest free descriptor number `>= min`.
    fn install_from(&self, min: usize, file: Rc<Open>, cloexec: bool) -> Result<u64, Errno> {
        self.check();
        let mut t = self.table.borrow_mut();
        let n = (min..MAX_FDS)
            .find(|&n| t.get(n).is_none_or(|e| e.is_none()))
            .ok_or(Errno::EMFILE)?;
        if n >= t.len() {
            t.resize(n + 1, None);
        }
        t[n] = Some(Entry { file, cloexec });
        Ok(n as u64)
    }

    /// Closes `fd`. The open file goes away with its last descriptor.
    pub fn remove(&self, fd: u64) -> Result<(), Errno> {
        self.entry(fd)?; // open, and usable here
        let old = self
            .table
            .borrow_mut()
            .get_mut(fd as usize)
            .and_then(|e| e.take())
            .ok_or(Errno::EBADF)?;
        drop(old); // outside the borrow: dropping a file may run code
        Ok(())
    }

    /// Sets or clears `fd`'s close-on-exec flag (`F_SETFD`, `FIOCLEX`).
    fn set_cloexec(&self, fd: FdNum, on: bool) -> SysResult {
        self.entry(fd.raw())?; // open, and usable here
        if let Some(Some(entry)) = self.table.borrow_mut().get_mut(fd.raw() as usize) {
            entry.cloexec = on;
        }
        Ok(0)
    }

    /// Puts `file` at exactly `fd`, closing what was there (`dup3`).
    fn replace(&self, fd: usize, file: Rc<Open>, cloexec: bool) -> Result<(), Errno> {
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

impl Fds {
    fn close_all(&self) {
        let old = core::mem::take(&mut *self.table.borrow_mut());
        drop(old); // outside the borrow: dropping a file may run code
    }
}

impl Subsystem for Fds {
    /// Closes every descriptor, as Linux does when a program exits, so a
    /// pipe's reader sees end of file. The next process of a pooled image
    /// gets stdin (from the start), stdout and stderr again.
    fn process_exited(&self, _process: &'static Process) {
        self.shared.borrow_mut().clear(); // not written back: its memory is gone
        if self.inherited.get() {
            self.close_all();
        } else {
            self.reset();
        }
    }

    /// Its process's image was replaced (`execve`) or released: closes every
    /// descriptor. What the new table inherited stays open there. It has no
    /// process until its image is taken again.
    fn released(&self) {
        self.close_all();
        self.process.set(None);
    }

    /// Its image is another process's now: the table is as set up, with
    /// stdin, stdout and stderr. A child's then gets
    /// [`inherit_from`](Fds::inherit_from).
    fn attached(&self, process: &'static Process) {
        self.process.set(Some(process));
        self.shared.borrow_mut().clear();
        self.inherited.set(false);
        self.reset();
    }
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
            let r = buf.fill_from(ctx, count, |_, out| f.read(out));
            Ok(f.or_wait(ctx, r)? as u64)
        }
    }

    handler! {
        /// `write(fd, buf, count)`
        pub fn write(this: &Fds, ctx, fd: FdNum, buf: UserPtr<u8>, count: usize) -> SysResult {
            let f = this.get(fd.raw())?;
            let r = buf.drain_to(ctx, count, |ctx, bytes| f.write(ctx, bytes));
            Ok(f.or_wait(ctx, r)? as u64)
        }
    }

    /// Runs `op(ctx, base, len, done)` on each buffer of `iov` in turn
    /// until one comes back short, and returns the bytes done. An error
    /// after some bytes (a bad buffer, nothing more to read) ends it with
    /// what was done, as on Linux. Only the first buffer may block.
    fn each_iovec(
        ctx: &mut Ctx<'_>,
        iov: UserPtr<IoVec>,
        iovcnt: usize,
        mut op: impl FnMut(&mut Ctx<'_>, UserPtr<u8>, usize, u64) -> Result<usize, Errno>,
    ) -> SysResult {
        check_iovecs(ctx, iov, iovcnt)?;
        let mut total = 0;
        for i in 0..iovcnt {
            let v = iov.add(i).read(ctx)?;
            let len = v.len as usize;
            let n = match op(ctx, UserPtr::new(v.base), len, total) {
                Ok(n) => n,
                Err(e) => return partial(total, e),
            };
            total += n as u64;
            if n < len {
                break;
            }
        }
        Ok(total)
    }

    handler! {
        /// `readv(fd, iov, iovcnt)`: fills buffers in order until the data
        /// runs out.
        pub fn readv(this: &Fds, ctx, fd: FdNum, iov: UserPtr<IoVec>, iovcnt: usize) -> SysResult {
            let f = this.get(fd.raw())?;
            each_iovec(ctx, iov, iovcnt, |ctx, buf, len, done| {
                let r = buf.fill_from(ctx, len, |_, out| f.read(out));
                if done == 0 { f.or_wait(ctx, r) } else { r }
            })
        }
    }

    handler! {
        /// `writev(fd, iov, iovcnt)`: writes the buffers in order, until one
        /// only partly fits.
        pub fn writev(this: &Fds, ctx, fd: FdNum, iov: UserPtr<IoVec>, iovcnt: usize) -> SysResult {
            let f = this.get(fd.raw())?;
            each_iovec(ctx, iov, iovcnt, |ctx, buf, len, done| {
                let r = buf.drain_to(ctx, len, |ctx, bytes| f.write(ctx, bytes));
                if done == 0 { f.or_wait(ctx, r) } else { r }
            })
        }
    }

    handler! {
        /// `pread64(fd, buf, count, offset)`: reads at `offset` without moving
        /// the offset. A negative offset is `EINVAL`.
        pub fn pread64(this: &Fds, ctx, fd: FdNum, buf: UserPtr<u8>, count: usize, offset: i64) -> SysResult {
            let f = this.get(fd.raw())?;
            let off = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
            let mut at = off;
            Ok(buf.fill_from(ctx, count, |_, out| {
                let n = f.read_at(out, at)?;
                at += n;
                Ok(n)
            })? as u64)
        }
    }

    handler! {
        /// `pwrite64(fd, buf, count, offset)`: writes at `offset` without
        /// moving the offset. A negative offset is `EINVAL`. On an `O_APPEND`
        /// descriptor the data goes to the end, as on Linux.
        pub fn pwrite64(this: &Fds, ctx, fd: FdNum, buf: UserPtr<u8>, count: usize, offset: i64) -> SysResult {
            let f = this.get(fd.raw())?;
            let off = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
            let mut at = off;
            Ok(buf.drain_to(ctx, count, |ctx, bytes| {
                let n = f.write_at(ctx, bytes, at)?;
                at += n;
                Ok(n)
            })? as u64)
        }
    }

    handler! {
        /// `preadv(fd, iov, iovcnt, offset)`: `readv` at `offset`, without
        /// moving the offset. A negative offset is `EINVAL`.
        pub fn preadv(this: &Fds, ctx, fd: FdNum, iov: UserPtr<IoVec>, iovcnt: usize, offset: i64) -> SysResult {
            let f = this.get(fd.raw())?;
            let off = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
            each_iovec(ctx, iov, iovcnt, |ctx, buf, len, done| {
                let mut at = off + done as usize;
                buf.fill_from(ctx, len, |_, out| {
                    let n = f.read_at(out, at)?;
                    at += n;
                    Ok(n)
                })
            })
        }
    }

    handler! {
        /// `pwritev(fd, iov, iovcnt, offset)`: `writev` at `offset`, without
        /// moving the offset (on `O_APPEND` it appends, as Linux does). A
        /// negative offset is `EINVAL`.
        pub fn pwritev(this: &Fds, ctx, fd: FdNum, iov: UserPtr<IoVec>, iovcnt: usize, offset: i64) -> SysResult {
            let f = this.get(fd.raw())?;
            let off = usize::try_from(offset).map_err(|_| Errno::EINVAL)?;
            each_iovec(ctx, iov, iovcnt, |ctx, buf, len, done| {
                let mut at = off + done as usize;
                buf.drain_to(ctx, len, |ctx, bytes| {
                    let n = f.write_at(ctx, bytes, at)?;
                    at += n;
                    Ok(n)
                })
            })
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
        pub fn fstat(this: &Fds, ctx, fd: FdNum, buf: UserPtr<LinuxStat>) -> SysResult {
            let st = this.get(fd.raw())?.file.stat();
            buf.write(ctx, LinuxStat::from(st))?;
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
        /// `flock(fd, op)`: checks that `fd` is open; the lock is always
        /// granted. Shortcut, as with `fcntl`'s locks: only one program and
        /// the processes it starts take them (the go command locks its
        /// build cache), so nothing else could hold them.
        pub fn flock(this: &Fds, _ctx, fd: FdNum, _op: u32) -> SysResult {
            this.get(fd.raw())?;
            Ok(0)
        }
    }

    handler! {
        /// `fchown(fd, owner, group)` and `fchmod(fd, mode)`: checks `fd` and
        /// does nothing. Shortcut: every file is owned by root with mode 0755.
        pub fn fchown_fchmod_ignore(this: &Fds, _ctx, fd: FdNum) -> SysResult {
            this.get(fd.raw())?;
            Ok(0)
        }
    }

    handler! {
        /// `getdents64(fd, dirp, count)`: lists an open directory as
        /// `linux_dirent64` records. Returns 0 at the end, `EINVAL` if not
        /// even one record fits, `ENOTDIR` for anything but a directory.
        pub fn getdents64(this: &Fds, ctx, fd: FdNum, dirp: UserPtr<u8>, count: usize) -> SysResult {
            let f = this.get(fd.raw())?;
            // One chunk: a listing shorter than asked is fine.
            Ok(dirp.fill_from(ctx, count.min(CHUNK), |_, out| f.getdents(out))? as u64)
        }
    }

    handler! {
        /// `dup(fd)`: the lowest free descriptor for the same open file,
        /// sharing its offset. Close-on-exec is off on the new one.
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
        /// - `F_GETFD`/`F_SETFD`: the close-on-exec flag (`execve` closes
        ///   those descriptors: [`Fds::inherit_from`]).
        /// - `F_GETFL`: the access mode plus `O_APPEND`/`O_NONBLOCK`.
        /// - `F_SETFL`: turns `O_APPEND` and `O_NONBLOCK` on or off (regular
        ///   files never block anyway). As on Linux, the access mode and
        ///   creation flags in `arg` are ignored. `O_ASYNC` and `O_DIRECT`
        ///   are UNSUPPORTED.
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
                F_SETFD => this.set_cloexec(fd, arg & FD_CLOEXEC != 0),
                F_SETLK | F_SETLKW | F_OFD_SETLK | F_OFD_SETLKW => Ok(0),
                F_SETFL => {
                    const O_ASYNC: u64 = 0o20000;
                    let unserved = arg & (O_ASYNC | O_DIRECT as u64);
                    if unserved != 0 {
                        return Err(ctx.unsupported(format_args!("F_SETFL flags {unserved:#o}")));
                    }
                    let keep = e.file.flags() & !(O_APPEND | O_NONBLOCK);
                    e.file.flags.set(keep | arg as u32 & (O_APPEND | O_NONBLOCK));
                    Ok(0)
                }
                F_GETFL => Ok(e.file.flags() as u64),
                F_GETLK | F_OFD_GETLK => {
                    // struct flock starts with `short l_type`; `arg` points at it.
                    UserPtr::<i16>::new(arg).write(ctx, F_UNLCK)?;
                    Ok(0)
                }
                _ => Err(ctx.unsupported(format_args!("fcntl command {cmd}"))),
            }
        }
    }

/// A terminal's `ioctl` request: type `'T'`, but not one of the `FIO*`
/// requests that share it and apply to any descriptor (`FIONREAD`,
/// `FIONBIO`, `FIONCLEX`, `FIOCLEX`, `FIOASYNC`, `FIOQSIZE`).
fn is_terminal_request(request: u32) -> bool {
    const FIO: [u32; 6] = [0x541b, 0x5421, 0x5450, 0x5451, 0x5452, 0x5460];
    (request >> 8) & 0xff == b'T' as u32 && !FIO.contains(&(request & 0xffff))
}

    handler! {
        /// `ioctl(fd, request, arg)`:
        /// - `FIONBIO` turns `O_NONBLOCK` on or off (`*arg` nonzero: on), as
        ///   `fcntl(F_SETFL)` does; libuv makes its descriptors non-blocking
        ///   this way.
        /// - `FIOCLEX` and `FIONCLEX` set and clear close-on-exec, as
        ///   `fcntl(F_SETFD)` does.
        /// - A terminal's requests (`TCGETS`, `TIOCGWINSZ`, ...) fail with
        ///   `ENOTTY`, as [`console::ioctl_not_a_tty`](crate::console::ioctl_not_a_tty):
        ///   nothing is a terminal.
        ///
        /// Other requests (`FIONREAD`, `FICLONE`, ...) are UNSUPPORTED: they
        /// aren't questions about a terminal, and a quiet `ENOTTY` would be
        /// a wrong answer the program may ignore.
        pub fn ioctl(this: &Fds, ctx, fd: FdNum, request: u32, arg: UserPtr<i32>) -> SysResult {
            const FIONBIO: u32 = 0x5421;
            const FIONCLEX: u32 = 0x5450;
            const FIOCLEX: u32 = 0x5451;
            let e = this.entry(fd.raw())?;
            match request {
                FIONBIO => {
                    let on = arg.read(ctx)? != 0;
                    let keep = e.file.flags() & !O_NONBLOCK;
                    e.file.flags.set(keep | if on { O_NONBLOCK } else { 0 });
                    Ok(0)
                }
                FIOCLEX | FIONCLEX => this.set_cloexec(fd, request == FIOCLEX),
                r if is_terminal_request(r) => Err(Errno::ENOTTY),
                r => Err(ctx.unsupported(format_args!("ioctl request {r:#x}"))),
            }
        }
    }

    handler! {
        /// `mmap(addr, len, prot, flags, fd, offset)`: anonymous memory (as
        /// [`purebin_posix::mem::mmap`](crate::mem::mmap)), or a copy of a
        /// file's bytes from `offset`. The rest of the last page stays
        /// zero, as on Linux. Later writes to the file don't show up in the
        /// mapping, nor the other way round: exactly a private mapping
        /// (`MAP_PRIVATE`). `MAP_SHARED` read-only is the same.
        ///
        /// `MAP_SHARED` with `PROT_WRITE` (a file open for reading and
        /// writing) is a copy too, which [`munmap`] and [`msync`] write back
        /// to the file. Shortcut: it isn't written back at exit, and other
        /// processes' writes don't show up meanwhile. Go's linker writes its
        /// output this way and unmaps it before closing. UNSUPPORTED unless
        /// registered with [`Fds::register_mmap`]: another `munmap` would
        /// lose the writes.
        ///
        /// Code mapped from a file (`PROT_EXEC`, e.g. a shared library) is
        /// named in reports by the file's name.
        pub fn mmap(this: &Fds, ctx, addr: usize, len: usize, prot: u32, flags: u32, fd: FdNum, offset: u64) -> SysResult {
            use crate::mem::{MAP_ANONYMOUS, map_anonymous};
            const MAP_SHARED: u32 = 0x01;
            const PROT_WRITE: u32 = 0x2;
            const PROT_EXEC: u32 = 0x4;
            if flags & MAP_ANONYMOUS != 0 {
                return Ok(map_anonymous(ctx, addr, len, prot, flags)? as u64);
            }
            // The file and the descriptor table are shared with other
            // domains' code (the file's tree, the kernel's hooks).
            ctx.kernel_lock()?;
            let f = this.get(fd.raw())?;
            if f.flags() & O_ACCMODE == O_WRONLY {
                return Err(Errno::EACCES); // write-only
            }
            let st = f.file.stat();
            if st.file_type() != S_IFREG {
                return Err(Errno::ENODEV);
            }
            if len == 0 || !(offset as usize).is_multiple_of(mmu::PAGE_SIZE) {
                return Err(Errno::EINVAL);
            }
            let shared = flags & MAP_SHARED != 0 && prot & PROT_WRITE != 0;
            if shared && f.flags() & O_ACCMODE != O_RDWR {
                return Err(Errno::EACCES);
            }
            if shared && !this.writes_back.get() {
                let (what, how) = ("MAP_SHARED | PROT_WRITE", "fds.register_mmap(p)");
                let why = "so that munmap writes it back";
                return Err(ctx.unsupported(format_args!("{what}: register {how}, {why}")));
            }
            let at = map_anonymous(ctx, addr, len, prot, flags & !MAP_SHARED)?;
            if shared {
                this.shared.borrow_mut().push((at, len, f.clone(), offset as usize));
            }
            // Only what the file has: pages past its end stay untouched.
            let n = (st.size as usize).saturating_sub(offset as usize).min(len);
            // Whole pages of page-aligned contents in memory are mapped in
            // place (copy-on-write); the rest is copied.
            let mut copied_from = 0;
            if let Some(data) = f.file.contents().filter(|d| d.frame_at(0).is_some()) {
                let whole = n / mmu::PAGE_SIZE * mmu::PAGE_SIZE;
                for p in (0..whole).step_by(mmu::PAGE_SIZE) {
                    mmu::map_user_shared(at + p, data.frame_at(offset as usize + p).expect("a page of the file"));
                }
                mmu::sync();
                copied_from = whole;
            }
            if copied_from < n {
                let mut from = offset as usize + copied_from;
                UserPtr::<u8>::new((at + copied_from) as u64).fill_from(ctx, n - copied_from, |_, out| {
                    let got = f.read_at(out, from)?;
                    from += got;
                    Ok(got)
                })?;
            }
            mmu::sync_icache(at, at + n);
            if prot & PROT_EXEC != 0
                && let Some(path) = f.file.path()
            {
                process::add_module(&path, at - offset as usize, at, at + len);
            }
            Ok(at as u64)
        }
    }

    handler! {
        /// `munmap(addr, len)`: as [`purebin_posix::mem::munmap`](crate::mem::munmap),
        /// first writing shared writable file mappings in the range back to
        /// their files ([`mmap`]).
        pub fn munmap(this: &Fds, ctx, addr: usize, len: usize) -> SysResult {
            this.write_back(ctx, addr, len, true)?;
            mem::munmap(ctx, [addr as u64, len as u64, 0, 0, 0, 0])
        }
    }

    handler! {
        /// `msync(addr, len, flags)`: writes shared writable file mappings in
        /// the range back to their files ([`mmap`]). Files are in RAM, so
        /// there is nothing else to do.
        pub fn msync(this: &Fds, ctx, addr: usize, len: usize, _flags: u32) -> SysResult {
            this.write_back(ctx, addr, len, false)?;
            Ok(0)
        }
    }
}

impl Fds {
    /// Writes the parts of shared writable file mappings within
    /// `addr..addr+len` back to their files, up to each file's size (past
    /// its end Linux has no page). With `forget`, the mappings wholly in the
    /// range are forgotten.
    fn write_back(
        &self,
        ctx: &mut Ctx<'_>,
        addr: usize,
        len: usize,
        forget: bool,
    ) -> Result<(), Errno> {
        let end = addr.checked_add(len).ok_or(Errno::EINVAL)?;
        let maps: Vec<_> = self
            .shared
            .borrow()
            .iter()
            .filter(|m| m.0 < end && addr < m.0 + m.1)
            .cloned()
            .collect();
        for (at, n, file, off) in maps {
            let (from, to) = (at.max(addr), (at + n).min(end));
            let size = (file.file.stat().size as usize).saturating_sub(off + (from - at));
            let bytes = UserPtr::<u8>::new(from as u64).to_vec(ctx, (to - from).min(size))?;
            file.write_at(ctx, &bytes, off + (from - at))?;
        }
        if forget {
            self.shared
                .borrow_mut()
                .retain(|m| !(m.0 >= addr && m.0 + m.1 <= end));
        }
        Ok(())
    }
}

/// A file's status, as the kernel keeps it: Linux's `struct stat` on
/// AArch64 (the asm-generic layout). Programs get [`LinuxStat`].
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

// SAFETY: integers only, `#[repr(C)]`: any bytes are a value.
unsafe impl purebin_machine::Plain for Stat {}
const _: () = assert!(size_of::<Stat>() == 128);

/// `struct stat` as the kernel's architecture lays it out for programs:
/// [`Stat`] itself on AArch64.
#[cfg(not(target_arch = "x86_64"))]
pub type LinuxStat = Stat;

/// `struct stat` as x86_64 lays it out for programs: `nlink` before
/// `mode`, and 64-bit `nlink` and `blksize`.
#[cfg(target_arch = "x86_64")]
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct LinuxStat {
    pub dev: u64,
    pub ino: u64,
    pub nlink: u64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub pad0: u32,
    pub rdev: u64,
    pub size: i64,
    pub blksize: i64,
    pub blocks: i64,
    pub atime: i64,
    pub atime_nsec: i64,
    pub mtime: i64,
    pub mtime_nsec: i64,
    pub ctime: i64,
    pub ctime_nsec: i64,
    pub unused: [i64; 3],
}

#[cfg(target_arch = "x86_64")]
// SAFETY: integers only, `#[repr(C)]`: any bytes are a value.
unsafe impl purebin_machine::Plain for LinuxStat {}
#[cfg(target_arch = "x86_64")]
const _: () = assert!(size_of::<LinuxStat>() == 144);

#[cfg(target_arch = "x86_64")]
impl From<Stat> for LinuxStat {
    fn from(s: Stat) -> LinuxStat {
        LinuxStat {
            dev: s.dev,
            ino: s.ino,
            nlink: s.nlink as u64,
            mode: s.mode,
            uid: s.uid,
            gid: s.gid,
            pad0: 0,
            rdev: s.rdev,
            size: s.size,
            blksize: s.blksize as i64,
            blocks: s.blocks,
            atime: s.atime,
            atime_nsec: s.atime_nsec,
            mtime: s.mtime,
            mtime_nsec: s.mtime_nsec,
            ctime: s.ctime,
            ctime_nsec: s.ctime_nsec,
            unused: [0; 3],
        }
    }
}

impl Stat {
    /// The file type (`S_IFREG`, `S_IFDIR`, ...): the mode's [`S_IFMT`] bits.
    pub fn file_type(&self) -> u32 {
        self.mode & S_IFMT
    }

    /// Node `node` of a file system on device `dev`, owned by root: inode
    /// `node + 10`, `size` bytes, last changed at `time` (seconds since
    /// 1970).
    pub fn node(dev: u64, node: usize, mode: u32, nlink: u32, size: usize, time: u64) -> Stat {
        let t = time as i64;
        Stat {
            dev,
            ino: node as u64 + 10,
            mode,
            nlink,
            size: size as i64,
            blksize: 4096,
            blocks: size.div_ceil(512) as i64,
            atime: t,
            mtime: t,
            ctime: t,
            ..Stat::default()
        }
    }
}

/// The file type bits of a mode ([`Stat::file_type`]), and the types.
pub const S_IFMT: u32 = 0o170000;
pub const S_IFREG: u32 = 0o100000;
pub const S_IFDIR: u32 = 0o040000;
pub const S_IFCHR: u32 = 0o020000;
pub const S_IFLNK: u32 = 0o120000;
pub const S_IFIFO: u32 = 0o010000;
pub const S_IFSOCK: u32 = 0o140000;

/// stdin, stdout and stderr look like a terminal's character device.
fn tty_stat(ino: u64) -> Stat {
    Stat {
        dev: fs::DEV_TTY,
        ino,
        mode: S_IFCHR | 0o620,
        nlink: 1,
        rdev: 0x8800,
        blksize: 4096,
        ..Stat::default()
    }
}

/// A new anonymous inode with mode `mode`, for what is neither a file nor
/// a terminal: a pipe, a socket, an eventfd, an epoll instance. Each call
/// gives another inode number, so make it with the object and keep it:
/// every `fstat` of the object then sees the same one.
pub fn new_anon_inode(mode: u32) -> Stat {
    static NEXT: AtomicU64 = AtomicU64::new(1000);
    let ino = NEXT.fetch_add(1, Ordering::Relaxed);
    Stat {
        dev: fs::DEV_ANON,
        ino,
        mode,
        nlink: 1,
        blksize: 4096,
        ..Stat::default()
    }
}

/// Copies `data[pos..]` into `buf`; returns the number of bytes copied.
pub fn copy_at(data: &[u8], pos: usize, buf: &mut [u8]) -> usize {
    let avail = data.get(pos..).unwrap_or(&[]);
    let n = avail.len().min(buf.len());
    buf[..n].copy_from_slice(&avail[..n]);
    n
}

/// One wait key per domain ([`ready_key`]): its byte's address.
static READY: [u8; domain::MAX_DOMAINS] = [0; domain::MAX_DOMAINS];

fn key_of(d: Domain) -> Object {
    key_at(d.index())
}

fn key_at(index: usize) -> Object {
    Object::of(&READY[index])
}

/// The wait key for "some descriptor may have become ready", the calling
/// thread's domain's (outside a trap, slot 0's, which no thread waits
/// on). Blocked reads, writes and epoll waits block on it.
/// Whatever changes a file's readiness calls [`readiness_changed`], which
/// wakes every domain's, or [`domain_readiness_changed`] for a file only
/// its domain reaches.
pub fn ready_key() -> Object {
    key_at(domain::current().map_or(0, Domain::index))
}

static READINESS_CHANGES: AtomicU64 = AtomicU64::new(0);

/// Says a descriptor may have become ready: data arrived, a buffer drained,
/// a connection came. Wakes threads waiting on [`ready_key`] in every
/// domain and counts the change, so edge-triggered epoll
/// ([`readiness_generation`]) reports again.
pub fn readiness_changed() {
    READINESS_CHANGES.fetch_add(1, Ordering::Relaxed);
    let all = READY.as_ptr_range();
    thread::wake_objects(all.start as usize..all.end as usize);
}

/// As [`readiness_changed`], for a file only its domain reaches
/// ([`OpenFile::local`]: an eventfd, a pipe): wakes only the domain whose
/// trap changed it, so other programs' waits aren't woken for nothing.
/// Kernel code outside a trap (a process released at idle) wakes them
/// all.
pub fn domain_readiness_changed() {
    match domain::current() {
        Some(d) => {
            READINESS_CHANGES.fetch_add(1, Ordering::Relaxed);
            thread::wake(key_of(d), usize::MAX);
        }
        None => readiness_changed(),
    }
}

/// The number of readiness changes so far. While it is unchanged, no
/// descriptor can have a new edge.
pub fn readiness_generation() -> u64 {
    READINESS_CHANGES.load(Ordering::Relaxed)
}

/// fd 0: reads the bytes given to [`Fds::stdin`], then end of file. It is
/// seekable, like a file redirected to stdin.
struct Stdin(&'static [u8]);

impl OpenFile for Stdin {
    fn read(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        Ok(copy_at(self.0, off, buf))
    }
    fn seekable(&self) -> bool {
        true
    }
    fn stat(&self) -> Stat {
        Stat {
            size: self.0.len() as i64,
            ..tty_stat(1)
        }
    }
    /// Always readable: data, or end of file like a pipe whose writer is
    /// gone.
    fn readiness(&self) -> Option<u32> {
        Some(EPOLLIN)
    }
    fn local(&self) -> bool {
        true
    }
}

/// fd 1: the UART (QEMU stdout).
struct Stdout(Rc<Terminal>);

impl OpenFile for Stdout {
    fn write(&self, ctx: &mut Ctx<'_>, buf: &[u8], _off: usize) -> Result<usize, Errno> {
        ctx.kernel_lock()?; // the echo is kernel code's
        uart::write_bytes(buf);
        self.0.wrote(buf);
        Ok(buf.len())
    }
    fn stat(&self) -> Stat {
        tty_stat(2)
    }
    fn readiness(&self) -> Option<u32> {
        Some(EPOLLOUT)
    }
    fn local(&self) -> bool {
        true
    }
}

/// fd 2: the second UART (QEMU stderr).
struct Stderr(Rc<Terminal>);

impl OpenFile for Stderr {
    fn write(&self, ctx: &mut Ctx<'_>, buf: &[u8], _off: usize) -> Result<usize, Errno> {
        ctx.kernel_lock()?; // the echo is kernel code's
        console::write_stderr(buf);
        self.0.wrote(buf);
        Ok(buf.len())
    }
    fn stat(&self) -> Stat {
        tty_stat(3)
    }
    fn readiness(&self) -> Option<u32> {
        Some(EPOLLOUT)
    }
    fn local(&self) -> bool {
        true
    }
}
