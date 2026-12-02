//! [`Program`]: what processes are made from (binary, name,
//! environment), the counters behind the syscall summary, and the pool of
//! images its processes let go of.

use core::ptr::addr_of_mut;

use crate::kernel::{Table, alloc_frames, get};
use crate::nr;
use crate::process::{Guarded, Process, ProcessState, Strings, StateRef};
use crate::subsystem::{Subsystem, hooks};
use crate::syscall::Registered;

/// What processes are made from: a binary, an environment and a name,
/// with the counters behind the syscall summary (which is per program).
/// Each process has its own syscall table (its handlers are bound to its
/// own subsystem instances, e.g. its `Fds`); the program records which
/// handler answered each syscall, for the summary. The rule: a program
/// holds what every process of it shares (binary, name, default
/// environment, `permissive`, stack size), a process what each start may
/// change (argv, the environment `execve` gives, its syscall table). Made
/// in `setup` (by [`Kernel::process`](crate::Kernel::process), or [`Kernel::program`](crate::Kernel::program) for
/// processes made later) and fixed after. Spawn and exec: `purebin_posix::spawn`.
pub struct Program {
    pub(crate) state: Guarded<ProgramState>,
}

unsafe impl Sync for Program {}

/// A program's binary: in the kernel image, or at a path in its
/// processes' files.
#[derive(Clone, Copy)]
pub(crate) enum Binary {
    Elf(&'static [u8]),
    Path(&'static str),
}

pub(crate) struct ProgramState {
    pub(crate) binary: Binary,
    /// `argv[0]`'s file name of its first program, or set by [`Process::named`].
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
    /// Images its processes let go of, for the next ones ([`Image`]).
    pub(crate) pool: Table<*mut Image>,
}

impl ProgramState {
    /// Writes a fresh state at `s`, field by field: the state is ~30 KB,
    /// too big to build on the kernel stack (a debug build makes several
    /// temporary copies) and then move.
    ///
    /// # Safety
    /// `s` must be valid for writes of a `ProgramState`.
    pub(crate) unsafe fn init(s: *mut ProgramState) {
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
            addr_of_mut!((*s).pool).write(Table::new());
        }
    }
}


/// A program's setup, applied once: the syscall table it registered and
/// the subsystem instances it made (a process's `Fds`, its `Files`). A
/// process has one; when it's released or execs, its image goes back to
/// its program's pool, and the next process of that program gets it
/// instead of being set up again: its instances take on the new process
/// ([`Subsystem::attached`]). So processes made at run time cost nothing
/// once a program has as many images as it had processes at once.
pub(crate) struct Image {
    pub(crate) syscalls: [Option<Registered>; nr::MAX + 1],
    /// Its subsystem instances: its process's hooks reach them.
    pub(crate) own: Table<&'static dyn Subsystem>,
    /// Made for a process at run time: back to the pool when that process
    /// lets go of it (a harness program's first image isn't: its
    /// instances are the program's, also after an `execve`).
    pub(crate) pooled: bool,
}

impl Image {
    /// A new empty image, from the page allocator (never freed: pooled).
    pub(crate) fn alloc(pooled: bool) -> *mut Image {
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

impl Program {
    /// The environment its processes start with ([`Process::env`]).
    pub fn environment(&self) -> &'static [&'static str] {
        self.state().envp
    }

    /// Sets the environment its processes start with.
    pub fn set_environment(&self, envp: &'static [&'static str]) {
        self.state().envp = envp;
    }

    /// Its binary if it's in the kernel image ([`Kernel::program`](crate::Kernel::program)),
    /// else `None` (a path in its processes' files).
    #[doc(hidden)]
    pub fn embedded(&self) -> Option<&'static [u8]> {
        match self.state().binary {
            Binary::Elf(elf) => Some(elf),
            Binary::Path(_) => None,
        }
    }

    /// Its binary for process `p` (the pages a process maps from it hold
    /// them): the embedded one, or the file at its path in `p`'s files (through its
    /// subsystems, [`Subsystem::file`]). `None` (logged): not there.
    #[doc(hidden)]
    pub fn binary_for(&self, p: &Process) -> Option<crate::Bytes> {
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

    /// The program's state, exclusively while the guard lives (keep it short).
    #[track_caller]
    pub(crate) fn state(&self) -> StateRef<'_, ProgramState> {
        self.state.borrow("a program's state")
    }

    /// Like [`state`](Self::state), but `None` if it's in use (for reports).
    pub(crate) fn try_state(&self) -> Option<StateRef<'_, ProgramState>> {
        self.state.try_borrow()
    }

    /// Its name in reports and the syscall summary.
    pub fn name(&self) -> &'static str {
        self.try_state().map_or("?", |s| s.name)
    }
}

impl Program {
    /// Makes a process of this program with `argv` and starts it. Its
    /// image (syscall table and subsystem instances) is one an earlier
    /// process of the program let go of, or, if there's none, a new one
    /// `set_up_image` fills: it registers the syscall table
    /// (`p.syscall(...)`), and the subsystem instances it makes meanwhile
    /// (its `Fds`, its `Files`) are the image's: the process's hooks reach
    /// them. `start` runs either way, before the process starts (e.g. its
    /// descriptors become a copy of its parent's). For kernel code (e.g.
    /// `purebin_map`), after setup; read how it ended
    /// ([`ended`](Process::ended)), then [`release`](Process::release) it.
    pub fn spawn(&'static self, argv: &[&str], set_up_image: impl FnOnce(&'static Process), start: impl FnOnce(&'static Process)) -> &'static Process {
        let (p, index, pid) = self.new_process(argv);
        p.take_image(self, set_up_image);
        start(p);
        p.launch(index, pid);
        p
    }

    /// A process of this program (fresh, or a released one reused), not
    /// started: the process, its index and pid.
    pub(crate) fn new_process(&'static self, argv: &[&str]) -> (&'static Process, usize, u64) {
        let k = get();
        let (p, index) = match k.free.pop() {
            Some(p) => {
                let index = p.state().index;
                // SAFETY: a released program: nothing uses its state now.
                unsafe { ProcessState::init(p.state.value.get()) };
                p.program.set(self);
                (p, index)
            }
            None => {
                // SAFETY: one CPU, the kernel never runs concurrently with itself.
                let p = unsafe { Process::alloc(self) };
                (p, k.processes.grow(p))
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
