//! [`Subsystem`], its registration (the kernel's, or one process's
//! image's), and polling devices when they're due ([`poll_soon`]).

use core::sync::atomic::Ordering::{Relaxed, SeqCst};
use core::sync::atomic::{AtomicBool, AtomicU64};
use core::{fmt, slice};

use crate::cores::Padded;
use crate::kernel::get;
use crate::process::{Process, ProcessState, processes};
use crate::{Bytes, clock, cores, virtio};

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
    /// Its lines in the summary at exit, after the syscalls' (its own,
    /// not indented under them).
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
    /// Every subsystem is asked in each round, in registration order. Rounds follow one another until nothing acts, a
    /// thread can run, a thread's deadline comes or 20 ms passed; only then
    /// are the devices polled, so what the rounds ask of the host goes
    /// together. So each call must be short: work that takes longer is cut
    /// into calls that say they acted, and goes on at the next ([`changes`]
    /// says what may have changed in between). The kernel's goals are
    /// polled in each round too, after the subsystems (a graph's wait
    /// answers once its evaluator's step moved nothing, `purebin_run::wait`). While the
    /// CPU stays idle, it's called again every
    /// [`IDLE_POLL_NS`](purebin_duty::IDLE_POLL_NS).
    fn idle(&self) -> bool {
        false
    }
    /// True if work may still come from outside the kernel while nothing
    /// runs: a connection to a port reachable from the host, a change in a
    /// watched host directory, an answer the subsystem waits for. The
    /// kernel then keeps polling devices and asking [`idle`](Self::idle)
    /// instead of exiting or reporting a deadlock. A thread waiting for the
    /// host says so itself ([`Ctx::block_for_host`](crate::Ctx::block_for_host),
    /// or [`Ctx::wait`](crate::Ctx::wait)'s `host`).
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
    /// Check devices (e.g. a network card for received packets) and the
    /// connections the kernel serves. Called when they're due
    /// ([`poll_soon`]: a device's interrupt, a program's change to such a
    /// connection, a deadline from [`Subsystem::poll_at`]) and whenever no
    /// thread can run. True if what came changed something the subsystems'
    /// idle work acts on (an answer, a new tree): the graph then takes
    /// another step, after the threads that woke. A thread woken by data
    /// for its program alone (its socket's readiness) is no reason: with a
    /// program transferring, that would be a step of the graph per packet.
    fn poll(&self) -> bool {
        false
    }
    /// When (ns since boot) it needs [`Subsystem::poll`] again with
    /// nothing having come (a protocol's timer: a retransmission, a delayed
    /// acknowledgement). Asked after each poll.
    fn poll_at(&self) -> Option<u64> {
        None
    }
}

/// Polls the subsystems' devices, after acknowledging their interrupts
/// (what comes after this raises one again). True if one changed
/// something for the subsystems' idle work ([`Subsystem::poll`]).
/// Under the kernel lock.
pub(crate) fn poll_devices() -> bool {
    DUE.store(false, SeqCst);
    let ended = crate::process::end_failed_launches();
    virtio::ack_interrupts();
    let woke = subsystems().fold(ended, |woke, s| s.poll() | woke);
    let next = subsystems().filter_map(|s| s.poll_at()).min();
    let next = next.map_or(u64::MAX, |t| t.max(clock::uptime_ns() + POLL_AT_MIN_NS));
    if next < POLL_AT.swap(next, Relaxed) {
        // This core's timer is armed again for it before it goes back to
        // a program (`thread::arm_timer`), as is a waiting core's.
        cores::mine().timer_kept.store(false, Relaxed);
    }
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
/// process ending or a device: the graph's next step asks again.
pub fn changed() {
    cores::event();
}

/// The devices are due a poll: an interrupt came, or a connection the
/// kernel serves changed ([`poll_soon`]).
static DUE: Padded<AtomicBool> = Padded(AtomicBool::new(false));

/// When the devices are due a poll anyway (ns since boot, `u64::MAX`:
/// never): the earliest [`Subsystem::poll_at`].
static POLL_AT: Padded<AtomicU64> = Padded(AtomicU64::new(u64::MAX));

/// The soonest after a poll that a deadline polls again (ns): a stack that
/// can't send what it has yet (its device's queue full) asks for at once.
const POLL_AT_MIN_NS: u64 = 1_000_000;

/// A connection the kernel serves (a host bridge, a kernel listener's)
/// changed: the devices are polled soon (`poll_if_due`), now if the
/// kernel lock is free, else when it's let go of.
pub fn poll_soon() {
    DUE.store(true, SeqCst);
    if !cores::held() {
        poll_if_due();
    }
}

/// A device's interrupt came (`irq`).
pub(crate) fn devices_interrupted() {
    DUE.store(true, SeqCst);
}

/// Something is due when the kernel lock is let go of (a failed launch's
/// abort): never acted on here, under the caller.
pub(crate) fn due() {
    DUE.store(true, SeqCst);
}

/// True if a poll is due ([`due`], an interrupt, a connection changed).
pub(crate) fn is_due() -> bool {
    DUE.load(SeqCst)
}

/// When the devices are due a poll with nothing having come (ns since
/// boot): a waiting core wakes for it, a running one's timer fires.
pub(crate) fn poll_at() -> u64 {
    POLL_AT.load(Relaxed)
}

/// Polls the devices if they're due (a deadline that passed makes them
/// due once: it's cleared as it's taken). True if it polled here.
///
/// - If the core with the idle duty sleeps, it's woken to poll them: not
///   the core whose syscall made them due, whose thread would wait for
///   the poll (a program that streams through a kernel-served connection
///   would wait for one at each read and write).
/// - Else here, if the kernel lock is free.
/// - Else its holder polls them: it looks after letting go
///   ([`cores::unlock`]), and whoever made them due did so before trying.
///   So a caller that didn't poll leaves it at that: looking again while
///   the lock is held would only spin on it.
pub(crate) fn poll_if_due() -> bool {
    let at = POLL_AT.load(Relaxed);
    if clock::uptime_ns() >= at
        && POLL_AT
            .compare_exchange(at, u64::MAX, Relaxed, Relaxed)
            .is_ok()
    {
        DUE.store(true, SeqCst);
    }
    if !DUE.load(SeqCst) || cores::wake_duty() || !cores::try_lock() {
        return false;
    }
    poll_devices();
    cores::unlock();
    true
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
///
/// `s` is `&'static` because handlers capture it, so an instance is never
/// dropped. That is why a process made at run time hands its setup (its
/// image) to the next process of its program instead of freeing it
/// ([`Process::release`]).
pub fn register_subsystem(s: &'static dyn Subsystem) {
    let k = get();
    // SAFETY: used only with the kernel lock held, which no other core has then.
    match unsafe { SETTING_UP } {
        Some(p) if k.subsystems.frozen.load(Relaxed) => {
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
