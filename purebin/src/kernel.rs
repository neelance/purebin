//! The `Kernel` builder a program crate configures in its setup function.

use core::cell::UnsafeCell;

use crate::fs::FileSystem;
use crate::nr;
use crate::process::ProcessInfo;
use crate::syscall::{Ctx, Handler, SysResult};

/// Configuration of a program kernel, filled in by the program crate's setup
/// function (see [`entry!`](crate::entry)).
pub struct Kernel {
    pub(crate) program: Option<&'static [u8]>,
    pub(crate) argv: &'static [&'static str],
    pub(crate) envp: &'static [&'static str],
    pub(crate) syscalls: [Option<Registered>; nr::MAX + 1],
    /// Calls handled per syscall number, and how many of them were UNSUPPORTED.
    pub(crate) calls: [u32; nr::MAX + 1],
    pub(crate) unsupported: [u32; nr::MAX + 1],
    /// Calls that returned an error, and which errnos (bit `e` for errno
    /// `e` < 63; bit 63 for any larger one), for the summary.
    pub(crate) failed: [u32; nr::MAX + 1],
    pub(crate) failed_errnos: [u64; nr::MAX + 1],
    pub(crate) permissive: bool,
    pub(crate) stack_size: usize,
    pub(crate) exports: [Option<&'static str>; MAX_EXPORTS],
    /// Facts about the loaded program (valid once it runs).
    pub process: ProcessInfo,
    /// Files and open file descriptors.
    pub fs: FileSystem,
}

impl Kernel {
    const fn new() -> Self {
        Kernel {
            program: None,
            argv: &[],
            envp: &[],
            syscalls: [None; nr::MAX + 1],
            calls: [0; nr::MAX + 1],
            unsupported: [0; nr::MAX + 1],
            failed: [0; nr::MAX + 1],
            failed_errnos: [0; nr::MAX + 1],
            permissive: false,
            stack_size: 8 << 20,
            exports: [None; MAX_EXPORTS],
            process: ProcessInfo { load_bias: 0, entry: 0, image_end: 0, stack_bottom: 0, brk: 0, mmap_next: 0 },
            fs: FileSystem::new(),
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

    /// Adds a file with initial contents `data` (copied to RAM on its first
    /// write) that the program can open at `path` (absolute, e.g.
    /// `"/data/words.txt"`). Relative paths in the program resolve against `/`.
    pub fn file(&mut self, path: &'static str, data: &'static [u8]) -> &mut Self {
        self.fs.add_file(path, data);
        self
    }

    /// What the program reads from fd 0. Default: empty (immediate end of file).
    pub fn stdin(&mut self, data: &'static [u8]) -> &mut Self {
        self.fs.set_stdin(data);
        self
    }

    /// Installs the handler for syscall number `nr` (see [`nr`](crate::nr)),
    /// replacing any earlier one. Use a ready-made handler from
    /// [`sys`](crate::sys) (e.g. `sys::io::write`), your own `fn` (plain or
    /// defined with [`handler!`](crate::handler)), or a non-capturing closure.
    /// The handler's name is recorded for the syscall summary at exit.
    pub fn syscall<F>(&mut self, nr: usize, handler: F) -> &mut Self
    where
        F: Fn(&mut Ctx, [u64; 6]) -> SysResult + Copy + 'static,
    {
        assert!(nr <= nr::MAX, "syscall number {nr} out of range");
        let _ = handler;
        self.syscalls[nr] = Some(Registered { handler: trampoline::<F>, name: handler_name::<F>() });
        self
    }

    /// Unknown syscalls return `-ENOSYS` (and are logged) instead of stopping the kernel.
    pub fn permissive(&mut self) -> &mut Self {
        self.permissive = true;
        self
    }

    /// Sends the file at `path` (as it is when the kernel exits) to the host.
    /// `cargo xtask run` saves it under `target/purebin-files/<program>/`;
    /// `cargo xtask test` compares it with `programs/<program>/expected_files/<path>`.
    pub fn export(&mut self, path: &'static str) -> &mut Self {
        assert!(path.starts_with('/'), "export path must be absolute: {path}");
        let slot = self.exports.iter().position(|e| e.is_none()).expect("too many exports (max 16)");
        self.exports[slot] = Some(path);
        self
    }

    /// Size of the program's stack. Default: 8 MiB, like Linux's usual
    /// `ulimit -s`. Demand-zero, so only the pages the program touches use RAM.
    pub fn stack_size(&mut self, bytes: usize) -> &mut Self {
        self.stack_size = bytes;
        self
    }
}

/// A registered handler and its name (e.g. `sys::io::write`).
#[derive(Clone, Copy)]
pub(crate) struct Registered {
    pub(crate) handler: Handler,
    pub(crate) name: &'static str,
}

/// Calls the handler `F` without storing it: fn items and non-capturing
/// closures are zero-sized, so one can be conjured from nothing. This lets
/// `k.syscall` accept any such handler while recording its type name.
fn trampoline<F: Fn(&mut Ctx, [u64; 6]) -> SysResult>(ctx: &mut Ctx, args: [u64; 6]) -> SysResult {
    const { assert!(core::mem::size_of::<F>() == 0, "syscall handlers must not capture variables") };
    // SAFETY: `F` is zero-sized (checked above), so it has no bytes to initialize.
    let f: F = unsafe { core::mem::zeroed() };
    f(ctx, args)
}

/// `purebin::sys::io::write` → `sys::io::write`; closures keep their path.
fn handler_name<F>() -> &'static str {
    let name = core::any::type_name::<F>();
    name.strip_prefix("purebin::").unwrap_or(name)
}

/// How many files `k.export` can send to the host.
pub const MAX_EXPORTS: usize = 16;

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
