//! Ready-made syscall handlers: plain functions you register one by one.
//!
//! ```ignore
//! p.syscall(nr::WRITE, purebin_posix::console::write);
//! p.syscall(nr::MPROTECT, purebin_posix::ignore); // shortcut visible at the call site
//! ```
//!
//! Handlers that need state belong to a subsystem instance and are bound to
//! it: `let fds = purebin_posix::fd::Fds::new(p);`, then
//! `p.syscall(nr::READ, fds.read())` (see [`fd`], [`fs`], [`poll`]). A
//! kernel contains only the subsystems it creates.
//!
//! Why instances, not module singletons: what a handler depends on shows
//! where it's registered. Using a handler *is* using its subsystem, so
//! there's nothing to forget to enable. And two programs can have separate
//! namespaces. Bind handlers to an instance, never to one process's table:
//! each process gets its own table from its setup function.
//!
//! Some functions register a set of handlers at once: what a kind of
//! program needs whatever else it does. None of them reaches beyond the
//! process, so a harness's own table lists only what says something about
//! the program: its files, writes, pipes, processes, the network, time.
//! The sets are [`process::startup`] for a static musl program,
//! [`process::rust_std`] for Rust std on musl, [`fs::go`] for a static Go
//! program and [`fs::glibc`] for a dynamically linked glibc program, with
//! [`process::glibc_threads`] if it has threads. They are made of
//! [`mem::heap`] (or [`fd::heap`], which maps files too) and [`fd::io`].
//! Two more add what a program does in its files and who it is:
//! [`fs::writes`] (directories, writing at an offset, renaming; what it
//! writes stays in its layer) and [`process::root`].
//!
//! A program's files are a [`fs::Files`], shared by the processes it
//! starts. Its inputs are immutable trees ([`fs::Tree`]) or variables
//! holding them ([`fs::Var`]), and it writes only in a layer of its own
//! over them. The [`fs`] module holds that model. Programs that start
//! programs, with `execve` decided by the harness, are [`spawn`]'s.
//!
//! Each module uses only the machine and the modules before it: [`console`]
//! and [`mem`], then [`fd`], then [`fs`], [`poll`], [`pipe`] and the rest.
//! The core never names a subsystem, and `fd` never names `fs`. So `fstat`
//! is a descriptor call in `fd`, and `mmap` of a file is `fd`'s, calling
//! `mem`'s anonymous one.
//!
//! Where to start besides those: [`fd`] ([`fd::Fds`], [`fd::Open`],
//! [`fd::OpenFile`]); in [`fs`], [`fs::Files`] (mounts, inputs),
//! [`fs::Tree`] (immutable, hashed, named, overlaid, fetched later),
//! [`fs::Var`] ([`fs::overlay`], [`fs::last_ready`],
//! [`fs::cache_as_one`]), [`fs::Source`], the layer a program writes in,
//! read tracking, [`fs::Dev`] and [`fs::Generated`] (`/dev`, `/proc`-like
//! files); [`spawn::Processes`] (posix_spawn, vfork, fork, `execve`
//! decided by the program's exec handler, `wait4`); [`pipe`], [`poll`]
//! (eventfd, epoll), [`mem`], [`process`], [`thread`], [`time`],
//! [`signal`], [`random`], [`console`] (fd 1 and 2 without a table).
//!
//! Each handler documents its shortcuts. When one doesn't fit your program,
//! replace the function on that line with your own (a `fn` or a closure).

#![no_std]

extern crate alloc;

pub mod console;
pub mod fd;
pub mod fs;
pub mod idle;
pub mod mem;
pub mod pipe;
pub mod poll;
pub mod process;
pub mod random;
pub mod signal;
pub mod spawn;
pub mod thread;
pub mod time;

use purebin_machine::{Errno, handler};

handler! {
    /// Does nothing and returns 0. For syscalls whose effect the program
    /// doesn't depend on (e.g. `munmap` when memory is never reused, `madvise`).
    pub fn ignore(_ctx) -> SysResult {
        Ok(0)
    }
}

handler! {
    /// Fails with `ENOSYS`, as a Linux kernel built without the feature, or
    /// too old for it, would. For syscalls programs probe and work without,
    /// e.g. `io_uring_setup`: libuv then uses epoll and threads. Unlike an
    /// unregistered syscall, this doesn't stop the kernel, and the
    /// registration documents the choice.
    pub fn unavailable(_ctx) -> SysResult {
        Err(Errno::ENOSYS)
    }
}

handler! {
    /// `socket(domain, type, protocol)`: fails with `EAFNOSUPPORT`, as on a
    /// kernel built without networking. glibc's `getifaddrs` (netlink) then
    /// reports no interfaces; programs that need the network can't work.
    pub fn no_sockets(_ctx) -> SysResult {
        Err(Errno::EAFNOSUPPORT)
    }
}
