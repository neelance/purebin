//! Ready-made syscall handlers. Pick what the program needs:
//! `k.syscalls(&[sys::io::WRITE, sys::process::EXIT_GROUP])`.
//!
//! Each handler documents its shortcuts. When a shortcut doesn't fit your
//! program, write your own handler with `k.syscall(nr::..., |ctx, args| ...)`.

pub mod io;
pub mod process;

use crate::syscall::Syscall;

/// Every ready-made handler with its path, so stop reports can suggest one.
pub const ALL: &[(&str, Syscall)] = &[
    ("sys::io::WRITE", io::WRITE),
    ("sys::io::WRITEV", io::WRITEV),
    ("sys::process::EXIT", process::EXIT),
    ("sys::process::EXIT_GROUP", process::EXIT_GROUP),
];

/// Path of the ready-made handler for syscall `nr`, if there is one.
pub fn find(nr: usize) -> Option<&'static str> {
    ALL.iter().find(|(_, s)| s.nr == nr).map(|(path, _)| *path)
}
