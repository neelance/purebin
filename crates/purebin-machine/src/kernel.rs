//! The [`Kernel`] a harness configures in its setup function.

use core::cell::{Cell, UnsafeCell};
use core::ptr::addr_of_mut;
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicUsize};
use core::{ptr, slice};

use crate::domain::{self, Domain};
use crate::exit_code::Job;
use crate::mmu;
use crate::process::{Life, Process};
use crate::program::{Binary, Image, Program, ProgramState};
use crate::subsystem::Subsystem;

/// The kernel being configured by the harness's setup function
/// ([`entry!`](crate::entry)): the programs and processes it runs, the
/// subsystems that take part outside syscalls, and its jobs.
pub struct Kernel {
    pub(crate) programs: Table<&'static Program>,
    pub(crate) processes: Table<&'static Process>,
    pub(crate) subsystems: Table<&'static dyn Subsystem>,
    /// Released processes, for reuse by the next process made at run time.
    pub(crate) free: Table<&'static Process>,
    /// Processes to release once the kernel is idle
    /// ([`Process::release_when_idle`]).
    pub(crate) releasing: Table<&'static Process>,
    /// Begun at boot.
    pub(crate) jobs: Table<&'static dyn Job>,
    /// Where the kernel's exit code comes from.
    pub(crate) result: Option<&'static dyn Job>,
}

/// A list that grows while `setup` adds to it and is frozen after
/// ([`freeze`]). It holds as many entries as the harness made, in memory
/// from the page allocator, so the kernel core needs no heap and has no
/// fixed limit.
pub(crate) struct Table<T: Copy> {
    /// Its entries: read on any core without a lock (the processes, by the
    /// scheduler), added to under the kernel lock. A table that grows
    /// after setup keeps its old buffers, so a reader's stays valid.
    ptr: AtomicPtr<T>,
    len: AtomicUsize,
    cap: usize,
    pub(crate) frozen: bool,
}

impl<T: Copy> Table<T> {
    pub(crate) const fn new() -> Self {
        Table {
            ptr: AtomicPtr::new(ptr::null_mut()),
            len: AtomicUsize::new(0),
            cap: 0,
            frozen: false,
        }
    }

    /// Adds `v`; its index.
    pub(crate) fn push(&mut self, v: T, what: &str) -> usize {
        assert!(
            !self.frozen,
            "{what} are added in setup, not after the kernel started"
        );
        self.grow(v)
    }

    /// Adds `v` also after setup (processes made at run time); its index.
    pub(crate) fn grow(&mut self, v: T) -> usize {
        let len = self.len();
        let mut ptr = self.ptr.load(Relaxed);
        if len == self.cap {
            let size = size_of::<T>();
            let cap = (self.cap * 2).max(mmu::PAGE_SIZE / size);
            let new = mmu::alloc_contiguous(cap * size)
                .expect("out of memory for the kernel's tables") as *mut T;
            if self.cap > 0 {
                // SAFETY: both are valid for `len` entries and don't overlap.
                unsafe { ptr::copy_nonoverlapping(ptr, new, len) };
                // Other cores may still read the old one once the kernel
                // started.
                if !self.frozen {
                    mmu::free_contiguous(ptr as usize, self.cap * size);
                }
            }
            ptr = new;
            self.ptr.store(new, Release);
            self.cap = cap;
        }
        // SAFETY: `len < cap`, inside the allocation.
        unsafe { ptr.add(len).write(v) };
        self.len.store(len + 1, Release);
        len
    }

    pub(crate) fn pop(&mut self) -> Option<T> {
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
    k.programs.frozen = true;
    k.processes.frozen = true;
    k.subsystems.frozen = true;
}

impl Kernel {
    pub(crate) const fn new() -> Self {
        Kernel {
            programs: Table::new(),
            processes: Table::new(),
            subsystems: Table::new(),
            free: Table::new(),
            releasing: Table::new(),
            jobs: Table::new(),
            result: None,
        }
    }

    /// The kernel's output: its exit code comes from `job`
    /// ([`exit_code`](crate::exit_code)). That's a process's exit status, a
    /// graph's code (`purebin_run::evaluate`), or several one after another
    /// ([`phases`](crate::exit_code::phases)). Once the code is known and
    /// nothing more can happen, the kernel exits with it, also while a
    /// server or a run it doesn't depend on still runs or watches. Called
    /// once.
    pub fn exit_code(&mut self, job: &'static dyn Job) {
        assert!(
            self.result.is_none(),
            "exit_code: the kernel has one exit code; merge several (purebin_machine::exit_code)"
        );
        self.jobs.push(job, "jobs");
        self.result = Some(job);
    }

    /// Runs `job` as a server, for what it does: a process (started at
    /// boot), or a graph (`purebin_run::evaluate` of a tool's run whose
    /// execution doesn't end). Its status isn't the kernel's exit code.
    pub fn serve(&mut self, job: &'static dyn Job) {
        self.jobs.push(job, "jobs");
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
    /// It runs only if the harness names it as a job: the kernel's exit
    /// code comes from it ([`exit_code`](Self::exit_code), at boot or as a
    /// later [`phase`](crate::exit_code::phases)), or the harness serves it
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
        let index = self.processes.len();
        let program = self.new_program(
            argv.first()
                .map_or("?", |a0| a0.rsplit('/').next().unwrap_or(a0)),
        );
        // SAFETY: setup runs alone (before the other cores start).
        let p = unsafe { Process::alloc(program) };
        p.state().image = Image::alloc(false); // its own, for its instances (setup's)
        program.state().binary = binary;

        domain::join(Domain::DEFAULT);
        let pid = domain::new_id(Domain::DEFAULT); // `PID` for the first
        p.set_ids(index, pid, Domain::DEFAULT);
        let mut s = p.state();
        s.argv = argv;
        s.life = Life::Waiting; // until its job begins it
        drop(s);
        self.processes.push(p, "processes");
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
        let t = self.new_program(name);
        t.state().binary = Binary::Path(path);
        t
    }

    fn new_program(&mut self, name: &'static str) -> &'static Program {
        // From the page allocator, so the heap stays out of kernels that
        // don't use it.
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
        self.programs.push(t, "programs");
        t
    }
}

/// `value` moved for good into memory of its own from the page allocator,
/// so the machine needs no heap.
pub(crate) fn leak_in_frames<T: 'static>(value: T) -> &'static T {
    let p = alloc_frames::<T>("a value");
    // SAFETY: fresh memory, big enough and page-aligned, never freed.
    unsafe {
        p.write(value);
        &*p
    }
}

/// Uninitialized memory for a `T` from the page allocator (never freed).
pub(crate) fn alloc_frames<T>(what: &str) -> *mut T {
    let addr =
        mmu::alloc_contiguous(size_of::<T>()).unwrap_or_else(|| panic!("out of memory for {what}"));
    addr as *mut T
}

struct Global(UnsafeCell<Kernel>);
// SAFETY: changed under the kernel lock only; what is read without it (the
// processes' table, by the scheduler and domains' traps) is atomic.
unsafe impl Sync for Global {}

static KERNEL: Global = Global(UnsafeCell::new(Kernel::new()));

/// The kernel configuration. Changed under the kernel lock only, with no
/// nested traps; [`Table`]s are also read without it.
#[allow(clippy::mut_from_ref)]
pub(crate) fn get() -> &'static mut Kernel {
    // SAFETY: the kernel lock and no nested traps: no other reference
    // changes the configuration meanwhile (see above).
    unsafe { &mut *KERNEL.0.get() }
}
