//! Threads on the cores: a fixed table of program threads, preemptive
//! switching, and blocking with timeouts.
//!
//! How it works: the kernel has a stack per core and never blocks inside a
//! handler. Every trap saves the program's registers in a [`TrapFrame`] on
//! the core's stack and restores them on return. So switching threads
//! means: after a syscall handler ran, copy the frame into the current
//! thread's slot and load another thread's into it. The FP/SIMD registers
//! and `TPIDR_EL0`, which traps don't save, are switched with it.
//!
//! Each core runs a thread of its own ([`Thread`]'s `on`). A process's
//! threads run on any cores, several at once ([`crate::cores`]). A core
//! picking a thread takes any it may run, preferring those it ran last;
//! one that finds none sleeps until another core offers it one, or a
//! deadline. A process being stopped ([`take_out`]) is frozen: its threads
//! aren't picked, and a core running one is interrupted to leave it.
//!
//! A thread runs until it blocks ([`Ctx::block`](crate::Ctx::block), or
//! waits for a future: [`Ctx::wait`](crate::Ctx::wait)), yields
//! ([`Ctx::yield_now`](crate::Ctx::yield_now)) or exits, or until it
//! has run for [`SLICE_NS`] while another thread is runnable. Then it gives
//! way at its next syscall, or when the timer interrupts it (`preempt`).
//! The timer is always armed while a program runs, for the end of the
//! slice or a sleeping thread's deadline; it also polls devices during a
//! long computation. So a program busy with syscalls that never block (npm
//! installing) doesn't keep a woken server from answering, and a thread
//! computing without syscalls doesn't starve the others (V8's compiler
//! threads, a spinning lock).
//!
//! When every thread is blocked, the cores wait for the earliest deadline,
//! one of them polling the devices. Without one, the kernel goes on only
//! while a thread runs on another core, a thread waits for the host
//! ([`Ctx::block_for_host`](crate::Ctx::block_for_host), or a future that
//! says so; a helper's doesn't count: [`Process::helper`]) or a subsystem
//! expects work from outside
//! ([`Subsystem::keeps_alive`](crate::Subsystem::keeps_alive)). Otherwise
//! it exits if no thread is left, else reports a deadlock and exits with
//! [`Failure::DEADLOCK`]. With no thread left and the exit code unknown because
//! what it needs waits behind a failure, it names the failures and exits
//! with [`Failure::BEHIND_FAILURE`]. `pick` is the one place this is decided.
//!
//! A process's main thread has its pid as thread id. Single-threaded
//! programs take the same path, the timer included: most kernels run more
//! than one thread, and one path is the one the tests exercise.
//!
//! ## Waiting
//!
//! A thread waits in one of two ways, by what it waits for.
//!
//! **For something that ends without the program** (a cache read, a host
//! file, a graph value such as a run's output): the handler waits for a
//! future. The thread parks it with a waker of its own, and the future is
//! polled again when that waker fires, under the locks the handler ran
//! under, with a fresh [`Ctx`](crate::Ctx) on each poll. Its output is the
//! syscall's result. The future is kept until it finishes, so it keeps its
//! progress, may commit as it goes, and may be an `async` block. A handler
//! that only needs something to be there (a file's bytes) goes on if it
//! is, else waits for it and then runs again from the start
//! ([`Ctx::run_again_after`](crate::Ctx::run_again_after)).
//!
//! - Such a wait is uninterruptible, as Linux's disk reads are: a signal
//!   is delivered once the future finished, and there is no deadline.
//! - A snapshot ([`take_out`]) waits until no thread of the process has a
//!   parked future; the process's other threads run on meanwhile, so a
//!   future may also depend on them, and what is copied is the process as
//!   it is then. A future that only waits before running the syscall
//!   again holds no progress: a snapshot drops it instead, as it rewinds
//!   a restarting wait, and the copy runs the syscall again. Otherwise
//!   only a process's end drops a future.
//! - The future must finish: a value that failed or can't be had ends it
//!   with an error.
//! - A future that waits for the host says so, so the kernel polls the
//!   devices; one that doesn't counts as nothing to move. A future that
//!   does depend on the program (on the thread a snapshot stopped) is then
//!   reported as a deadlock ([`Failure::DEADLOCK`]), naming it.
//!
//! **For another program, or a descriptor** (a pipe, a socket, also one to
//! the Mac, a futex, a child): the handler blocks on a [`Key`] (a kernel
//! object, or a futex of its process: [`Ctx::block`](crate::Ctx::block)),
//! and
//! is woken by whoever changes what the key names. These waits stay
//! interruptible, as Linux's: a signal ends them, and the syscall runs
//! again (`SA_RESTART`) or returns `EINTR`. With [`OnWake::Restart`] the
//! handler runs again from the start when woken, so it computes its result
//! from scratch, and what it waits on keeps the waiter's state; [`take_out`]
//! rewinds such a wait so a clone runs the syscall again, and a thread's
//! `restart_deadline` keeps its deadline across runs.
//!
//! Shortcuts:
//!
//! - Every descriptor's readiness shares one key
//!   (`purebin_posix::fd::ready_key`): any change wakes every thread
//!   waiting on any descriptor, and each runs its syscall again.

use alloc::vec::Vec;
use core::cell::Cell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use core::task::{RawWaker, RawWakerVTable, Waker};
use core::{mem, ptr, slice};

use purebin_duty::{IDLE_POLL_NS, Pace, Then, View};

use crate::cores::{self, KernelLocked, MAX_CORES, Padded};
use crate::domain::{self, Domain, Tid};
use crate::lock::{Locked, LockedGuard};
use crate::process::{Label, LabelOf, Process};
use crate::syscall::Errno;
use crate::trap::TrapFrame;
use crate::mmu::UserAddr;
use crate::exit::Failure;
use crate::{clock, goals, irq, klog, mmu, nr, process, signal, simd, subsystem, syscall};

/// Thread slots the table starts with, in the kernel image; it grows
/// beyond in memory from the page allocator ([`Slots::take_unused`]).
const FIRST_SLOTS: usize = 256;
/// How long (ns) a thread runs before giving way to another runnable one.
pub const SLICE_NS: u64 = 10_000_000;

/// What the thread sees when it is woken by [`wake`]. Woken by its
/// deadline, it sees what the blocking handler returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnWake {
    /// The syscall returns this value (e.g. 0 for `futex` wait).
    Return(u64),
    /// The syscall runs again from the start, with its original arguments
    /// (e.g. `epoll_pwait` checks again which descriptors are ready). The
    /// handler must be able to compute its result from scratch. If it
    /// blocks again, the original deadline still applies: as in Starnix, a
    /// relative timeout doesn't start over on every wake-up.
    Restart,
}

/// What a blocked thread waits on ([`Ctx::block`](crate::Ctx::block)):
/// a wake of the same key ends the wait, and of no other kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// A kernel object, the same for every process ([`wake`],
    /// [`wake_objects`]).
    Object(Object),
    /// A futex: an address in the waiter's own process ([`wake_futex`],
    /// [`requeue_futex`]).
    Futex(u64),
    /// Nothing a wake names: only the deadline ends the wait (a sleep).
    Timeout,
}

/// A kernel object as a wait key: its address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Object(usize);

impl Object {
    /// `object`, by its address.
    pub fn of<T: ?Sized>(object: &T) -> Object {
        Object(object as *const T as *const () as usize)
    }

    /// A second key on the same object, for a second kind of wait on it.
    pub fn next(self) -> Object {
        Object(self.0 + 1)
    }
}

impl From<Object> for Key {
    fn from(object: Object) -> Key {
        Key::Object(object)
    }
}

/// What a blocked thread waits on: a [`Key`], or its parked future.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum On {
    Key(Key),
    /// Its future's waker ends the wait ([`Waiting::Parked`]).
    Future,
}

/// Why a thread is blocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Wait {
    on: On,
    /// When (ns since boot) the thread wakes anyway; `None`: no timeout.
    deadline: Option<u64>,
    on_wake: OnWake,
    /// Only the host can end the wait (a packet from a device), not another
    /// thread, so the kernel keeps polling for it instead of reporting a
    /// deadlock.
    host: bool,
    /// Syscall number and the register its result overwrote
    /// (`TrapFrame::syscall_clobbered`), for restarting and for reports.
    nr: usize,
    clobbered: u64,
    /// Order of blocking, so [`wake`] wakes the longest waiter first.
    seq: u64,
}

/// Where a thread is with a future it waits for
/// ([`Ctx::wait`](crate::Ctx::wait)).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Waiting {
    None,
    /// It polls one; `woken`: its waker fired meanwhile, so it doesn't block.
    Polling { woken: bool },
    /// One is parked in its process's state: the thread blocks on
    /// [`On::Future`] and, woken, runs its syscall again, which polls it.
    /// `run_again`: it only waits before the syscall runs again from the
    /// start ([`Ctx::run_again_after`](crate::Ctx::run_again_after)), so a
    /// snapshot drops it.
    Parked { run_again: bool },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Free,
    /// Running (if it is `current`) or ready to run.
    Runnable,
    /// Waiting, for this.
    Blocked(Wait),
}

use crate::simd::FpState;

#[derive(Clone, Copy)]
struct Thread {
    tid: u64,
    /// The process it belongs to (index in the kernel's process list).
    process: usize,
    state: State,
    /// `CLONE_CHILD_CLEARTID` / `set_tid_address`: zeroed and futex-woken at exit.
    clear_child_tid: UserAddr,
    /// Set when woken with [`OnWake::Restart`]: the deadline of the wait,
    /// reused if the restarted syscall blocks again.
    restart_deadline: Option<Option<u64>>,
    /// Its registers were saved when it blocked ([`syscall_done`]): the
    /// slot's frame is the newer one, the trap frame isn't saved again.
    frame_saved: bool,
    /// The wake that ended its wait, not yet applied to its registers
    /// ([`woken`]: the syscall's result, or the syscall again). A waker
    /// never writes registers, wherever they are (a trap frame of the core
    /// running it, or its slot): the core that runs the thread applies it,
    /// at the end of the syscall that blocked ([`syscall_done`]) or when
    /// the thread is switched in (`now_runs`). (A domain's local handler
    /// may wake another domain's thread, as an eventfd write does.)
    woken: Option<Wait>,
    /// Signals raised for it and not yet delivered ([`interrupt`]), and
    /// those blocked while a handler runs. Bit `n - 1` is signal `n`.
    pending: u64,
    blocked: u64,
    /// The core running it ([`NOT_ON`]: none). It stays a core's while that
    /// core's trap goes on, also once its process ended there (`Free`), so
    /// the slot isn't reused before the core leaves it.
    on: u8,
    /// The core that ran it last: while that core is idle, it runs it
    /// again (its TLB and caches may still hold its memory).
    last: u8,
    /// Its process is being stopped ([`take_out`]): no core picks it, and
    /// a core running it leaves it at its next trap.
    frozen: bool,
    /// A future it waits for. Signals wait for it to finish.
    future: Waiting,
}

impl Thread {
    /// What it waits for, if it's blocked.
    fn wait(&self) -> Option<&Wait> {
        match &self.state {
            State::Blocked(w) => Some(w),
            _ => None,
        }
    }
}

/// [`Thread`]'s `on` when no core runs it.
const NOT_ON: u8 = u8::MAX;
const _: () = assert!(MAX_CORES < NOT_ON as usize);

const EMPTY: Thread = Thread {
    tid: 0,
    process: 0,
    state: State::Free,
    clear_child_tid: UserAddr::NULL,
    restart_deadline: None,
    frame_saved: false,
    woken: None,
    pending: 0,
    blocked: 0,
    on: NOT_ON,
    last: NOT_ON,
    frozen: false,
    future: Waiting::None,
};

/// A thread's registers while no core runs it: kept apart from its
/// [`Thread`] (`Slots::regs`), so the scheduler's looks at its threads read
/// a few cache lines each, not the ~800 bytes of registers.
#[derive(Clone, Copy)]
struct Regs {
    frame: TrapFrame,
    fp: FpState,
    tpidr: ThreadPointer,
}

const NO_REGS: Regs = Regs {
    frame: TrapFrame::ZERO,
    fp: FpState::ZERO,
    tpidr: ThreadPointer(0),
};

/// A thread's thread pointer (libc's TLS: TPIDR_EL0, the FS base), one
/// the register takes: a program's value goes through [`new`](Self::new)
/// (`clone`'s tls, `arch_prctl`), and only this reaches the register
/// (`arch::set_thread_pointer`). On x86_64 that's an address in the user
/// half: writing one that isn't canonical faults in the kernel.
#[derive(Clone, Copy)]
pub struct ThreadPointer(u64);

impl ThreadPointer {
    /// `v` as a thread pointer, or `None` if the register can't take it
    /// (the caller answers `EPERM`, as Linux).
    pub fn new(v: u64) -> Option<ThreadPointer> {
        crate::arch::valid_thread_pointer(v).then_some(ThreadPointer(v))
    }
    /// The one the running thread has (the register holds only those).
    fn current() -> ThreadPointer {
        ThreadPointer(crate::arch::thread_pointer())
    }
    pub fn get(self) -> u64 {
        self.0
    }
}

/// What a core runs.
#[derive(Clone, Copy)]
struct Core {
    /// Its thread's slot (the last one, while it has none).
    current: usize,
    /// Set when the running thread blocked, yielded or exited: switch after
    /// the current syscall.
    reschedule: bool,
    /// When (ns since boot) the running thread got the core, for
    /// [`SLICE_NS`].
    running_since: u64,
    /// It runs a thread: one slot's `on` is this core (`Threads::set_on`).
    busy: bool,
}

struct Threads {
    slots: Slots,
    cores: [Core; MAX_CORES],
    seq: u64,
    /// A thread became runnable, or a core left one, under this hold of
    /// [`SCHED`]: the hold offers it to the cores when it ends ([`Sched`]).
    offer: bool,
}

/// The thread table's slots: [`FIRST_SLOTS`] in the kernel image, then a
/// block twice as big each time they're all taken. Indices stay; a
/// reference into the slots doesn't outlive a hold of [`SCHED`], under
/// which they grow. Each slot's registers are in a block of their own
/// (`regs`, same indices).
///
/// As a slice, the slots are those up to the highest ever used (`used`):
/// every look at the threads goes over those only, so it costs what the
/// kernel's threads need, not the table's size.
struct Slots {
    ptr: *mut Thread,
    regs: *mut Regs,
    /// How many there are.
    len: usize,
    /// Those from `used` on were never taken (at least 1: a core's
    /// `current` starts at slot 0).
    used: usize,
}

static mut FIRST: [Thread; FIRST_SLOTS] = [EMPTY; FIRST_SLOTS];
static mut FIRST_REGS: [Regs; FIRST_SLOTS] = [NO_REGS; FIRST_SLOTS];

/// A copy of `old`'s `len` entries in a fresh block for `new_len`, the rest
/// `empty`; `old` freed unless it is `first` (in the kernel image). `None`
/// if there's no memory.
///
/// # Safety
/// `old` holds `len` initialized entries and nothing else uses it.
unsafe fn regrow<T: Copy>(
    old: *mut T,
    first: *mut T,
    len: usize,
    new_len: usize,
    empty: T,
) -> Option<*mut T> {
    let new = mmu::alloc_contiguous(new_len * size_of::<T>())? as *mut T;
    // SAFETY: a fresh block for `new_len`; `old` has `len` (caller), and
    // they don't overlap.
    unsafe {
        ptr::copy_nonoverlapping(old, new, len);
        for i in len..new_len {
            new.add(i).write(empty);
        }
    }
    if old != first {
        mmu::free_contiguous(old as usize, len * size_of::<T>());
    }
    Some(new)
}

// SAFETY: the blocks the slots point to are theirs alone, reached only
// through them (under `SCHED`).
unsafe impl Send for Slots {}

impl Slots {
    /// A slot never taken, the table doubled if there's none. `None` if
    /// there's no memory for more.
    fn take_unused(&mut self) -> Option<usize> {
        if self.used == self.len {
            let len = self.len * 2;
            // SAFETY: both blocks hold `self.len` slots, used only here
            // (under `SCHED`); a block not grown is left as it was.
            unsafe {
                let ptr = regrow(self.ptr, (&raw mut FIRST).cast(), self.len, len, EMPTY)?;
                let Some(regs) = regrow(
                    self.regs,
                    (&raw mut FIRST_REGS).cast(),
                    self.len,
                    len,
                    NO_REGS,
                ) else {
                    mmu::free_contiguous(ptr as usize, len * size_of::<Thread>());
                    return None;
                };
                (self.ptr, self.regs) = (ptr, regs);
            }
            self.len = len;
        }
        self.used += 1;
        Some(self.used - 1)
    }

    /// Slot `i`'s registers.
    fn regs(&self, i: usize) -> &Regs {
        assert!(i < self.used);
        // SAFETY: an initialized entry, read under `SCHED`.
        unsafe { &*self.regs.add(i) }
    }

    /// Slot `i` and its registers, to change.
    fn both(&mut self, i: usize) -> (&mut Thread, &mut Regs) {
        assert!(i < self.used);
        // SAFETY: initialized entries of two separate blocks, changed under
        // `SCHED`.
        unsafe { (&mut *self.ptr.add(i), &mut *self.regs.add(i)) }
    }

    /// Slot `i`'s registers, to change.
    fn regs_mut(&mut self, i: usize) -> &mut Regs {
        self.both(i).1
    }
}

impl Deref for Slots {
    type Target = [Thread];
    fn deref(&self) -> &[Thread] {
        // SAFETY: `used` initialized slots; read under `SCHED` (`threads`).
        unsafe { slice::from_raw_parts(self.ptr, self.used) }
    }
}

impl DerefMut for Slots {
    fn deref_mut(&mut self) -> &mut [Thread] {
        // SAFETY: as `deref`, changed under `SCHED`.
        unsafe { slice::from_raw_parts_mut(self.ptr, self.used) }
    }
}

/// The thread table and its lock. It is taken after a domain's and the
/// kernel lock, never before (`cores`' module docs): code holding it calls
/// nothing that takes those (process state, subsystems, `pick`'s idle
/// work).
static SCHED: Padded<Locked<Threads>> = Padded(Locked::new(Threads {
    slots: Slots {
        ptr: (&raw mut FIRST).cast(),
        regs: (&raw mut FIRST_REGS).cast(),
        len: FIRST_SLOTS,
        used: 1,
    },
    cores: [Core {
        current: 0,
        reschedule: false,
        running_since: 0,
        busy: false,
    }; MAX_CORES],
    seq: 0,
    offer: false,
}));

/// A hold of [`SCHED`]: the thread table. Code under it passes `&mut
/// Threads` on, never takes it again. When it ends, the threads that
/// became runnable under it are offered to the cores (`offer_unclaimed`),
/// so no change that makes one runnable can leave the idle cores asleep.
struct Sched(LockedGuard<'static, Threads>);

#[track_caller]
fn sched() -> Sched {
    Sched(SCHED.lock())
}

impl Deref for Sched {
    type Target = Threads;
    fn deref(&self) -> &Threads {
        &self.0
    }
}

impl DerefMut for Sched {
    fn deref_mut(&mut self) -> &mut Threads {
        &mut self.0
    }
}

impl Drop for Sched {
    fn drop(&mut self) {
        if mem::take(&mut self.0.offer) {
            offer_unclaimed(&self.0);
        }
    }
}

/// The calling core runs thread `next` from now on (under `SCHED`).
fn now_runs(t: &mut Threads, next: usize) {
    let me = cores::index();
    let (s, r) = t.slots.both(next);
    if let Some(w) = s.woken.take() {
        woken(&mut r.frame, &mut s.restart_deadline, w);
    }
    t.cores[me].current = next;
    // Busy now: the threads it ran last are any core's to take.
    t.offer = true;
    let c = cores::of(me);
    c.domain
        .store(process::domain_of(t.slots[next].process).0 + 1, Relaxed);
    c.tid.store(t.slots[next].tid, Relaxed);
    c.gone.store(false, Relaxed);
}

/// Thread `s` ended (under `SCHED`); the core running it sees so at its
/// next trap ([`current_gone`]), which an interrupt brings at once.
fn ended(s: &mut Thread) {
    s.state = State::Free;
    s.woken = None;
    s.frozen = false;
    s.future = Waiting::None;
    if s.on != NOT_ON {
        cores::of(s.on as usize).gone.store(true, Release);
        // Its core leaves it at its next trap: brought now, not at the
        // slice's end (up to SLICE_NS of a process that ended).
        if s.on as usize != cores::index() {
            irq::wake(s.on as usize);
        }
    }
}

impl Threads {
    /// Slot `i` runs on core `on` now ([`NOT_ON`]: none), and that core
    /// (or the one it ran on) is busy (or idle): the one way a slot's
    /// `on` changes.
    fn set_on(&mut self, i: usize, on: u8) {
        let old = mem::replace(&mut self.slots[i].on, on);
        if old != NOT_ON {
            self.cores[old as usize].busy = false;
        }
        if on != NOT_ON {
            debug_assert!(!self.cores[on as usize].busy, "a core runs two threads");
            self.cores[on as usize].busy = true;
        }
    }

    /// The calling core's.
    fn core(&mut self) -> &mut Core {
        &mut self.cores[cores::index()]
    }

    /// The calling core's thread's slot.
    fn current(&self) -> usize {
        self.cores[cores::index()].current
    }
}

/// The running thread's id, in its process's domain. The main thread's is
/// its process's pid. The core keeps it (`now_runs`): no lock is taken.
pub fn current_tid() -> u64 {
    cores::mine().tid.load(Relaxed)
}

/// The running thread, for reports: `d3 t2`.
pub(crate) fn current_label() -> Tid {
    let c = cores::mine();
    Tid(current_domain(), c.tid.load(Relaxed))
}

/// True if the calling core's thread ended while it ran (its process
/// ended from another core): its trap is not handled, another thread
/// runs.
pub(crate) fn current_gone() -> bool {
    cores::mine().gone.load(Acquire)
}

/// True if core `c` runs no thread.
fn idle(t: &Threads, c: u8) -> bool {
    !t.cores[c as usize].busy
}

/// True if core `me` may run the thread in slot `i`: runnable, not frozen,
/// and no other core runs it. Unless its address space is `me`'s already,
/// the core it ran on last must be `me` or busy with another (an idle one
/// takes it back).
fn takeable(t: &Threads, me: usize, i: usize) -> bool {
    let s = &t.slots[i];
    if s.state != State::Runnable || s.frozen || (s.on != NOT_ON && s.on as usize != me) {
        return false;
    }
    let space = process::space_of(s.process);
    if space == usize::MAX {
        return true;
    }
    s.last == NOT_ON || s.last as usize == me || !idle(t, s.last) || mmu::loaded_here(space)
}

/// For each runnable thread that no core runs: wakes the core it last ran
/// on if that one is idle, else any sleeping core.
fn offer_unclaimed(t: &Threads) {
    let mut to = 0u64;
    let mut any = false;
    for s in t.slots.iter() {
        if s.state != State::Runnable || s.on != NOT_ON || s.frozen {
            continue;
        }
        if s.last != NOT_ON && idle(t, s.last) {
            to |= 1 << s.last;
        } else {
            any = true;
        }
    }
    while to != 0 {
        cores::offer_to(to.trailing_zeros() as usize);
        to &= to - 1;
    }
    if any {
        cores::offer();
    }
}

/// Number of threads alive.
pub fn count() -> usize {
    sched()
        .slots
        .iter()
        .filter(|s| s.state != State::Free)
        .count()
}

/// A free slot for a new thread, but never a running thread's. If that
/// thread just ended (its process `execve`d, or was ended from another
/// core), its core still has to switch away from it, and must not mistake a
/// new thread in the same slot for it.
/// The table grows if they're all taken; `None` if there's no memory for
/// more.
fn free_slot(t: &mut Threads) -> Option<usize> {
    let free = |s: &Thread| s.state == State::Free && s.on == NOT_ON;
    if let Some(i) = t.slots.iter().position(free) {
        return Some(i);
    }
    t.slots.take_unused()
}

/// A new runnable thread `tid` of process `process` (index) starting with
/// registers `frame`, in a free slot. `None` if there's no memory for one.
fn new_thread(
    t: &mut Threads,
    process: usize,
    tid: u64,
    frame: TrapFrame,
) -> Option<(&mut Thread, &mut Regs)> {
    let slot = free_slot(t)?;
    t.offer = true;
    let (s, r) = t.slots.both(slot);
    *s = Thread {
        tid,
        process,
        state: State::Runnable,
        ..EMPTY
    };
    *r = Regs { frame, ..NO_REGS };
    Some((s, r))
}

/// When a core starts, with no thread yet: waits, as the scheduler does
/// when idle, until a thread can run. On the boot core, a subsystem starts
/// what the goals need (the graph's runs). Returns that thread's registers
/// to enter it, its FP/SIMD registers and TLS loaded, holding its domain's
/// lock (`domain::leave` lets go). Called without locks.
pub(crate) fn first_runnable() -> TrapFrame {
    let cur = { sched().current() };
    let next = take_next(cur);
    switch_in(&mut sched(), next)
}

/// The thread this core runs next, after `cur`, taken: it waits until one
/// can run ([`pick`]).
fn take_next(cur: usize) -> usize {
    loop {
        let next = pick(cur);
        if take(next) {
            return next;
        }
    }
}

/// This core runs thread `next` from now on, a new slice: its process's
/// space, FP/SIMD registers and thread pointer are loaded, the timer is
/// armed. Its registers' frame, to return to.
fn switch_in(t: &mut Threads, next: usize) -> TrapFrame {
    t.core().running_since = clock::uptime_ns();
    now_runs(t, next);
    process::switch_process(t.slots[next].process);
    let r = t.slots.regs(next);
    simd::load_program(&r.fp);
    crate::arch::set_thread_pointer(r.tpidr);
    let frame = r.frame;
    arm_timer_in(t); // a new slice, and maybe a new deadline
    frame
}

/// Creates the main thread of process `process` (index), id `tid`. It
/// starts with registers `frame`, zeroed FP/SIMD registers and TLS. It's
/// offered to the cores: an idle one runs it at once, else it waits for a
/// thread to block, yield or exit.
pub(crate) fn spawn_main(frame: TrapFrame, process: usize, tid: u64) {
    new_thread(&mut sched(), process, tid, frame).expect("out of memory for a thread");
}

/// Creates a thread that starts with registers `frame` (typically a copy of
/// the caller's, with the result 0 and a new sp), the caller's FP/SIMD
/// registers, and the thread pointer `tls` (or the caller's). It belongs to the
/// caller's process and runs on any core, at once if one is idle.
/// Returns its id, or `None` if there's no memory for it.
pub fn spawn(
    frame: TrapFrame,
    tls: Option<ThreadPointer>,
    clear_child_tid: u64,
) -> Option<u64> {
    let mut sched = sched();
    let t = &mut *sched;
    let process = t.slots[t.current()].process;
    let tid = domain::new_id(process::domain_of(process));
    let (s, r) = new_thread(t, process, tid, frame)?;
    simd::save_program(&mut r.fp); // the creating thread's
    r.tpidr = tls.unwrap_or_else(ThreadPointer::current);
    s.clear_child_tid = UserAddr::new(clear_child_tid);
    Some(tid)
}

/// Creates the first thread of process `process` (index), id `tid`, which
/// runs in the caller's address space: a `vfork` child
/// (`process::Process::fork_vm`). It starts with registers `frame` and the
/// caller's FP/SIMD registers and TLS.
pub(crate) fn spawn_into(process: usize, tid: u64, frame: TrapFrame) {
    let mut sched = sched();
    let (_, r) = new_thread(&mut sched, process, tid, frame).expect("out of memory for a thread");
    simd::save_program(&mut r.fp);
    r.tpidr = ThreadPointer::current();
}

/// A thread of a stopped process as it was when it stopped
/// ([`Stopped`](crate::process::Stopped)): its registers, TLS and wait.
#[derive(Clone, Copy)]
pub(crate) struct Saved(Thread, Regs);

/// What [`take_out`] did.
pub(crate) enum TakeOut {
    /// The threads, out of the scheduler.
    Taken(Vec<Saved>),
    /// Nothing changed: the calling core runs one of them (a handler that
    /// didn't block).
    Runs,
    /// Some run on other cores. They're all frozen now (no core picks
    /// them), and those cores interrupted: each leaves its thread at the
    /// trap, and a [`cores::event`] says so. Asked again then, it takes
    /// them; [`thaw`] lets them go on instead.
    Frozen,
    /// One waits for a future ([`Ctx::wait`](crate::Ctx::wait)) that may
    /// hold progress: nothing changed, and the threads run on (frozen ones
    /// too). A [`cores::event`] says when the future finished; ask again
    /// then.
    Waits,
}

/// Takes the threads of process `process` (index) out of the scheduler, as
/// they are now, to start copies of them later ([`adopt`]).
///
/// Each must have its registers in its slot: none is the running thread,
/// unless that one blocked and was saved after its syscall's handler (the
/// calling core then runs another thread after the trap). A thread waiting
/// to run its syscall again on a wake ([`OnWake::Restart`]) is saved as
/// woken. A copy runs the syscall again, so it sees the copy's
/// descriptors; that's a spurious wake, which such a syscall allows. A
/// wait for a futex (an address in the process) stays, with its deadline.
pub(crate) fn take_out(process: usize) -> TakeOut {
    let mut sched = sched();
    let t = &mut *sched;
    let mut saved = Vec::new();
    let me = cores::index() as u8;
    let of_process = |s: &Thread| s.process == process && s.state != State::Free;
    let elsewhere = |s: &Thread| s.on != NOT_ON && s.on != me;
    if t.slots
        .iter()
        .any(|s| of_process(s) && s.on == me && !s.frame_saved)
    {
        return TakeOut::Runs;
    }
    if t.slots.iter().any(|s| of_process(s) && elsewhere(s)) {
        // Frozen: they leave their cores at their next trap, which an
        // interrupt brings now.
        let mut cores_running = 0u64;
        for s in t.slots.iter_mut().filter(|s| of_process(s)) {
            s.frozen = true;
            if elsewhere(s) {
                cores_running |= 1 << s.on;
            }
        }
        while cores_running != 0 {
            let c = cores_running.trailing_zeros() as usize;
            t.cores[c].reschedule = true;
            irq::wake(c);
            cores_running &= cores_running - 1;
        }
        return TakeOut::Frozen;
    }
    let holds = |s: &Thread| s.future == (Waiting::Parked { run_again: false });
    if t.slots.iter().any(|s| of_process(s) && holds(s)) {
        for s in t.slots.iter_mut().filter(|s| of_process(s)) {
            s.frozen = false;
        }
        t.offer = true;
        return TakeOut::Waits;
    }
    for i in 0..t.slots.len() {
        if !of_process(&t.slots[i]) {
            continue;
        }
        let mut copy = t.slots[i];
        copy.frame_saved = false;
        copy.on = NOT_ON;
        copy.frozen = false; // its copies run
        // A future that only waits to run the syscall again is dropped with
        // the process: the copy runs the syscall again, and waits itself.
        copy.future = Waiting::None;
        let regs = *t.slots.regs(i);
        if copy.wait().is_some_and(|w| w.on_wake == OnWake::Restart) {
            resume_slot(&mut copy, &regs, false);
        }
        saved.push(Saved(copy, regs));
        ended(&mut t.slots[i]);
    }
    t.core().reschedule = true;
    TakeOut::Taken(saved)
}

/// Lets the threads of process `process` (index), frozen by a stop that
/// didn't happen ([`take_out`]), run again.
pub(crate) fn thaw(process: usize) {
    let mut sched = sched();
    let t = &mut *sched;
    for s in t.slots.iter_mut().filter(|s| s.process == process) {
        s.frozen = false;
    }
    t.offer = true;
}

/// Starts copies of `saved` as the threads of process `process` (index),
/// with the same ids, registers, TLS and waits.
pub(crate) fn adopt(process: usize, saved: &[Saved]) {
    let mut sched = sched();
    for s in saved {
        let (slot, regs) = new_thread(&mut sched, process, s.0.tid, s.1.frame)
            .expect("out of memory for a thread");
        *slot = Thread { process, ..s.0 };
        *regs = s.1;
    }
}

/// Sets the running thread's clear-child-tid address (`set_tid_address`).
pub fn set_clear_child_tid(addr: u64) {
    let mut sched = sched();
    let t = &mut *sched;
    let cur = t.current();
    t.slots[cur].clear_child_tid = UserAddr::new(addr);
}

/// Sets the clear-child-tid address of `child`'s main thread: a fork
/// child's, for `CLONE_CHILD_CLEARTID`.
#[doc(hidden)]
pub fn set_clear_child_tid_of(child: &Process, addr: u64) {
    let (index, pid) = (child.index(), child.pid());
    let mut sched = sched();
    let t = &mut *sched;
    if let Some(s) = t
        .slots
        .iter_mut()
        .find(|s| s.process == index && s.tid == pid && s.state != State::Free)
    {
        s.clear_child_tid = UserAddr::new(addr);
    }
}

/// Blocks the running thread once the current syscall handler returns.
/// Called through [`Ctx::block`](crate::Ctx::block).
pub(crate) fn block(
    key: Key,
    deadline: Option<u64>,
    on_wake: OnWake,
    host: bool,
    nr: usize,
    clobbered: u64,
) {
    let mut sched = sched();
    let t = &mut *sched;
    t.seq += 1;
    let cur = t.current();
    let deadline = t.slots[cur].restart_deadline.take().unwrap_or(deadline);
    t.slots[cur].state = State::Blocked(Wait {
        on: On::Key(key),
        deadline,
        on_wake,
        host,
        nr,
        clobbered,
        seq: t.seq,
    });
    t.core().reschedule = true;
}

/// The running thread starts polling a future
/// ([`Ctx::wait`](crate::Ctx::wait)): the waker to poll it with. A wake
/// from now on isn't lost: one before [`park`] keeps it from blocking.
pub(crate) fn polling() -> Waker {
    let mut sched = sched();
    let t = &mut *sched;
    let cur = t.current();
    assert!(
        !matches!(t.slots[cur].future, Waiting::Polling { .. }),
        "Ctx::wait inside a future's poll"
    );
    t.slots[cur].future = Waiting::Polling { woken: false };
    let data = cur << 32 | (t.slots[cur].tid as u32 as usize);
    // SAFETY: the vtable's functions take any data (slot and tid).
    unsafe { Waker::new(data as *const (), &FUTURE_WAKER) }
}

/// The future the running thread polled finished.
pub(crate) fn future_done() {
    let mut sched = sched();
    let t = &mut *sched;
    let cur = t.current();
    t.slots[cur].future = Waiting::None;
    drop(sched);
    cores::event(); // a stop waiting for it asks again (`TakeOut::Waits`)
}

/// The running thread's future is pending and parked: it blocks once the
/// handler returns, until the future's waker fires, and then runs its
/// syscall again. If the waker fired while it polled, it runs the syscall
/// again at once.
pub(crate) fn park(host: bool, run_again: bool, nr: usize, clobbered: u64) {
    let mut sched = sched();
    let t = &mut *sched;
    let cur = t.current();
    let woken = t.slots[cur].future == (Waiting::Polling { woken: true });
    t.slots[cur].future = Waiting::Parked { run_again };
    t.seq += 1;
    t.slots[cur].state = State::Blocked(Wait {
        on: On::Future,
        deadline: None,
        on_wake: OnWake::Restart,
        host,
        nr,
        clobbered,
        seq: t.seq,
    });
    t.core().reschedule = true;
    if woken {
        resume(t, cur, false);
    }
}

/// The running thread runs its syscall again from the start once the
/// handler returns ([`Ctx::run_again_after`](crate::Ctx::run_again_after)).
pub(crate) fn run_again(nr: usize, clobbered: u64) {
    let mut sched = sched();
    let t = &mut *sched;
    let cur = t.current();
    t.slots[cur].woken = Some(Wait {
        on: On::Future,
        deadline: None,
        on_wake: OnWake::Restart,
        host: false,
        nr,
        clobbered,
        seq: t.seq,
    });
}

/// A parked future's waker: slot and tid in its data.
static FUTURE_WAKER: RawWakerVTable = RawWakerVTable::new(
    |data| RawWaker::new(data, &FUTURE_WAKER),
    |data| wake_future(data as usize),
    |data| wake_future(data as usize),
    |_| {},
);

/// The waker of the future of the thread in slot `data >> 32`, if it's
/// still the thread with tid `data as u32` and still waits for one: it
/// polls it again. Fired for a future that finished, or by another of the
/// same thread, it costs a poll that returns pending again.
fn wake_future(data: usize) {
    let mut sched = sched();
    let t = &mut *sched;
    let (i, tid) = (data >> 32, data as u32);
    let Some(s) = t.slots.get_mut(i) else { return };
    if s.state == State::Free || s.tid as u32 != tid {
        return;
    }
    match s.future {
        Waiting::Polling { .. } => s.future = Waiting::Polling { woken: true },
        Waiting::Parked { .. } if s.wait().is_some() => resume(t, i, false),
        _ => {}
    }
}

/// Lets other runnable threads run before the current one continues.
pub fn yield_now() {
    sched().core().reschedule = true;
}

/// Wakes up to `max` threads blocked on `object`, longest waiter first.
/// Returns how many woke.
pub fn wake(object: Object, max: usize) -> usize {
    wake_in(&mut sched(), Key::Object(object), None, max)
}

/// Wakes up to `max` threads of `process` blocked on its futex at `addr`,
/// longest waiter first. Returns how many woke.
pub fn wake_futex(process: &Process, addr: u64, max: usize) -> usize {
    wake_in(&mut sched(), Key::Futex(addr), Some(process.index()), max)
}

/// True if `s` waits on `key`, of `process` (index) if it's a futex.
fn waits_on(s: &Thread, key: Key, process: Option<usize>) -> bool {
    s.wait().is_some_and(|w| w.on == On::Key(key))
        && (!matches!(key, Key::Futex(_)) || Some(s.process) == process)
}

/// [`wake`] or [`wake_futex`] under a hold of [`SCHED`].
fn wake_in(t: &mut Threads, key: Key, process: Option<usize>, max: usize) -> usize {
    let mut woken = 0;
    if max == usize::MAX {
        for i in 0..t.slots.len() {
            if waits_on(&t.slots[i], key, process) {
                resume(t, i, false);
                woken += 1;
            }
        }
        return woken;
    }
    while woken < max {
        let next = (0..t.slots.len())
            .filter(|&i| waits_on(&t.slots[i], key, process))
            .min_by_key(|&i| t.slots[i].wait().map(|w| w.seq));
        let Some(i) = next else { break };
        resume(t, i, false);
        woken += 1;
    }
    woken
}

/// Wakes every thread blocked on an object whose address is in
/// `addresses` (one key per domain, say), in one pass. Returns how many
/// woke.
pub fn wake_objects(addresses: core::ops::Range<usize>) -> usize {
    let t = &mut *sched();
    let mut woken = 0;
    for i in 0..t.slots.len() {
        let hit = t.slots[i].wait().is_some_and(
            |w| matches!(w.on, On::Key(Key::Object(Object(a))) if addresses.contains(&a)),
        );
        if hit {
            resume(t, i, false);
            woken += 1;
        }
    }
    woken
}

/// Moves up to `max` threads of `process` blocked on its futex at `from`
/// to wait on its futex at `to` instead, longest waiters first, without
/// waking them. Returns how many moved.
pub fn requeue_futex(process: &Process, from: u64, to: u64, max: usize) -> usize {
    let t = &mut *sched();
    let (from_key, process) = (Key::Futex(from), Some(process.index()));
    if from == to {
        let waiting = t.slots.iter().filter(|s| waits_on(s, from_key, process)).count();
        return waiting.min(max);
    }
    let mut moved = 0;
    while moved < max {
        let next = (0..t.slots.len())
            .filter(|&i| waits_on(&t.slots[i], from_key, process))
            .min_by_key(|&i| t.slots[i].wait().map(|w| w.seq));
        let Some(i) = next else { break };
        if let State::Blocked(w) = &mut t.slots[i].state {
            w.on = On::Key(Key::Futex(to));
        }
        moved += 1;
    }
    moved
}

/// Makes a blocked thread runnable, by [`wake`] or because its deadline
/// passed (then the registers hold what the handler returned already). The wake
/// waits in its slot for the core that runs it (`woken`).
fn resume(t: &mut Threads, i: usize, timed_out: bool) {
    let (s, r) = t.slots.both(i);
    resume_slot(s, r, timed_out);
    t.offer = true;
}

/// [`resume`] for a thread outside the table (a stopped process's,
/// [`take_out`]).
fn resume_slot(s: &mut Thread, regs: &Regs, timed_out: bool) {
    let State::Blocked(w) = s.state else {
        unreachable!("resumed a thread that doesn't wait")
    };
    s.state = State::Runnable;
    if !timed_out {
        s.woken = Some(w);
    }
    if syscall::TRACE {
        let name = nr::name(w.nr).unwrap_or("?");
        let how = if timed_out {
            "timed out"
        } else if w.on_wake == OnWake::Restart {
            "woken, restarting"
        } else {
            "woken"
        };
        let result = match w.on_wake {
            OnWake::Return(v) if !timed_out => v as i64,
            _ => regs.frame.result() as i64,
        };
        let label = LabelOf(s.process);
        let tid = Tid(process::domain_of(s.process), s.tid);
        if w.on_wake == OnWake::Restart && !timed_out {
            klog!("{label}[{tid}] {name} {how}");
        } else if (-4095..0).contains(&result) {
            let e = Errno(-result as u32);
            klog!(
                "{label}[{tid}] {name} {how} = -{} ({})",
                e.0,
                syscall::errno_name(e)
            );
        } else {
            klog!("{label}[{tid}] {name} {how} = {result:#x}");
        }
    }
}

/// True if the running thread is its process's only one left: its exit
/// ([`exit_current`]) ends the process. That can't change before the
/// thread's trap ends, since its domain's traps take turns.
pub fn is_last() -> bool {
    let mut sched = sched();
    let t = &mut *sched;
    let cur = t.current();
    let process = t.slots[cur].process;
    !t.slots
        .iter()
        .enumerate()
        .any(|(i, s)| i != cur && s.state != State::Free && s.process == process)
}

/// The running thread exits (`exit`, not `exit_group`). Its clear-child-tid
/// word is zeroed and futex-woken. When it was its process's last thread,
/// the process ends with `status`.
pub fn exit_current(status: u32) {
    let last = {
        let mut sched = sched();
        let t = &mut *sched;
        let cur = t.current();
        let process = t.slots[cur].process;
        let ctid = t.slots[cur].clear_child_tid;
        // Aligned, mapped and writable, or nothing is written or woken.
        if !ctid.is_null() && mmu::put_user_u32(ctid, 0) {
            wake_in(t, Key::Futex(ctid.get()), Some(process), usize::MAX);
        }
        ended(&mut t.slots[cur]);
        t.core().reschedule = true;
        !t.slots
            .iter()
            .any(|s| s.state != State::Free && s.process == process)
    };
    if last {
        process::end_current_process(status);
    }
}

/// Ends every thread of process `process` (it exited). One running on
/// another core runs until that core's next trap, which then runs another
/// thread (`current_gone`).
pub(crate) fn end_process(process: usize) {
    let mut sched = sched();
    let t = &mut *sched;
    for s in t
        .slots
        .iter_mut()
        .filter(|s| s.process == process && s.state != State::Free)
    {
        ended(s);
    }
    t.core().reschedule = true;
}

/// What a wake does to the registers of a thread blocked in a syscall: the
/// syscall's result, or the syscall again.
fn woken(frame: &mut TrapFrame, restart_deadline: &mut Option<Option<u64>>, w: Wait) {
    match w.on_wake {
        OnWake::Return(v) => frame.set_result(v),
        OnWake::Restart => {
            frame.restart_syscall(w.clobbered);
            *restart_deadline = Some(w.deadline);
        }
    }
}

/// Called after a syscall handler, with its result in `frame`, under one
/// hold of [`SCHED`]: the syscall is done (a restart's deadline is
/// forgotten), a wake that came meanwhile (`woken`) is applied to `frame`,
/// and a thread still blocked keeps its registers in its slot from now on,
/// where a later wake is applied when it's switched in (`now_runs`).
pub(crate) fn syscall_done(frame: &mut TrapFrame) -> Done {
    let mut sched = sched();
    let t = &mut *sched;
    let cur = t.current();
    let (s, r) = t.slots.both(cur);
    s.restart_deadline = None;
    let mut done = Done::Returns;
    if let Some(w) = s.woken.take() {
        if w.on_wake == OnWake::Restart {
            done = Done::RunsAgain;
        }
        woken(frame, &mut s.restart_deadline, w);
    }
    if s.wait().is_none() {
        return done;
    }
    r.frame = *frame;
    simd::save_program(&mut r.fp);
    r.tpidr = ThreadPointer::current();
    s.frame_saved = true;
    Done::Blocks
}

/// How a syscall ended ([`syscall_done`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Done {
    /// The program sees the result in its registers.
    Returns,
    /// The thread blocked: the program sees what its wake says.
    Blocks,
    /// It runs again from the start: the program sees no result.
    RunsAgain,
}

/// Called after every syscall, and by the timer's interrupt ([`preempt`]).
/// Switches threads if the running one blocked, yielded or exited, or its
/// slice is up while another can run (the trap then arms the timer,
/// [`arm_timer`]). `frame` is the trap frame that will be restored.
pub(crate) fn schedule_if_needed(frame: &mut TrapFrame) {
    // Mostly one hold of `SCHED`: no switch, and no signal to deliver.
    while switch_if_needed(frame) {
        // A signal for the thread that runs now: its handler first.
        let (cur, sig, blocked) = {
            let mut sched = sched();
            let t = &mut *sched;
            let cur = t.current();
            let ready = t.slots[cur].pending & !t.slots[cur].blocked;
            if !signal_ready(t, cur) {
                break;
            }
            // Delivering it may end the process, whose hooks need the
            // kernel lock: taken first, which may wait (then look again).
            if !cores::held() {
                drop(sched);
                domain::upgrade();
                continue;
            }
            let sig = ready.trailing_zeros() + 1;
            t.slots[cur].pending &= !(1 << (sig - 1));
            (cur, sig, t.slots[cur].blocked)
        };
        // None: the process ended, switch again.
        if let Some(b) = signal::deliver(frame, sig, blocked) {
            sched().slots[cur].blocked = b;
        }
    }
}

/// Raises signals `bits` for process `process` (index) with pid `pid`
/// ([`Process::raise`](crate::Process::raise)), for its main thread, else
/// another. If the thread waits and doesn't block them, the wait ends,
/// unless it waits for a future: they come once that finished. A syscall
/// restarting on a wake runs again after the handler; any other returns
/// `EINTR`.
pub(crate) fn interrupt(process: usize, pid: u64, bits: u64) {
    let mut sched = sched();
    let t = &mut *sched;
    let mine = |s: &Thread| s.process == process && s.state != State::Free;
    let Some(i) = (0..t.slots.len())
        .find(|&i| mine(&t.slots[i]) && t.slots[i].tid == pid)
        .or_else(|| (0..t.slots.len()).find(|&i| mine(&t.slots[i])))
    else {
        return;
    };
    let s = &mut t.slots[i];
    s.pending |= bits;
    // A future's wait isn't interruptible: the signal comes after it.
    if s.wait().is_some() && bits & !s.blocked != 0 && s.future == Waiting::None {
        if let State::Blocked(w) = &mut s.state
            && w.on_wake != OnWake::Restart
        {
            w.on_wake = OnWake::Return((-(Errno::EINTR.0 as i64)) as u64);
        }
        resume(t, i, false);
    }
}

/// The running thread's blocked signals become `mask` (`rt_sigreturn`).
pub(crate) fn set_blocked(mask: u64) {
    let mut sched = sched();
    let t = &mut *sched;
    let cur = t.current();
    t.slots[cur].blocked = mask;
}

fn wake_expired(t: &mut Threads, now: u64) {
    for i in 0..t.slots.len() {
        let s = &t.slots[i];
        if s.wait().is_some_and(|w| w.deadline.is_some_and(|d| d <= now))
        {
            resume(t, i, true);
        }
    }
}

/// The timer's interrupt from a program (`irq::handle`). Threads whose
/// deadline passed wake, devices are polled if due (their deadline,
/// `subsystem::poll_at`), and the running thread
/// gives way if its slice is up and another can run. This keeps a thread
/// that computes (or spins, waiting for another) without making syscalls
/// from starving the others.
pub(crate) fn preempt(frame: &mut TrapFrame) {
    {
        wake_expired(&mut sched(), clock::uptime_ns());
    }
    subsystem::poll_if_due();
    schedule_if_needed(frame);
}

/// Arms the timer for the next preemption point: the end of the running
/// thread's slice, or a sleeping thread's deadline if that comes first.
pub(crate) fn arm_timer() {
    arm_timer_in(&mut sched());
}

/// [`arm_timer`] under a hold of [`SCHED`].
fn arm_timer_in(t: &mut Threads) {
    let slice_end = t.core().running_since + SLICE_NS;
    let mine = earliest_of(t, cores::index());
    let until = slice_end.min(subsystem::poll_at());
    irq::timer_at(mine.map_or(until, |d| d.min(until)));
    cores::timer_armed();
}

/// A signal is ready for runnable thread `i`: raised and not blocked.
fn signal_ready(t: &Threads, i: usize) -> bool {
    let s = &t.slots[i];
    s.state == State::Runnable && s.pending & !s.blocked != 0 && s.future == Waiting::None
}

/// Switches to another thread if the current one blocked, yielded, ended,
/// is frozen or used up its slice. True if a signal is ready for the
/// thread that runs now (`schedule_if_needed` delivers it).
fn switch_if_needed(frame: &mut TrapFrame) -> bool {
    let (cur, ended) = {
        let mut sched = sched();
        let t = &mut *sched;
        let me = cores::index();
        let cur = t.current();
        // Ended while it ran, by another core.
        let gone = t.slots[cur].state == State::Free;
        if !t.core().reschedule && !gone {
            // Its slice is up and another thread could run: round-robin.
            let now = clock::uptime_ns();
            if now >= t.core().running_since + SLICE_NS {
                if (0..t.slots.len()).any(|i| i != cur && takeable(t, me, i)) {
                    t.core().reschedule = true;
                } else {
                    t.core().running_since = now; // alone: a new slice
                }
            }
        }
        let frozen = t.slots[cur].frozen;
        if !t.core().reschedule && !gone && !frozen {
            return signal_ready(t, cur);
        }
        t.core().reschedule = false;
        if !gone && !mem::take(&mut t.slots[cur].frame_saved) {
            let r = t.slots.regs_mut(cur);
            r.frame = *frame;
            simd::save_program(&mut r.fp);
            r.tpidr = ThreadPointer::current();
        }
        t.set_on(cur, NOT_ON);
        if frozen {
            cores::event(); // the stop may go on (`take_out`)
        }
        // Its process ended: no thread of it is left.
        let process = t.slots[cur].process;
        let ended = gone
            && !t
                .slots
                .iter()
                .any(|s| s.state != State::Free && s.process == process);
        (cur, ended)
    };
    // Its process ended: this core leaves its tables before letting go of
    // the lock, so the release at the next idle point frees its space at
    // once (`Process::release_when_idle`). Still loaded here, the space
    // would wait for this core's next switch (`mmu::free_space`), and its
    // pages count as used meanwhile, after the kernel was idle.
    if ended {
        process::park();
    }
    // Another core may take the thread once it lets go of its lock.
    domain::leave();
    let next = take_next(cur);
    // What other cores did meanwhile is in the slots now. The thread's
    // registers come from its slot, also when it continues (a wake may
    // have changed them, another core may have run it).
    let mut sched = sched();
    let t = &mut *sched;
    *frame = switch_in(t, next);
    signal_ready(t, next)
}

/// The earliest deadline of the threads core `me` ran last: it sees to
/// those (it wakes for them, `arm_timer`). Threads that never ran don't
/// wait.
fn earliest_of(t: &Threads, me: usize) -> Option<u64> {
    t.slots
        .iter()
        .filter(|s| s.last as usize == me)
        .filter_map(|s| s.wait().and_then(|w| w.deadline))
        .min()
}

/// The threads as a core without one sees them ([`View`]), all read
/// under one hold of [`SCHED`] (a `&Threads`).
fn view(t: &Threads, me: usize) -> View {
    let deadline = |s: &Thread| s.wait().and_then(|w| w.deadline);
    let for_host = |s: &Thread| s.wait().is_some_and(|w| w.host);
    View {
        earliest: t.slots.iter().filter_map(deadline).min(),
        mine: earliest_of(t, me),
        elsewhere: t
            .slots
            .iter()
            .any(|s| s.on != NOT_ON && s.on as usize != me),
        runnable: t.slots.iter().any(|s| s.state == State::Runnable),
        program_waits_for_host: t
            .slots
            .iter()
            .any(|s| for_host(s) && !process::helper_of(s.process)),
    }
}

/// The view under its own hold of [`SCHED`].
fn view_now(me: usize) -> View {
    view(&sched(), me)
}

/// Chooses the next thread for the calling core to run: round-robin after
/// `cur` among the threads it may take ([`takeable`]), which it then runs
/// (`on`). If there is none, it waits for the earliest deadline, or for
/// another core to offer it one. Called without locks; the idle duty's
/// work takes the kernel lock (`idle_duty`).
fn pick(cur: usize) -> usize {
    let me = cores::index();
    let mut nudged = false;
    loop {
        let now = clock::uptime_ns();
        let v = {
            let mut sched = sched();
            let t = &mut *sched;
            wake_expired(t, now);
            let len = t.slots.len();
            if let Some(idx) = (1..=len)
                .map(|i| (cur + i) % len)
                .find(|&i| takeable(t, me, i))
            {
                t.slots[idx].last = me as u8;
                t.set_on(idx, me as u8);
                cores::drop_duty();
                return idx;
            }
            view(t, me)
        };
        // Another idle core does what's done while idle: this one waits for
        // a thread.
        if !cores::take_duty() {
            if !mem::replace(&mut nudged, true) {
                cores::nudge_duty(v.earliest, !v.elsewhere);
            }
            let poll = now + IDLE_POLL_NS;
            wait(v.mine.map_or(poll, |d| d.min(poll)));
            continue;
        }
        cores::lock();
        let then = idle_duty(me, now);
        cores::unlock();
        if let Some(until) = then {
            wait(until);
        }
    }
}

/// True if core `me` may take a thread now.
fn any_takeable(me: usize) -> bool {
    let mut sched = sched();
    let t = &mut *sched;
    (0..t.slots.len()).any(|i| takeable(t, me, i))
}

/// When the subsystems last acted and what came of it: the idle duty's,
/// under the kernel lock.
static PACE: KernelLocked<Cell<Pace>> = KernelLocked::new(Cell::new(Pace::new()));

/// What the core with the idle duty does while it has no thread, under the
/// kernel lock: it polls the devices, lets the subsystems act when they're
/// due ([`Pace`]), and decides whether the kernel goes on
/// ([`purebin_duty::decide`], from one [`View`]). Returns until when it
/// then waits, or `None` to look for a thread again at once.
fn idle_duty(me: usize, now: u64) -> Option<u64> {
    // Devices first: a thread that what they did woke (an answer for the
    // graph) runs before the subsystems act, unless threads run elsewhere
    // (then another core takes it).
    let woke = subsystem::poll_devices();
    let v = view_now(me);
    if woke && !v.elsewhere {
        return None;
    }
    let mut pace = PACE.get();
    let mut events = cores::events();
    if pace.due(now, events, &v) {
        // While their work does something, more steps before the devices
        // are polled, so what they queue for the outside (the action
        // cache's lookups) goes in one round, not a round per step
        // (`Subsystem::idle`), unless threads run elsewhere
        // (`Pace::batch_end`). Not while another core waits for the kernel
        // or a thread can run.
        let work = cores::work();
        let until = Pace::batch_end(now, &v);
        let mut did = goals::idle();
        while did && !any_takeable(me) && clock::uptime_ns() < until && !cores::contended() {
            events = cores::events();
            did = goals::idle();
        }
        pace.acted(now, clock::uptime_ns(), events, did);
        PACE.set(pace);
        if cores::work() != work {
            return None; // it started something: maybe more at once
        }
    }
    // What the subsystems did made a poll due (a launch that failed):
    // polled before deciding, as it may end a process.
    if subsystem::is_due() {
        return None;
    }
    // Kept alive only changes under the kernel lock, held here.
    let kept_alive = goals::kept_alive();
    let v = view_now(me);
    match purebin_duty::decide(&v, clock::uptime_ns(), &pace, cores::events(), kept_alive) {
        Then::Wait(until) => Some(until),
        Then::Finish => finish(),
    }
}

/// Waits, holding no lock, until `until` (ns since boot), until another
/// core offers work (`cores::offer`), or until it polled the devices
/// (`subsystem::poll_if_due`: an interrupt, a wake-up for the idle duty,
/// and for the idle duty their deadline, `subsystem::poll_at`).
fn wait(until: u64) {
    let until = if cores::has_duty() {
        cores::duty_waits_until(until);
        until.min(subsystem::poll_at())
    } else {
        until
    };
    process::park();
    let seen = cores::work();
    // A thread offered before `seen` was read wakes nothing: it is looked
    // for instead. One made runnable while this core looked elsewhere (the
    // idle duty's work can take milliseconds) would otherwise wait for
    // `until` when only this core may take it (the one it ran on last,
    // idle: `takeable`).
    if any_takeable(cores::index()) {
        return;
    }
    while cores::work() == seen && clock::uptime_ns() < until {
        cores::sleep_until(until, seen);
        if subsystem::poll_if_due() {
            return;
        }
    }
    subsystem::poll_if_due();
}

/// Nothing can happen any more. With no thread left (but helpers', which
/// wait for nothing the rest needs: `Process::helper`), every process has
/// exited (or waits for a start that can't come), and the kernel exits
/// with its exit code. Otherwise threads are blocked for good. Under the
/// kernel lock.
fn finish() -> ! {
    let all_free = {
        sched()
            .slots
            .iter()
            .all(|s| s.state == State::Free || process::helper_of(s.process))
    };
    if all_free {
        if let Some(status) = goals::final_status() {
            goals::exit(status);
        }
        let mut behind = false;
        goals::failures(&mut |_| behind = true);
        if behind {
            klog!(
                "STOPPED behind a failure: no thread is left, and the exit code waits; what failed:"
            );
            goals::failures(&mut |why| klog!("  {why}"));
            crate::exit(Failure::BEHIND_FAILURE.get())
        }
        klog!("DEADLOCK: no thread is left, and the exit code isn't known");
        crate::exit(Failure::DEADLOCK.get())
    }
    deadlock()
}

fn deadlock() -> ! {
    klog!("DEADLOCK: every thread is blocked and none has a timeout");
    for i in 0.. {
        // A copy: reporting it reads its process, not under `SCHED`.
        let Some((s, r)) = ({
            let t = sched();
            t.slots.get(i).map(|s| (*s, *t.slots.regs(i)))
        }) else {
            break;
        };
        let State::Blocked(w) = s.state else {
            continue;
        };
        let name = nr::name(w.nr).unwrap_or("?");
        process::switch_process(s.process);
        let tid = Tid(process::domain_of(s.process), s.tid);
        let at = r.frame.at_syscall();
        match w.on {
            On::Future => klog!("  {Label}thread {tid}: {name} waiting for a future, at {at}"),
            On::Key(key) => klog!("  {Label}thread {tid}: {name} waiting on {key:x?}, at {at}"),
        }
    }
    crate::exit(Failure::DEADLOCK.get())
}

/// True if the calling core holds the thread table's lock.
pub(crate) fn sched_held() -> bool {
    SCHED.held()
}

/// The domain of the calling core's thread, whose lock its trap takes.
pub(crate) fn current_domain() -> Domain {
    match cores::mine().domain.load(Relaxed) {
        0 => panic!("a trap on a core that never ran a thread"),
        d => Domain(d - 1),
    }
}

/// The calling core runs thread `next`, which `pick` chose: it takes its
/// domain's lock (`domain::enter`). False if its process ended meanwhile
/// (from another core): the core lets go of it and picks again.
fn take(next: usize) -> bool {
    let d = { process::domain_of(sched().slots[next].process) };
    domain::enter(d);
    let mut sched = sched();
    let s = &sched.slots[next];
    if s.state != State::Free && process::domain_of(s.process) == d {
        return true;
    }
    sched.set_on(next, NOT_ON);
    drop(sched);
    domain::leave();
    false
}

