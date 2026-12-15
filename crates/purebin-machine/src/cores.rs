//! The CPU cores. A kernel uses every core QEMU gives it (xtask passes
//! `-smp` with the host's count): the boot core finds the others
//! (`irq::probe`: AArch64's GIC redistributors, x86_64's fw_cfg) and
//! starts them (`boot`: PSCI, or INIT and start-up interrupts).
//!
//! Programs run on all the cores at once, and so does kernel code, under
//! locks. Each core has its own stack, trap frame, running thread
//! (`thread`), current process and loaded address space (`mmu`). The
//! locks, in the order a core takes them (never one after a later one):
//!
//! 1. The kernel lock ([`lock`]): everything shared that has no lock of
//!    its own: subsystems and devices, the graph, files and trees, the
//!    programs. The idle duty
//!    does its work under it.
//! 2. A domain's lock (`domain`): its processes' state and descriptor
//!    tables, taken by each trap of their threads
//!    ([`domain::enter`](crate::domain)). Under the
//!    kernel lock, code may take any domain's (a process's `state()` does);
//!    without it, only its own thread's.
//! 3. The thread table's (`thread`): threads, waits and wakes.
//! 4. The heap's (`heap`), the address spaces' (`mmu::MEM`), then the
//!    frame allocator's (`mmu`'s `FRAMES`), each a [`Locked`] its data is
//!    reached through, never taken twice. The console's output is a leaf
//!    too. So nothing allocates while it holds `MEM` or `FRAMES`.
//!
//! [`Locked`]: crate::lock::Locked
//!
//! So a trap takes its thread's domain lock. Page faults and the handlers on `local_list.rs`
//! touch only the calling process (its state, its memory, its futex
//! waits) and its domain's own open files, and run under that lock alone, while other domains' threads do
//! the same on other cores. Any other handler takes the kernel lock as
//! well before it runs, letting go of the domain's while it waits for it
//! (`domain::upgrade`), and so does a trap that delivers a signal (it may
//! end the process, whose hooks are the subsystems'). Something that
//! changes what a subsystem sees happens under the kernel lock.
//!
//! A process's threads run on several cores at once: their program code
//! in parallel, their traps one at a time (its domain's lock). A change to
//! its page tables reaches the TLBs of the other cores running it (`mmu`).
//!
//! A core with nothing to run sleeps ([`sleep_until`]), holding no lock,
//! until a deadline or until another core [`offer`]s it work, with an
//! interrupt (an SGI). One idle core at a time has the idle duty
//! ([`take_duty`]): it does what the one core did while nothing ran
//! (`thread`'s `pick`), under the kernel lock: it polls the devices, lets
//! the subsystems act and decides whether the kernel goes on.

use core::sync::atomic::Ordering::{Relaxed, SeqCst};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize};

use crate::{clock, irq};

/// Most cores the kernel uses (one bit each in [`SLEEPING`]).
pub const MAX_CORES: usize = 64;

/// A value alone in its cache line (128 bytes: Apple's, twice the usual):
/// for what one core changes while others read or change something else.
/// Two such things sharing a line would make every write of one cost the
/// others a miss, how much depending on where the linker put them.
#[repr(align(128))]
pub(crate) struct Padded<T>(pub(crate) T);

impl<T> core::ops::Deref for Padded<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

/// What each core keeps about itself, in one place and a cache line of its
/// own ([`mine`], [`of`]). Atomics, as other cores read some of it (`root`)
/// or write it (`gone`); the others are its core's alone.
#[repr(align(128))]
pub(crate) struct PerCore {
    /// The domain whose lock it holds for its thread, plus one (0: none),
    /// from `domain::enter` to `domain::leave`.
    pub(crate) entered: AtomicU32,
    /// The domain of the thread it runs or ran last, plus one (0: none
    /// yet), set when it takes a thread (`thread::now_runs`): what a trap
    /// enters.
    pub(crate) domain: AtomicU32,
    /// That thread's id, for reports.
    pub(crate) tid: AtomicU64,
    /// That thread ended while it ran (its process's end, on any core):
    /// set under its domain's lock, cleared when the core takes another.
    pub(crate) gone: AtomicBool,
    /// The index of the process whose code it runs
    /// (`process::switch_process`); [`NONE`] while it runs none (parked).
    pub(crate) process: AtomicUsize,
    /// Its address space (`mmu::switch_space`); [`NONE`] while it has the
    /// kernel's table alone loaded (`mmu::park`).
    pub(crate) space: AtomicUsize,
    /// The root table it has loaded; other cores look (`mmu`'s
    /// `loaded_elsewhere`).
    pub(crate) root: AtomicUsize,
    /// Its timer is as the scheduler armed it last ([`timer_kept`]).
    pub(crate) timer_kept: AtomicBool,
    /// `syscall::after_this_syscall`'s function (0: none) and argument.
    pub(crate) after_fn: AtomicUsize,
    pub(crate) after_arg: AtomicUsize,
    /// Its syscall buffer is in use (`args`' scratch).
    pub(crate) scratch_busy: AtomicBool,
    /// The handler it runs asked for the kernel lock
    /// (`syscall::kernel_lock`): it runs again with it, whatever it
    /// returned.
    pub(crate) wants_kernel_lock: AtomicBool,
    /// The `Ctx` of the syscall whose future it polls (0: none), for
    /// `Ctx::with`.
    pub(crate) ctx: AtomicUsize,
}

/// No process, no address space: a core's `process` and `space` while it
/// runs none.
pub(crate) const NONE: usize = usize::MAX;

static PER_CORE: [PerCore; MAX_CORES] = [const {
    PerCore {
        entered: AtomicU32::new(0),
        domain: AtomicU32::new(0),
        tid: AtomicU64::new(0),
        gone: AtomicBool::new(false),
        process: AtomicUsize::new(NONE),
        space: AtomicUsize::new(NONE),
        root: AtomicUsize::new(0),
        timer_kept: AtomicBool::new(false),
        after_fn: AtomicUsize::new(0),
        after_arg: AtomicUsize::new(0),
        scratch_busy: AtomicBool::new(false),
        wants_kernel_lock: AtomicBool::new(false),
        ctx: AtomicUsize::new(0),
    }
}; MAX_CORES];

/// The calling core's [`PerCore`].
#[inline]
pub(crate) fn mine() -> &'static PerCore {
    &PER_CORE[index()]
}

/// Core `c`'s [`PerCore`].
pub(crate) fn of(c: usize) -> &'static PerCore {
    &PER_CORE[c]
}

/// The calling core's index: 0 is the boot core. Kept in `TPIDR_EL1`
/// from boot on.
#[inline]
pub fn index() -> usize {
    crate::arch::core_index()
}

static COUNT: AtomicUsize = AtomicUsize::new(1);

/// How many cores the kernel uses.
pub fn count() -> usize {
    COUNT.load(Relaxed)
}

pub(crate) fn set_count(n: usize) {
    COUNT.store(n.min(MAX_CORES), Relaxed);
}

// The kernel lock: whoever is spinning for it when it's let go of takes
// it. A core that waited longer sleeps, and is woken only when none
// spins: it never holds the others up. Handing the lock on in order (a
// ticket lock) would make every core behind a sleeping one wait for its
// wake-up, which takes 100 µs and more in a nested guest: one long hold
// put every waiter to sleep, and then each handoff waited for a wake-up.

/// How long (ns) a core spins for the kernel lock before it sleeps until
/// it's let go of. Most holds are a syscall's, far shorter; a long one
/// (the idle duty's work, boot) would keep a spinning core's host thread
/// busy for nothing.
const SPIN_NS: u64 = 50_000;

/// The longest (ns) a core sleeps for the kernel lock before it looks
/// again, in case the wake-up didn't come (`irq::wake`).
const LOCK_SLEEP_NS: u64 = 1_000_000;

/// The core holding the kernel lock, plus one (0: none): the lock itself.
static HOLDER: Padded<AtomicUsize> = Padded(AtomicUsize::new(0));
/// Cores spinning for the kernel lock.
static SPINNING: Padded<AtomicUsize> = Padded(AtomicUsize::new(0));
/// Cores asleep waiting for the kernel lock, a bit each.
static LOCK_SLEEPERS: Padded<AtomicU64> = Padded(AtomicU64::new(0));

/// The scheduler armed the calling core's timer (`thread::arm_timer`).
pub(crate) fn timer_armed() {
    mine().timer_kept.store(true, Relaxed);
}

/// True if nothing set or stopped the calling core's timer since the
/// scheduler armed it: a trap that changed no thread's deadline or slice
/// (a page fault) needn't arm it again.
pub(crate) fn timer_kept() -> bool {
    mine().timer_kept.load(Relaxed)
}

/// True if the calling core holds the kernel lock.
pub(crate) fn held() -> bool {
    HOLDER.load(Relaxed) == index() + 1
}

/// A value only the kernel lock's holder reaches, for a `static` that
/// holds a `Cell` or a `RefCell`: setup, handlers that take the kernel
/// lock, subsystems, the idle duty. Reaching it checks, in debug builds,
/// that the calling core holds the lock: forgetting to is a panic, not a
/// data race.
pub struct KernelLocked<T>(T);

// SAFETY: every access goes through `Deref`, by the kernel lock's holder
// only (checked in debug builds), and the lock orders the accesses of
// successive holders.
unsafe impl<T> Sync for KernelLocked<T> {}

impl<T> KernelLocked<T> {
    pub const fn new(value: T) -> Self {
        KernelLocked(value)
    }
}

impl<T> core::ops::Deref for KernelLocked<T> {
    type Target = T;
    fn deref(&self) -> &T {
        debug_assert!(held(), "a KernelLocked static reached without the kernel lock");
        &self.0
    }
}

/// Waits for the kernel lock and takes it. Long work under the lock stops
/// for the caller ([`contended`]). The caller holds no other lock (it
/// comes first: [module docs](self)).
pub(crate) fn lock() {
    debug_assert!(
        !held() && !crate::domain::holds_domain_lock() && !crate::thread::sched_held(),
        "the kernel lock taken after another (kernel bug)"
    );
    WANTING.fetch_add(1, Relaxed);
    let me = index() + 1;
    let bit = 1u64 << index();
    SPINNING.fetch_add(1, SeqCst);
    loop {
        let since = clock::uptime_ns();
        while clock::uptime_ns() < since + SPIN_NS {
            if take(me) {
                SPINNING.fetch_sub(1, SeqCst);
                WANTING.fetch_sub(1, Relaxed);
                return;
            }
            crate::arch::spin();
        }
        // Asleep from now on, as `unlock` sees it, then a last look: a
        // holder that let go before this saw it still spinning and woke
        // no one.
        LOCK_SLEEPERS.fetch_or(bit, SeqCst);
        SPINNING.fetch_sub(1, SeqCst);
        if take(me) {
            LOCK_SLEEPERS.fetch_and(!bit, SeqCst);
            WANTING.fetch_sub(1, Relaxed);
            return;
        }
        // The timer too: the wake-up SGI may not come (`irq::wake`).
        irq::timer_at(clock::uptime_ns() + LOCK_SLEEP_NS);
        // Masked: the interrupt wakes the core without being taken.
        crate::arch::wait_for_interrupt();
        irq::drain();
        SPINNING.fetch_add(1, SeqCst);
        LOCK_SLEEPERS.fetch_and(!bit, SeqCst);
    }
}

/// Takes the kernel lock for core `me` (plus one) if no core holds it.
fn take(me: usize) -> bool {
    HOLDER.load(Relaxed) == 0 && HOLDER.compare_exchange(0, me, SeqCst, Relaxed).is_ok()
}

/// Cores waiting for the kernel lock.
static WANTING: Padded<AtomicUsize> = Padded(AtomicUsize::new(0));

/// Takes the kernel lock if no core holds it or waits for it.
pub(crate) fn try_lock() -> bool {
    // After the store that made the devices due (`subsystem::poll_if_due`),
    // so a holder letting go meanwhile sees that, or this sees it gone.
    WANTING.load(SeqCst) == 0 && take(index() + 1)
}

/// Lets go of the kernel lock, waking a core asleep waiting for it if none
/// spins.
/// Devices that became due while it was held are polled then
/// (`subsystem::poll_if_due`: by the idle duty's core if it sleeps, else
/// by this one if no other waits for the lock, else by that one when it
/// lets go).
pub(crate) fn unlock() {
    debug_assert!(
        held(),
        "the kernel lock let go of by a core that doesn't hold it"
    );
    HOLDER.store(0, SeqCst);
    // A spinning core takes it, and lets go in turn; the last to stop
    // spinning looks again before it sleeps (`lock`). A sleeper's bit is
    // cleared here, so it is woken once: it spins when it wakes, and
    // sleeps again with its bit set.
    let sleepers = LOCK_SLEEPERS.load(SeqCst);
    if sleepers != 0 && SPINNING.load(SeqCst) == 0 {
        let bit = 1u64 << sleepers.trailing_zeros();
        if LOCK_SLEEPERS.fetch_and(!bit, SeqCst) & bit != 0 {
            irq::wake(bit.trailing_zeros() as usize);
        }
    }
    crate::subsystem::poll_if_due();
}

/// True if another core waits for the kernel lock (held by the caller),
/// a program's trap or a core that woke to run a thread: long work under
/// the lock (a subsystem's idle work) stops for it.
pub fn contended() -> bool {
    WANTING.load(Relaxed) > 0
}

/// Counts offers of work ([`offer`]): a sleeping core goes on when it
/// changed.
static WORK: Padded<AtomicU64> = Padded(AtomicU64::new(0));
/// The cores asleep in [`sleep_until`], a bit each.
static SLEEPING: Padded<AtomicU64> = Padded(AtomicU64::new(0));
/// The core with the idle duty, plus one (0: none).
static DUTY: Padded<AtomicUsize> = Padded(AtomicUsize::new(0));

/// The count of offers so far, for [`sleep_until`].
pub(crate) fn work() -> u64 {
    WORK.load(SeqCst)
}

/// There is work another core may take (a thread it can run): wakes one
/// sleeping core.
pub(crate) fn offer() {
    WORK.fetch_add(1, SeqCst);
    let sleeping = SLEEPING.load(SeqCst);
    if sleeping != 0 {
        irq::wake(sleeping.trailing_zeros() as usize);
    }
}

/// There is work for core `core` (a thread that last ran there): wakes it
/// if it sleeps.
pub(crate) fn offer_to(core: usize) {
    WORK.fetch_add(1, SeqCst);
    if SLEEPING.load(SeqCst) & 1 << core != 0 {
        irq::wake(core);
    }
}

/// Sleeps until `until` (ns since boot), or until work is offered after
/// [`work`] read `seen`. Called without the kernel lock.
pub(crate) fn sleep_until(until: u64, seen: u64) {
    let bit = 1u64 << index();
    SLEEPING.fetch_or(bit, SeqCst);
    if WORK.load(SeqCst) == seen {
        irq::timer_at(until);
        // Masked: the interrupt wakes the core without being taken.
        crate::arch::wait_for_interrupt();
        irq::drain();
    }
    SLEEPING.fetch_and(!bit, SeqCst);
}

/// Takes the idle duty, unless another core has it. True if the calling
/// core has it.
pub(crate) fn take_duty() -> bool {
    let me = index() + 1;
    match DUTY.compare_exchange(0, me, Relaxed, Relaxed) {
        Ok(_) => true,
        Err(holder) => holder == me,
    }
}

/// Counts what the subsystems' idle work may act on (a process ended, a
/// device poll woke a thread): while threads run on other cores, the idle
/// duty does that work when it changed ([`event`]).
static EVENTS: Padded<AtomicU64> = Padded(AtomicU64::new(0));

/// The count of [`event`]s so far.
pub(crate) fn events() -> u64 {
    EVENTS.load(SeqCst)
}

/// Something the subsystems' idle work may act on happened: the core with
/// the idle duty wakes to do it.
pub(crate) fn event() {
    EVENTS.fetch_add(1, SeqCst);
    let holder = DUTY.load(Relaxed);
    if holder != 0 && holder != index() + 1 {
        WORK.fetch_add(1, SeqCst);
        if SLEEPING.load(SeqCst) & 1 << (holder - 1) != 0 {
            irq::wake(holder - 1);
        }
    }
}

/// Wakes the core with the idle duty if it sleeps and isn't the caller:
/// work it can do instead of a core that runs threads. True if it did.
pub(crate) fn wake_duty() -> bool {
    let holder = DUTY.load(Relaxed);
    if holder == 0 || holder == index() + 1 || SLEEPING.load(SeqCst) & 1 << (holder - 1) == 0 {
        return false;
    }
    irq::wake(holder - 1);
    true
}

/// Until when (ns since boot) the core with the idle duty waits.
static DUTY_UNTIL: Padded<AtomicU64> = Padded(AtomicU64::new(0));

/// The core with the idle duty waits until `until`.
pub(crate) fn duty_waits_until(until: u64) {
    DUTY_UNTIL.store(until, Relaxed);
}

/// The calling core has just become idle without the idle duty. The core
/// with it wakes to look again if that changes what it waits for: a
/// deadline before `until`, or no thread running anywhere (`all_idle`),
/// so it polls the devices.
pub(crate) fn nudge_duty(deadline: Option<u64>, all_idle: bool) {
    let holder = DUTY.load(Relaxed);
    let sooner = deadline.is_some_and(|d| d < DUTY_UNTIL.load(Relaxed));
    if holder != 0 && (all_idle || sooner) {
        WORK.fetch_add(1, SeqCst);
        irq::wake(holder - 1);
    }
}

/// True if the calling core has the idle duty.
pub(crate) fn has_duty() -> bool {
    DUTY.load(Relaxed) == index() + 1
}

/// Gives up the idle duty, if the calling core has it (it runs a thread
/// now): a sleeping core wakes to take it.
pub(crate) fn drop_duty() {
    if DUTY
        .compare_exchange(index() + 1, 0, Relaxed, Relaxed)
        .is_ok()
    {
        offer();
    }
}
