//! [`Program`], and the images its processes let go of for the next ones.

use alloc::boxed::Box;
use core::cell::Cell;
use core::ptr::addr_of_mut;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};

use crate::domain::{self, Domain};
use crate::kernel::{Table, alloc_frames, get};
use crate::process::{Guarded, Process, ProcessState, StateRef, Stopped, Strings, strings};
use crate::subsystem::{Subsystem, hooks};
use crate::syscall::Registered;
use crate::{Bytes, cores, nr};

/// What processes are made from: a binary, an environment and a name,
/// with the counters behind the syscall summary, which is per program.
///
/// A program holds what all its processes share: binary, name, default
/// environment, `permissive`, stack size. A process holds what each start
/// may change: argv, the environment `execve` gives, its syscall table.
/// Each process has its own table because its handlers are bound to its
/// own subsystem instances (e.g. its `Fds`). The program records which
/// handler answered each syscall, for the summary, and keeps the pool of
/// images its processes let go of.
///
/// It's made in `setup` ([`Kernel::process`](crate::Kernel::process), or
/// [`Kernel::program`](crate::Kernel::program) for processes made later)
/// and fixed after. Spawn and exec are in `purebin_posix::spawn`.
pub struct Program {
    /// Under the kernel lock.
    pub(crate) state: Guarded<ProgramState>,
    /// Counted by its processes' syscalls, on any core.
    pub(crate) counts: Counts,
    /// The file name in its first process's `argv[0]`, or set by
    /// [`Process::named`]. Set in setup.
    pub(crate) name: Cell<&'static str>,
}

// SAFETY: for its name, the one field that isn't `Sync` by itself: it's
// set only while setup runs, before any other core does (its state is
// `Guarded`, its counts atomics).
unsafe impl Sync for Program {}

/// How many errnos the syscall summary tells apart, a multiple of 64; a
/// larger one counts as the last.
pub(crate) const ERRNOS: usize = 192;

/// Calls handled per syscall number, and how many of them were
/// UNSUPPORTED; calls that returned an error, and which errnos: bit `e`
/// for errno `e`, up to [`ERRNOS`] (Linux's go to 133). All zero to start
/// (zeroed memory).
pub(crate) struct Counts {
    pub(crate) calls: [AtomicU32; nr::MAX + 1],
    pub(crate) unsupported: [AtomicU32; nr::MAX + 1],
    pub(crate) failed: [AtomicU32; nr::MAX + 1],
    pub(crate) failed_errnos: [[AtomicU64; ERRNOS / 64]; nr::MAX + 1],
    /// Unknown syscalls return `-ENOSYS` ([`Process::permissive`]).
    pub(crate) permissive: AtomicBool,
    /// Its processes help the kernel's subsystems ([`Process::helper`]).
    pub(crate) helper: AtomicBool,
}

/// Embedded in the kernel image, or at a path in its processes' files.
#[derive(Clone, Copy)]
pub(crate) enum Binary {
    Elf(&'static [u8]),
    Path(&'static str),
}

pub(crate) struct ProgramState {
    pub(crate) binary: Binary,
    pub(crate) envp: &'static [&'static str],
    /// The name of the handler registered per syscall number, by any of its
    /// processes.
    pub(crate) handlers: [Option<&'static str>; nr::MAX + 1],
    pub(crate) stack_size: usize,
    /// Its processes get the vDSO ([`Process::no_vdso`](crate::Process::no_vdso)).
    pub(crate) vdso: bool,
    /// Images its processes let go of, for the next ones.
    pub(crate) pool: Table<*mut Image>,
}

impl ProgramState {
    /// Writes a fresh state at `s`, field by field. The state is ~30 KB,
    /// too big to build on the kernel stack and then move: a debug build
    /// makes several temporary copies.
    ///
    /// # Safety
    /// `s` must be valid for writes of a `ProgramState`.
    pub(crate) unsafe fn init(s: *mut ProgramState) {
        // Names every field: one added to the struct and not written below
        // doesn't compile.
        let _ = |s: &ProgramState| {
            let ProgramState {
                binary: _,
                envp: _,
                handlers: _,
                stack_size: _,
                vdso: _,
                pool: _,
            } = s;
        };
        // SAFETY: `s` is valid for writes (the caller's promise); each
        // field is written once through its raw place, without reading the
        // uninitialized rest.
        unsafe {
            addr_of_mut!((*s).binary).write(Binary::Elf(&[]));
            addr_of_mut!((*s).envp).write(&[]);
            for nr in 0..=nr::MAX {
                addr_of_mut!((*s).handlers[nr]).write(None);
            }
            addr_of_mut!((*s).stack_size).write(8 << 20);
            addr_of_mut!((*s).vdso).write(true);
            addr_of_mut!((*s).pool).write(Table::new());
        }
    }
}

/// A program's setup, applied once: the syscall table it registered and
/// the subsystem instances it made (a process's `Fds`, its `Files`). A
/// process has one. When it's released or execs, its image goes back to
/// its program's pool. The next process of that program gets it instead of
/// being set up again, and its instances take on the new process
/// ([`Subsystem::attached`]). So processes made at run time cost nothing
/// once a program has as many images as it had processes at once.
///
/// Images are pooled because they can't be freed: the handlers in the
/// table hold their instances as `&'static`
/// ([`register_subsystem`](crate::subsystem::register_subsystem)), so
/// dropping an image would leave what its setup made behind.
pub(crate) struct Image {
    pub(crate) syscalls: [Option<Registered>; nr::MAX + 1],
    /// Its subsystem instances, which its process's hooks reach.
    pub(crate) own: Table<&'static dyn Subsystem>,
    /// Made for a process at run time, so it goes back to the pool when
    /// that process lets go of it. A harness program's first image isn't:
    /// its instances are the program's, also after an `execve`.
    pub(crate) pooled: bool,
    /// The working directory its setup left its first process in
    /// ([`Process::set_cwd`]): where a run of [`Program::spawn`] that
    /// reuses it starts too.
    pub(crate) cwd: Box<[u8]>,
}

impl Image {
    /// A new empty image, from the page allocator. It's never freed, only
    /// pooled.
    pub(crate) fn alloc(pooled: bool) -> *mut Image {
        // Names every field: one added to the struct and not written below
        // doesn't compile. (Too big to build on the stack, like
        // `ProgramState`.)
        let _ = |i: &Image| {
            let Image { syscalls: _, own: _, pooled: _, cwd: _ } = i;
        };
        let i = alloc_frames::<Image>("an image");
        // SAFETY: fresh memory of the right size; every field written.
        unsafe {
            for nr in 0..=nr::MAX {
                addr_of_mut!((*i).syscalls[nr]).write(None);
            }
            addr_of_mut!((*i).own).write(Table::new());
            addr_of_mut!((*i).pooled).write(pooled);
            addr_of_mut!((*i).cwd).write(Box::default());
        }
        i
    }
}

impl Program {
    /// The environment its processes start with ([`Process::env`]).
    pub fn environment(&self) -> &'static [&'static str] {
        self.state().envp
    }

    /// Sets the environment its processes start with.
    pub fn set_environment(&self, envp: &'static [&'static str]) {
        self.state().envp = envp;
    }

    /// Its binary for process `p`: the embedded one, or the file at its path
    /// in `p`'s files ([`Subsystem::file`]). The pages a process maps from
    /// it hold the bytes. `None`, logged, if it isn't there.
    #[doc(hidden)]
    pub fn binary_for(&self, p: &Process) -> Option<Bytes> {
        let binary = self.state().binary;
        match binary {
            Binary::Elf(elf) => Some(Bytes::from_static(elf)),
            Binary::Path(path) => {
                let elf = hooks(p).find_map(|s| s.file(path.as_bytes()));
                if elf.is_none() {
                    crate::klog!("[{}] its binary {path} isn't in its files", self.name());
                }
                elf
            }
        }
    }

    /// The program's state, exclusively while the guard lives (keep it
    /// short).
    #[track_caller]
    pub(crate) fn state(&self) -> StateRef<'_, ProgramState> {
        debug_assert!(
            cores::held(),
            "a program's state used without the kernel lock (kernel bug)"
        );
        self.state.borrow("a program's state", None)
    }

    /// Like [`state`](Self::state), but `None` if it's in use (for
    /// reports).
    pub(crate) fn try_state(&self) -> Option<StateRef<'_, ProgramState>> {
        if !cores::held() {
            return None;
        }
        self.state.try_borrow(None)
    }

    /// Its name in reports and the syscall summary.
    pub fn name(&self) -> &'static str {
        self.name.get()
    }
}

impl Program {
    /// Makes a process of this program with `argv` and starts it. For
    /// kernel code (e.g. `purebin_map`), after setup.
    ///
    /// Its image is one an earlier process of the program let go of, or, if
    /// there's none, a new one that `set_up_image` fills. `set_up_image`
    /// registers the syscall table (`p.syscall(...)`), and the subsystem
    /// instances it makes meanwhile (its `Fds`, its `Files`) are the
    /// image's. `start` runs either way, before the process starts (e.g.
    /// its descriptors become a copy of its parent's). Read how it ended
    /// ([`ended`](Process::ended)), then [`release`](Process::release) it.
    pub fn spawn(
        &'static self,
        argv: &[&str],
        set_up_image: impl FnOnce(&'static Process),
        start: impl FnOnce(&'static Process),
    ) -> &'static Process {
        let p = self.new_process(strings(argv), domain::fork(Domain::ROOT), None).0;
        p.take_image(self, set_up_image);
        // Where its setup put it, also with an image set up before.
        // SAFETY: its image, which only it has.
        p.set_cwd(unsafe { &(*p.state().image).cwd });
        start(p);
        p.launch();
        p
    }

    /// A process of this program with `argv` and an image, but nothing
    /// loaded and no threads: frozen as it is, in a fork of the root
    /// domain (pid 1). Its image comes as in [`spawn`](Self::spawn):
    /// `set_up_image` registers the syscall table and makes the instances
    /// (descriptors, files) that each [`Stopped::exec`] of it copies in its
    /// `start`. Kernel code (e.g. `purebin_run`'s tools), after setup.
    pub fn empty(
        &'static self,
        argv: &[&str],
        set_up_image: impl FnOnce(&'static Process),
    ) -> Stopped {
        let (p, _, _) = self.new_process(strings(argv), domain::fork(Domain::ROOT), None);
        p.take_image(self, set_up_image);
        // SAFETY: its image, which only it has.
        p.set_cwd(unsafe { &(*p.state().image).cwd });
        Stopped::empty(p)
    }

    /// A process of this program in `domain`, made at run time, fresh or a
    /// released one reused, not started: the process, its index and pid.
    /// The pid is `pid` if given (a clone's, which keeps it), else the
    /// domain's next id.
    pub(crate) fn new_process(
        &'static self,
        argv: Strings,
        domain: Domain,
        pid: Option<u64>,
    ) -> (&'static Process, usize, u64) {
        let (p, index, pid) = self.made(domain, pid);
        let mut s = p.state();
        s.argv = argv;
        s.spawned = true;
        drop(s);
        (p, index, pid)
    }

    /// A process of this program in `domain`, with its ids and no address
    /// space, nothing else set: what every process is made with, a
    /// harness's in setup too (`Kernel::process`).
    pub(crate) fn made(
        &'static self,
        domain: Domain,
        pid: Option<u64>,
    ) -> (&'static Process, usize, u64) {
        let k = get();
        let (p, index) = match k.free.pop() {
            Some(p) => {
                let index = p.index();
                // SAFETY: a released process: nothing uses its state now.
                unsafe { ProcessState::init(p.state.value.get()) };
                p.set_program(self);
                (p, index)
            }
            None => {
                // SAFETY: the kernel lock is held: the tables grow only under it.
                let p = unsafe { Process::alloc(self) };
                (p, k.processes.grow(p))
            }
        };
        domain::join(domain);
        let pid = pid.unwrap_or_else(|| domain::new_id(domain));
        p.set_ids(index, pid, domain);
        p.set_space(usize::MAX);
        (p, index, pid)
    }
}
