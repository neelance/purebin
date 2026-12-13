//! [`Process`], the current process, and processes made at run time
//! (spawn, fork, `execve`). The ELF and dynamic loaders and the initial
//! stack are in the private `load`; its constants and [`ProcessInfo`] are
//! here.

use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr::addr_of_mut;
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize};
use core::{fmt, mem, ptr};

use crate::domain::{self, Domain};
use crate::goals::at_idle;
use crate::kernel::{alloc_frames, get};
use crate::lock::Lock;
use crate::program::{Image, Program};
use crate::subsystem::{hooks, set_up};
use crate::syscall::{HandlerFn, Parked, registered};
use crate::thread::Saved;
use crate::trap::TrapFrame;
use crate::{cores, mmu, nr, thread};

mod load;
pub use load::{
    Addr, BRK_MAX, INTERP_BASE, MMAP_BASE, PID, PIE_BASE, ProcessInfo, STACK_TOP, add_module,
};
pub(crate) use load::{Modules, load_program};

/// A value behind a borrow flag. [`StateRef`] gives exclusive access; a
/// second borrow at once panics, or with `try_borrow` gives `None`. The
/// value is also behind a lock (a process's domain's, or the kernel lock),
/// which the borrow holds or the caller does: the flag catches what the
/// lock doesn't, a second borrow on the same core.
pub(crate) struct Guarded<T> {
    pub(crate) value: UnsafeCell<T>,
    pub(crate) in_use: AtomicBool,
}

// SAFETY: the value is reached only through a borrow that holds its lock
// and its in-use flag (`borrow`), so by one core at a time. With this,
// what holds a `Guarded` is `Sync` only if its other fields are: a
// process is (atomics), with no `unsafe impl` that could cover a field
// read without the lock.
unsafe impl<T: Send> Sync for Guarded<T> {}

// A process is read on every core: `Sync` from its fields, checked here
// (nothing else asks, the process list being `Sync` by its own impl).
const _: () = {
    const fn sync<T: Sync>() {}
    sync::<Process>();
};

impl<T> Guarded<T> {
    /// Borrows the value, holding `lock` (taken by the caller) until the
    /// borrow ends.
    #[track_caller]
    pub(crate) fn borrow(&self, what: &str, lock: Option<&'static Lock>) -> StateRef<'_, T> {
        if self.in_use.swap(true, Acquire) {
            panic!("{what} was borrowed twice at once (kernel bug)");
        }
        StateRef {
            in_use: &self.in_use,
            value: self.value.get(),
            lock,
            _borrow: PhantomData,
        }
    }

    pub(crate) fn try_borrow(&self, lock: Option<&'static Lock>) -> Option<StateRef<'_, T>> {
        if self.in_use.swap(true, Acquire) {
            if let Some(l) = lock {
                l.unlock();
            }
            return None;
        }
        Some(StateRef {
            in_use: &self.in_use,
            value: self.value.get(),
            lock,
            _borrow: PhantomData,
        })
    }
}

/// Where a process's run is: `Waiting → Running → Ended`. It runs once.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Life {
    /// Waits for its future to be polled, or code to start it.
    Waiting,
    Running,
    Ended(Ended),
}

/// How a process's run ended. Code waiting for a run matches every case:
/// a run the kernel aborts never exits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// It exited with this status: its result, whatever the status.
    Exited(u32),
    /// The kernel aborted it ([`Process::abort`]), e.g. because it couldn't
    /// give the run an input. Not a result.
    Aborted(Abort),
    /// Another process ended it with this signal ([`Process::kill`]). Its
    /// status is `128 + signal`, as a shell reports it.
    Killed(u32),
}

/// Why the kernel aborted a run ([`Process::abort`]), and whether
/// executing it again may go better.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Abort {
    /// A fixed text, with details in the kernel log.
    pub why: &'static str,
    /// Executing it again may go better (an input failed to arrive, RAM ran
    /// out): a tool's run executes again after a backoff. If not (the
    /// kernel can't do what the program asked: [`Ctx::unsupported`](crate::Ctx::unsupported)),
    /// it executes again only when what it read changes.
    pub retry: bool,
}

impl Ended {
    /// Its exit status: an exit's, or `128 + signal` for a process killed.
    /// `None` if the kernel aborted it.
    pub fn status(self) -> Option<u32> {
        match self {
            Ended::Exited(status) => Some(status),
            Ended::Killed(signal) => Some(128 + signal),
            Ended::Aborted(_) => None,
        }
    }
}

/// A process made from a [`Program`]: its arguments, address space,
/// threads, pid, image and how its run ended. It runs once.
///
/// It's made by [`Kernel::process`](crate::Kernel::process) and started
/// when needed, or made at run time (a child, a tool's execution). It lives
/// for the rest of the kernel's run, so handles can be kept and used
/// together (`&'static Process`, methods take `&self`).
///
/// Nothing set up is ever freed, since handlers hold their instances as
/// `&'static`. So what a process made at run time leaves when it's let go
/// of ([`release`](Process::release)) is reused. Its slot goes to the next
/// process made (of any program, with a new pid), and its image to the
/// next process of its program
/// ([`Subsystem::attached`](crate::Subsystem::attached)). Memory then grows
/// only to the most processes that existed at once. A tool's executions
/// are such processes.
pub struct Process {
    /// What the scheduler and reports read on any core, without its
    /// state's lock, so atomics. Set while no thread of it runs: its
    /// program ([`program`](Self::program); `helper_of` reads it from the
    /// scheduler while another core makes or execs it), its slot in the
    /// process list, its pid, its domain, its address space
    /// ([`mmu::new_space`], `usize::MAX`: none).
    program: AtomicPtr<Program>,
    index: AtomicUsize,
    pid: AtomicU64,
    domain: AtomicU32,
    space: AtomicUsize,
    pub(crate) state: Guarded<ProcessState>,
}

/// Exclusive access to (part of) a process's or program's state (e.g. from
/// [`Ctx::process`](crate::Ctx::process)), like `RefCell`'s `RefMut`. While
/// one exists, another `state()` of the same one panics: two `&mut` to the
/// same state at once would be undefined behavior, even on one core.
pub struct StateRef<'a, T: ?Sized> {
    in_use: &'a AtomicBool,
    value: *mut T,
    /// Let go of when the borrow ends.
    lock: Option<&'static Lock>,
    _borrow: PhantomData<&'a mut T>,
}

impl<'a, T: ?Sized> StateRef<'a, T> {
    /// Narrows the borrow to a part of the state (still exclusive).
    pub fn map<U: ?Sized>(self, f: impl FnOnce(&mut T) -> &mut U) -> StateRef<'a, U> {
        let (in_use, lock) = (self.in_use, self.lock);
        // SAFETY: `self` is the only access to the state while it lives.
        let value = f(unsafe { &mut *self.value }) as *mut U;
        mem::forget(self); // the flag and the lock stay for the new borrow
        StateRef {
            in_use,
            value,
            lock,
            _borrow: PhantomData,
        }
    }
}

impl<T: ?Sized> Deref for StateRef<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: exclusive while `self` lives (the in-use flag).
        unsafe { &*self.value }
    }
}

impl<T: ?Sized> DerefMut for StateRef<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: exclusive while `self` lives (the in-use flag).
        unsafe { &mut *self.value }
    }
}

impl<T: ?Sized> Drop for StateRef<'_, T> {
    fn drop(&mut self) {
        self.in_use.store(false, Release);
        if let Some(l) = self.lock {
            l.unlock();
        }
    }
}


/// Strings a process owns, copied for it at run time: a spawn's or an
/// `execve`'s arguments and environment, a working directory. They're
/// freed when it's released or they're replaced. A harness's `&'static`
/// strings aren't copied.
#[derive(Default)]
pub(crate) struct Owned {
    pub(crate) argv: Strings,
    pub(crate) envp: Strings,
    pub(crate) cwd: Box<[u8]>,
}

/// A list of strings and the slice of them handed out. It's only kept,
/// never read: it owns the bytes the handed-out slice points into.
#[derive(Default)]
#[allow(dead_code)]
pub(crate) struct Strings {
    strings: Vec<Box<str>>,
    list: Box<[&'static str]>,
}

impl Strings {
    /// A copy of `items`, and the list as the process's state keeps it.
    pub(crate) fn of(items: &[&str]) -> (Strings, &'static [&'static str]) {
        let strings: Vec<Box<str>> = items.iter().map(|s| (*s).into()).collect();
        // SAFETY: each string's bytes are on the heap and don't move when
        // the `Vec` does; they live as long as this `Strings`, which the
        // process's state keeps while it hands the list out (until it's
        // released, or the list replaced).
        let list: Box<[&'static str]> = strings
            .iter()
            .map(|s| unsafe { &*(&**s as *const str) })
            .collect();
        // SAFETY: the boxed slice is on the heap and doesn't move with
        // `list`; it lives as long as this `Strings`, kept as the strings
        // are.
        let out = unsafe { &*(&*list as *const [&'static str]) };
        (Strings { strings, list }, out)
    }
}

pub(crate) struct ProcessState {
    /// The harness's, or its own copy ([`Owned`]).
    pub(crate) argv: &'static [&'static str],
    /// Replaced by an empty one when released ([`Process::release`]).
    pub(crate) owned: Owned,
    /// Null while released. The process's own (`Send` below).
    pub(crate) image: *mut Image,
    /// Made at run time.
    pub(crate) spawned: bool,
    /// Not a process any more until reused.
    pub(crate) released: bool,
    /// Its environment if not its program's (given to `execve`).
    pub(crate) envp: Option<&'static [&'static str]>,
    /// Runs in its parent's address space ([`Process::fork_vm`]) until it
    /// execs, so the space isn't its to free.
    pub(crate) shares_space: bool,
    /// Facts about the loaded program, valid once it runs.
    pub(crate) process: ProcessInfo,
    pub(crate) life: Life,
    /// Code mapped from files, for reports ([`process::Addr`](crate::process::Addr)).
    pub(crate) modules: Modules,
    /// Its working directory (normalized, no leading `/`), as `chdir` left
    /// it. A child starts there ([`fork`](Process::fork)), and an `execve`
    /// keeps it. `Files` made in the process's setup start there.
    pub(crate) cwd: &'static [u8],
    /// The futures its threads wait for ([`Ctx::wait`](crate::Ctx::wait)),
    /// dropped when it ends.
    pub(crate) futures: Vec<Parked>,
}

// SAFETY: its image is its own, reached only through the state (under its
// domain's lock, on whichever core holds that), never shared with another
// process; everything else in it is `Send` already.
unsafe impl Send for ProcessState {}

impl ProcessState {
    /// Its image, which it has while it isn't released.
    pub(crate) fn image(&mut self) -> &mut Image {
        assert!(!self.image.is_null(), "a released process has no image");
        // SAFETY: an image belongs to one process at a time, and this
        // borrow is tied to the state's guard.
        unsafe { &mut *self.image }
    }

    /// Writes a fresh state at `s`, field by field, as `ProgramState::init`
    /// does.
    ///
    /// # Safety
    /// `s` must be valid for writes of a `ProcessState`.
    pub(crate) unsafe fn init(s: *mut ProcessState) {
        // SAFETY: `s` is valid for writes (the caller's promise); each
        // field is written once through its raw place, without reading the
        // uninitialized rest.
        unsafe {
            addr_of_mut!((*s).argv).write(&[]);
            addr_of_mut!((*s).owned).write(Owned::default());
            addr_of_mut!((*s).image).write(ptr::null_mut());
            addr_of_mut!((*s).spawned).write(false);
            addr_of_mut!((*s).released).write(false);
            addr_of_mut!((*s).envp).write(None);
            addr_of_mut!((*s).shares_space).write(false);
            addr_of_mut!((*s).process).write(ProcessInfo::EMPTY);
            addr_of_mut!((*s).life).write(Life::Running); // a process made at run time runs at once
            addr_of_mut!((*s).modules).write(Modules::default());
            addr_of_mut!((*s).cwd).write(&[]);
            addr_of_mut!((*s).futures).write(Vec::new());
        }
    }
}

impl Process {
    /// The process's state, exclusively while the guard lives. Keep it
    /// short: taking it again before the guard is dropped (e.g. by calling
    /// something that needs the state) panics.
    /// It takes its domain's lock meanwhile (`domain::lock_state`).
    #[track_caller]
    pub(crate) fn state(&self) -> StateRef<'_, ProcessState> {
        let lock = domain::lock_state(self.domain());
        self.state.borrow("a process's state", lock)
    }

    /// Like [`state`](Self::state), but `None` instead of a panic or a wait
    /// if the state is in use: for reports, which may run inside a panic.
    pub(crate) fn try_state(&self) -> Option<StateRef<'_, ProcessState>> {
        let lock = domain::try_lock_state(self.domain())?;
        self.state.try_borrow(lock)
    }

    /// Like [`state`](Self::state), but `None` if this core borrowed it
    /// already (a hook of its own end).
    pub(crate) fn state_unless_borrowed(&self) -> Option<StateRef<'_, ProcessState>> {
        let lock = domain::lock_state(self.domain());
        self.state.try_borrow(lock)
    }

    /// Sets the ids of a process made or reused, before it runs.
    pub(crate) fn set_ids(&self, index: usize, pid: u64, domain: Domain) {
        self.index.store(index, Release);
        self.pid.store(pid, Release);
        self.domain.store(domain.0, Release);
    }

    /// Its address space (`usize::MAX`: none).
    pub(crate) fn space(&self) -> usize {
        self.space.load(Acquire)
    }

    /// Sets its address space, while no thread of it runs.
    pub(crate) fn set_space(&self, space: usize) {
        self.space.store(space, Release);
    }

    /// The program it was made from: its binary, name and default
    /// environment. Not its syscall table, which is the process's own.
    pub fn program(&self) -> &'static Program {
        // SAFETY: always a `&'static Program` (`set_program`, `alloc`).
        unsafe { &*self.program.load(Acquire) }
    }

    /// Sets the program it's made from, while no thread of it runs.
    pub(crate) fn set_program(&self, program: &'static Program) {
        self.program.store(ptr::from_ref(program).cast_mut(), Release);
    }

    /// Sets environment variables, as `"KEY=value"` strings, on its
    /// program: every process of it starts with them unless `execve` gives
    /// others. Default: none.
    pub fn env(&self, envp: &'static [&'static str]) -> &Self {
        self.program().state().envp = envp;
        self
    }

    /// Installs the handler for syscall number `nr` ([`crate::nr`]) in this
    /// process's own table. A syscall registered twice with different
    /// handlers is a mistake: it panics when the table is made, naming the
    /// syscall and the harness line. The same handler again (the same
    /// function, bound to the same instance) is no conflict: a library's
    /// table may grow to cover what a harness registers too. The handler's
    /// name is recorded for the syscall summary.
    /// [`syscalls!`](crate::syscalls) registers several at once.
    ///
    /// The handler is a ready-made one from `purebin_posix`, your own `fn`
    /// (plain or defined with [`handler!`](crate::handler)), or a closure.
    /// A ready-made handler is plain (e.g. `purebin_posix::console::write`)
    /// or bound to a subsystem instance (e.g. `fds.read()`, see
    /// `purebin_posix::fd`). A closure may capture up to 16 bytes of `Copy`
    /// data, such as a `&'static` subsystem instance: `move |ctx, args|
    /// my_read(fds, ctx, args)`.
    #[track_caller]
    pub fn syscall<F: HandlerFn>(&self, nr: usize, handler: F) -> &Self {
        assert!(nr <= nr::MAX, "syscall number {nr} out of range");
        let r = registered(handler);
        let (index, old) = {
            let mut s = self.state();
            (self.index(), s.image().syscalls[nr])
        };
        if let Some(old) = old {
            if old.name == r.name && old.data == r.data {
                return self;
            }
            panic!(
                "{}syscall {} is registered twice (already: {})",
                LabelOf(index),
                nr::name(nr).unwrap_or("?"),
                old.name
            );
        }
        self.state().image().syscalls[nr] = Some(r);
        self.program().state().handlers[nr] = Some(r.name);
        self
    }

    /// True if its handler for syscall `nr` runs without the kernel lock
    /// (on the local list, `local_list.rs`, matched by the handler's type
    /// name). For a test of that matching: `programs/files` prints it.
    #[doc(hidden)]
    pub fn syscall_is_local(&self, nr: usize) -> bool {
        self.state().image().syscalls[nr].is_some_and(|h| h.local)
    }

    /// Makes unknown syscalls return `-ENOSYS`, logged, instead of stopping
    /// the kernel. Set on its program, for every process of it.
    pub fn permissive(&self) -> &Self {
        self.program().counts.permissive.store(true, Relaxed);
        self
    }

    /// Marks its program as a helper of the kernel's subsystems, for every
    /// process of it: one that runs for as long as the kernel does and
    /// waits for the host meanwhile (the action cache's proxy), whose work
    /// its subsystem asks for and waits for
    /// ([`Subsystem::keeps_alive`](crate::Subsystem::keeps_alive)). Its
    /// threads' waits don't keep the kernel going, and when the rest is
    /// done or stuck they don't count as left: the kernel exits, stops
    /// behind a failure or reports a deadlock as it would without it.
    pub fn helper(&self) -> &Self {
        self.program().counts.helper.store(true, Relaxed);
        self
    }

    /// Names its program in reports, for every process of it, e.g. `npm`
    /// for `node .../npm-cli.js`. Default: `argv[0]`'s file name. Only in
    /// setup: other cores read the name without a lock once it's done.
    pub fn named(&self, name: &'static str) -> &Self {
        self.program().name.set(name);
        self
    }

    /// Sets the size of the program's stack, on its program, for every
    /// process of it. Default: 8 MiB, like Linux's usual `ulimit -s`. It's
    /// demand-zero, so only the pages the program touches use RAM.
    pub fn stack_size(&self, bytes: usize) -> &Self {
        self.program().state().stack_size = bytes;
        self
    }

    /// Leaves the vDSO out of its program's processes, so every clock
    /// read is a syscall its table handles (and `xtask trace` shows).
    /// Default: each process gets one, as on Linux, and libc's
    /// `clock_gettime` reads the monotonic and CPU-time clocks there,
    /// without a syscall, as the kernel's handler would. `CLOCK_REALTIME`
    /// is a syscall either way, so which wall clock a program sees is its
    /// handler's.
    pub fn no_vdso(&self) -> &Self {
        self.program().state().vdso = false;
        self
    }
}

impl Process {
    /// Starts a waiting process, when its future is first polled
    /// ([`Status`](crate::exit_code::Status)). Does nothing if it has started already. Subsystems prepare
    /// the run first ([`Subsystem::run_starting`]); then its binary is
    /// loaded into a fresh address space with a main thread.
    pub(crate) fn start(&self) {
        if !self.is_waiting() {
            return;
        }
        crate::klog!("[{}] starting", self.name());
        let me: &'static Process = get()
            .processes
            .get(self.index())
            .expect("not one of this kernel's processes");
        me.state().cwd = &[]; // a run starts at the root
        for sub in hooks(me) {
            sub.run_starting(me);
        }
        me.launch();
    }

    /// Loads the binary into a fresh address space and starts its main
    /// thread (tid `pid`), then switches back to the caller's address
    /// space. A launch that fails (the binary missing, or not one it can
    /// load) never ends the process here: it's aborted once the kernel
    /// lock is let go of ([`end_failed_launches`]), so whoever started it
    /// (`Program::spawn`'s caller) has recorded it before its end is
    /// reported ([`Subsystem::process_exited`]).
    pub(crate) fn launch(&'static self) {
        let caller = try_current_process().map(|p| p.index());
        let (index, pid) = (self.index(), self.pid());
        if self.space() != usize::MAX {
            mmu::free_space(self.space());
        }
        self.set_space(mmu::new_space());
        {
            let mut s = self.state();
            s.life = Life::Running;
            s.modules = Modules::default();
        }
        let Some(elf) = self.program().binary_for(self) else {
            self.launch_failed("its binary isn't in its files", true);
            return;
        };
        switch_process(index);
        match load_program(self, &elf) {
            Ok(frame) => thread::spawn_main(frame, index, pid),
            // A file the program's: the run ends, run again once its
            // files change (not on a backoff: the same file fails again).
            Err(why) => self.launch_failed(why, false),
        }
        // Back to the caller's address space, if it was another process;
        // else none (the idle duty's core, a process gone meanwhile).
        match caller.filter(|&c| {
            get().processes.get(c).is_some_and(|p| {
                p.try_state()
                    .is_some_and(|s| s.life == Life::Running && !s.released)
            })
        }) {
            Some(c) if c == index => {}
            Some(c) => switch_process(c),
            None => park(),
        }
    }

    /// Memory for a process of `program`, fresh, without an image yet. A
    /// harness's process gets its own, a spawned one `take_image`'s.
    ///
    /// # Safety
    /// Only while no other code uses the kernel (the kernel lock).
    pub(crate) unsafe fn alloc(program: &'static Program) -> &'static Process {
        // From the page allocator. Never freed: released ones are reused.
        // SAFETY: the caller's promise (no other code uses the kernel);
        // `alloc_frames` gives memory sized and aligned for a `Process`,
        // and every field is written below before anything reads it.
        unsafe {
            let p = alloc_frames::<Process>("a process");
            ProcessState::init(addr_of_mut!((*p).state.value) as *mut ProcessState);
            addr_of_mut!((*p).state.in_use).write(AtomicBool::new(false));
            addr_of_mut!((*p).program).write(AtomicPtr::new(ptr::from_ref(program).cast_mut()));
            addr_of_mut!((*p).index).write(AtomicUsize::new(0));
            addr_of_mut!((*p).pid).write(AtomicU64::new(0));
            addr_of_mut!((*p).domain).write(AtomicU32::new(Domain::DEFAULT.0));
            addr_of_mut!((*p).space).write(AtomicUsize::new(usize::MAX));
            &*p
        }
    }

    /// Gives back a process made at run time, once it has exited and its
    /// status was read. Its address space goes, its image goes back to its
    /// program's pool, and its memory and slot are reused by the next
    /// process made. Don't use the handle after this.
    pub fn release(&'static self) {
        let space = {
            let mut s = self.state();
            assert!(
                s.spawned && !s.released,
                "release: only a process from Program::spawn, once"
            );
            assert!(
                matches!(s.life, Life::Ended(_)),
                "release: the process hasn't exited"
            );
            s.released = true;
            s.argv = &[];
            s.envp = None;
            s.cwd = &[];
            s.owned = Owned::default();
            s.modules = Modules::default();
            (!mem::take(&mut s.shares_space)).then_some(self.space())
        };
        self.set_space(usize::MAX);
        // Its instances let go under its domain's lock: the domain's other
        // processes may share their files and run local handlers on them
        // meanwhile (`purebin_posix::fd::OpenFile::local`).
        let lock = domain::lock_state(self.domain());
        let image = mem::replace(&mut self.state().image, ptr::null_mut());
        let_go_of_image(image, self.program());
        if let Some(l) = lock {
            l.unlock();
        }
        domain::released(self.domain());
        if let Some(space) = space {
            mmu::free_space(space);
        }
        get().free.grow(self);
    }

    /// [`release`](Self::release)s it once the kernel is next idle. For a
    /// process that just exited, called from its own exit's hooks
    /// ([`Subsystem::process_exited`](crate::Subsystem::process_exited)),
    /// which still use it meanwhile.
    pub fn release_when_idle(&'static self) {
        assert!(
            matches!(self.state().life, Life::Ended(_)),
            "release_when_idle: the process hasn't exited"
        );
        get().releasing.grow(self);
        // A hook only kernels that release this way link, since `release`
        // uses the heap.
        at_idle(|| {
            while let Some(p) = get().releasing.pop() {
                p.release();
            }
        });
    }

    /// Gives it an image of `program`: one from the pool, whose instances
    /// take on this process
    /// ([`Subsystem::attached`](crate::Subsystem::attached)), else a new
    /// one that `set_up_image` fills.
    pub(crate) fn take_image(
        &'static self,
        program: &'static Program,
        set_up_image: impl FnOnce(&'static Process),
    ) {
        let pooled = program.state().pool.pop();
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
                let image = Image::alloc(true);
                self.state().image = image;
                set_up(set_up_image, self);
                // SAFETY: its new image, which only it has.
                unsafe { (*image).cwd = self.state().cwd.into() };
            }
        }
    }

    /// True while its job hasn't begun it yet.
    pub(crate) fn is_waiting(&self) -> bool {
        self.state().life == Life::Waiting
    }

    /// How its run ended, if it did. `None` while it runs or waits to
    /// start.
    pub fn ended(&self) -> Option<Ended> {
        match self.state().life {
            Life::Ended(e) => Some(e),
            Life::Waiting | Life::Running => None,
        }
    }

    /// True if it was made at run time, by another process (fork,
    /// `posix_spawn`) or by kernel code ([`Program::spawn`]).
    pub fn is_spawned(&self) -> bool {
        self.state().spawned
    }

    /// True while a run goes on: started, and not exited or aborted.
    pub fn is_running(&self) -> bool {
        self.state().life == Life::Running
    }

    /// Ends the run going on without an exit status. That's for when the
    /// kernel couldn't give it an input it asked for (a download failed,
    /// RAM ran out): anything after that would be a result of the failure,
    /// not of its inputs. It's also for when whoever started it no longer
    /// wants its result (a tool's run cancelling an execution whose inputs
    /// changed), and for a call the kernel can't serve
    /// ([`Ctx::unsupported`](crate::Ctx::unsupported)). Does nothing if no
    /// run goes on.
    ///
    /// Its threads end and subsystems let go of what it held, as at an
    /// exit; `ended()` says why. With `retry`, a tool's run executes again
    /// after a backoff; without, once what it read changes ([`Abort`]).
    /// A process whose status is the exit code makes the kernel
    /// exit with [`EXIT_ABORTED`]. Callable from a handler (also one of its
    /// own: the calling thread doesn't continue), a subsystem or a node.
    /// `why` is a fixed text, with details in the kernel log; the run's
    /// record keeps it for as long as the record is kept.
    pub fn abort(&'static self, why: &'static str, retry: bool) {
        if !self.is_running() {
            return;
        }
        crate::klog!("[{}] run aborted: {why}", self.name());
        self.state().life = Life::Ended(Ended::Aborted(Abort { why, retry }));
        end_process(self);
    }

    /// Its launch failed: aborted once the kernel lock is let go of.
    fn launch_failed(&'static self, why: &'static str, retry: bool) {
        get().failed_launches.grow((self, Abort { why, retry }));
        crate::subsystem::due();
    }

    /// Ends the run going on with `signal`, which another process sent it
    /// with `kill`. Any signal ends it; none is delivered. Its threads end
    /// and subsystems let go of what it held, as at an exit. Does nothing if
    /// no run goes on.
    pub fn kill(&'static self, signal: u32) {
        if !self.is_running() {
            return;
        }
        crate::klog!("[{}] killed (signal {signal})", self.name());
        self.state().life = Life::Ended(Ended::Killed(signal));
        end_process(self);
    }

    /// The process's name in reports (`[npm] ...`): its program's, set
    /// with [`named`](Self::named), else `argv[0]` without its directory.
    pub fn name(&self) -> &'static str {
        // Used in reports (also inside a panic): never panics itself.
        self.program().name()
    }

    /// `argv[0]` without its directory: the binary's file name, for code
    /// addresses in reports.
    pub(crate) fn binary_name(&self) -> &'static str {
        let a0 = self
            .try_state()
            .and_then(|s| s.argv.first().copied())
            .unwrap_or("?");
        a0.rsplit('/').next().unwrap_or(a0)
    }
}

fn current_index() -> usize {
    cores::mine().process.load(Relaxed)
}

/// The process the calling thread belongs to.
#[doc(hidden)]
pub fn current_process() -> &'static Process {
    get()
        .processes
        .get(current_index())
        .expect("no process is running")
}

/// The current process, if any has been added.
#[doc(hidden)]
pub fn try_current_process() -> Option<&'static Process> {
    get().processes.get(current_index())
}

/// The domain of process `index`.
pub(crate) fn domain_of(index: usize) -> Domain {
    get()
        .processes
        .get(index)
        .map_or(Domain::DEFAULT, |p| p.domain())
}

/// Whether process `index` is a helper ([`Process::helper`]).
pub(crate) fn helper_of(index: usize) -> bool {
    get()
        .processes
        .get(index)
        .is_some_and(|p| p.program().counts.helper.load(Relaxed))
}

/// The address space of process `index`.
pub(crate) fn space_of(index: usize) -> usize {
    get().processes.get(index).map_or(usize::MAX, |p| p.space())
}

/// The processes (not released), in the order they were added.
pub(crate) fn processes() -> impl Iterator<Item = &'static Process> {
    get()
        .processes
        .as_slice()
        .iter()
        .copied()
        .filter(|p| p.try_state().is_none_or(|s| !s.released))
}

/// The programs, in the order they were made.
pub(crate) fn programs() -> impl Iterator<Item = &'static Program> {
    get().programs.as_slice().iter().copied()
}

/// True if the kernel has more than one process: reports then name them.
pub(crate) fn several_processes() -> bool {
    get().processes.len() > 1
}

/// Leaves the current process: the core runs none and loads the kernel's
/// table alone ([`mmu::park`]), so [`try_current_process`] is `None`.
pub(crate) fn park() {
    cores::mine().process.store(cores::NONE, Relaxed);
    mmu::park();
}

/// Switches to process `index`: its address space, and what
/// [`current_process`] returns. Called at start and by thread switches.
pub(crate) fn switch_process(index: usize) {
    let p = get().processes.get(index).expect("no such process");
    cores::mine().process.store(index, Relaxed);
    mmu::switch_space(p.space());
}

/// `"[name] "` for report lines about process `index` when several
/// processes run, else `""`.
pub(crate) struct LabelOf(pub usize);

impl fmt::Display for LabelOf {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match get().processes.get(self.0) {
            Some(p) if several_processes() => write!(f, "[{}] ", p.name()),
            _ => Ok(()),
        }
    }
}

/// `"[name] "` for report lines when several processes run, else `""`.
#[doc(hidden)]
pub struct Label;

impl fmt::Display for Label {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if several_processes() {
            write!(f, "[{}] ", current_process().name())
        } else {
            Ok(())
        }
    }
}

/// The calling process ends with `status` (`exit_group`, or its last thread
/// exited). Its threads are gone, and subsystems let go of what it held:
/// its descriptors close, so a pipe it wrote to reaches end of file. The
/// scheduler decides whether the kernel then exits, when no thread can run
/// (`thread::pick`).
#[doc(hidden)]
pub fn end_current_process(status: u32) {
    let p = current_process();
    crate::klog!("{}program exited with code {status}", Label);
    p.state().life = Life::Ended(Ended::Exited(status));
    end_process(p);
}

/// Ends `p`'s run: its threads, then what subsystems hold for it. Under
/// the kernel lock, and its domain's throughout, so none of the domain's
/// handlers runs meanwhile (a thread of it on another core goes on until
/// its next trap, which then runs another).
fn end_process(p: &'static Process) {
    let lock = domain::lock_state(p.domain());
    thread::end_process(p.index());
    for s in hooks(p) {
        s.process_exited(p);
    }
    if let Some(l) = lock {
        l.unlock();
    }
    drop_futures(p);
    cores::event();
}

/// Drops the futures `p`'s threads waited for: its threads ended. Taken
/// out of its state first, since dropping one may use it.
fn drop_futures(p: &'static Process) {
    let futures = mem::take(&mut p.state().futures);
    drop(futures);
}

/// A process's code ([`Status`](crate::exit_code::Status)) when its run was
/// aborted ([`Process::abort`]) and nothing started it again. The kernel
/// exits with it if its exit code comes from that process.
pub const EXIT_ABORTED: u32 = 104;

impl Process {
    /// A child process that runs in this process's address space, as a
    /// thread would (`clone` with `CLONE_VM | CLONE_VFORK`), until it
    /// [`exec`](Self::exec)s or exits. It's of the same program, with a
    /// thread starting with `frame` and the caller's FP/SIMD registers and
    /// TLS. Its image comes as in [`Program::spawn`]. Called from a handler
    /// of this process; release the child once it exited.
    pub fn fork_vm(
        &'static self,
        frame: TrapFrame,
        set_up_image: impl FnOnce(&'static Process),
        start: impl FnOnce(&'static Process),
    ) -> &'static Process {
        self.child(frame, false, set_up_image, start)
    }

    /// A child process with a copy of this one's memory (`fork`). As
    /// [`fork_vm`](Self::fork_vm), but in its own address space
    /// ([`mmu::share_space`]: each page copied on its first write in
    /// either, under the domain they share), and the caller doesn't wait.
    /// Release it once it exited.
    pub fn fork(
        &'static self,
        frame: TrapFrame,
        set_up_image: impl FnOnce(&'static Process),
        start: impl FnOnce(&'static Process),
    ) -> &'static Process {
        self.child(frame, true, set_up_image, start)
    }

    fn child(
        &'static self,
        frame: TrapFrame,
        copy: bool,
        set_up_image: impl FnOnce(&'static Process),
        start: impl FnOnce(&'static Process),
    ) -> &'static Process {
        let (space, domain) = (self.space(), self.domain());
        let (argv, info, envp, cwd) = {
            let s = self.state();
            (s.argv, s.process, s.envp, s.cwd)
        };
        // Its own copies: the parent may exec or go while it runs.
        let (child, index, pid) = self.program().new_process(argv, domain, None);
        child.set_space(if copy { mmu::share_space(space) } else { space });
        {
            let mut s = child.state();
            s.process = info;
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
        child.take_image(self.program(), set_up_image);
        start(child);
        thread::spawn_into(index, pid, frame);
        child
    }

    /// Stops it for good, as it is now, to start clones that go on from
    /// there ([`Stopped::clone_running`]): its threads leave the scheduler
    /// (registers, TLS, waits kept), its memory and image stay.
    /// [`NotStopped::Never`], and nothing changes, unless it is alone in a
    /// domain of its own (one [`Program::spawn`] began, none of its
    /// children left) and the calling core doesn't run one of its threads
    /// (in a handler that didn't block). [`NotStopped::Yet`] while a thread
    /// of it waits for a future that may hold progress
    /// ([`Ctx::wait`](crate::Ctx::wait)): nothing changes, and it goes on
    /// until the future finished (one from
    /// [`Ctx::run_again_after`](crate::Ctx::run_again_after) is dropped,
    /// and its thread runs the syscall again). Also while
    /// threads of it run on other cores: they're frozen then, no core runs
    /// them again, and each core leaves its thread at once. Once either
    /// happened ([`subsystem::changes`](crate::subsystem::changes) moved),
    /// ask again, or [`thaw`](Self::thaw) it to let it go on.
    ///
    /// Its threads must have their registers saved, so call it from kernel
    /// code that isn't one of its handlers, or after one
    /// ([`after_this_syscall`](crate::syscall::after_this_syscall)). What
    /// its subsystem instances hold (descriptors) stays with it: each
    /// clone's `start` copies what it needs.
    pub fn stop(&'static self) -> Result<Stopped, NotStopped> {
        let d = self.domain();
        if d == Domain::DEFAULT || domain::processes(d) != 1 || !self.is_running() {
            return Err(NotStopped::Never);
        }
        match thread::take_out(self.index()) {
            thread::TakeOut::Taken(threads) => Ok(Stopped {
                process: self,
                threads,
            }),
            thread::TakeOut::Runs => Err(NotStopped::Never),
            thread::TakeOut::Frozen | thread::TakeOut::Waits => Err(NotStopped::Yet),
        }
    }

    /// Lets its threads run again after a [`stop`](Self::stop) that froze
    /// them and isn't asked again.
    pub fn thaw(&self) {
        thread::thaw(self.index());
    }

    /// Replaces the image of the calling process (`execve`). Its threads
    /// end, and it gets `program` (binary, name, counters), `argv` and
    /// `envp`, a fresh address space, and an image of `program` as in
    /// [`Program::spawn`]. It keeps its pid. The old image's instances are
    /// let go of after `start`, which may take from them; its hooks no
    /// longer reach them. The old image goes back to its program's pool.
    /// Called from one of its own handlers; the calling thread doesn't
    /// continue.
    pub fn exec(
        &'static self,
        program: &'static Program,
        argv: &[&str],
        envp: &[&str],
        set_up_image: impl FnOnce(&'static Process),
        start: impl FnOnce(&'static Process),
    ) {
        thread::end_process(self.index());
        drop_futures(self);
        let old_program = self.program();
        let old = {
            let mut s = self.state();
            let (argv_strings, argv) = Strings::of(argv);
            let (envp_strings, envp) = Strings::of(envp);
            s.argv = argv;
            s.envp = Some(envp);
            s.owned.argv = argv_strings; // the old image's go
            s.owned.envp = envp_strings;
            if mem::take(&mut s.shares_space) {
                self.set_space(usize::MAX); // the parent's: not freed
            }
            mem::replace(&mut s.image, ptr::null_mut())
        };
        self.set_program(program);
        self.take_image(program, set_up_image);
        start(self);
        // The old image's instances go, once the new ones took what they
        // inherit (descriptors without `O_CLOEXEC`).
        let_go_of_image(old, old_program);
        self.launch();
    }

    /// Writes `value` at `addr` in its memory (`CLONE_CHILD_SETTID`).
    /// False if that isn't mapped.
    #[doc(hidden)]
    pub fn write_user_u32(&self, addr: u64, value: u32) -> bool {
        mmu::write_user_u32(self.space(), addr as usize, value)
    }

    /// Its slot in the kernel's process list. A later process reuses the
    /// slot once it's released, but not its pid.
    #[doc(hidden)]
    pub fn index(&self) -> usize {
        self.index.load(Acquire)
    }

    /// Its process id, in its [`domain`](Self::domain).
    pub fn pid(&self) -> u64 {
        self.pid.load(Acquire)
    }

    /// The domain it is in ([`domain`](crate::domain)).
    pub fn domain(&self) -> Domain {
        Domain(self.domain.load(Acquire))
    }

    /// Its working directory, without the leading `/` (empty: the root).
    /// `files.chdir()` sets it. A run starts at the root, a child in its
    /// parent's, and an `execve` keeps it. A copy: its own is freed when
    /// it changes directory, execs or is released.
    pub fn cwd(&self) -> Vec<u8> {
        self.state().cwd.into()
    }

    /// Sets its working directory ([`cwd`](Self::cwd)) to a copy of
    /// `cwd`.
    pub fn set_cwd(&self, cwd: &[u8]) {
        let mut s = self.state();
        s.owned.cwd = cwd.into();
        // SAFETY: owned by its state until replaced or released (as
        // `Strings::of`).
        s.cwd = unsafe { &*(&*s.owned.cwd as *const [u8]) };
    }
}

/// Why [`Process::stop`] didn't stop a process.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NotStopped {
    /// It can't be: it shares its domain, or the caller runs it.
    Never,
    /// Not yet: its threads leave the other cores running them.
    Yet,
}

/// A process stopped for good ([`Process::stop`]), and its domain: a
/// template that each [`clone_running`](Stopped::clone_running) goes on
/// from. Dropping it ends the process (its subsystems let go of what it
/// held) and releases it once the kernel is idle.
pub struct Stopped {
    process: &'static Process,
    threads: Vec<Saved>,
}

impl Stopped {
    /// The stopped process, e.g. to read its descriptors.
    pub fn process(&self) -> &'static Process {
        self.process
    }

    /// A new process of the stopped one's program going on from where it
    /// stopped, in a clone of its domain: its memory is shared, each page
    /// copied on its first write; its threads are copies; it keeps the pid
    /// and thread ids, and its domain's ids count on from the stopped
    /// one's. Its image comes as in [`Program::spawn`]; `start` gives it,
    /// e.g., copies of the stopped process's descriptors. Release it once
    /// it exited.
    pub fn clone_running(
        &self,
        set_up_image: impl FnOnce(&'static Process),
        start: impl FnOnce(&'static Process),
    ) -> &'static Process {
        let from = self.process;
        let program = from.program();
        let argv: Vec<String> = from.state().argv.iter().map(|a| String::from(*a)).collect();
        let argv: Vec<&str> = argv.iter().map(|a| a.as_str()).collect();
        let domain = domain::clone(from.domain());
        let (p, index, _pid) = program.new_process(&argv, domain, Some(from.pid()));
        p.set_space(mmu::share_space(from.space())); // copied on write
        {
            let f = from.state();
            let envp: Option<Vec<String>> =
                f.envp.map(|e| e.iter().map(|a| String::from(*a)).collect());
            let (info, cwd, modules) = (f.process, Box::<[u8]>::from(f.cwd), f.modules.clone());
            drop(f);
            let mut s = p.state();
            s.process = info;
            if let Some(envp) = &envp {
                let envp: Vec<&str> = envp.iter().map(|a| a.as_str()).collect();
                let (strings, list) = Strings::of(&envp);
                s.envp = Some(list);
                s.owned.envp = strings;
            }
            s.owned.cwd = cwd;
            // SAFETY: owned by its state, as `Strings::of`.
            s.cwd = unsafe { &*(&*s.owned.cwd as *const [u8]) };
            s.modules = modules;
        }
        p.take_image(program, set_up_image);
        start(p);
        thread::adopt(index, &self.threads);
        p
    }
}

impl Drop for Stopped {
    fn drop(&mut self) {
        let p = self.process;
        if p.is_running() {
            p.state().life = Life::Ended(Ended::Aborted(Abort {
                why: "stopped",
                retry: true,
            }));
            end_process(p);
        }
        p.release_when_idle();
    }
}

/// Gives an image back, when its process is released or `execve`d to
/// another program. Its instances let go of what they hold, and an image
/// made at run time goes to `program`'s pool.
fn let_go_of_image(image: *mut Image, program: &'static Program) {
    // SAFETY: the image was this process's, and no one else's.
    let img = unsafe { &mut *image };
    for sub in img.own.as_slice().to_vec() {
        sub.released();
    }
    if img.pooled {
        program.state().pool.grow(image);
    }
}

/// Aborts the processes whose launch failed ([`Process::launch`]), under
/// the kernel lock as the devices are polled. True if there were any.
pub(crate) fn end_failed_launches() -> bool {
    let mut any = false;
    while let Some((p, a)) = get().failed_launches.pop() {
        p.abort(a.why, a.retry);
        any = true;
    }
    any
}
