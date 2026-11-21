//! The `Kernel` builder a program crate configures in its setup function.

use core::cell::UnsafeCell;

use crate::nr;
use crate::process::ProcessInfo;
use crate::syscall::{Handler, Syscall};

/// Configuration of a program kernel, filled in by the program crate's setup
/// function (see [`entry!`](crate::entry)).
pub struct Kernel {
    pub(crate) program: Option<&'static [u8]>,
    pub(crate) argv: &'static [&'static str],
    pub(crate) envp: &'static [&'static str],
    pub(crate) syscalls: [Option<Handler>; nr::MAX + 1],
    pub(crate) permissive: bool,
    pub(crate) stack_size: usize,
    /// Facts about the loaded program (valid once it runs).
    pub process: ProcessInfo,
}

impl Kernel {
    const fn new() -> Self {
        Kernel {
            program: None,
            argv: &[],
            envp: &[],
            syscalls: [None; nr::MAX + 1],
            permissive: false,
            stack_size: 1 << 20,
            process: ProcessInfo { load_bias: 0, entry: 0, image_end: 0, stack_bottom: 0, brk: 0, mmap_next: 0 },
        }
    }

    /// The static AArch64 Linux ELF to run, and its argv (argv[0] is the program name).
    pub fn program(&mut self, elf: &'static [u8], argv: &'static [&'static str]) -> &mut Self {
        self.program = Some(elf);
        self.argv = argv;
        self
    }

    /// Environment variables, as `"KEY=value"` strings. Default: none.
    pub fn env(&mut self, envp: &'static [&'static str]) -> &mut Self {
        self.envp = envp;
        self
    }

    /// Installs ready-made handlers, e.g. `&[sys::io::WRITE, sys::process::EXIT_GROUP]`.
    pub fn syscalls(&mut self, list: &[Syscall]) -> &mut Self {
        for s in list {
            self.syscall(s.nr, s.handler);
        }
        self
    }

    /// Installs a custom handler for syscall number `nr` (see [`nr`](crate::nr)),
    /// replacing any earlier one. A non-capturing closure works.
    pub fn syscall(&mut self, nr: usize, handler: Handler) -> &mut Self {
        assert!(nr <= nr::MAX, "syscall number {nr} out of range");
        self.syscalls[nr] = Some(handler);
        self
    }

    /// Unknown syscalls return `-ENOSYS` (and are logged) instead of stopping the kernel.
    pub fn permissive(&mut self) -> &mut Self {
        self.permissive = true;
        self
    }

    /// Size of the program's stack, mapped up front. Default: 1 MiB.
    pub fn stack_size(&mut self, bytes: usize) -> &mut Self {
        self.stack_size = bytes;
        self
    }
}

struct Global(UnsafeCell<Kernel>);
// Single core, and the kernel never runs concurrently with itself.
unsafe impl Sync for Global {}

static KERNEL: Global = Global(UnsafeCell::new(Kernel::new()));

/// The kernel configuration. Single core and no nested traps, so there is
/// never more than one user of this at a time.
#[allow(clippy::mut_from_ref)]
pub(crate) fn get() -> &'static mut Kernel {
    unsafe { &mut *KERNEL.0.get() }
}
