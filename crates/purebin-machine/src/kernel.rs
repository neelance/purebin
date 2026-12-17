//! The [`Kernel`] a harness configures in its setup function.

use core::cell::Cell;
use core::future::IntoFuture;
use core::ptr::addr_of_mut;
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize};
use core::{ptr, slice};

use crate::exit::Failure;
use crate::exit_code::{Goal, goal};
use crate::process::{self, Abort, Life, Process};
use crate::program::{Binary, Image, Program, ProgramState};
use crate::subsystem::Subsystem;
use crate::domain::{self, Domain};
use crate::{cores, mmu};

/// The kernel a harness configures in its setup function
/// ([`entry!`](crate::entry)): the programs and processes it runs, the
/// subsystems that take part outside syscalls, and its goals. A handle: what
/// it configures is the kernel's ([`Config`]), shared with the code that
/// reads it, so no `&mut` to that exists.
pub struct Kernel(());

/// What a harness configured ([`Kernel`]), and the processes made since.
/// Its tables change under the kernel lock and are read without it.
pub(crate) struct Config {
    pub(crate) programs: Table<&'static Program>,
    pub(crate) processes: Table<&'static Process>,
    pub(crate) subsystems: Table<&'static dyn Subsystem>,
    /// Released processes, for reuse by the next process made at run time.
    pub(crate) free: Table<&'static Process>,
    /// Processes to release once the kernel is idle
    /// ([`Process::release_when_idle`]).
    pub(crate) releasing: Table<&'static Process>,
    /// Processes whose launch failed, aborted once the kernel lock is let
    /// go of ([`Process::launch`]).
    pub(crate) failed_launches: Table<(&'static Process, Abort)>,
    /// Polled from boot on.
    pub(crate) goals: Table<&'static dyn Goal>,
}

/// A list that grows while `setup` adds to it and is frozen after
/// ([`freeze`]). It holds as many entries as the harness made, in memory
/// from the page allocator, with no fixed limit.
pub(crate) struct Table<T: Copy> {
    /// Its entries: read on any core without a lock (the processes, by the
    /// scheduler), added to under the kernel lock. A table that grows
    /// after setup keeps its old buffers, so a reader's stays valid.
    ptr: AtomicPtr<T>,
    len: AtomicUsize,
    /// Changed, like the entries, under the kernel lock.
    cap: AtomicUsize,
    pub(crate) frozen: AtomicBool,
}

impl<T: Copy> Table<T> {
    pub(crate) const fn new() -> Self {
        Table {
            ptr: AtomicPtr::new(ptr::null_mut()),
            len: AtomicUsize::new(0),
            cap: AtomicUsize::new(0),
            frozen: AtomicBool::new(false),
        }
    }

    /// Adds `v`; its index.
    pub(crate) fn push(&self, v: T, what: &str) -> usize {
        assert!(
            !self.frozen.load(Relaxed),
            "{what} are added in setup, not after the kernel started"
        );
        self.grow(v)
    }

    /// Adds `v` also after setup (processes made at run time); its index.
    pub(crate) fn grow(&self, v: T) -> usize {
        debug_assert!(
            cores::held(),
            "a kernel table changed without the kernel lock"
        );
        let len = self.len();
        let mut ptr = self.ptr.load(Relaxed);
        let old_cap = self.cap.load(Relaxed);
        if len == old_cap {
            let size = size_of::<T>();
            let cap = (old_cap * 2).max(mmu::PAGE_SIZE / size);
            let new = mmu::alloc_contiguous(cap * size)
                .expect("out of memory for the kernel's tables") as *mut T;
            if old_cap > 0 {
                // SAFETY: both are valid for `len` entries and don't overlap.
                unsafe { ptr::copy_nonoverlapping(ptr, new, len) };
                // Other cores may still read the old one once the kernel
                // started.
                if !self.frozen.load(Relaxed) {
                    mmu::free_contiguous(ptr as usize, old_cap * size);
                }
            }
            ptr = new;
            self.ptr.store(new, Release);
            self.cap.store(cap, Relaxed);
        }
        // SAFETY: `len < cap`, inside the allocation.
        unsafe { ptr.add(len).write(v) };
        self.len.store(len + 1, Release);
        len
    }

    pub(crate) fn pop(&self) -> Option<T> {
        debug_assert!(
            cores::held(),
            "a kernel table changed without the kernel lock"
        );
        let last = self.get(self.len().checked_sub(1)?)?;
        self.len.store(self.len() - 1, Release);
        Some(last)
    }

    pub(crate) fn get(&self, i: usize) -> Option<T> {
        self.as_slice().get(i).copied()
    }

    /// How many entries it has.
    pub(crate) fn len(&self) -> usize {
        self.len.load(Acquire)
    }

    pub(crate) fn as_slice(&self) -> &[T] {
        let len = self.len();
        if len == 0 {
            return &[];
        }
        // SAFETY: `len` initialized entries, written before `len` was
        // stored; the buffer was stored before them and is never freed
        // while a reader may hold it (`grow`).
        unsafe { slice::from_raw_parts(self.ptr.load(Acquire), len) }
    }
}

/// Fixes the programs, processes and subsystems once `setup` has returned.
/// Adding one after that panics.
pub(crate) fn freeze() {
    let k = get();
    k.programs.frozen.store(true, Relaxed);
    k.processes.frozen.store(true, Relaxed);
    k.subsystems.frozen.store(true, Relaxed);
}

impl Config {
    const fn new() -> Self {
        Config {
            programs: Table::new(),
            processes: Table::new(),
            subsystems: Table::new(),
            free: Table::new(),
            releasing: Table::new(),
            failed_launches: Table::new(),
            goals: Table::new(),
        }
    }
}

/// The harness's handle, for its setup: once, at boot. `'static`, so
/// what setup returns (its exit code, a future) may hold on to what setup
/// made with it.
pub(crate) fn handle() -> &'static mut Kernel {
    static mut HANDLE: Kernel = Kernel::new();
    // SAFETY: called once, at boot, before anything else runs.
    unsafe { &mut *addr_of_mut!(HANDLE) }
}

impl Kernel {
    /// The harness's handle, made once, for its setup (`boot`).
    pub(crate) const fn new() -> Self {
        Kernel(())
    }

    /// Leaves out of the summary at exit the programs' syscalls, the
    /// memory and the kernel stack, keeping the subsystems' lines (the
    /// runs, the cache): for a kernel whose programs are tools run many
    /// times over, where their syscalls are a matter for its developer.
    /// A stop report (an unimplemented syscall, a fault) still names
    /// them.
    pub fn no_syscall_summary(&mut self) {
        crate::syscall::SYSCALL_SUMMARY.store(false, Relaxed);
    }

    /// Runs `server` as a server, for what it does: a process (started at
    /// boot), or a graph (`purebin_run::wait` of a tool's run whose
    /// execution doesn't end, `purebin_run::keep` of runs kept up to date).
    /// Its code isn't the kernel's exit code.
    pub fn serve<F: IntoFuture<Output = Result<(), Failure>>>(&mut self, server: F)
    where
        F::IntoFuture: 'static,
    {
        get().goals.push(goal(server.into_future()), "goals");
    }

    /// Adds a process of a new program: an AArch64 Linux ELF (static or
    /// dynamically linked) and its argv (`argv[0]` is the program name).
    /// Its syscall handlers, environment and stack size are set on the
    /// returned handle (`p.syscall(...)`).
    ///
    /// Each process has its own address space and syscall table. Processes
    /// run side by side (on all the cores), and talk only through
    /// what their handlers share (e.g. a pipe in their descriptor tables, a
    /// file system).
    ///
    /// It runs only if something polls it: the kernel's exit
    /// code comes from it (setup returns it, or a block it returns awaits
    /// it), or the harness serves it
    /// ([`serve`](Self::serve)). What it mounts must be ready when it
    /// starts ([`exit_code`](crate::exit_code)). It runs once: a program to
    /// run again with other arguments is a tool's run each time.
    ///
    /// This is the short form of a [`Program`] (binary, name, environment)
    /// plus its first process. `env`, `named`, `permissive` and
    /// `stack_size` called on the process go to its program.
    pub fn process(
        &mut self,
        elf: &'static [u8],
        argv: &'static [&'static str],
    ) -> &'static Process {
        self.new_process(Binary::Elf(elf), argv)
    }

    fn new_process(&mut self, binary: Binary, argv: &'static [&'static str]) -> &'static Process {
        let program = self.new_program(
            argv.first()
                .map_or("?", |a0| a0.rsplit('/').next().unwrap_or(a0)),
        );
        program.state().binary = binary;
        // Made as a process kernel code starts, in a domain of its own, but
        // waiting to be polled, with an image of its own: its instances
        // (setup's) are its program's.
        let p = program.made(domain::fork(Domain::ROOT), None).0;
        let mut s = p.state();
        s.argv = process::strings(argv);
        s.life = Life::Waiting; // until it's polled
        s.image = Image::alloc(false);
        drop(s);
        p
    }

    /// A program for processes that kernel code makes at run time
    /// ([`Program::spawn`], e.g. `purebin_map`'s runs), named `name` in
    /// reports and the summary.
    pub fn program(&mut self, name: &'static str, elf: &'static [u8]) -> &'static Program {
        let t = self.new_program(name);
        t.state().binary = Binary::Elf(elf);
        t
    }

    /// As [`program`](Self::program), with the binary at `path` in each
    /// process's files (e.g. a store path its `Files` mounts). It's looked
    /// up when the process starts; a run whose binary isn't there is
    /// aborted.
    pub fn program_at(&mut self, name: &'static str, path: &'static str) -> &'static Program {
        Program::at(name, path)
    }

    fn new_program(&mut self, name: &'static str) -> &'static Program {
        new_program(name, false)
    }
}

impl Program {
    /// As [`Kernel::program_at`], at run time too, under the kernel lock:
    /// for library code that makes programs as it needs them
    /// (`purebin_run`'s tool stages).
    #[doc(hidden)]
    pub fn at(name: &'static str, path: &'static str) -> &'static Program {
        let t = new_program(name, true);
        t.state().binary = Binary::Path(path);
        t
    }
}

/// A new program named `name`, with no binary yet; only in setup unless
/// `at_run_time`. Under the kernel lock.
fn new_program(name: &'static str, at_run_time: bool) -> &'static Program {
    // From the page allocator, never freed.
    // SAFETY: fresh memory of the right size, never freed; every field
    // is written before use.
    let t: &'static Program = unsafe {
        let t = alloc_frames::<Program>("a program");
        ProgramState::init(addr_of_mut!((*t).state.value) as *mut ProgramState);
        addr_of_mut!((*t).state.in_use).write(AtomicBool::new(false));
        // The counts start at zero: `alloc_frames`' memory is zeroed.
        addr_of_mut!((*t).name).write(Cell::new(name));
        &*t
    };
    if at_run_time {
        get().programs.grow(t);
    } else {
        get().programs.push(t, "programs");
    }
    t
}

/// Uninitialized memory for a `T` from the page allocator (never freed).
pub(crate) fn alloc_frames<T>(what: &str) -> *mut T {
    let addr =
        mmu::alloc_contiguous(size_of::<T>()).unwrap_or_else(|| panic!("out of memory for {what}"));
    addr as *mut T
}

static KERNEL: Config = Config::new();

/// The kernel configuration. Its tables are atomic: read on any core
/// without a lock, changed under the kernel lock ([`Table`]).
pub(crate) fn get() -> &'static Config {
    &KERNEL
}
