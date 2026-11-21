//! Ready-made syscall handlers. Pick what the program needs:
//! `k.syscalls(&[sys::io::WRITE, sys::process::EXIT_GROUP])`.
//!
//! Each handler documents its shortcuts. When a shortcut doesn't fit your
//! program, write your own handler with `k.syscall(nr::..., |ctx, args| ...)`.

pub mod io;
pub mod mem;
pub mod process;

use crate::syscall::Syscall;

/// Every ready-made handler with its path, so stop reports can suggest one.
pub const ALL: &[(&str, Syscall)] = &[
    ("sys::io::WRITE", io::WRITE),
    ("sys::io::WRITEV", io::WRITEV),
    ("sys::io::IOCTL_NOT_A_TTY", io::IOCTL_NOT_A_TTY),
    ("sys::mem::BRK", mem::BRK),
    ("sys::mem::MMAP", mem::MMAP),
    ("sys::mem::MUNMAP", mem::MUNMAP),
    ("sys::mem::MPROTECT", mem::MPROTECT),
    ("sys::mem::MADVISE", mem::MADVISE),
    ("sys::process::EXIT", process::EXIT),
    ("sys::process::EXIT_GROUP", process::EXIT_GROUP),
    ("sys::process::SET_TID_ADDRESS", process::SET_TID_ADDRESS),
    ("sys::process::SCHED_GETAFFINITY", process::SCHED_GETAFFINITY),
];

/// Path of the ready-made handler for syscall `nr`, if there is one.
pub fn find(nr: usize) -> Option<&'static str> {
    ALL.iter().find(|(_, s)| s.nr == nr).map(|(path, _)| *path)
}
