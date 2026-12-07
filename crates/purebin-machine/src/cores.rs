//! The CPU cores. A kernel uses every core QEMU gives it (xtask passes
//! `-smp` with the host's count): the boot core finds the others through
//! the GIC's redistributors (`irq::probe`) and starts them with PSCI
//! (`boot`).
//!
//! The kernel runs on one core at a time: every trap takes the kernel
//! lock ([`lock`]) before it does anything and lets go of it just before
//! returning to the program. So kernel code still never runs concurrently
//! with itself, and its state needs no other locking. Programs run on all
//! the cores at once. Each core has its own stack, trap frame, running
//! thread (`thread`), current process and loaded address space (`mmu`).
//!
//! An address space runs on one core at a time (`thread`'s `pick`), so a
//! process's threads take turns on one core, as before, while other
//! processes run on the others. Its page tables then only matter to the
//! core running it, and changing them needs no other core's TLB.
//!
//! A core with nothing to run sleeps ([`sleep_until`]) until a deadline or
//! until another core [`offer`]s it work, with an interrupt (an SGI). One
//! idle core at a time has the idle duty ([`take_duty`]): it does what the
//! one core did while nothing ran (`thread`'s `pick`): it polls the
//! devices, lets the subsystems act and decides whether the kernel goes
//! on.

use core::arch::asm;
use core::hint;
use core::sync::atomic::Ordering::{Acquire, Relaxed, SeqCst};
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize};

use crate::{clock, irq};

/// Most cores the kernel uses (one bit each in [`SLEEPING`]).
pub const MAX_CORES: usize = 64;

/// The calling core's index: 0 is the boot core. Kept in `TPIDR_EL1`
/// from boot on.
#[inline]
pub fn index() -> usize {
    let i: usize;
    // SAFETY: reading a system register has no effect.
    unsafe { asm!("mrs {}, tpidr_el1", out(reg) i, options(nomem, nostack, preserves_flags)) };
    i
}

static COUNT: AtomicUsize = AtomicUsize::new(1);

/// How many cores the kernel uses.
pub fn count() -> usize {
    COUNT.load(Relaxed)
}

pub(crate) fn set_count(n: usize) {
    COUNT.store(n.min(MAX_CORES), Relaxed);
}

// The kernel lock: a ticket lock, so cores get it in the order they asked.
static NEXT: AtomicU32 = AtomicU32::new(0);
static SERVING: AtomicU32 = AtomicU32::new(0);
/// The core (plus one) asleep waiting for each ticket, by ticket modulo
/// [`MAX_CORES`]: no more tickets are out at once than there are cores.
static WAITING: [AtomicUsize; MAX_CORES] = [const { AtomicUsize::new(0) }; MAX_CORES];

/// How long (ns) a core spins for the kernel lock before it sleeps until
/// the core before it lets go. Most holds are a syscall's, far shorter;
/// a long one (the idle duty's work, boot) would keep a spinning core's
/// host thread busy for nothing.
const SPIN_NS: u64 = 50_000;

/// The longest (ns) a core sleeps for the kernel lock before it looks
/// again, in case the wake-up didn't come (`irq::wake`).
const LOCK_SLEEP_NS: u64 = 1_000_000;

/// Waits for the kernel lock and takes it. Long work under the lock stops
/// for the caller ([`contended`]).
pub(crate) fn lock() {
    WANTING.fetch_add(1, Relaxed);
    take_ticket();
    WANTING.fetch_sub(1, Relaxed);
}

fn take_ticket() {
    let ticket = NEXT.fetch_add(1, Relaxed);
    let since = clock::uptime_ns();
    while SERVING.load(Acquire) != ticket {
        if clock::uptime_ns() < since + SPIN_NS {
            hint::spin_loop();
            continue;
        }
        let slot = &WAITING[ticket as usize % MAX_CORES];
        slot.store(index() + 1, SeqCst);
        if SERVING.load(SeqCst) != ticket {
            // The timer too: the wake-up SGI may not come (`irq::wake`).
            irq::timer_at(clock::uptime_ns() + LOCK_SLEEP_NS);
            // SAFETY: waits for an interrupt (masked: it wakes the core
            // without being taken).
            unsafe { asm!("wfi", options(nomem, nostack)) };
            irq::drain();
        }
        slot.store(0, SeqCst);
    }
}

/// Cores waiting for the kernel lock, but those starting ([`lock_at_start`]).
static WANTING: AtomicUsize = AtomicUsize::new(0);

/// [`lock`] for a core that just started: it has nothing to run yet, so
/// the holder's long work doesn't stop for it ([`contended`]).
pub(crate) fn lock_at_start() {
    take_ticket();
}

/// Lets the cores waiting for the kernel lock (held by the caller) have it
/// first, then takes it again.
pub(crate) fn let_others_first() {
    unlock();
    take_ticket();
}

/// Takes the kernel lock if no core holds it or waits for it.
pub(crate) fn try_lock() -> bool {
    let s = SERVING.load(Relaxed);
    NEXT.compare_exchange(s, s.wrapping_add(1), Acquire, Relaxed)
        .is_ok()
}

/// Lets go of the kernel lock, waking the core next in line if it sleeps.
pub(crate) fn unlock() {
    let next = SERVING.load(Relaxed).wrapping_add(1);
    SERVING.store(next, SeqCst);
    let waiting = WAITING[next as usize % MAX_CORES].load(SeqCst);
    if waiting != 0 {
        irq::wake(waiting - 1);
    }
}

/// True if another core waits for the kernel lock (held by the caller),
/// a program's trap or a core that woke to run a thread: long work under
/// the lock (a subsystem's idle work) stops for it.
pub fn contended() -> bool {
    WANTING.load(Relaxed) > 0
}

/// Counts offers of work ([`offer`]): a sleeping core goes on when it
/// changed.
static WORK: AtomicU64 = AtomicU64::new(0);
/// The cores asleep in [`sleep_until`], a bit each.
static SLEEPING: AtomicU64 = AtomicU64::new(0);
/// The core with the idle duty, plus one (0: none).
static DUTY: AtomicUsize = AtomicUsize::new(0);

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
        // SAFETY: waits for an interrupt (masked: it wakes the core
        // without being taken).
        unsafe { asm!("wfi", options(nomem, nostack)) };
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
static EVENTS: AtomicU64 = AtomicU64::new(0);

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

/// Until when (ns since boot) the core with the idle duty waits.
static DUTY_UNTIL: AtomicU64 = AtomicU64::new(0);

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
