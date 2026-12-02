//! Ready-made syscall handlers: plain functions you register one by one.
//!
//! ```ignore
//! p.syscall(nr::WRITE, purebin_posix::console::write);
//! p.syscall(nr::MPROTECT, purebin_posix::ignore); // shortcut visible at the call site
//! ```
//!
//! Handlers that need state belong to a subsystem instance and are bound to
//! it: `let fds = purebin_posix::fd::Fds::new(p);` then `p.syscall(nr::READ, fds.read())`
//! (see [`fd`], [`fs`], [`poll`]). A kernel only contains the subsystems it
//! creates.
//!
//! Why instances, not module singletons: what a handler depends on shows
//! where it's registered, using a handler *is* using its subsystem (there's
//! nothing to forget to enable), and two programs can have separate
//! namespaces. Bind handlers to an instance, never to one process's table:
//! each process gets its own table from its setup function.
//!
//! Each module uses only the machine and the modules before it: [`graph`]
//! (the graph's evaluation, a subsystem), [`console`] and [`mem`], then [`fd`], then [`fs`], [`poll`], [`pipe`] and the rest. The
//! core never names a subsystem, and `fd` never names `fs`: so `fstat` is
//! a descriptor call in `fd`, and `mmap` of a file is `fd`'s, calling
//! `mem`'s anonymous one.
//!
//! Each handler documents its shortcuts. When one doesn't fit your program,
//! replace the function on that line with your own (a `fn` or a closure).

#![no_std]

extern crate alloc;

/// The machine, for this crate's macros (`$crate::__machine::record!`):
/// they work in crates that don't name it.
#[doc(hidden)]
pub use purebin_machine as __machine;

pub use graph::evaluate;

pub mod console;
pub mod fd;
pub mod fs;
pub mod graph;
pub mod idle;
pub mod mem;
pub mod pipe;
pub mod poll;
pub mod process;
pub mod random;
pub mod run;
pub mod signal;
pub mod spawn;
pub mod thread;
pub mod time;

use purebin_machine::handler;

handler! {
    /// Does nothing and returns 0. For syscalls whose effect the program
    /// doesn't depend on (e.g. `munmap` when memory is never reused, `madvise`).
    pub fn ignore(_ctx) -> SysResult {
        Ok(0)
    }
}

handler! {
    /// Fails with `ENOSYS`, as a Linux kernel without the feature would
    /// (built without it, or too old). For syscalls programs probe and work
    /// without, e.g. `io_uring_setup` (libuv then uses epoll and threads).
    /// Unlike an unregistered syscall, this doesn't stop the kernel, and the
    /// registration documents the choice.
    pub fn unavailable(_ctx) -> SysResult {
        Err(purebin_machine::Errno::ENOSYS)
    }
}

handler! {
    /// `socket(domain, type, protocol)`: fails with `EAFNOSUPPORT`, as on a
    /// kernel built without networking. glibc's `getifaddrs` (netlink) then
    /// reports no interfaces; programs that need the network can't work.
    pub fn no_sockets(_ctx) -> SysResult {
        Err(purebin_machine::Errno::EAFNOSUPPORT)
    }
}


