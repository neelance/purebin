//! The [`Kernel`] a harness configures in its setup function.

use core::cell::{Cell, UnsafeCell};
use core::ptr::addr_of_mut;
use core::{ptr, slice};

use crate::domain::{self, Domain, DomainState};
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
    /// The default domain's ids ([`domain`](crate::domain)).
    pub(crate) default_domain: DomainState,
    /// The other domains' slots: domain `i + 1` at `i`.
    pub(crate) domains: Table<DomainState>,
    /// Domains made so far, for their numbers in reports.
    pub(crate) domains_made: u64,
}

/// A list that grows while `setup` adds to it and is frozen after
/// ([`freeze`]). It holds as many entries as the harness made, in memory
/// from the page allocator, so the kernel core needs no heap and has no
/// fixed limit.
pub(crate) struct Table<T: Copy> {
    ptr: *mut T,
    pub(crate) len: usize,
    cap: usize,
    pub(crate) frozen: bool,
}

impl<T: Copy> Table<T> {
    pub(crate) const fn new() -> Self {
        Table {
            ptr: ptr::null_mut(),
            len: 0,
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
        if self.len == self.cap {
            let size = size_of::<T>();
            let cap = (self.cap * 2).max(mmu::PAGE_SIZE / size);
            let ptr = mmu::alloc_contiguous(cap * size)
                .expect("out of memory for the kernel's tables") as *mut T;
            if self.cap > 0 {
                // SAFETY: both are valid for `len` entries and don't overlap.
                unsafe { ptr::copy_nonoverlapping(self.ptr, ptr, self.len) };
                mmu::free_contiguous(self.ptr as usize, self.cap * size);
            }
            self.ptr = ptr;
            self.cap = cap;
        }
        // SAFETY: `len < cap`, inside the allocation.
        unsafe { self.ptr.add(self.len).write(v) };
        self.len += 1;
        self.len - 1
    }

    pub(crate) fn pop(&mut self) -> Option<T> {
        let last = self.get(self.len.checked_sub(1)?)?;
        self.len -= 1;
        Some(last)
    }

    pub(crate) fn get(&self, i: usize) -> Option<T> {
        self.as_slice().get(i).copied()
    }

    pub(crate) fn get_mut(&mut self, i: usize) -> Option<&mut T> {
        if i >= self.len {
            return None;
        }
        // SAFETY: `i < len`, an initialized entry.
        Some(unsafe { &mut *self.ptr.add(i) })
    }

    pub(crate) fn as_slice(&self) -> &[T] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: `len` initialized entries; frozen tables never move, and a
        // growing one only moves during setup, when no slice is held.
        unsafe { slice::from_raw_parts(self.ptr, self.len) }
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
            default_domain: DomainState::DEFAULT,
            domains: Table::new(),
            domains_made: 0,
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
        let index = self.processes.len;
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
        let mut s = p.state();
        s.argv = argv;
        s.index = index;
        s.pid = pid;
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
            addr_of_mut!((*t).state.in_use).write(Cell::new(false));
            &*t
        };
        let mut s = t.state();
        s.name = name;
        drop(s);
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
// SAFETY: the kernel lock: the kernel never runs concurrently with itself.
unsafe impl Sync for Global {}

static KERNEL: Global = Global(UnsafeCell::new(Kernel::new()));

/// The kernel configuration. The kernel lock and no nested traps, so there is never
/// more than one user of this at a time.
#[allow(clippy::mut_from_ref)]
pub(crate) fn get() -> &'static mut Kernel {
    // SAFETY: the kernel lock and no nested traps: no other reference to the
    // kernel's configuration is live (see above).
    unsafe { &mut *KERNEL.0.get() }
}
