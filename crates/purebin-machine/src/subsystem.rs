//! [`Subsystem`]: how a subsystem instance (e.g. `purebin_posix::fs::Files`) takes
//! part outside syscalls, its registration (the kernel's, or one
//! process's image's), and polling devices.

use core::sync::atomic::{AtomicU64, Ordering};
use core::{fmt, slice};

use crate::kernel::get;
use crate::process::{Process, processes};
use crate::{Bytes, clock};

/// The subsystems whose hooks a process's start and end reach: the ones
/// made for it ([`Program::spawn`]), then the registered ones.
pub(crate) fn hooks(p: &Process) -> impl Iterator<Item = &'static dyn Subsystem> {
    let own: &[&'static dyn Subsystem] = match p.try_state() {
        // SAFETY: an image's table changes only while it's set up, never
        // while its hooks run.
        Some(s) if !s.image.is_null() => unsafe {
            slice::from_raw_parts((*s.image).own.as_slice().as_ptr(), (*s.image).own.len)
        },
        _ => &[],
    };
    own.iter().copied().chain(subsystems())
}

/// How a subsystem instance (e.g. `purebin_posix::fs::Files`) takes part in work
/// outside syscalls. The core knows subsystems only through this; every
/// method has a default that does nothing. Register with
/// [`register_subsystem`].
pub trait Subsystem {
    /// The contents of the file at `path`, if this subsystem has it. The
    /// ELF loader finds a program's dynamic loader (`PT_INTERP`) this way.
    fn file(&self, _path: &[u8]) -> Option<Bytes> {
        None
    }
    /// Extra lines at the end of the syscall summary.
    fn summary(&self) {}
    /// At exit, after the summary (e.g. send files to the host).
    fn at_exit(&self) {}
    /// A process exited: let go of what it held (e.g. close its descriptors).
    fn process_exited(&self, _process: &'static Process) {}
    /// This instance, made for one process's image
    /// ([`register_subsystem_for`]), is let go: the process's image was
    /// replaced (`execve`; after the new image's start, so its instances
    /// could inherit from this one) or the process was released
    /// ([`Process::release`]). Let go of what it holds: the image waits in
    /// its program's pool for another process. Not an exit: an
    /// `execve`'s process and run go on.
    fn released(&self) {}
    /// This instance's image, set up for an earlier process of its
    /// program, now belongs to `process` (a new process, or one after
    /// `execve`): take it on as if made for it (its process, a fresh
    /// run's state). Called before the process starts.
    fn attached(&self, _process: &'static Process) {}
    /// A process is about to start its run: its binary isn't loaded yet.
    /// Not for a spawned process or an `execve` (the same run goes on); a
    /// pooled image's next execution is [`attached`](Self::attached).
    fn run_starting(&self, _process: &'static Process) {}
    /// No thread can run (all blocked, or no process running): act now if
    /// there is something to do (a graph's step: `purebin_run::graph`;
    /// unpack a fetched store path). True if it did. Called again every [`IDLE_POLL_NS`](crate::goals::IDLE_POLL_NS) while
    /// the CPU stays idle; subsystems are asked in registration order, and
    /// the first that acts ends the round. Rounds follow one another
    /// before the devices are polled (until nothing acts, a thread can
    /// run or 20 ms passed): what they ask of the host goes together.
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
    /// True while it has work the kernel's output depends on that
    /// isn't done (writes in flight to the host): the kernel doesn't exit
    /// yet once its exit code is known. It must also keep the kernel
    /// alive ([`keeps_alive`](Self::keeps_alive)) meanwhile.
    fn holds_exit(&self) -> bool {
        false
    }
    /// Why what it keeps ready can't become ready without a change from
    /// outside (a graph's node behind a failed run), told to `report`;
    /// nothing if it can. When no thread is left and the exit code isn't
    /// known, the kernel names these and exits with
    /// [`EXIT_BEHIND_FAILURE`](crate::thread::EXIT_BEHIND_FAILURE) (105)
    /// instead of reporting a deadlock.
    fn failed(&self, _report: &mut dyn FnMut(fmt::Arguments<'_>)) {}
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
    LAST_DEVICE_POLL.store(clock::uptime_ns(), Ordering::Relaxed);
    subsystems().fold(false, |woke, s| s.poll() | woke)
}

/// When devices were last polled (ns since boot).
static LAST_DEVICE_POLL: AtomicU64 = AtomicU64::new(0);

/// How often devices are polled while threads keep running (see
/// [`poll_devices_if_due`]).
const BUSY_POLL_NS: u64 = 1_000_000;

/// Polls devices if they weren't for [`BUSY_POLL_NS`]: called after every
/// syscall, so a program that polls in a loop (a socket that is always
/// writable) doesn't keep its own packets out.
pub(crate) fn poll_devices_if_due() {
    let now = clock::uptime_ns();
    if now >= LAST_DEVICE_POLL.load(Ordering::Relaxed) + BUSY_POLL_NS {
        poll_devices();
    }
}

/// Makes `s` one of `p`'s own subsystem instances (its `Fds`, its
/// `Files`): only `p`'s hooks reach it, and it goes with a process
/// ([`Process::release`]). Subsystems for one process do this when they
/// are created.
pub fn register_subsystem_for(p: &'static Process, s: &'static dyn Subsystem) {
    p.state().image().own.grow(s);
}

/// Every subsystem instance: the registered ones, then each process's own
/// (for the summary and the exit).
pub(crate) fn all_subsystems() -> impl Iterator<Item = &'static dyn Subsystem> {
    subsystems().chain(processes().flat_map(|p| {
        hooks(p).take(
            p.try_state()
                .filter(|s| !s.image.is_null())
                // SAFETY: a process's image, once set (not null), lives as
                // long as the process (images are kept in the program's
                // pool, never freed).
                .map_or(0, |s| unsafe { (*s.image).own.len }),
        )
    }))
}

/// Lets the machine call `s` (see [`Subsystem`]). Subsystems do this when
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

/// The process [`Program::spawn`] sets up: subsystem instances made now
/// are its own.
static mut SETTING_UP: Option<&'static Process> = None;

/// The process being set up at run time (a spawn, a fork child, an
/// `execve`), if any: subsystems made now belong to it.
#[doc(hidden)]
pub fn setting_up() -> Option<&'static Process> {
    // SAFETY: one CPU; only written around setup calls.
    unsafe { SETTING_UP }
}

/// Runs `setup` for process `p` made at run time: subsystem instances
/// made meanwhile are `p`'s own ([`register_subsystem`]).
pub(crate) fn set_up(setup: impl FnOnce(&'static Process), p: &'static Process) {
    // SAFETY: one CPU; setups don't nest (they only configure).
    unsafe { SETTING_UP = Some(p) };
    setup(p);
    // SAFETY: one CPU; setups don't nest.
    unsafe { SETTING_UP = None };
}

/// The registered subsystem instances.
pub(crate) fn subsystems() -> impl Iterator<Item = &'static dyn Subsystem> {
    get().subsystems.as_slice().iter().copied()
}
