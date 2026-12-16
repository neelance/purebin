//! Domains: groups of processes, each with process and thread ids of its
//! own and a lock of its own. Each process `setup` makes, and each that
//! kernel code starts ([`Program::spawn`], e.g. a tool's execution in
//! `purebin_run`), begins a domain; the processes it starts (`fork`,
//! `vfork`, `posix_spawn`) join it.
//!
//! Every domain is a fork of a *frozen* one: a domain nothing in can run,
//! which takes no ids and no processes. The root domain is frozen from
//! boot and has no processes; the domain of a process `setup` makes or
//! kernel code starts is a fork of it, so its ids count from 1: such a
//! process is pid 1 and its children follow, whatever else the kernel
//! runs. What an execution sees doesn't depend on how many ran before it
//! or beside it.
//!
//! A domain is frozen when its process is stopped for good
//! ([`Process::stop`]): its threads leave the scheduler, and its process
//! stays as it was. Each clone of it ([`Stopped::clone_running`]) is in a
//! fork of that domain and goes on from there: its process keeps the
//! pid, its threads their ids, and its ids count on from the frozen
//! domain's. A thread of the frozen domain making an id or a process
//! joining it is a kernel bug, and panics.
//!
//! Kernel code outside a trap is in no domain ([`current`] is `None`): it
//! runs under the kernel lock.
//!
//! Processes of different domains share nothing the harness didn't give
//! them both (files, a `purebin_net::Net`, the graph). So a domain's
//! threads take its lock, not the kernel lock, for what touches only
//! their processes: their state, their memory, waits on their futexes
//! (`cores`' module docs say which traps). A domain's slot is reused
//! once its last process is released.
//!
//! [`Program::spawn`]: crate::Program::spawn
//! [`Process::stop`]: crate::Process::stop
//! [`Stopped::clone_running`]: crate::process::Stopped::clone_running
use core::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use core::fmt;

use crate::lock::Lock;
use crate::{clock, cores, thread};

/// A domain ([module docs](self)).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Domain(pub(crate) u32);

impl Domain {
    /// The root domain, frozen from boot ([module docs](self)).
    pub(crate) const ROOT: Domain = Domain(0);

    /// Its slot, below [`MAX_DOMAINS`]: no other domain has it at the same
    /// time (a slot is reused once its domain's processes are released).
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// Most domains at once, the root included: one per process a
/// kernel starts (a graph's runs at once, their clones), so far more than
/// a kernel runs; at least 128 bytes each (a slot is aligned to 128).
pub const MAX_DOMAINS: usize = 4096;

/// The domain whose thread's trap the calling core runs, if any (not the
/// idle duty, not boot).
pub fn current() -> Option<Domain> {
    entered()
}

#[repr(align(128))] // its lock is taken on its cores only
struct Slot {
    /// The next process or thread id.
    next_id: AtomicU64,
    /// Its processes that aren't released.
    processes: AtomicU32,
    /// In use, from [`fork`] until its last process is released (the
    /// root's always).
    taken: AtomicBool,
    /// Nothing in it can run: it takes no ids and no processes, and only
    /// a frozen domain can be forked.
    frozen: AtomicBool,
    /// Which domain it is in reports: the domains made before it, plus 1.
    serial: AtomicU64,
    /// Its processes' lock.
    lock: Lock,
}

static SLOTS: [Slot; MAX_DOMAINS] = {
    let mut slots = [const {
        Slot {
            next_id: AtomicU64::new(1),
            processes: AtomicU32::new(0),
            taken: AtomicBool::new(false),
            frozen: AtomicBool::new(false),
            serial: AtomicU64::new(0),
            lock: Lock::new(),
        }
    }; MAX_DOMAINS];
    // The root: taken and frozen for good, its ids from 1.
    slots[Domain::ROOT.0 as usize].taken = AtomicBool::new(true);
    slots[Domain::ROOT.0 as usize].frozen = AtomicBool::new(true);
    slots
};

/// Domains made so far.
static MADE: AtomicU64 = AtomicU64::new(0);

fn slot(d: Domain) -> &'static Slot {
    &SLOTS[d.0 as usize]
}

/// A new domain forked from `parent`, which must be frozen: empty until
/// a process joins it ([`join`]), its ids going on from `parent`'s (from
/// 1 for the root's forks). Under the kernel lock.
pub(crate) fn fork(parent: Domain) -> Domain {
    let from = slot(parent);
    assert!(
        from.frozen.load(Acquire),
        "a domain forked while it can run (kernel bug)"
    );
    let i = (0..MAX_DOMAINS)
        .find(|&i| !SLOTS[i].taken.load(Acquire))
        .expect("too many domains at once (MAX_DOMAINS)");
    let s = &SLOTS[i];
    s.next_id.store(from.next_id.load(Relaxed), Relaxed);
    s.processes.store(0, Relaxed);
    s.frozen.store(false, Relaxed);
    s.serial.store(MADE.fetch_add(1, Relaxed) + 1, Relaxed);
    s.taken.store(true, Release);
    Domain(i as u32)
}

/// Nothing in `d` runs any more: its process is stopped for good
/// ([`Process::stop`](crate::Process::stop)).
pub(crate) fn freeze(d: Domain) {
    slot(d).frozen.store(true, Release);
}

/// A new process or thread id in `d`, which isn't frozen.
pub(crate) fn new_id(d: Domain) -> u64 {
    let s = slot(d);
    assert!(
        !s.frozen.load(Acquire),
        "an id made in a frozen domain (kernel bug)"
    );
    s.next_id.fetch_add(1, Relaxed)
}

/// How many processes of `d` aren't released.
pub(crate) fn processes(d: Domain) -> u32 {
    slot(d).processes.load(Relaxed)
}

/// A process joins `d`, which isn't frozen.
pub(crate) fn join(d: Domain) {
    let s = slot(d);
    assert!(
        !s.frozen.load(Acquire),
        "a process joined a frozen domain (kernel bug)"
    );
    s.processes.fetch_add(1, Relaxed);
}

/// A process of `d` was released: the last one frees its slot.
pub(crate) fn released(d: Domain) {
    let s = slot(d);
    if s.processes.fetch_sub(1, AcqRel) == 1 {
        s.taken.store(false, Release);
    }
}

/// Takes `d`'s lock for its processes' state (`Process::state`): the
/// returned lock, let go of when the borrow ends.
///
/// The order of locks (`cores`' module docs): a core takes a domain's lock
/// before the thread table's, and holds no other domain's unless it holds
/// the kernel lock.
#[track_caller]
pub(crate) fn lock_state(d: Domain) -> &'static Lock {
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
    l
}

/// Like [`lock_state`], but `None` if another core holds the lock.
pub(crate) fn try_lock_state(d: Domain) -> Option<&'static Lock> {
    let l = &slot(d).lock;
    l.try_lock().then_some(l)
}

/// The calling core's thread runs kernel code (a trap) under its
/// domain's lock.
pub(crate) fn enter(d: Domain) {
    debug_assert!(!cores::held() && !holds_domain_lock());
    slot(d).lock.lock();
    cores::mine().entered.store(d.0 + 1, Relaxed);
}

/// The trap is done: the calling core lets go of its thread's lock, and of
/// the kernel lock if it took that too ([`upgrade`]).
pub(crate) fn leave() {
    let d = cores::mine().entered.swap(0, Relaxed);
    if d != 0 {
        slot(Domain(d - 1)).lock.unlock();
    }
    if cores::held() {
        cores::unlock();
    }
}

/// The domain whose lock the calling core holds for its thread, if any.
pub(crate) fn entered() -> Option<Domain> {
    match cores::mine().entered.load(Relaxed) {
        0 => None,
        d => Some(Domain(d - 1)),
    }
}

/// True if the calling core holds a domain's lock for its thread.
pub(crate) fn holds_domain_lock() -> bool {
    entered().is_some_and(|d| slot(d).lock.held())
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
        crate::arch::spin();
    }
    for s in &SLOTS {
        while s.taken.load(Acquire) && !s.lock.held() && !s.lock.try_lock() {
            if clock::uptime_ns() > give_up {
                break;
            }
            crate::arch::spin();
        }
    }
}

/// Thread `tid` of a process in domain `d`, for reports: `d3 t2`.
pub(crate) struct Tid(pub Domain, pub u64);

impl fmt::Display for Tid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "d{} t{}", slot(self.0).serial.load(Relaxed), self.1)
    }
}
