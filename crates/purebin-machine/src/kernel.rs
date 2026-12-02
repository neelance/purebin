//! The [`Kernel`] a harness configures in its setup function: the
//! programs and processes it makes, its subsystems and goals, in tables
//! from the page allocator (no heap).

use core::cell::{Cell, UnsafeCell};
use core::ptr::addr_of_mut;

use crate::exit_code::ExitSource;
use crate::goals::Node;
use crate::process::{Life, Process};
use crate::program::{Binary, Image, Program, ProgramState};
use crate::subsystem::Subsystem;

/// The kernel being configured by the harness's setup function (see
/// [`entry!`](crate::entry)): the programs and processes it runs, and the subsystems
/// that take part outside syscalls.
pub struct Kernel {
    pub(crate) programs: Table<&'static Program>,
    pub(crate) processes: Table<&'static Process>,
    /// Subsystem instances that asked to be called outside syscalls.
    pub(crate) subsystems: Table<&'static dyn Subsystem>,
    /// How many processes `setup` made.
    pub(crate) setup_processes: usize,
    /// Released processes, for reuse by the next [`Program::spawn`].
    pub(crate) free: Table<&'static Process>,
    /// Processes to release once the kernel is idle
    /// ([`Process::release_when_idle`]).
    pub(crate) releasing: Table<&'static Process>,
    /// The scheduler's last pass's needed nodes: its table, reused
    /// (`Needed`).
    pub(crate) needed: Table<&'static dyn Node>,
    /// The nodes kept ready: evaluated graphs' ([`evaluate`](crate::exit_code::evaluate)), and [`goal`]s.
    pub(crate) goals: Table<&'static dyn Node>,
    /// What the harness named ([`Kernel::exit_code`], [`Kernel::serve`]),
    /// begun at boot.
    pub(crate) sources: Table<&'static dyn ExitSource>,
    /// Where the kernel's exit code comes from ([`Kernel::exit_code`]).
    pub(crate) result: Option<&'static dyn ExitSource>,
}

/// A list that grows while `setup` adds to it and is frozen after (see
/// [`freeze`]): as many entries as the harness made, in memory from the
/// page allocator, so the kernel core needs no heap and has no fixed limit.
pub(crate) struct Table<T: Copy> {
    ptr: *mut T,
    pub(crate) len: usize,
    cap: usize,
    pub(crate) frozen: bool,
}

impl<T: Copy> Table<T> {
    pub(crate) const fn new() -> Self {
        Table { ptr: core::ptr::null_mut(), len: 0, cap: 0, frozen: false }
    }

    /// Adds `v`; its index.
    pub(crate) fn push(&mut self, v: T, what: &str) -> usize {
        assert!(!self.frozen, "{what} are added in setup, not after the kernel started");
        self.grow(v)
    }

    /// Adds `v` also after setup (processes made at run time); its index.
    pub(crate) fn grow(&mut self, v: T) -> usize {
        if self.len == self.cap {
            let size = core::mem::size_of::<T>();
            let cap = (self.cap * 2).max(crate::mmu::PAGE_SIZE / size);
            let ptr = crate::mmu::alloc_contiguous(cap * size).expect("out of memory for the kernel's tables") as *mut T;
            if self.cap > 0 {
                // SAFETY: both are valid for `len` entries and don't overlap.
                unsafe { core::ptr::copy_nonoverlapping(self.ptr, ptr, self.len) };
                crate::mmu::free_contiguous(self.ptr as usize, self.cap * size);
            }
            self.ptr = ptr;
            self.cap = cap;
        }
        // SAFETY: `len < cap`, inside the allocation.
        unsafe { self.ptr.add(self.len).write(v) };
        self.len += 1;
        self.len - 1
    }

    /// Takes the last entry out.
    pub(crate) fn pop(&mut self) -> Option<T> {
        let last = self.get(self.len.checked_sub(1)?)?;
        self.len -= 1;
        Some(last)
    }

    pub(crate) fn get(&self, i: usize) -> Option<T> {
        self.as_slice().get(i).copied()
    }

    pub(crate) fn as_mut_slice(&mut self) -> &mut [T] {
        if self.len == 0 {
            return &mut [];
        }
        // SAFETY: `len` initialized entries, borrowed mutably once.
        unsafe { core::slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    pub(crate) fn as_slice(&self) -> &[T] {
        if self.len == 0 {
            return &[];
        }
        // SAFETY: `len` initialized entries; frozen tables never move, and a
        // growing one only moves during setup, when no slice is held.
        unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
    }
}

/// Fixes the programs, processes and subsystems once `setup` has returned: nothing is
/// added after that (it would panic).
pub(crate) fn freeze() {
    let k = get();
    k.programs.frozen = true;
    k.processes.frozen = true;
    k.setup_processes = k.processes.len;
    k.subsystems.frozen = true;
}

impl Kernel {
    pub(crate) const fn new() -> Self {
        Kernel { programs: Table::new(), processes: Table::new(), subsystems: Table::new(), setup_processes: 0, free: Table::new(), releasing: Table::new(), needed: Table::new(), goals: Table::new(), sources: Table::new(), result: None }
    }


    /// The kernel's output: its exit code comes from `source`, a process
    /// (its exit status: it starts at boot) or a graph
    /// ([`evaluate`](crate::exit_code::evaluate): its code, computed by the
    /// scheduler), or several one after another
    /// ([`phases`](crate::exit_code::phases); see
    /// [`exit_code`](crate::exit_code)). Once the code is
    /// known and nothing more can happen, the kernel exits with it, also
    /// while a server or a run it doesn't depend on still runs or watches.
    /// Said once.
    pub fn exit_code(&mut self, source: &'static dyn ExitSource) {
        assert!(self.result.is_none(), "exit_code: the kernel has one exit code; merge several (purebin::exit_code)");
        self.sources.push(source, "exit sources");
        self.result = Some(source);
    }

    /// The harness wants `source` running for what it does, a server: a
    /// process (started at boot) or a graph ([`evaluate`](crate::exit_code::evaluate) a
    /// tool's run whose execution doesn't end). Its status isn't the
    /// kernel's exit code.
    pub fn serve(&mut self, source: &'static dyn ExitSource) {
        self.sources.push(source, "exit sources");
    }

    /// Adds a program: an AArch64 Linux ELF (static or dynamically linked)
    /// and its argv (`argv[0]` is the program name). Returns its handle: its
    /// syscall handlers, environment and stack size are set on it
    /// (`p.syscall(...)`). Each program has its own address space and
    /// syscall table; they run side by side (threads on the one CPU), and
    /// talk only through what their handlers share (e.g. a pipe in their
    /// descriptor tables, a file system). It runs only if the harness
    /// names it: the kernel's exit code comes from it
    /// ([`exit_code`](Self::exit_code), at boot or as a later
    /// [`phase`](crate::exit_code::phases)) or the harness serves it
    /// ([`serve`](Self::serve)). What it mounts must be ready when it starts (a
    /// tree, a host directory); a program that waits for what the graph
    /// computes (a store path, a run's output) is a tool's run
    /// (`purebin_posix::run`). It runs once: a program to run again with
    /// other arguments is a tool's run each time too.
    ///
    /// The short form of a [`Program`] (binary, name, environment) plus
    /// its first process (the returned [`Process`], with its own syscall
    /// table): `env`, `named`, `permissive` and `stack_size` made on the
    /// process go to its program.
    pub fn process(&mut self, elf: &'static [u8], argv: &'static [&'static str]) -> &'static Process {
        self.new_process(Binary::Elf(elf), argv)
    }

    /// As [`program`](Self::program), with the binary at `path` in the
    /// program's own files (e.g. a store path its `Files` mounts), looked
    /// up when it starts: a run whose binary isn't there is aborted.
    pub fn process_at(&mut self, path: &'static str, argv: &'static [&'static str]) -> &'static Process {
        self.new_process(Binary::Path(path), argv)
    }

    pub(crate) fn new_process(&mut self, binary: Binary, argv: &'static [&'static str]) -> &'static Process {
        let index = self.processes.len;
        let program = self.new_program(argv.first().map_or("?", |a0| a0.rsplit('/').next().unwrap_or(a0)));
        // SAFETY: setup runs alone (one CPU).
        let p = unsafe { Process::alloc(program) };
        p.state().image = Image::alloc(false); // its own, for its instances (setup's)
        program.state().binary = binary;

        let pid = if index == 0 { crate::process::PID } else { crate::thread::new_tid() };
        let mut s = p.state();
        s.argv = argv;
        s.index = index;
        s.pid = pid;
        s.life = Life::Waiting; // until a goal needs it or code starts it
        drop(s);
        self.processes.push(p, "processes");
        p
    }

    /// A program for processes that kernel code makes at run time
    /// ([`Program::spawn`], e.g. `purebin_map`'s runs):
    /// `elf`, named `name` in reports and the summary.
    pub fn program(&mut self, name: &'static str, elf: &'static [u8]) -> &'static Program {
        let t = self.new_program(name);
        t.state().binary = Binary::Elf(elf);
        t
    }

    /// As [`program`](Self::program), with the binary at `path` in each
    /// process's files (see [`program_at`](Self::program_at)).
    pub fn program_at(&mut self, name: &'static str, path: &'static str) -> &'static Program {
        let t = self.new_program(name);
        t.state().binary = Binary::Path(path);
        t
    }

    /// A new program named `name`.
    fn new_program(&mut self, name: &'static str) -> &'static Program {
        let index = self.programs.len;
        // From the page allocator, so the heap stays out of kernels that
        // don't use it. SAFETY: fresh memory of the right size, never
        // freed; every field is written before use.
        let t: &'static Program = unsafe {
            let t = alloc_frames::<Program>("a program");
            ProgramState::init(addr_of_mut!((*t).state.value) as *mut ProgramState);
            addr_of_mut!((*t).state.in_use).write(Cell::new(false));
            &*t
        };
        let mut s = t.state();
        s.name = name;
        s.index = index;
        drop(s);
        self.programs.push(t, "programs");
        t
    }
}

/// `value` moved into memory of its own from the page allocator, for good
/// (so the machine needs no heap).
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
    let addr = crate::mmu::alloc_contiguous(core::mem::size_of::<T>()).unwrap_or_else(|| panic!("out of memory for {what}"));
    addr as *mut T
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
