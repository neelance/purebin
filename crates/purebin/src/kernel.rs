//! The `Kernel` a program crate configures in its setup function, and the
//! [`Program`]s it runs (each a process of a [`Template`]).

use core::cell::{Cell, UnsafeCell};
use core::ptr::{addr_of, addr_of_mut};

use crate::nr;
use crate::process::ProcessInfo;
use crate::syscall::{Ctx, HandlerFn, SysResult};

/// The kernel being configured by the program crate's setup function (see
/// [`entry!`](crate::entry)): which program it runs, and the subsystems
/// that take part outside syscalls.
pub struct Kernel {
    pub(crate) templates: Table<&'static Template>,
    pub(crate) programs: Table<&'static Program>,
    /// Subsystem instances that asked to be called outside syscalls.
    pub(crate) subsystems: Table<&'static dyn Subsystem>,
    /// How many programs `setup` made (the last one's status is the kernel's).
    setup_programs: usize,
    /// Released processes, for reuse by the next [`Template::spawn`].
    free: Table<&'static Program>,
    /// Processes to release once the kernel is idle
    /// ([`Program::release_when_idle`]).
    releasing: Table<&'static Program>,
    /// The scheduler's last pass's needed nodes: its table, reused
    /// (`Needed`).
    needed: Table<&'static dyn Node>,
    /// What the harness wants computed ([`Kernel::exit_code`], [`Kernel::serve`], [`goal`]).
    goals: Table<&'static dyn Node>,
    /// Where the kernel's exit code comes from ([`Kernel::exit_code`]).
    result: Option<&'static dyn crate::exit_code::ExitCode>,
}

/// A list that grows while `setup` adds to it and is frozen after (see
/// [`freeze`]): as many entries as the harness made, in memory from the
/// page allocator, so the kernel core needs no heap and has no fixed limit.
pub(crate) struct Table<T: Copy> {
    ptr: *mut T,
    len: usize,
    cap: usize,
    frozen: bool,
}

impl<T: Copy> Table<T> {
    const fn new() -> Self {
        Table { ptr: core::ptr::null_mut(), len: 0, cap: 0, frozen: false }
    }

    /// Adds `v`; its index.
    fn push(&mut self, v: T, what: &str) -> usize {
        assert!(!self.frozen, "{what} are added in setup, not after the kernel started");
        self.grow(v)
    }

    /// Adds `v` also after setup (processes made at run time); its index.
    fn grow(&mut self, v: T) -> usize {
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
    fn pop(&mut self) -> Option<T> {
        let last = self.get(self.len.checked_sub(1)?)?;
        self.len -= 1;
        Some(last)
    }

    pub(crate) fn get(&self, i: usize) -> Option<T> {
        self.as_slice().get(i).copied()
    }

    fn as_mut_slice(&mut self) -> &mut [T] {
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

/// Fixes the programs and subsystems once `setup` has returned: nothing is
/// added after that (it would panic).
pub(crate) fn freeze() {
    let k = get();
    k.templates.frozen = true;
    k.programs.frozen = true;
    k.setup_programs = k.programs.len;
    k.subsystems.frozen = true;
}

impl Kernel {
    const fn new() -> Self {
        Kernel { templates: Table::new(), programs: Table::new(), subsystems: Table::new(), setup_programs: 0, free: Table::new(), releasing: Table::new(), needed: Table::new(), goals: Table::new(), result: None }
    }


    /// The kernel's output: its exit code comes from `code`, a program's
    /// exit status or several merged ([`exit_code`](crate::exit_code)).
    /// That is the kernel's goal: the programs it names run (each when
    /// what it waits for is current: at boot if nothing), and once the
    /// code is known and nothing more can happen, the kernel exits with
    /// it, also while a server or a run it doesn't depend on still runs
    /// or watches. A test that advances in phases says so in its code
    /// (`purebin_timeline::steps`). Said once.
    pub fn exit_code(&mut self, code: &'static dyn crate::exit_code::ExitCode) {
        assert!(self.result.is_none(), "exit_code: the kernel has one exit code; merge several (purebin::exit_code)");
        self.goals.push(code, "goals");
        self.result = Some(code);
    }

    /// The harness wants `node` kept current for what it does (a server:
    /// a program, or a tool's run whose execution doesn't end; a program
    /// a test talks to): a goal that gives no exit code.
    pub fn serve(&mut self, node: &'static dyn Node) {
        self.goals.push(node, "goals");
    }

    /// Adds a program: an AArch64 Linux ELF (static or dynamically linked)
    /// and its argv (`argv[0]` is the program name). Returns its handle: its
    /// syscall handlers, environment and stack size are set on it
    /// (`p.syscall(...)`). Each program has its own address space and
    /// syscall table; they run side by side (threads on the one CPU), and
    /// talk only through what their handlers share (e.g. a pipe in their
    /// descriptor tables, a file system). A program runs only when
    /// something needs it: the kernel's exit code comes from it
    /// ([`exit_code`](Self::exit_code)), the harness serves it
    /// ([`serve`](Self::serve)), or a node starts it (a fetcher:
    /// [`Program::restart`] in its `advance`).
    ///
    /// The short form of a [`Template`] (binary, name, environment) plus
    /// its first process (the returned [`Program`], with its own syscall
    /// table): `env`, `named`, `permissive` and `stack_size` made on the
    /// program go to its template.
    pub fn program(&mut self, elf: &'static [u8], argv: &'static [&'static str]) -> &'static Program {
        self.new_program(Binary::Elf(elf), argv)
    }

    /// As [`program`](Self::program), with the binary at `path` in the
    /// program's own files (e.g. a store path its `Files` mounts), looked
    /// up whenever it starts: a run whose binary isn't there is aborted.
    /// A binary that arrives later (a store path) is waited for like any
    /// input: mount what brings it (a closure's store).
    pub fn program_at(&mut self, path: &'static str, argv: &'static [&'static str]) -> &'static Program {
        self.new_program(Binary::Path(path), argv)
    }

    fn new_program(&mut self, binary: Binary, argv: &'static [&'static str]) -> &'static Program {
        let index = self.programs.len;
        let template = self.new_template(argv.first().map_or("?", |a0| a0.rsplit('/').next().unwrap_or(a0)));
        // SAFETY: setup runs alone (one CPU).
        let p = unsafe { Program::alloc(template) };
        p.state().image = Image::alloc(false); // its own, for its instances (setup's)
        template.state().binary = binary;

        let pid = if index == 0 { crate::process::PID } else { crate::thread::new_tid() };
        let mut s = p.state();
        s.argv = argv;
        s.index = index;
        s.pid = pid;
        s.life = Life::Waiting; // until a goal needs it or code starts it
        drop(s);
        self.programs.push(p, "programs");
        p
    }

    /// A template for processes that kernel code makes at run time
    /// ([`Template::spawn`], e.g. `purebin_map`'s runs):
    /// `elf`, named `name` in reports and the summary.
    pub fn template(&mut self, name: &'static str, elf: &'static [u8]) -> &'static Template {
        let t = self.new_template(name);
        t.state().binary = Binary::Elf(elf);
        t
    }

    /// As [`template`](Self::template), with the binary at `path` in each
    /// process's files (see [`program_at`](Self::program_at)).
    pub fn template_at(&mut self, name: &'static str, path: &'static str) -> &'static Template {
        let t = self.new_template(name);
        t.state().binary = Binary::Path(path);
        t
    }

    /// A new template named `name`.
    fn new_template(&mut self, name: &'static str) -> &'static Template {
        let index = self.templates.len;
        // From the page allocator, so the heap stays out of kernels that
        // don't use it. SAFETY: fresh memory of the right size, never
        // freed; every field is written before use.
        let t: &'static Template = unsafe {
            let t = alloc_frames::<Template>("a template");
            TemplateState::init(addr_of_mut!((*t).state.value) as *mut TemplateState);
            addr_of_mut!((*t).state.in_use).write(Cell::new(false));
            &*t
        };
        let mut s = t.state();
        s.name = name;
        s.index = index;
        drop(s);
        self.templates.push(t, "templates");
        t
    }
}

/// `value` moved into memory of its own from the page allocator, for good
/// (so the core needs no heap).
pub(crate) fn leak_in_frames<T: 'static>(value: T) -> &'static T {
    let p = alloc_frames::<T>("a value");
    // SAFETY: fresh memory, big enough and page-aligned, never freed.
    unsafe {
        p.write(value);
        &*p
    }
}

/// Uninitialized memory for a `T` from the page allocator (never freed).
fn alloc_frames<T>(what: &str) -> *mut T {
    let addr = crate::mmu::alloc_contiguous(core::mem::size_of::<T>()).unwrap_or_else(|| panic!("out of memory for {what}"));
    addr as *mut T
}

/// A value behind a borrow flag: [`StateRef`] gives exclusive access, and
/// a second borrow at once panics (or, with `try_borrow`, gives `None`).
pub(crate) struct Guarded<T> {
    value: UnsafeCell<T>,
    in_use: Cell<bool>,
}

impl<T> Guarded<T> {
    #[track_caller]
    fn borrow(&self, what: &str) -> StateRef<'_, T> {
        if self.in_use.replace(true) {
            panic!("{what} was borrowed twice at once (kernel bug)");
        }
        StateRef { in_use: &self.in_use, value: self.value.get(), _borrow: core::marker::PhantomData }
    }

    fn try_borrow(&self) -> Option<StateRef<'_, T>> {
        if self.in_use.replace(true) {
            return None;
        }
        Some(StateRef { in_use: &self.in_use, value: self.value.get(), _borrow: core::marker::PhantomData })
    }
}

/// Where a program's run is: `Waiting → Running → Ended`, and from
/// `Ended` to `Running` again when it's restarted.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Life {
    /// Never started: waits for a goal to need it, or code to start it.
    Waiting,
    Running,
    Ended(Ended),
}

/// How a program's run ended ([`Program::ended`]). Code waiting for a run
/// matches both: a run the kernel aborts never exits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// It exited with this status: its result, whatever the status.
    Exited(u32),
    /// The kernel aborted it ([`Program::abort`]): it couldn't give the
    /// run an input. Not a result.
    Aborted(&'static str),
}

/// What processes are made from: a binary, an environment and a name,
/// with the counters behind the syscall summary (which is per template).
/// Each process has its own syscall table (its handlers are bound to its
/// own subsystem instances, e.g. its `Fds`); the template records which
/// handler answered each syscall, for the summary. The rule: a template
/// holds what every process of it shares (binary, name, default
/// environment, `permissive`, stack size), a process what each start may
/// change (argv, the environment `execve` gives, its syscall table). Made
/// in `setup` (by [`Kernel::program`], or [`Kernel::template`] for
/// processes made later) and fixed after. Spawn and exec: `purebin_posix::spawn`.
pub struct Template {
    state: Guarded<TemplateState>,
}

/// A process made from a [`Template`]: its arguments, address space,
/// threads, pid and exit status. Made by [`Kernel::program`]; lives for
/// the rest of the run, so handles can be kept and used together
/// (`&'static Program`, methods take `&self`). Restarting it replaces its
/// image (same pid, same template).
pub struct Program {
    template: Cell<&'static Template>,
    state: Guarded<ProgramState>,
}

/// Exclusive access to (part of) a program's state (e.g. from
/// [`Ctx::process`](crate::Ctx::process)): like `RefCell`'s `RefMut`. While one exists,
/// another `state()` of the same program panics: two `&mut` to the same
/// state at once would be undefined behavior, even on one core.
pub struct StateRef<'a, T: ?Sized> {
    in_use: &'a Cell<bool>,
    value: *mut T,
    _borrow: core::marker::PhantomData<&'a mut T>,
}

impl<'a, T: ?Sized> StateRef<'a, T> {
    /// Narrows the borrow to a part of the state (still exclusive).
    pub fn map<U: ?Sized>(self, f: impl FnOnce(&mut T) -> &mut U) -> StateRef<'a, U> {
        let in_use = self.in_use;
        // SAFETY: `self` is the only access to the state while it lives.
        let value = f(unsafe { &mut *self.value }) as *mut U;
        core::mem::forget(self); // the flag stays set for the new borrow
        StateRef { in_use, value, _borrow: core::marker::PhantomData }
    }
}

impl<T: ?Sized> core::ops::Deref for StateRef<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: exclusive while `self` lives (the in-use flag).
        unsafe { &*self.value }
    }
}

impl<T: ?Sized> core::ops::DerefMut for StateRef<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: exclusive while `self` lives (the in-use flag).
        unsafe { &mut *self.value }
    }
}

impl<T: ?Sized> Drop for StateRef<'_, T> {
    fn drop(&mut self) {
        self.in_use.set(false);
    }
}

// Single core, and the kernel never runs concurrently with itself.
unsafe impl Sync for Template {}
unsafe impl Sync for Program {}

/// A template's binary: in the kernel image, or at a path in its
/// processes' files.
#[derive(Clone, Copy)]
pub(crate) enum Binary {
    Elf(&'static [u8]),
    Path(&'static str),
}

pub(crate) struct TemplateState {
    pub(crate) binary: Binary,
    /// `argv[0]`'s file name of its first program, or set by [`Program::named`].
    pub(crate) name: &'static str,
    pub(crate) envp: &'static [&'static str],
    /// The handler registered per syscall number (its name), by any of its processes.
    pub(crate) handlers: [Option<&'static str>; nr::MAX + 1],
    /// Calls handled per syscall number, and how many of them were UNSUPPORTED.
    pub(crate) calls: [u32; nr::MAX + 1],
    pub(crate) unsupported: [u32; nr::MAX + 1],
    /// Calls that returned an error, and which errnos (bit `e` for errno
    /// `e` < 63; bit 63 for any larger one), for the summary.
    pub(crate) failed: [u32; nr::MAX + 1],
    pub(crate) failed_errnos: [u64; nr::MAX + 1],
    pub(crate) permissive: bool,
    pub(crate) stack_size: usize,
    /// Position in the kernel's template list.
    pub(crate) index: usize,
    /// Images its processes let go of, for the next ones ([`Image`]).
    pub(crate) pool: Table<*mut Image>,
}

impl TemplateState {
    /// Writes a fresh state at `s`, field by field: the state is ~30 KB,
    /// too big to build on the kernel stack (a debug build makes several
    /// temporary copies) and then move.
    ///
    /// # Safety
    /// `s` must be valid for writes of a `TemplateState`.
    unsafe fn init(s: *mut TemplateState) {
        unsafe {
            addr_of_mut!((*s).binary).write(Binary::Elf(&[]));
            addr_of_mut!((*s).name).write("?");
            addr_of_mut!((*s).envp).write(&[]);
            for nr in 0..=nr::MAX {
                addr_of_mut!((*s).handlers[nr]).write(None);
                addr_of_mut!((*s).calls[nr]).write(0);
                addr_of_mut!((*s).unsupported[nr]).write(0);
                addr_of_mut!((*s).failed[nr]).write(0);
                addr_of_mut!((*s).failed_errnos[nr]).write(0);
            }
            addr_of_mut!((*s).permissive).write(false);
            addr_of_mut!((*s).stack_size).write(8 << 20);
            addr_of_mut!((*s).index).write(0);
            addr_of_mut!((*s).pool).write(Table::new());
        }
    }
}


/// A template's setup, applied once: the syscall table it registered and
/// the subsystem instances it made (a process's `Fds`, its `Files`). A
/// process has one; when it's released or execs, its image goes back to
/// its template's pool, and the next process of that template gets it
/// instead of being set up again: its instances take on the new process
/// ([`Subsystem::attached`]). So processes made at run time cost nothing
/// once a template has as many images as it had processes at once.
pub(crate) struct Image {
    pub(crate) syscalls: [Option<Registered>; nr::MAX + 1],
    /// Its subsystem instances: its process's hooks reach them.
    pub(crate) own: Table<&'static dyn Subsystem>,
    /// Made for a process at run time: back to the pool when that process
    /// lets go of it (a harness program's first image isn't: its
    /// instances are the program's, also after an `execve`).
    pooled: bool,
}

impl Image {
    /// A new empty image, from the page allocator (never freed: pooled).
    fn alloc(pooled: bool) -> *mut Image {
        let i = alloc_frames::<Image>("an image");
        // SAFETY: fresh memory of the right size; every field written.
        unsafe {
            for nr in 0..=nr::MAX {
                addr_of_mut!((*i).syscalls[nr]).write(None);
            }
            addr_of_mut!((*i).own).write(Table::new());
            addr_of_mut!((*i).pooled).write(pooled);
        }
        i
    }
}

/// Strings a process owns: copied for it at run time (a spawn's or an
/// `execve`'s arguments and environment, a working directory), freed when
/// it's released or they're replaced. A harness's `&'static` strings
/// aren't copied.
#[derive(Default)]
pub(crate) struct Owned {
    argv: Strings,
    envp: Strings,
    cwd: alloc::boxed::Box<[u8]>,
}

/// A list of strings and the slice of them handed out. Only kept: they
/// own the bytes the handed-out slice points into.
#[derive(Default)]
#[allow(dead_code)]
struct Strings {
    strings: alloc::vec::Vec<alloc::boxed::Box<str>>,
    list: alloc::boxed::Box<[&'static str]>,
}

impl Strings {
    /// A copy of `items`, and the list as the process's state keeps it.
    fn of(items: &[&str]) -> (Strings, &'static [&'static str]) {
        let strings: alloc::vec::Vec<alloc::boxed::Box<str>> = items.iter().map(|s| (*s).into()).collect();
        // SAFETY: each string's bytes are on the heap and don't move when
        // the `Vec` does; they live as long as this `Strings`, which the
        // process's state keeps while it hands the list out (until it's
        // released, or the list replaced).
        let list: alloc::boxed::Box<[&'static str]> = strings.iter().map(|s| unsafe { &*(&**s as *const str) }).collect();
        let out = unsafe { &*(&*list as *const [&'static str]) };
        (Strings { strings, list }, out)
    }
}

pub(crate) struct ProgramState {
    /// Its arguments: the harness's, or its own copy ([`Owned`]).
    pub(crate) argv: &'static [&'static str],
    /// The strings it owns (see [`Owned`]). Dropped by hand
    /// ([`Program::release`]): `ProgramState` has no drop glue, so a
    /// kernel that never copies a string doesn't link the heap (a
    /// program's vtables would reach it).
    owned: core::mem::ManuallyDrop<Owned>,
    /// Its image: syscall table and subsystem instances (null while
    /// released).
    image: *mut Image,
    /// Made at run time by [`Template::spawn`].
    pub(crate) spawned: bool,
    /// Released ([`Program::release`]): not a program any more until reused.
    pub(crate) released: bool,
    /// Its environment if not its template's (given to `execve`).
    pub(crate) envp: Option<&'static [&'static str]>,
    /// Runs in its parent's address space ([`Program::fork_vm`]) until it
    /// execs: the space isn't its to free.
    pub(crate) shares_space: bool,
    /// Facts about the loaded program (valid once it runs).
    pub(crate) process: ProcessInfo,
    /// Position in the kernel's program list.
    pub(crate) index: usize,
    /// Its process id (the main thread's id).
    pub(crate) pid: u64,
    /// Its address space ([`mmu::new_space`](crate::mmu::new_space)).
    pub(crate) space: usize,
    /// Where its run is.
    pub(crate) life: Life,
    /// Code mapped from files, for reports (see [`process::Addr`](crate::process::Addr)).
    pub(crate) modules: crate::process::Modules,
    /// Its working directory (normalized, no leading `/`), as `chdir` left
    /// it: a child starts there ([`fork`](Program::fork)), an `execve`
    /// keeps it. `Files` made in the process's setup start there.
    pub(crate) cwd: &'static [u8],
}

impl ProgramState {
    /// Its image (it has one while it isn't released).
    pub(crate) fn image(&mut self) -> &mut Image {
        assert!(!self.image.is_null(), "a released process has no image");
        // SAFETY: an image belongs to one process at a time, and this
        // borrow is tied to the state's guard.
        unsafe { &mut *self.image }
    }

    /// Writes a fresh state at `s`, field by field (see `TemplateState::init`).
    ///
    /// # Safety
    /// `s` must be valid for writes of a `ProgramState`.
    unsafe fn init(s: *mut ProgramState) {
        unsafe {
            addr_of_mut!((*s).argv).write(&[]);
            addr_of_mut!((*s).owned).write(core::mem::ManuallyDrop::new(Owned::default()));
            addr_of_mut!((*s).image).write(core::ptr::null_mut());
            addr_of_mut!((*s).spawned).write(false);
            addr_of_mut!((*s).released).write(false);
            addr_of_mut!((*s).envp).write(None);
            addr_of_mut!((*s).shares_space).write(false);
            addr_of_mut!((*s).process).write(ProcessInfo::EMPTY);
            addr_of_mut!((*s).index).write(0);
            addr_of_mut!((*s).pid).write(0);
            addr_of_mut!((*s).space).write(0);
            addr_of_mut!((*s).life).write(Life::Running); // a process made at run time runs at once
            crate::process::Modules::init(addr_of_mut!((*s).modules));
            addr_of_mut!((*s).cwd).write(&[]);
        }
    }
}

impl Template {
    /// The environment its processes start with ([`Program::env`]).
    pub fn environment(&self) -> &'static [&'static str] {
        self.state().envp
    }

    /// Sets the environment its processes start with.
    pub fn set_environment(&self, envp: &'static [&'static str]) {
        self.state().envp = envp;
    }

    /// Its binary for process `p` (the pages a process maps from it hold
    /// them): the embedded one, or the file at its path in `p`'s files (through its
    /// subsystems, [`Subsystem::file`]). `None` (logged): not there.
    #[doc(hidden)]
    pub fn binary_for(&self, p: &Program) -> Option<crate::Bytes> {
        let binary = self.state().binary;
        match binary {
            Binary::Elf(elf) => Some(crate::Bytes::from_static(elf)),
            Binary::Path(path) => {
                let elf = hooks(p).find_map(|s| s.file(path.as_bytes()));
                if elf.is_none() {
                    crate::klog!("[{}] its binary {path} isn't in its files", self.name());
                }
                elf
            }
        }
    }

    /// The template's state, exclusively while the guard lives (keep it short).
    #[track_caller]
    pub(crate) fn state(&self) -> StateRef<'_, TemplateState> {
        self.state.borrow("a template's state")
    }

    /// Like [`state`](Self::state), but `None` if it's in use (for reports).
    pub(crate) fn try_state(&self) -> Option<StateRef<'_, TemplateState>> {
        self.state.try_borrow()
    }

    /// Its name in reports and the syscall summary.
    pub fn name(&self) -> &'static str {
        self.try_state().map_or("?", |s| s.name)
    }
}

impl Program {
    /// The program's state, exclusively while the guard lives. Keep it
    /// short: taking it again before the guard is dropped (e.g. by calling
    /// something that needs the state) panics.
    #[track_caller]
    pub(crate) fn state(&self) -> StateRef<'_, ProgramState> {
        self.state.borrow("a program's state")
    }

    /// Like [`state`](Self::state), but `None` instead of a panic if the
    /// state is in use: for reports, which may run inside a panic.
    pub(crate) fn try_state(&self) -> Option<StateRef<'_, ProgramState>> {
        self.state.try_borrow()
    }

    /// The template it was made from (its binary, name and default
    /// environment; not its syscall table, which is the process's own).
    pub fn template(&self) -> &'static Template {
        self.template.get()
    }

    /// Environment variables, as `"KEY=value"` strings, on its template:
    /// every process of it starts with them unless `execve` gives others.
    /// Default: none.
    pub fn env(&self, envp: &'static [&'static str]) -> &Self {
        self.template.get().state().envp = envp;
        self
    }

    /// Installs the handler for syscall number `nr` (see [`crate::nr`])
    /// in this process's own table. A syscall registered twice is a mistake: it
    /// panics at boot, naming the syscall and the harness line. Use a ready-made
    /// handler from `purebin_posix` (`sys`): a plain one (e.g.
    /// `sys::console::write`) or one bound to a subsystem instance (e.g.
    /// `fds.read()`, see `sys::fd`); your own `fn` (plain
    /// or defined with [`handler!`](crate::handler)), or a closure. A
    /// closure may capture up to 16 bytes of `Copy` data, such as a
    /// `&'static` subsystem instance: `move |ctx, args| my_read(fds, ctx,
    /// args)`. The handler's name is recorded for the syscall summary.
    /// Several at once: [`syscalls!`](crate::syscalls).
    #[track_caller]
    pub fn syscall<F: HandlerFn>(&self, nr: usize, handler: F) -> &Self {
        assert!(nr <= nr::MAX, "syscall number {nr} out of range");
        let (index, old) = {
            let mut s = self.state();
            (s.index, s.image().syscalls[nr].map(|r| r.name))
        };
        if let Some(old) = old {
            panic!("{}syscall {} is registered twice (already: {old})", LabelOf(index), nr::name(nr).unwrap_or("?"));
        }
        let r = registered(handler);
        self.state().image().syscalls[nr] = Some(r);
        self.template.get().state().handlers[nr] = Some(r.name);
        self
    }

    /// Unknown syscalls return `-ENOSYS` (and are logged) instead of
    /// stopping the kernel: on its template, for every process of it.
    pub fn permissive(&self) -> &Self {
        self.template.get().state().permissive = true;
        self
    }

    /// Names the program in reports, e.g. `npm` for `node .../npm-cli.js`
    /// (default: `argv[0]`'s file name): its template's name, for every
    /// process of it.
    pub fn named(&self, name: &'static str) -> &Self {
        self.template.get().state().name = name;
        self
    }

    /// Size of the program's stack, on its template (for every process of
    /// it). Default: 8 MiB, like Linux's usual `ulimit -s`. Demand-zero, so
    /// only the pages the program touches use RAM.
    pub fn stack_size(&self, bytes: usize) -> &Self {
        self.template.get().state().stack_size = bytes;
        self
    }
}

impl Program {
    /// Starts the program again from the beginning, as a new process with
    /// the same syscall table: its threads end, subsystems let go of what
    /// it held (its descriptors close), its address space and memory are
    /// freed, and the binary is loaded into a fresh address space with a new
    /// main thread (same pid). Subsystems prepare the new run first
    /// ([`Subsystem::run_starting`]: e.g. its root file system is put back
    /// as set up, so what a run wrote there isn't the next one's input).
    /// Callable from a handler, also one of this program's own (the calling
    /// thread then doesn't continue). It doesn't wait for the program's
    /// inputs: the scheduler starts programs only once they're current
    /// (a node's `advance`), and so should other callers.
    pub fn restart(&self) {
        let (index, pid) = {
            let s = self.state();
            (s.index, s.pid)
        };
        let me: &'static Program = get().programs.get(index).expect("not one of this kernel's programs");
        // Ends the run that is going on; one that exited already ended.
        if self.is_running() {
            end_program(me);
        }
        me.state().cwd = &[]; // a run starts at the root
        for sub in hooks(me) {
            sub.run_starting(me);
        }
        me.launch(index, pid);
    }

    /// Loads the binary into a fresh address space and starts its main
    /// thread (tid `pid`); then back to the caller's address space.
    fn launch(&'static self, index: usize, pid: u64) {
        let caller = try_current_program().map(|p| p.state().index);
        {
            let mut s = self.state();
            if s.space != usize::MAX {
                crate::mmu::free_space(s.space);
            }
            s.space = crate::mmu::new_space();
            s.life = Life::Running;
            s.modules = crate::process::Modules::new();
        }
        let Some(elf) = self.template().binary_for(self) else {
            self.abort("its binary isn't in its files");
            return;
        };
        switch_program(index);
        let frame = crate::process::load_program(self, &elf);
        crate::thread::spawn_main(frame, index, pid);
        // Back to the caller's address space, if it was another program.
        if let Some(c) = caller.filter(|&c| c != index && get().programs.get(c).is_some_and(|p| p.try_state().is_some_and(|s| s.life == Life::Running && !s.released))) {
            switch_program(c);
        }
    }

    /// Memory for a program of `template`, fresh, without an image yet
    /// (a harness program gets its own, a spawned one `take_image`'s).
    ///
    /// # Safety
    /// Only while no other code uses the kernel (one CPU).
    unsafe fn alloc(template: &'static Template) -> &'static Program {
        // From the page allocator, so the heap stays out of kernels that
        // don't use it. Never freed (released ones are reused); every
        // field is written before use.
        unsafe {
            let p = alloc_frames::<Program>("a program");
            ProgramState::init(addr_of_mut!((*p).state.value) as *mut ProgramState);
            addr_of_mut!((*p).state.in_use).write(Cell::new(false));
            addr_of_mut!((*p).template).write(Cell::new(template));
            &*p
        }
    }

    /// Gives back a process made by [`Template::spawn`] once it has exited
    /// (and its status was read): its address space goes, its image
    /// (syscall table, subsystem instances) goes back to its template's
    /// pool, and its memory and slot are reused by the next spawn. Don't
    /// use the handle after this.
    pub fn release(&'static self) {
        let space = {
            let mut s = self.state();
            assert!(s.spawned && !s.released, "release: only a process from Template::spawn, once");
            assert!(matches!(s.life, Life::Ended(_)), "release: the process hasn't exited");
            s.released = true;
            s.argv = &[];
            s.envp = None;
            s.cwd = &[];
            // SAFETY: not used again: a reused process gets a new one.
            unsafe { core::mem::ManuallyDrop::drop(&mut s.owned) };
            s.owned = core::mem::ManuallyDrop::new(Owned::default());
            let space = core::mem::replace(&mut s.space, usize::MAX);
            (!core::mem::take(&mut s.shares_space)).then_some(space)
        };
        self.let_go_of_image(self.template());
        if let Some(space) = space {
            crate::mmu::free_space(space);
        }
        get().free.grow(self);
    }

    /// [`release`](Self::release)s it once the kernel is next idle: for a
    /// process that just exited, from its own exit's hooks
    /// ([`Subsystem::program_exited`]), which still use it meanwhile.
    pub fn release_when_idle(&'static self) {
        assert!(matches!(self.state().life, Life::Ended(_)), "release_when_idle: the process hasn't exited");
        get().releasing.grow(self);
        // A hook only kernels that release this way link (`release` uses
        // the heap).
        at_idle(|| {
            while let Some(p) = get().releasing.pop() {
                p.release();
            }
        });
    }

    /// Gives its image back (released, or `execve`d to another): its
    /// instances let go of what they hold, and it goes to `template`'s
    /// pool (one made at run time).
    fn let_go_of_image(&self, template: &'static Template) {
        let image = core::mem::replace(&mut self.state().image, core::ptr::null_mut());
        // SAFETY: the image was this process's, and no one else's.
        let img = unsafe { &mut *image };
        for sub in img.own.as_slice().to_vec() {
            sub.released();
        }
        if img.pooled {
            template.state().pool.grow(image);
        }
    }

    /// Gives it an image of `template`: one from the pool (its instances
    /// take on this process: [`Subsystem::attached`]), else a new one that
    /// `set_up` fills (syscall table, subsystem instances).
    fn take_image(&'static self, template: &'static Template, set_up_image: impl FnOnce(&'static Program)) {
        let pooled = template.state().pool.pop();
        match pooled {
            Some(image) => {
                self.state().image = image;
                // SAFETY: from the pool: no process has it.
                let own = unsafe { (*image).own.as_slice().to_vec() };
                for sub in own {
                    sub.attached(self);
                }
            }
            None => {
                self.state().image = Image::alloc(true);
                set_up(set_up_image, self);
            }
        }
    }

    /// Sets the arguments of its next start (e.g. a tool run with
    /// different arguments each time): copied, its own until replaced.
    pub fn set_argv(&self, argv: &[&str]) -> &Self {
        let (strings, list) = Strings::of(argv);
        let mut s = self.state();
        s.argv = list;
        s.owned.argv = strings; // the old copy goes
        self
    }


    /// Passes each node it needs to `each`: the values it mounts (its
    /// subsystems say, [`Subsystem::inputs`]). A producer's inputs are its
    /// program's.
    pub fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for s in hooks(self) {
            s.inputs(self, each);
        }
    }

    /// True while the program has never started (or was put back to wait,
    /// [`rerun`](Self::rerun)): nothing needed it yet, or what it needs
    /// isn't there ([`inputs`](Self::inputs)).
    fn is_waiting(&self) -> bool {
        self.state().life == Life::Waiting
    }

    /// Runs an ended program again through the graph: it waits until it's
    /// needed and what it needs is current, as before its first start (a
    /// client to run again once its server is back up). Ends a run going
    /// on first.
    pub fn rerun(&'static self) {
        if self.is_running() {
            end_program(self);
        }
        self.state().life = Life::Waiting;
    }

    /// Starts a waiting program (the scheduler, when a goal needs it);
    /// does nothing if it has started already.
    fn start(&self) {
        if self.is_waiting() {
            crate::klog!("[{}] starting", self.name());
            self.restart();
        }
    }

    /// How its last run ended, if it did (and it wasn't started again
    /// since): it exited, or the kernel aborted it. `None` while it runs
    /// or waits to start.
    pub fn ended(&self) -> Option<Ended> {
        match self.state().life {
            Life::Ended(e) => Some(e),
            Life::Waiting | Life::Running => None,
        }
    }

    /// True if it was made at run time (a process another program started:
    /// fork, `posix_spawn`; or kernel code: [`Template::spawn`]).
    pub fn is_spawned(&self) -> bool {
        self.state().spawned
    }

    /// True while a run goes on: started, and not exited or aborted.
    pub fn is_running(&self) -> bool {
        self.state().life == Life::Running
    }

    /// Ends the run going on without an exit status, because the kernel
    /// couldn't give it an input it asked for (a download failed, RAM ran
    /// out): anything after that would be a result of the failure, not of
    /// its inputs. Also when whoever started it no longer wants its result
    /// (a tool's run cancelling an execution whose inputs changed). Its
    /// threads end and subsystems let go of what it held, as at an exit;
    /// `ended()` says why. A tool's run executes again after a backoff; a
    /// program whose status is the exit code makes the kernel exit with
    /// [`EXIT_ABORTED`]. Callable from a handler (also
    /// one of its own: the calling thread doesn't continue), a subsystem
    /// or a node. Does nothing if no run goes on.
    /// `why` is a fixed text (details go to the kernel log): the run's
    /// record keeps it for as long as it's kept.
    pub fn abort(&'static self, why: &'static str) {
        if !self.is_running() {
            return;
        }
        crate::klog!("[{}] run aborted: {why}", self.name());
        self.state().life = Life::Ended(Ended::Aborted(why));
        end_program(self);
    }

    /// The program's name in reports (`[npm] ...`): its template's, set
    /// with [`named`](Self::named), else `argv[0]` without its directory.
    pub fn name(&self) -> &'static str {
        // Used in reports (also inside a panic): never panics itself.
        self.template.get().name()
    }

    /// `argv[0]` without its directory (the binary's file name, for code
    /// addresses in reports).
    pub(crate) fn binary_name(&self) -> &'static str {
        let a0 = self.try_state().and_then(|s| s.argv.first().copied()).unwrap_or("?");
        a0.rsplit('/').next().unwrap_or(a0)
    }
}

/// Index of the program whose code runs (or ran last); set at start and by
/// thread switches.
static mut CURRENT: usize = 0;

/// The program the calling thread belongs to.
#[doc(hidden)]
pub fn current_program() -> &'static Program {
    get().programs.get(unsafe { CURRENT }).expect("no program is running")
}

/// The current program, if any has been added.
#[doc(hidden)]
pub fn try_current_program() -> Option<&'static Program> {
    get().programs.get(unsafe { CURRENT })
}

/// The programs, in the order they were added.
pub(crate) fn programs() -> impl Iterator<Item = &'static Program> {
    get().programs.as_slice().iter().copied().filter(|p| p.try_state().is_none_or(|s| !s.released))
}

/// The templates, in the order they were made.
pub(crate) fn templates() -> impl Iterator<Item = &'static Template> {
    get().templates.as_slice().iter().copied()
}

/// True if the kernel runs more than one program: reports then name them.
pub(crate) fn several_programs() -> bool {
    get().programs.len > 1
}

/// Switches to program `index`: its address space, and what
/// [`current_program`] returns. Called at start and by thread switches.
pub(crate) fn switch_program(index: usize) {
    let p = get().programs.get(index).expect("no such program");
    unsafe { CURRENT = index };
    crate::mmu::switch_space(p.state().space);
}

/// `"[name] "` for report lines about program `index` when several
/// programs run, else `""`.
pub(crate) struct LabelOf(pub usize);

impl core::fmt::Display for LabelOf {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match get().programs.get(self.0) {
            Some(p) if several_programs() => write!(f, "[{}] ", p.name()),
            _ => Ok(()),
        }
    }
}

/// `"[name] "` for report lines when several programs run, else `""`.
#[doc(hidden)]
pub struct Label;

impl core::fmt::Display for Label {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        if several_programs() { write!(f, "[{}] ", current_program().name()) } else { Ok(()) }
    }
}

/// The name of the program that ran last, for reports about the kernel
/// itself (`none` before any program was added).
pub(crate) struct LastProgram;

impl core::fmt::Display for LastProgram {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match try_current_program() {
            Some(p) => f.write_str(p.name()),
            None => f.write_str("none"),
        }
    }
}

/// The calling program ends with `status` (`exit_group`, or its last thread
/// exited): its threads are gone, and subsystems let go of what it held (its
/// descriptors close, so a pipe it wrote to reaches end of file). Whether
/// the kernel then exits is decided by the scheduler, when no thread can
/// run (`thread::pick`): with its exit code ([`Kernel::exit_code`]).
#[doc(hidden)]
pub fn end_current_program(status: u32) {
    let p = current_program();
    crate::klog!("{}program exited with code {status}", Label);
    p.state().life = Life::Ended(Ended::Exited(status));
    end_program(p);
}

/// The calling program wrote `bytes` to the console: tells the
/// subsystems ([`Subsystem::program_wrote`]). Called by the console
/// handlers (`purebin_posix::console`, `purebin_posix::fd`'s stdout and
/// stderr), not for the kernel's own log.
pub fn wrote_to_console(bytes: &[u8]) {
    if let Some(p) = try_current_program()
        && !bytes.is_empty()
    {
        for s in hooks(p) {
            s.program_wrote(p, bytes);
        }
    }
}

/// Ends `p`'s run: its threads, then what subsystems hold for it.
fn end_program(p: &'static Program) {
    let index = p.state().index;
    crate::thread::end_program(index);
    for s in hooks(p) {
        s.program_exited(p);
    }
}

/// The subsystems whose hooks a program's start and end reach: the ones
/// made for it ([`Template::spawn`]), then the registered ones.
pub(crate) fn hooks(p: &Program) -> impl Iterator<Item = &'static dyn Subsystem> {
    let own: &[&'static dyn Subsystem] = match p.try_state() {
        // SAFETY: an image's table changes only while it's set up, never
        // while its hooks run.
        Some(s) if !s.image.is_null() => unsafe { core::slice::from_raw_parts((*s.image).own.as_slice().as_ptr(), (*s.image).own.len) },
        _ => &[],
    };
    own.iter().copied().chain(subsystems())
}

/// Panics at boot if the harness made programs but named nothing to
/// compute: no exit code ([`Kernel::exit_code`]), no goal
/// ([`Kernel::serve`], [`goal`]), so nothing would ever run.
pub(crate) fn check_goals() {
    let k = get();
    assert!(
        k.setup_programs == 0 || k.goals.len > 0,
        "no goal: say what to compute, e.g. k.exit_code(p) for a program's exit status"
    );
}

/// The kernel's exit status once nothing can run any more: its exit code
/// ([`Kernel::exit_code`]; `None`: not known, a program never ran); 0
/// without one.
pub(crate) fn final_status() -> Option<u32> {
    get().result.map_or(Some(0), |c| c.status())
}


/// A program's exit code when its run was aborted ([`Program::abort`])
/// and nothing started it again: the kernel's, if its exit code comes
/// from that program.
pub const EXIT_ABORTED: u32 = 104;

/// The names of the programs still waiting to start, for reports.
pub(crate) struct Waiting;

impl core::fmt::Display for Waiting {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let mut first = true;
        for p in programs().filter(|p| p.is_waiting()) {
            write!(f, "{}{}", if first { "" } else { ", " }, p.name())?;
            first = false;
        }
        Ok(())
    }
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

/// Registers several syscalls of program `p`, one line each (`nr::`
/// implied); the same as a `p.syscall(...)` per line:
///
/// ```ignore
/// purebin::syscalls!(p, {
///     READ       => fds.read(),
///     MPROTECT   => sys::ignore,        // Shortcut: all pages stay RWX
///     EXIT_GROUP => sys::process::exit,
/// });
/// ```
///
/// Helpers that register several handlers stay plain functions taking
/// `p` (`sockets.register(p)`): a table type with `replace`/`extend` was
/// tried and dropped.
#[macro_export]
macro_rules! syscalls {
    ($p:expr, { $($name:ident => $handler:expr),* $(,)? }) => {{
        let p: &$crate::Program = $p;
        $( p.syscall($crate::nr::$name, $handler); )*
    }};
}

/// `handler` as a table entry: its captured bytes, the function that calls
/// it, its name.
fn registered<F: HandlerFn>(handler: F) -> Registered {
    const {
        assert!(
            core::mem::size_of::<F>() <= HANDLER_DATA && core::mem::align_of::<F>() <= 8,
            "a syscall handler may capture at most 16 bytes (e.g. two &'static references)"
        )
    };
    let mut data = [0usize; HANDLER_DATA / 8];
    // SAFETY: `F` fits (checked above), and `trampoline::<F>` reads it back as `F`.
    unsafe { core::ptr::write(data.as_mut_ptr() as *mut F, handler) };
    Registered { call: trampoline::<F>, data, name: core::any::type_name::<F>() }
}

/// How a subsystem instance (e.g. `sys::fs::Files`) takes part in work
/// outside syscalls. The core knows subsystems only through this; every
/// method has a default that does nothing. Register with
/// [`register_subsystem`].
pub trait Subsystem {
    /// The contents of the file at `path`, if this subsystem has it. The
    /// ELF loader finds a program's dynamic loader (`PT_INTERP`) this way.
    fn file(&self, _path: &[u8]) -> Option<crate::Bytes> {
        None
    }
    /// Extra lines at the end of the syscall summary.
    fn summary(&self) {}
    /// At exit, after the summary (e.g. send files to the host).
    fn at_exit(&self) {}
    /// A program exited: let go of what it held (e.g. close its descriptors).
    fn program_exited(&self, _program: &'static Program) {}
    /// This instance, made for one process's image
    /// ([`register_subsystem_for`]), is let go: the process's image was
    /// replaced (`execve`; after the new image's start, so its instances
    /// could inherit from this one) or the process was released
    /// ([`Program::release`]). Let go of what it holds: the image waits in
    /// its template's pool for another process. Not an exit: an
    /// `execve`'s process and run go on.
    fn released(&self) {}
    /// This instance's image, set up for an earlier process of its
    /// template, now belongs to `program` (a new process, or one after
    /// `execve`): take it on as if made for it (its process, a fresh
    /// run's state). Called before the process starts.
    fn attached(&self, _program: &'static Program) {}
    /// Passes to `each` the nodes `program` needs (one of this
    /// instance's processes): its inputs in the graph. `Files` answers
    /// with the values the program mounted.
    fn inputs(&self, _program: &Program, _each: &mut dyn FnMut(&'static dyn Node)) {}
    /// A program is about to start a run of its own (the first, or again:
    /// [`Program::restart`]). Its
    /// last run has ended, its binary isn't loaded yet. Not for a spawned
    /// process or an `execve` (the same run goes on). E.g. its root file
    /// system is put back as set up.
    fn run_starting(&self, _program: &'static Program) {}
    /// `program` wrote `bytes` to the console (its stdout or stderr):
    /// its terminal output ([`wrote_to_console`]).
    fn program_wrote(&self, _program: &'static Program, _bytes: &[u8]) {}
    /// No thread can run (all blocked, or no program running): act now if
    /// there is something to do that isn't a node's (e.g. unpack a fetched
    /// store path; programs are started by nodes). True if it did. Called again every [`IDLE_POLL_NS`] while
    /// the CPU stays idle; subsystems are asked in registration order, and
    /// the first that acts ends the round.
    fn idle(&self) -> bool {
        false
    }
    /// True if work may still come from outside the kernel while nothing
    /// runs (a connection to a port reachable from the host, a change in a
    /// watched host directory, an answer the subsystem waits for), so the
    /// kernel keeps polling devices and asking [`idle`](Self::idle) instead
    /// of exiting or reporting a deadlock. A thread waiting for the host says so
    /// itself ([`Ctx::block_for_host`](crate::Ctx::block_for_host)).
    fn keeps_alive(&self) -> bool {
        false
    }
    /// Check devices (e.g. a network card for received packets). Called
    /// whenever no thread can run, and continually while the CPU waits
    /// (there are no interrupts). True if it woke a thread.
    fn poll(&self) -> bool {
        false
    }
}

/// Polls the subsystems' devices (see [`Subsystem::poll`]). True if one
/// woke a thread.
pub(crate) fn poll_devices() -> bool {
    LAST_DEVICE_POLL.store(crate::clock::uptime_ns(), core::sync::atomic::Ordering::Relaxed);
    subsystems().fold(false, |woke, s| s.poll() | woke)
}

/// When devices were last polled (ns since boot).
static LAST_DEVICE_POLL: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// How often devices are polled while threads keep running (see
/// [`poll_devices_if_due`]).
const BUSY_POLL_NS: u64 = 1_000_000;

/// Polls devices if they weren't for [`BUSY_POLL_NS`]: called after every
/// syscall, so a program that polls in a loop (a socket that is always
/// writable) doesn't keep its own packets out.
pub(crate) fn poll_devices_if_due() {
    let now = crate::clock::uptime_ns();
    if now >= LAST_DEVICE_POLL.load(core::sync::atomic::Ordering::Relaxed) + BUSY_POLL_NS {
        poll_devices();
    }
}

/// A node of the graph the scheduler evaluates: a value (an output, a
/// tool's run, a map's tree, a checkout, a store path) or a program. Programs wait for
/// nodes before each start ([`Program::inputs`], and the values they
/// mount); goals pull what they need through them.
///
/// The model is a lazy language's. *Leaves* change only from outside (a
/// harness's edits, the host, a fetch); *results* are functions of their
/// inputs (a tool's run, a map). **Evaluation pulls**: a goal (the
/// kernel's exit code, [`Kernel::exit_code`]; a served program,
/// [`Kernel::serve`]; a node, [`goal`]) needs what it mounts or waits for,
/// and what no goal reaches is never evaluated (an unused map doesn't
/// run, an unmounted store path isn't fetched: `programs/lazy`).
/// **Changes only invalidate**: what changes is a variable holding
/// immutable trees, and a run is out of date when a variable it read
/// holds another tree *and* re-reading what it saw finds a difference; checked on demand, as Salsa does with
/// revisions, not by marks pushed along reverse edges (that stays pull
/// based). **Early cutoff** comes from reads comparing contents: a result
/// recomputed to the same bytes changes nothing a consumer read.
/// **Effects stay at the edges**: a server, a program that prints, the
/// fetchers are goals or behind leaves, never values a run depends on; a
/// value's function is a tool's run, pure enough exactly when it's
/// cacheable.
pub trait Node {
    /// Its value is there and up to date: a program waiting for it may
    /// start, a node needing it may advance. E.g. a repository's checkout
    /// once it is done (`purebin_git`).
    fn current(&self) -> bool;
    /// What must be current before it can advance (its inputs): each
    /// passed to `each`.
    fn inputs(&self, _each: &mut dyn FnMut(&'static dyn Node)) {}
    /// It's needed (a goal reaches it), its inputs are current and it
    /// isn't: make progress (fetch, decide, run the producer), and say
    /// what happened ([`Step`]). Called again on each pass until it's
    /// current.
    fn advance(&self) -> Step {
        Step::Waits
    }
    /// Why it won't become current without a change of its inputs (a
    /// failure: a run's output after it failed), told to `report`; nothing
    /// if it will, or is. The kernel names these when it can't go on
    /// (exit code [`EXIT_BEHIND_FAILURE`](crate::thread::EXIT_BEHIND_FAILURE)).
    fn failed(&self, _report: &mut dyn FnMut(core::fmt::Arguments)) {}
}

/// What a node's [`advance`](Node::advance) did.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Step {
    /// Something changed (a run started or ended, a decision, a result):
    /// the scheduler looks at the graph again.
    Moved,
    /// Nothing to do now: it waits for a thread (its program running) or
    /// another node.
    Waits,
    /// Nothing to do now: it waits for something outside the kernel (the
    /// network, a DNS answer, the host), so the kernel stays up while
    /// nothing else moves instead of reporting a deadlock.
    WaitsOutside,
}

/// A program as a value of the graph: current once it has started (a
/// goal's run is wanted once; `rerun` puts it back to wait), its inputs what it
/// waits for, advanced by starting it.
impl Node for Program {
    fn current(&self) -> bool {
        !self.is_waiting()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        Program::inputs(self, each);
    }
    fn advance(&self) -> Step {
        self.start();
        Step::Moved
    }
}

/// Makes `node` a goal: it's kept current whatever the exit code needs.
/// For library nodes that must stay current on their own: the
/// downloads and git, which serve whoever asks. Harnesses name their goals with [`Kernel::exit_code`] and
/// [`Kernel::serve`].
pub fn goal(node: &'static dyn Node) {
    get().goals.grow(node);
}

/// The nodes the goals need, each once, inputs before what needs them: a
/// table from the page allocator (no heap: every kernel runs the
/// scheduler), as long as the graph is, kept in the kernel between passes
/// so a pass doesn't allocate.
struct Needed(Table<&'static dyn Node>);

impl Needed {
    /// Every node the goals reach, from the goals in the order they were
    /// named.
    fn walk() -> Needed {
        let mut table = core::mem::replace(&mut get().needed, Table::new());
        table.len = 0;
        let mut n = Needed(table);
        for g in get().goals.as_slice() {
            n.visit(*g);
        }
        n
    }

    fn has(&self, node: &dyn Node) -> bool {
        self.0.as_slice().iter().any(|m| core::ptr::addr_eq(*m as *const dyn Node, node as *const dyn Node))
    }

    fn visit(&mut self, node: &'static dyn Node) {
        if self.has(node) {
            return;
        }
        // Marked before its inputs (a cycle ends here), placed after them.
        let at = self.0.grow(node);
        node.inputs(&mut |i| self.visit(i));
        self.0.as_mut_slice()[at..].rotate_left(1);
    }

    fn iter(&self) -> impl Iterator<Item = &'static dyn Node> + '_ {
        self.0.as_slice().iter().copied()
    }
}

/// Its table goes back to the kernel for the next pass.
impl Drop for Needed {
    fn drop(&mut self) {
        get().needed = core::mem::replace(&mut self.0, Table::new());
    }
}

/// Tells `each` why each node the goals need failed ([`Node::failed`]):
/// what keeps the goals from being reached.
pub(crate) fn failures(each: &mut dyn FnMut(core::fmt::Arguments)) {
    let needed = Needed::walk();
    for node in needed.iter() {
        node.failed(each);
    }
}

/// True if every input of `node` is current.
fn inputs_current(node: &dyn Node) -> bool {
    let mut all = true;
    node.inputs(&mut |i| all &= i.current());
    all
}

/// One step of the scheduler: the first needed node (inputs first) that
/// isn't current while its inputs are and makes progress (a goal program
/// starts, a run executes or is answered from the cache). One step at a
/// time: what it did (a run stored, a tree published) is there for the
/// next decision (two runs with the same key: the second is the first's
/// cache hit). True if something was done.
fn schedule() -> bool {
    let needed = Needed::walk();
    let mut outside = false;
    let moved = needed.iter().filter(|node| !node.current() && inputs_current(*node)).any(|node| match node.advance() {
        Step::Moved => true,
        Step::Waits => false,
        Step::WaitsOutside => {
            outside = true;
            false
        }
    });
    // A pass that moved nothing asked every node that could move.
    if !moved {
        WAITS_OUTSIDE.store(outside, core::sync::atomic::Ordering::Relaxed);
    }
    moved
}

/// How often idle subsystems are asked again while the CPU has nothing to do.
pub const IDLE_POLL_NS: u64 = 100_000_000;

/// While no thread can run: one step of the scheduler (which starts every
/// program), else asks the subsystems to act (see [`Subsystem::idle`]),
/// else, the exit code being known, exits with it. True if something was
/// done.
pub(crate) fn idle() -> bool {
    // SAFETY: one CPU; hooks are only added, never removed.
    for hook in unsafe { (*addr_of!(IDLE_HOOKS)).iter().flatten() } {
        hook();
    }
    schedule() || subsystems().any(|s| s.idle()) || exit_code_known()
}

/// Code run whenever the kernel is idle (see [`at_idle`]).
static mut IDLE_HOOKS: [Option<fn()>; 4] = [None; 4];

/// Runs `hook` whenever no thread can run, before the scheduler's step:
/// nothing is in flight then (no handler, no node advancing), so what it
/// frees can't be in use (e.g. views of trees replaced meanwhile, which a
/// handler may still have been reading). Once per hook; at most four.
pub fn at_idle(hook: fn()) {
    // SAFETY: one CPU, and the kernel never runs concurrently with itself.
    let hooks = unsafe { &mut *addr_of_mut!(IDLE_HOOKS) };
    if hooks.iter().flatten().any(|h| core::ptr::fn_addr_eq(*h, hook)) {
        return;
    }
    *hooks.iter_mut().find(|h| h.is_none()).expect("at_idle: at most four hooks") = Some(hook);
}

/// The exit code is known and nothing more can happen: the kernel's output
/// is there, so it exits with it, whatever else still runs or watches (a
/// server, a run watching its inputs).
fn exit_code_known() -> bool {
    match get().result.and_then(|c| c.status()) {
        Some(code) => crate::exit(code),
        None => false,
    }
}

/// True if a subsystem keeps the kernel running (see
/// [`Subsystem::keeps_alive`]), or a needed node waits for something
/// outside (the last scheduler pass that moved nothing:
/// [`Step::WaitsOutside`]).
pub(crate) fn kept_alive() -> bool {
    subsystems().any(|s| s.keeps_alive()) || WAITS_OUTSIDE.load(core::sync::atomic::Ordering::Relaxed)
}

/// A node said [`Step::WaitsOutside`] in the last scheduler pass that
/// moved nothing.
static WAITS_OUTSIDE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Makes `s` one of `p`'s own subsystem instances (its `Fds`, its
/// `Files`): only `p`'s hooks reach it, and it goes with a process
/// ([`Program::release`]). Subsystems for one program do this when they
/// are created.
pub fn register_subsystem_for(p: &'static Program, s: &'static dyn Subsystem) {
    p.state().image().own.grow(s);
}

/// Every subsystem instance: the registered ones, then each program's own
/// (for the summary and the exit).
pub(crate) fn all_subsystems() -> impl Iterator<Item = &'static dyn Subsystem> {
    subsystems().chain(programs().flat_map(|p| hooks(p).take(p.try_state().filter(|s| !s.image.is_null()).map_or(0, |s| unsafe { (*s.image).own.len }))))
}

/// Lets the core call `s` (see [`Subsystem`]). Subsystems do this when
/// they are created.
pub fn register_subsystem(s: &'static dyn Subsystem) {
    let k = get();
    // SAFETY: one CPU, and the kernel never runs concurrently with itself.
    match unsafe { SETTING_UP } {
        Some(p) if k.subsystems.frozen => {
            p.state().image().own.grow(s);
        }
        _ => {
            k.subsystems.push(s, "subsystems");
        }
    }
}

/// The process [`Template::spawn`] sets up: subsystem instances made now
/// are its own.
static mut SETTING_UP: Option<&'static Program> = None;

/// The process being set up at run time (a spawn, a fork child, an
/// `execve`), if any: subsystems made now belong to it.
#[doc(hidden)]
pub fn setting_up() -> Option<&'static Program> {
    // SAFETY: one CPU; only written around setup calls.
    unsafe { SETTING_UP }
}

/// Runs `setup` for process `p` made at run time: subsystem instances
/// made meanwhile are `p`'s own ([`register_subsystem`]).
fn set_up(setup: impl FnOnce(&'static Program), p: &'static Program) {
    // SAFETY: one CPU; setups don't nest (they only configure).
    unsafe { SETTING_UP = Some(p) };
    setup(p);
    unsafe { SETTING_UP = None };
}

impl Template {
    /// Makes a process of this template with `argv` and starts it. Its
    /// image (syscall table and subsystem instances) is one an earlier
    /// process of the template let go of, or, if there's none, a new one
    /// `set_up_image` fills: it registers the syscall table
    /// (`p.syscall(...)`), and the subsystem instances it makes meanwhile
    /// (its `Fds`, its `Files`) are the image's: the process's hooks reach
    /// them. `start` runs either way, before the process starts (e.g. its
    /// descriptors become a copy of its parent's). For kernel code (e.g.
    /// `purebin_map`), after setup; read how it ended
    /// ([`ended`](Program::ended)), then [`release`](Program::release) it.
    pub fn spawn(&'static self, argv: &[&str], set_up_image: impl FnOnce(&'static Program), start: impl FnOnce(&'static Program)) -> &'static Program {
        let (p, index, pid) = self.new_process(argv);
        p.take_image(self, set_up_image);
        start(p);
        p.launch(index, pid);
        p
    }

    /// A process of this template (fresh, or a released one reused), not
    /// started: the process, its index and pid.
    fn new_process(&'static self, argv: &[&str]) -> (&'static Program, usize, u64) {
        let k = get();
        let (p, index) = match k.free.pop() {
            Some(p) => {
                let index = p.state().index;
                // SAFETY: a released program: nothing uses its state now.
                unsafe { ProgramState::init(p.state.value.get()) };
                p.template.set(self);
                (p, index)
            }
            None => {
                // SAFETY: one CPU, the kernel never runs concurrently with itself.
                let p = unsafe { Program::alloc(self) };
                (p, k.programs.grow(p))
            }
        };
        let pid = crate::thread::new_tid();
        {
            let mut s = p.state();
            let (strings, list) = Strings::of(argv);
            s.argv = list;
            s.owned.argv = strings;
            s.index = index;
            s.pid = pid;
            s.spawned = true;
            s.space = usize::MAX;
        }
        (p, index, pid)
    }
}

impl Program {
    /// A child process that runs in this program's address space, as a
    /// thread would (`clone` with `CLONE_VM | CLONE_VFORK`), until it
    /// [`exec`](Self::exec)s or exits: same template, a thread starting
    /// with `frame` and the caller's FP/SIMD registers and TLS. Its image
    /// as in [`Template::spawn`] (`set_up_image` if the pool has none,
    /// `start` either way). Called from a handler of this program; release
    /// the child once it exited.
    pub fn fork_vm(&'static self, frame: crate::trap::TrapFrame, set_up_image: impl FnOnce(&'static Program), start: impl FnOnce(&'static Program)) -> &'static Program {
        self.child(frame, false, set_up_image, start)
    }

    /// A child process with a copy of this one's memory (`fork`): as
    /// [`fork_vm`](Self::fork_vm), but in its own address space
    /// ([`mmu::copy_space`](crate::mmu::copy_space): private pages copied
    /// at once), and the caller doesn't wait. Release it once it exited.
    pub fn fork(&'static self, frame: crate::trap::TrapFrame, set_up_image: impl FnOnce(&'static Program), start: impl FnOnce(&'static Program)) -> &'static Program {
        self.child(frame, true, set_up_image, start)
    }

    fn child(&'static self, frame: crate::trap::TrapFrame, copy: bool, set_up_image: impl FnOnce(&'static Program), start: impl FnOnce(&'static Program)) -> &'static Program {
        let (argv, info, space, envp, cwd) = {
            let s = self.state();
            (s.argv, s.process, s.space, s.envp, s.cwd)
        };
        // Its own copies: the parent may exec or go while it runs.
        let (child, index, pid) = self.template().new_process(argv);
        let space = if copy { crate::mmu::copy_space(space) } else { space };
        {
            let mut s = child.state();
            s.process = info;
            s.space = space;
            s.shares_space = !copy;
            if let Some(envp) = envp {
                let (strings, list) = Strings::of(envp);
                s.envp = Some(list);
                s.owned.envp = strings;
            }
            s.owned.cwd = cwd.into();
            // SAFETY: owned by the child's state, as `Strings::of`.
            s.cwd = unsafe { &*(&*s.owned.cwd as *const [u8]) };
        }
        if copy {
            let modules = self.state().modules.clone();
            child.state().modules = modules;
        }
        child.take_image(self.template(), set_up_image);
        start(child);
        crate::thread::spawn_into(index, pid, frame);
        child
    }

    /// Replaces the image of the calling program (`execve`): its threads
    /// end, it gets `template` (binary, name, counters), `argv` and `envp`,
    /// a fresh address space, and an image of `template` as in
    /// [`Template::spawn`] (`set_up_image` if the pool has none, `start`
    /// either way). The old image's instances are let go of after `start`
    /// (they're no longer reached by its hooks; `start` may take from
    /// them), and the image goes back to its template's pool. Same pid.
    /// Called from one of its own handlers (the calling thread doesn't
    /// continue).
    pub fn exec(&'static self, template: &'static Template, argv: &[&str], envp: &[&str], set_up_image: impl FnOnce(&'static Program), start: impl FnOnce(&'static Program)) {
        let (index, pid) = {
            let s = self.state();
            (s.index, s.pid)
        };
        crate::thread::end_program(index);
        let old_template = self.template();
        let old = {
            let mut s = self.state();
            let (argv_strings, argv) = Strings::of(argv);
            let (envp_strings, envp) = Strings::of(envp);
            s.argv = argv;
            s.envp = Some(envp);
            s.owned.argv = argv_strings; // the old image's go
            s.owned.envp = envp_strings;
            if core::mem::take(&mut s.shares_space) {
                s.space = usize::MAX; // the parent's: not freed
            }
            core::mem::replace(&mut s.image, core::ptr::null_mut())
        };
        self.template.set(template);
        self.take_image(template, set_up_image);
        start(self);
        // The old image's instances go, once the new ones took what they
        // inherit (descriptors without `O_CLOEXEC`).
        let new = core::mem::replace(&mut self.state().image, old);
        self.let_go_of_image(old_template);
        self.state().image = new;
        self.launch(index, pid);
    }

    /// Writes `value` at `addr` in its memory (`CLONE_CHILD_SETTID`);
    /// false if that isn't mapped.
    #[doc(hidden)]
    pub fn write_user_u32(&self, addr: u64, value: u32) -> bool {
        let space = self.state().space;
        crate::mmu::write_user_u32(space, addr as usize, value)
    }

    /// Its process id.
    pub fn pid(&self) -> u64 {
        self.state().pid
    }

    /// Its arguments (as of its last start or exec). Copied ones (a
    /// spawn's, an exec's, [`set_argv`](Self::set_argv)'s) are its own:
    /// use them before it's released, execs or gets new ones.
    pub fn argv(&self) -> &'static [&'static str] {
        self.state().argv
    }

    /// Its environment: the one `execve` gave it, else its template's.
    pub fn environment(&self) -> &'static [&'static str] {
        let own = self.state().envp;
        own.unwrap_or_else(|| self.template().environment())
    }

    /// Its working directory, without the leading `/` (empty: the root).
    /// `files.chdir()` sets it; a run starts at the root, a child in its
    /// parent's, an `execve` keeps it.
    pub fn cwd(&self) -> &'static [u8] {
        self.state().cwd
    }

    /// Sets its working directory (see [`cwd`](Self::cwd)): copied, its
    /// own until replaced.
    pub fn set_cwd(&self, cwd: &[u8]) {
        let mut s = self.state();
        s.owned.cwd = cwd.into();
        // SAFETY: owned by its state until replaced or released (as
        // `Strings::of`).
        s.cwd = unsafe { &*(&*s.owned.cwd as *const [u8]) };
    }
}

/// The registered subsystem instances.
pub(crate) fn subsystems() -> impl Iterator<Item = &'static dyn Subsystem> {
    get().subsystems.as_slice().iter().copied()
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
