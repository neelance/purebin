//! The `Kernel` a program crate configures in its setup function, and the
//! [`Program`]s it runs.

use core::cell::UnsafeCell;

use crate::nr;
use crate::process::ProcessInfo;
use crate::syscall::{Ctx, HandlerFn, SysResult};

/// The kernel being configured by the program crate's setup function (see
/// [`entry!`](crate::entry)): which program it runs, and the subsystems
/// that take part outside syscalls.
pub struct Kernel {
    pub(crate) program: Option<&'static Program>,
    /// Subsystem instances that asked to be called outside syscalls.
    pub(crate) subsystems: [Option<&'static dyn Subsystem>; MAX_SUBSYSTEMS],
}

impl Kernel {
    const fn new() -> Self {
        Kernel { program: None, subsystems: [None; MAX_SUBSYSTEMS] }
    }

    /// The AArch64 Linux ELF to run (static or dynamically linked) and its
    /// argv (argv[0] is the program name). Returns the program's handle:
    /// its syscall handlers, environment and stack size are set on it
    /// (`p.syscall(...)`). One program per kernel for now.
    pub fn program(&mut self, elf: &'static [u8], argv: &'static [&'static str]) -> &'static Program {
        assert!(self.program.is_none(), "one program per kernel for now (k.program was called twice)");
        let p = &FIRST_PROGRAM;
        let s = p.state();
        s.elf = Some(elf);
        s.argv = argv;
        self.program = Some(p);
        p
    }
}

/// A program the kernel runs, with its own syscall table (its harness), the
/// counters behind the syscall summary, and its process facts. Made by
/// [`Kernel::program`]; lives for the rest of the run, so handles can be
/// kept and used together (`&'static Program`, methods take `&self`).
pub struct Program(UnsafeCell<ProgramState>);

// Single core, and the kernel never runs concurrently with itself.
unsafe impl Sync for Program {}

pub(crate) struct ProgramState {
    pub(crate) elf: Option<&'static [u8]>,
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
    /// Facts about the loaded program (valid once it runs).
    pub(crate) process: ProcessInfo,
}

/// The first program lives in static memory, so a kernel that doesn't use
/// the heap doesn't link it.
static FIRST_PROGRAM: Program = Program(UnsafeCell::new(ProgramState {
    elf: None,
    argv: &[],
    envp: &[],
    syscalls: [None; nr::MAX + 1],
    calls: [0; nr::MAX + 1],
    unsupported: [0; nr::MAX + 1],
    failed: [0; nr::MAX + 1],
    failed_errnos: [0; nr::MAX + 1],
    permissive: false,
    stack_size: 8 << 20,
    process: ProcessInfo { load_bias: 0, entry: 0, image_end: 0, stack_bottom: 0, brk: 0, mmap_next: 0 },
}));

impl Program {
    /// The program's state. Single core and no nested traps, so there is
    /// never more than one user of it at a time.
    #[allow(clippy::mut_from_ref)]
    pub(crate) fn state(&self) -> &mut ProgramState {
        unsafe { &mut *self.0.get() }
    }

    /// Environment variables, as `"KEY=value"` strings. Default: none.
    pub fn env(&self, envp: &'static [&'static str]) -> &Self {
        self.state().envp = envp;
        self
    }

    /// Installs the handler for syscall number `nr` (see [`nr`](crate::nr))
    /// in this program's table, replacing any earlier one. Use a ready-made
    /// handler from [`sys`](crate::sys): a plain one (e.g.
    /// `sys::console::write`) or one bound to a subsystem instance (e.g.
    /// `fds.read()`, see [`sys::fd`](crate::sys::fd)); your own `fn` (plain
    /// or defined with [`handler!`](crate::handler)), or a closure. A
    /// closure may capture up to 16 bytes of `Copy` data, such as a
    /// `&'static` subsystem instance: `move |ctx, args| my_read(fds, ctx,
    /// args)`. The handler's name is recorded for the syscall summary.
    pub fn syscall<F: HandlerFn>(&self, nr: usize, handler: F) -> &Self {
        assert!(nr <= nr::MAX, "syscall number {nr} out of range");
        const {
            assert!(
                core::mem::size_of::<F>() <= HANDLER_DATA && core::mem::align_of::<F>() <= 8,
                "a syscall handler may capture at most 16 bytes (e.g. two &'static references)"
            )
        };
        let mut data = [0usize; HANDLER_DATA / 8];
        // SAFETY: `F` fits (checked above), and `trampoline::<F>` reads it back as `F`.
        unsafe { core::ptr::write(data.as_mut_ptr() as *mut F, handler) };
        self.state().syscalls[nr] = Some(Registered { call: trampoline::<F>, data, name: handler_name::<F>() });
        self
    }

    /// Unknown syscalls return `-ENOSYS` (and are logged) instead of stopping the kernel.
    pub fn permissive(&self) -> &Self {
        self.state().permissive = true;
        self
    }

    /// Size of the program's stack. Default: 8 MiB, like Linux's usual
    /// `ulimit -s`. Demand-zero, so only the pages the program touches use RAM.
    pub fn stack_size(&self, bytes: usize) -> &Self {
        self.state().stack_size = bytes;
        self
    }
}

/// The program the calling thread belongs to. (One program per kernel for
/// now; with several, each thread will record its program.)
pub(crate) fn current_program() -> &'static Program {
    get().program.expect("no program is running")
}

/// Bytes a registered handler may capture.
const HANDLER_DATA: usize = 16;

/// A registered handler: its captured bytes, the function that turns them
/// back into the handler and calls it, and its name (e.g.
/// `sys::console::write`, `fds.read()`).
#[derive(Clone, Copy)]
pub(crate) struct Registered {
    pub(crate) call: fn(&[usize; HANDLER_DATA / 8], &mut Ctx, [u64; 6]) -> SysResult,
    pub(crate) data: [usize; HANDLER_DATA / 8],
    pub(crate) name: &'static str,
}

/// Calls the handler `F` stored in `data` by [`Kernel::syscall`].
fn trampoline<F: HandlerFn>(data: &[usize; HANDLER_DATA / 8], ctx: &mut Ctx, args: [u64; 6]) -> SysResult {
    // SAFETY: `data` holds an `F` (written in `Kernel::syscall`); `F: Copy`,
    // so reading it out leaves nothing to drop.
    let f: F = unsafe { core::ptr::read(data.as_ptr() as *const F) };
    f(ctx, args)
}

/// `purebin::sys::console::write` → `sys::console::write`; closures keep
/// their path (shown as written: see `syscall::display_name`).
fn handler_name<F>() -> &'static str {
    let name = core::any::type_name::<F>();
    name.strip_prefix("purebin::").unwrap_or(name)
}

/// How a subsystem instance (e.g. `sys::fs::Files`) takes part in work
/// outside syscalls. The core knows subsystems only through this; every
/// method has a default that does nothing. Register with
/// [`register_subsystem`].
pub trait Subsystem {
    /// The contents of the file at `path`, if this subsystem has it. The
    /// ELF loader finds a program's dynamic loader (`PT_INTERP`) this way.
    fn file(&self, _path: &[u8]) -> Option<&'static [u8]> {
        None
    }
    /// Extra lines at the end of the syscall summary.
    fn summary(&self) {}
    /// At exit, after the summary (e.g. send files to the host).
    fn at_exit(&self) {}
}

/// How many subsystem instances can register.
const MAX_SUBSYSTEMS: usize = 8;

/// Lets the core call `s` (see [`Subsystem`]). Subsystems do this when
/// they are created.
pub fn register_subsystem(s: &'static dyn Subsystem) {
    let slot = get().subsystems.iter_mut().find(|x| x.is_none()).expect("too many subsystems (MAX_SUBSYSTEMS)");
    *slot = Some(s);
}

/// The registered subsystem instances.
pub(crate) fn subsystems() -> impl Iterator<Item = &'static dyn Subsystem> {
    get().subsystems.iter().flatten().copied()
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
