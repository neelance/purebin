//! Ready-made syscall handlers: plain functions you register one by one.
//!
//! ```ignore
//! k.syscall(nr::WRITE, sys::io::write);
//! k.syscall(nr::MUNMAP, sys::ignore); // shortcut visible at the call site
//! ```
//!
//! Each handler documents its shortcuts. When one doesn't fit your program,
//! replace the function on that line with your own (a `fn` or a closure).

pub mod io;
pub mod mem;
pub mod process;

use crate::nr;
use crate::syscall::{Ctx, Handler, SysResult};

/// Does nothing and returns 0. For syscalls whose effect the program doesn't
/// depend on (e.g. `munmap` when memory is never reused, `madvise`).
pub fn ignore(_ctx: &mut Ctx, _args: [u64; 6]) -> SysResult {
    Ok(0)
}

/// Every ready-made handler: syscall number, path, function. Stop reports use
/// this to suggest a handler. Add new handlers here.
pub const ALL: &[(usize, &str, Handler)] = &[
    (nr::WRITE, "sys::io::write", io::write),
    (nr::WRITEV, "sys::io::writev", io::writev),
    (nr::IOCTL, "sys::io::ioctl_not_a_tty", io::ioctl_not_a_tty),
    (nr::BRK, "sys::mem::brk", mem::brk),
    (nr::MMAP, "sys::mem::mmap_anonymous", mem::mmap_anonymous),
    (nr::MUNMAP, "sys::ignore", ignore),
    (nr::MPROTECT, "sys::ignore", ignore),
    (nr::MADVISE, "sys::ignore", ignore),
    (nr::EXIT, "sys::process::exit", process::exit),
    (nr::EXIT_GROUP, "sys::process::exit", process::exit),
    (nr::SET_TID_ADDRESS, "sys::process::set_tid_address", process::set_tid_address),
    (nr::SCHED_GETAFFINITY, "sys::process::sched_getaffinity_one_cpu", process::sched_getaffinity_one_cpu),
];

/// Path of the ready-made handler for syscall `nr`, if there is one.
pub fn find(nr: usize) -> Option<&'static str> {
    ALL.iter().find(|(n, _, _)| *n == nr).map(|(_, path, _)| *path)
}
