//! [`Subsystem`], its registration (the kernel's, or one process's
//! image's), and polling devices.

use core::sync::atomic::{AtomicU64, Ordering};
use core::{fmt, slice};

use crate::kernel::get;
use crate::process::{Process, ProcessState, processes};
use crate::{Bytes, clock, cores};

/// The subsystems whose hooks a process's start and end reach: the ones
/// made for it ([`Program::spawn`]), then the registered ones.
pub(crate) fn hooks(p: &Process) -> impl Iterator<Item = &'static dyn Subsystem> {
    let own = p.state_unless_borrowed().map_or(&[][..], |s| own(&s));
    own.iter().copied().chain(subsystems())
}

/// The subsystem instances made for a process's image (none without one).
fn own(s: &ProcessState) -> &'static [&'static dyn Subsystem] {
    if s.image.is_null() {
        return &[];
    }
    // SAFETY: a process's image, once set, lives as long as the process
    // (images are kept in the program's pool, never freed), and its table
    // changes only while it's set up, never while its hooks run.
    unsafe { slice::from_raw_parts((*s.image).own.as_slice().as_ptr(), (*s.image).own.len()) }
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
    /// Called at exit, after the summary (e.g. to send files to the host).
    fn at_exit(&self) {}
    /// A process exited: let go of what it held (e.g. close its descriptors).
    fn process_exited(&self, _process: &'static Process) {}
    /// This instance, made for one process's image
    /// ([`register_subsystem_for`]), is let go. Either the process's image
    /// was replaced by `execve`, or the process was released
    /// ([`Process::release`]). On `execve` it's called after the new
    /// image's start, so the new instances could inherit from this one.
    /// Let go of what it holds: the image waits in its program's pool for
    /// another process. Not an exit: an `execve`'s process and run go on.
    fn released(&self) {}
    /// This instance's image, set up for an earlier process of its
    /// program, now belongs to `process` (a new process, or one after
    /// `execve`). Take it on as if made for it, with a fresh run's state.
    /// Called before the process starts.
    fn attached(&self, _process: &'static Process) {}
    /// A process is about to start its run; its binary isn't loaded yet.
    /// Not called for a spawned process or an `execve`, where the same run
    /// goes on. A pooled image's next execution gets
    /// [`attached`](Self::attached) instead.
    fn run_starting(&self, _process: &'static Process) {}
    /// No thread can run (all blocked, or no process running): act now if
    /// there is something to do, such as a graph's step
    /// (`purebin_run::graph`) or unpacking a fetched store path. True if it
    /// did.
    ///
    /// Subsystems are asked in registration order, and the first that acts
    /// ends the round. Rounds follow one another until nothing acts, a
    /// thread can run, a thread's deadline comes or 20 ms passed; only then
    /// are the devices polled, so what the rounds ask of the host goes
    /// together. So each call must be short: work that takes longer is cut
    /// into calls that say they acted, and goes on at the next (the graph's
    /// steps; [`changes`] says what may have changed in between). While the
    /// CPU stays idle, it's called again every
    /// [`IDLE_POLL_NS`](crate::goals::IDLE_POLL_NS).
    fn idle(&self) -> bool {
        false
    }
    /// True if work may still come from outside the kernel while nothing
    /// runs: a connection to a port reachable from the host, a change in a
    /// watched host directory, an answer the subsystem waits for. The
    /// kernel then keeps polling devices and asking [`idle`](Self::idle)
    /// instead of exiting or reporting a deadlock. A thread waiting for the
    /// host says so itself ([`Ctx::block_for_host`](crate::Ctx::block_for_host)).
    fn keeps_alive(&self) -> bool {
        false
    }
    /// True while work the kernel's output depends on isn't done (writes
    /// in flight to the host): the kernel doesn't exit yet once its exit
    /// code is known. It must also keep the kernel alive
    /// ([`keeps_alive`](Self::keeps_alive)) meanwhile.
    fn holds_exit(&self) -> bool {
        false
    }
    /// Tells `report` why what it keeps ready can't become ready without a
    /// change from outside (a graph's node behind a failed run); nothing if
    /// it can. When no thread is left and the exit code isn't known, the
    /// kernel names these and exits with
    /// [`EXIT_BEHIND_FAILURE`](crate::thread::EXIT_BEHIND_FAILURE) instead
    /// of reporting a deadlock.
    fn failed(&self, _report: &mut dyn FnMut(fmt::Arguments<'_>)) {}
    /// Check devices (e.g. a network card for received packets). Called
    /// whenever no thread can run, and continually while the CPU waits,
    /// since devices raise no interrupts. True if it woke a thread.
    fn poll(&self) -> bool {
        false
    }
}

/// Polls the subsystems' devices. True if one woke a thread.
pub(crate) fn poll_devices() -> bool {
    LAST_DEVICE_POLL.store(clock::uptime_ns(), Ordering::Relaxed);
    let woke = subsystems().fold(false, |woke, s| s.poll() | woke);
    if woke {
        cores::event();
    }
    woke
}

/// How many times something happened that the subsystems' idle work may
/// act on ([`cores::event`]): a process ended, a device poll did
/// something. A subsystem whose idle work is cut in slices (the graph's
/// evaluator) knows from it whether what it saw before the cut still
/// holds. What programs do in their syscalls meanwhile isn't counted:
/// what the idle work waits for changes through these (a run's
/// execution ends with its process).
pub fn changes() -> u64 {
    cores::events()
}

/// Something the subsystems' idle work may act on happened, outside a
/// process ending or a device: the evaluator takes another step.
pub fn changed() {
    cores::event();
}

/// When devices were last polled (ns since boot).
static LAST_DEVICE_POLL: AtomicU64 = AtomicU64::new(0);

/// How often (ns) devices are polled while threads keep running.
const BUSY_POLL_NS: u64 = 1_000_000;

/// Polls devices if they weren't for [`BUSY_POLL_NS`]. Called after every
/// syscall, so a program that polls in a loop (a socket that is always
/// writable) doesn't keep its own packets out.
/// Devices are the kernel lock's: a trap without it polls them only if
/// it's free, else they wait for the next trap or the idle duty. One core
/// claims each due poll: the others, ending their syscalls at about the
/// same time, would each take the lock to poll again right after it.
pub(crate) fn poll_devices_if_due() {
    let now = clock::uptime_ns();
    let last = LAST_DEVICE_POLL.load(Ordering::Relaxed);
    if now < last + BUSY_POLL_NS
        || LAST_DEVICE_POLL
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
    {
        return;
    }
    if cores::held() {
        poll_devices();
    } else if cores::try_lock() {
        poll_devices();
        cores::unlock();
    }
}

/// Makes `s` one of `p`'s own subsystem instances (its `Fds`, its
/// `Files`). Only `p`'s hooks reach it, and it's let go with the process
/// ([`Process::release`]). Subsystems for one process do this when they
/// are created.
pub fn register_subsystem_for(p: &'static Process, s: &'static dyn Subsystem) {
    p.state().image().own.grow(s);
}

/// Every subsystem instance: the registered ones, then each process's own
/// (for the summary and the exit). A process whose state another core
/// holds is left out: the exit doesn't wait for a core stuck behind a
/// panic.
pub(crate) fn all_subsystems() -> impl Iterator<Item = &'static dyn Subsystem> {
    subsystems()
        .chain(processes().flat_map(|p| p.try_state().map_or(&[][..], |s| own(&s)).iter().copied()))
}

/// Lets the machine call `s`'s hooks. Subsystems do this when they are
/// created. While a process made at run time is set up (a spawn, a fork
/// child, an `execve`), `s` becomes that process's own.
pub fn register_subsystem(s: &'static dyn Subsystem) {
    let k = get();
    // SAFETY: the kernel lock: the kernel never runs concurrently with itself.
    match unsafe { SETTING_UP } {
        Some(p) if k.subsystems.frozen.load(Ordering::Relaxed) => {
            p.state().image().own.grow(s);
        }
        _ => {
            k.subsystems.push(s, "subsystems");
        }
    }
}

static mut SETTING_UP: Option<&'static Process> = None;

/// The process being set up at run time (a spawn, a fork child, an
/// `execve`), if any: subsystems made now belong to it.
#[doc(hidden)]
pub fn setting_up() -> Option<&'static Process> {
    // SAFETY: the kernel lock; only written around setup calls.
    unsafe { SETTING_UP }
}

/// Runs `setup` for process `p` made at run time. Subsystem instances
/// made meanwhile are `p`'s own.
pub(crate) fn set_up(setup: impl FnOnce(&'static Process), p: &'static Process) {
    // SAFETY: the kernel lock; setups don't nest (they only configure).
    unsafe { SETTING_UP = Some(p) };
    setup(p);
    // SAFETY: the kernel lock; setups don't nest.
    unsafe { SETTING_UP = None };
}

pub(crate) fn subsystems() -> impl Iterator<Item = &'static dyn Subsystem> {
    get().subsystems.as_slice().iter().copied()
}
