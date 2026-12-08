//! Domains: groups of processes, each with process and thread ids of its
//! own and a lock of its own. Each process `setup` makes, and each that
//! kernel code starts ([`Program::spawn`], e.g. a tool's execution in
//! `purebin_run`), begins a domain; the processes it starts (`fork`,
//! `vfork`, `posix_spawn`) join it. The default domain has no processes:
//! it stands for kernel code outside a trap, under the kernel lock.
//!
//! A domain's ids count from 1, so such a process is pid 1 and its
//! children follow, whatever else the kernel runs: what an execution sees
//! doesn't depend on how many ran before it or beside it.
//!
//! A domain may be stopped for good ([`Process::stop`]): its threads leave
//! the scheduler, and its process stays as it was. Each clone of it
//! ([`Stopped::clone_running`]) is a domain that goes on from there: its
//! process keeps the pid, its threads their ids, and its ids count on
//! from the stopped domain's.
//!
//! Processes of different domains share nothing the harness didn't give
//! them both (files, a `purebin_net::Net`, the graph). So a domain's
//! threads take its lock, not the kernel lock, for what touches only
//! their processes: their state, their memory, waits on their futexes
//! (`cores`' module docs say which traps). The default domain's lock is
//! the kernel lock. A domain's slot is reused once its last process is
//! released.
//!
//! [`Program::spawn`]: crate::Program::spawn
//! [`Process::stop`]: crate::Process::stop
//! [`Stopped::clone_running`]: crate::process::Stopped::clone_running
use core::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use core::{fmt, hint};

use crate::cores::{self, MAX_CORES};
use crate::lock::Lock;
use crate::{clock, subsystem, thread};

/// A domain ([module docs](self)).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Domain(pub(crate) u32);

impl Domain {
    /// Kernel code outside a trap ([module docs](self)).
    pub const DEFAULT: Domain = Domain(0);

    /// Its slot, below [`MAX_DOMAINS`]: no other domain has it at the same
    /// time (a slot is reused once its domain's processes are released).
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// Most domains at once, the default one included.
pub const MAX_DOMAINS: usize = 256;

/// The domain whose thread's trap the calling core runs, if any (not the
/// idle duty, not boot).
pub fn current() -> Option<Domain> {
    entered()
}

struct Slot {
    /// The next process or thread id.
    next_id: AtomicU64,
    /// Its processes that aren't released.
    processes: AtomicU32,
    /// In use, from [`new`] until its last process is released.
    taken: AtomicBool,
    /// Which domain it is in reports: the domains made before it, plus 1.
    serial: AtomicU64,
    /// Its processes' lock (unused for the default domain: the kernel
    /// lock).
    lock: Lock,
}

static SLOTS: [Slot; MAX_DOMAINS] = [const {
    Slot {
        next_id: AtomicU64::new(1),
        processes: AtomicU32::new(0),
        taken: AtomicBool::new(false),
        serial: AtomicU64::new(0),
        lock: Lock::new(),
    }
}; MAX_DOMAINS];

/// Domains made so far.
static MADE: AtomicU64 = AtomicU64::new(0);

fn slot(d: Domain) -> &'static Slot {
    &SLOTS[d.0 as usize]
}

/// A new domain, empty until a process joins it ([`join`]), with ids from
/// 1. Under the kernel lock.
pub(crate) fn new() -> Domain {
    with_ids_from(1)
}

/// A new domain whose ids go on from `d`'s: for a clone of a stopped
/// domain, whose processes keep their ids. Under the kernel lock.
pub(crate) fn clone(d: Domain) -> Domain {
    with_ids_from(slot(d).next_id.load(Relaxed))
}

fn with_ids_from(first_id: u64) -> Domain {
    let i = (1..MAX_DOMAINS)
        .find(|&i| !SLOTS[i].taken.load(Acquire))
        .expect("too many domains at once (MAX_DOMAINS)");
    let s = &SLOTS[i];
    s.next_id.store(first_id, Relaxed);
    s.processes.store(0, Relaxed);
    s.serial.store(MADE.fetch_add(1, Relaxed) + 1, Relaxed);
    s.taken.store(true, Release);
    Domain(i as u32)
}

/// A new process or thread id in `d`.
pub(crate) fn new_id(d: Domain) -> u64 {
    slot(d).next_id.fetch_add(1, Relaxed)
}

/// How many processes of `d` aren't released.
pub(crate) fn processes(d: Domain) -> u32 {
    slot(d).processes.load(Relaxed)
}

/// A process joins `d`.
pub(crate) fn join(d: Domain) {
    slot(d).processes.fetch_add(1, Relaxed);
}

/// A process of `d` was released: the last one frees its slot.
pub(crate) fn released(d: Domain) {
    let s = slot(d);
    if s.processes.fetch_sub(1, AcqRel) == 1 && d != Domain::DEFAULT {
        s.taken.store(false, Release);
    }
}

/// Takes `d`'s lock for its processes' state (`Process::state`): the
/// returned lock, let go of when the borrow ends. The default domain's is
/// the kernel lock, which the caller holds already: `None`.
///
/// The order of locks (`cores`' module docs): a core takes a domain's lock
/// before the thread table's, and holds no other domain's unless it holds
/// the kernel lock.
#[track_caller]
pub(crate) fn lock_state(d: Domain) -> Option<&'static Lock> {
    if d == Domain::DEFAULT {
        debug_assert!(
            cores::held(),
            "a process of the default domain used without the kernel lock (kernel bug)"
        );
        return None;
    }
    let l = &slot(d).lock;
    if !l.held() {
        debug_assert!(
            !thread::sched_held(),
            "a process's state used under the thread table's lock (kernel bug)"
        );
        debug_assert!(
            cores::held() || !holds_domain_lock(),
            "a process of another domain used without the kernel lock (kernel bug)"
        );
    }
    l.lock();
    Some(l)
}

/// Like [`lock_state`], but `None` if another core holds the lock (or,
/// for the default domain, the caller doesn't hold the kernel lock).
pub(crate) fn try_lock_state(d: Domain) -> Option<Option<&'static Lock>> {
    if d == Domain::DEFAULT {
        return cores::held().then_some(None);
    }
    let l = &slot(d).lock;
    l.try_lock().then_some(Some(l))
}

/// The domain whose lock each core holds for its thread, plus one (0:
/// none), from [`enter`] to [`leave`].
static THREAD: [AtomicU32; MAX_CORES] = [const { AtomicU32::new(0) }; MAX_CORES];

/// The calling core's thread runs kernel code (a trap) under its
/// domain's lock: the kernel lock for the default domain.
pub(crate) fn enter(d: Domain) {
    if d == Domain::DEFAULT {
        cores::lock();
        // What a subsystem waits for may change (`subsystem::changes`).
        subsystem::changed();
    } else {
        debug_assert!(!cores::held() && !holds_domain_lock());
        slot(d).lock.lock();
    }
    THREAD[cores::index()].store(d.0 + 1, Relaxed);
}

/// The trap is done: the calling core lets go of its thread's lock, and of
/// the kernel lock if it took that too ([`upgrade`]).
pub(crate) fn leave() {
    let d = THREAD[cores::index()].swap(0, Relaxed);
    if d > 1 {
        slot(Domain(d - 1)).lock.unlock();
    }
    if cores::held() {
        cores::unlock();
    }
}

/// The domain whose lock the calling core holds for its thread, if any.
pub(crate) fn entered() -> Option<Domain> {
    match THREAD[cores::index()].load(Relaxed) {
        0 => None,
        d => Some(Domain(d - 1)),
    }
}

/// True if the calling core holds a domain's lock (not the default's) for
/// its thread.
pub(crate) fn holds_domain_lock() -> bool {
    entered().is_some_and(|d| d != Domain::DEFAULT && slot(d).lock.held())
}

/// The calling core's thread needs the kernel lock as well as its
/// domain's (a handler that isn't local, the end of its process). Locks
/// are taken in that order, so it lets go of its domain's lock while it
/// waits. True if it held the kernel lock already; false if it waited, and
/// what another core did meanwhile may have ended its process
/// ([`thread::current_gone`]).
pub(crate) fn upgrade() -> bool {
    if cores::held() {
        return true;
    }
    let d = entered().expect("upgrade outside a trap");
    // What a subsystem waits for may change (`subsystem::changes`): it
    // changes only under the kernel lock.
    subsystem::changed();
    let l = &slot(d).lock;
    l.unlock();
    assert!(
        !l.held(),
        "a domain's lock held across an upgrade (kernel bug)"
    );
    cores::lock();
    l.lock();
    false
}

/// The kernel exits: the calling core takes the kernel lock and every
/// domain's, so no other core runs kernel code while the exit's reports
/// and hooks do. A lock it can't get within a while (a core stuck while
/// holding it, behind a panic) it goes without.
pub(crate) fn stop_others() {
    let give_up = clock::uptime_ns() + 200_000_000;
    if holds_domain_lock() && !cores::held() {
        // The kernel lock first, then the domains' (in that order).
        if let Some(d) = entered() {
            slot(d).lock.unlock();
        }
    }
    while !cores::held() && !cores::try_lock() {
        if clock::uptime_ns() > give_up {
            break;
        }
        hint::spin_loop();
    }
    for s in SLOTS.iter().skip(1) {
        while s.taken.load(Acquire) && !s.lock.held() && !s.lock.try_lock() {
            if clock::uptime_ns() > give_up {
                break;
            }
            hint::spin_loop();
        }
    }
}

/// Thread `tid` of a process in domain `d`, for reports: `t2`, or `d3 t2`
/// outside the default domain.
pub(crate) struct Tid(pub Domain, pub u64);

impl fmt::Display for Tid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Domain::DEFAULT => write!(f, "t{}", self.1),
            d => write!(f, "d{} t{}", slot(d).serial.load(Relaxed), self.1),
        }
    }
}
