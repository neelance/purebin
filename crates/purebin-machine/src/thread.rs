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
//! A thread runs until it blocks ([`Ctx::block`](crate::Ctx::block)),
//! yields ([`Ctx::yield_now`](crate::Ctx::yield_now)) or exits, or until it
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
//! ([`Ctx::block_for_host`](crate::Ctx::block_for_host); a helper's
//! doesn't count: [`Process::helper`]) or a subsystem
//! expects work from outside
//! ([`Subsystem::keeps_alive`](crate::Subsystem::keeps_alive)). Otherwise
//! it exits if no thread is left, else reports a deadlock and exits with
//! [`EXIT_DEADLOCK`]. With no thread left and the exit code unknown because
//! what it needs waits behind a failure, it names the failures and exits
//! with [`EXIT_BEHIND_FAILURE`]. `pick` is the one place this is decided.
//!
//! A process's main thread has its pid as thread id. Single-threaded
//! programs take the same path, the timer included: most kernels run more
//! than one thread, and one path is the one the tests exercise.

use alloc::vec::Vec;
use core::arch::asm;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use core::{mem, ptr, slice};

use crate::cores::{self, MAX_CORES, Padded};
use crate::domain::{self, Domain, Tid};
use crate::lock::{Locked, LockedGuard};
use crate::process::{Addr, Label, LabelOf, Process};
use crate::syscall::Errno;
use crate::trap::TrapFrame;
use crate::{clock, goals, irq, klog, mmu, nr, process, signal, simd, subsystem, syscall};

/// Thread slots the table starts with, in the kernel image; it grows
/// beyond in memory from the page allocator ([`Slots::grow`]).
const FIRST_SLOTS: usize = 256;
/// Exit code when every thread is blocked and nothing can wake any of them.
pub const EXIT_DEADLOCK: u32 = 103;
/// Exit code when nothing can run and the exit code isn't known because
/// something it needs waits behind a failure (a program mounting a failed
/// run's output). The failures are reported first
/// ([`Subsystem::failed`](crate::Subsystem::failed)).
pub const EXIT_BEHIND_FAILURE: u32 = 105;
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

/// Why a thread is blocked.
#[derive(Clone, Copy, Debug)]
pub struct Wait {
    /// [`wake`] with the same key ends the wait. Futexes use the user
    /// address; kernel objects use a kernel address, which is never a user
    /// address, so the two can't collide.
    pub key: u64,
    /// When (ns since boot) the thread wakes anyway; `None`: no timeout.
    pub deadline: Option<u64>,
    pub on_wake: OnWake,
    /// Only the host can end the wait (a packet from a device), not another
    /// thread, so the kernel keeps polling for it instead of reporting a
    /// deadlock.
    pub host: bool,
    /// Syscall number and original x0, for restarting and for reports.
    nr: usize,
    x0: u64,
    /// Order of blocking, so [`wake`] wakes the longest waiter first.
    seq: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Free,
    /// Running (if it is `current`) or ready to run.
    Runnable,
    Blocked,
}

use crate::simd::FpState;

#[derive(Clone, Copy)]
struct Thread {
    tid: u64,
    /// The process it belongs to (index in the kernel's process list).
    process: usize,
    state: State,
    /// `CLONE_CHILD_CLEARTID` / `set_tid_address`: zeroed and futex-woken at exit.
    clear_child_tid: u64,
    wait: Option<Wait>,
    /// Set when woken with [`OnWake::Restart`]: the deadline of the wait,
    /// reused if the restarted syscall blocks again.
    restart_deadline: Option<Option<u64>>,
    /// Its registers were saved when it blocked ([`save_blocked`]): the
    /// slot's frame is the newer one, the trap frame isn't saved again.
    frame_saved: bool,
    /// The wake that ended its wait, not yet applied to its registers
    /// ([`woken`]: the syscall's result, or the syscall again). A waker
    /// never writes registers, wherever they are (a trap frame of the core
    /// running it, or its slot): the core that runs the thread applies it,
    /// at the end of the syscall that blocked ([`save_blocked`]) or when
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
}

/// [`Thread`]'s `on` when no core runs it.
const NOT_ON: u8 = u8::MAX;
const _: () = assert!(MAX_CORES < NOT_ON as usize);

const EMPTY: Thread = Thread {
    tid: 0,
    process: 0,
    state: State::Free,
    clear_child_tid: 0,
    wait: None,
    restart_deadline: None,
    frame_saved: false,
    woken: None,
    pending: 0,
    blocked: 0,
    on: NOT_ON,
    last: NOT_ON,
    frozen: false,
};

/// A thread's registers while no core runs it: kept apart from its
/// [`Thread`] (`Slots::regs`), so the scheduler's looks at its threads read
/// a few cache lines each, not the ~800 bytes of registers.
#[derive(Clone, Copy)]
struct Regs {
    frame: TrapFrame,
    fp: FpState,
    tpidr: u64,
}

const NO_REGS: Regs = Regs {
    frame: TrapFrame {
        x: [0; 31],
        sp: 0,
        pc: 0,
        pstate: 0,
    },
    fp: FpState::ZERO,
    tpidr: 0,
};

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

/// Per core, what each trap asks of its thread, so a trap that touches
/// only its process (a page fault) needs no [`SCHED`]: its domain (plus
/// one; 0 before the first thread), set when the core takes a thread.
static DOMAIN: [Padded<AtomicU32>; MAX_CORES] = [const { Padded(AtomicU32::new(0)) }; MAX_CORES];
/// Per core: its thread ended while it ran (by its process's end, on any
/// core). Set under the thread's domain's lock, as `end_process` and
/// `exit_current` run, and cleared when the core takes another thread.
static GONE: [Padded<AtomicBool>; MAX_CORES] =
    [const { Padded(AtomicBool::new(false)) }; MAX_CORES];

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
    DOMAIN[me].store(process::domain_of(t.slots[next].process).0 + 1, Relaxed);
    GONE[me].store(false, Relaxed);
}

/// Thread `s` ended (under `SCHED`); the core running it sees so at its
/// next trap ([`current_gone`]).
fn ended(s: &mut Thread) {
    s.state = State::Free;
    s.wait = None;
    s.woken = None;
    s.frozen = false;
    if s.on != NOT_ON {
        GONE[s.on as usize].store(true, Release);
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
/// its process's pid.
pub fn current_tid() -> u64 {
    let mut sched = sched();
    let t = &mut *sched;
    t.slots[t.current()].tid
}

/// The running thread, for reports: `t2`, or `d3 t2` outside the default
/// domain.
pub(crate) fn current_label() -> Tid {
    let mut sched = sched();
    let t = &mut *sched;
    let s = &t.slots[t.current()];
    Tid(process::domain_of(s.process), s.tid)
}

/// True if the calling core's thread ended while it ran (its process
/// ended from another core): its trap is not handled, another thread
/// runs.
pub(crate) fn current_gone() -> bool {
    GONE[cores::index()].load(Acquire)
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
    let next = loop {
        let next = pick(cur);
        if take(next) {
            break next;
        }
    };
    let mut sched = sched();
    let t = &mut *sched;
    now_runs(t, next);
    t.core().running_since = clock::uptime_ns();
    process::switch_process(t.slots[next].process);
    let r = t.slots.regs(next);
    simd::load_program(&r.fp);
    write_tpidr(r.tpidr);
    let frame = r.frame;
    arm_timer_in(t);
    frame
}

/// Creates the main thread of process `process` (index), id `tid`. It
/// starts with registers `frame`, zeroed FP/SIMD registers and TLS, and
/// runs once the running thread blocks, yields or exits.
pub(crate) fn spawn_main(frame: TrapFrame, process: usize, tid: u64) {
    new_thread(&mut sched(), process, tid, frame).expect("out of memory for a thread");
}

/// Creates a thread that starts with registers `frame` (typically a copy of
/// the caller's, with x0 = 0 and a new sp), the caller's FP/SIMD
/// registers, and `TPIDR_EL0` = `tls` (or the caller's). It belongs to the
/// caller's process and runs on any core, at once if one is idle.
/// Returns its id, or `None` if there's no memory for it.
pub fn spawn(frame: TrapFrame, tls: Option<u64>, clear_child_tid: u64) -> Option<u64> {
    let mut sched = sched();
    let t = &mut *sched;
    let process = t.slots[t.current()].process;
    let tid = domain::new_id(process::domain_of(process));
    let (s, r) = new_thread(t, process, tid, frame)?;
    simd::save_program(&mut r.fp); // the creating thread's
    r.tpidr = tls.unwrap_or_else(read_tpidr);
    s.clear_child_tid = clear_child_tid;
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
    r.tpidr = read_tpidr();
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
    for i in 0..t.slots.len() {
        if !of_process(&t.slots[i]) {
            continue;
        }
        let mut copy = t.slots[i];
        copy.frame_saved = false;
        copy.on = NOT_ON;
        copy.frozen = false; // its copies run
        let regs = *t.slots.regs(i);
        if copy.state == State::Blocked && copy.wait.is_some_and(|w| w.on_wake == OnWake::Restart) {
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
    t.slots[cur].clear_child_tid = addr;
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
        s.clear_child_tid = addr;
    }
}

/// Blocks the running thread once the current syscall handler returns.
/// Called through [`Ctx::block`](crate::Ctx::block).
pub(crate) fn block(
    key: u64,
    deadline: Option<u64>,
    on_wake: OnWake,
    host: bool,
    nr: usize,
    x0: u64,
) {
    let mut sched = sched();
    let t = &mut *sched;
    t.seq += 1;
    let cur = t.current();
    let deadline = t.slots[cur].restart_deadline.take().unwrap_or(deadline);
    t.slots[cur].state = State::Blocked;
    t.slots[cur].wait = Some(Wait {
        key,
        deadline,
        on_wake,
        host,
        nr,
        x0,
        seq: t.seq,
    });
    t.core().reschedule = true;
}

pub(crate) fn current_blocked() -> bool {
    let mut sched = sched();
    let t = &mut *sched;
    t.slots[t.current()].state == State::Blocked
}

/// Lets other runnable threads run before the current one continues.
pub fn yield_now() {
    sched().core().reschedule = true;
}

/// True if `s` waits on `key` as seen from the running thread. A key that
/// is a user address (a futex) means that address in the running thread's
/// process only, since each process has its own address space. A kernel
/// address (pipes, epoll) is the same object for every process.
fn waits_on(t: &Threads, s: &Thread, key: u64) -> bool {
    let kernel_key = mmu::KERNEL_REGION.contains(&(key as usize));
    s.state == State::Blocked
        && s.wait.is_some_and(|w| w.key == key)
        && (kernel_key || s.process == t.slots[t.current()].process)
}

/// Wakes up to `max` threads blocked on `key`, longest waiter first. Returns
/// how many woke.
pub fn wake(key: u64, max: usize) -> usize {
    wake_in(&mut sched(), key, max)
}

/// [`wake`] under a hold of [`SCHED`].
fn wake_in(t: &mut Threads, key: u64, max: usize) -> usize {
    if max == usize::MAX {
        return wake_keys(t, key..key + 1);
    }
    let mut woken = 0;
    while woken < max {
        let next = t
            .slots
            .iter()
            .enumerate()
            .filter(|(_, s)| waits_on(t, s, key))
            .min_by_key(|(_, s)| s.wait.unwrap().seq)
            .map(|(i, _)| i);
        let Some(i) = next else { break };
        resume(t, i, false);
        woken += 1;
    }
    woken
}

/// Wakes every thread blocked on a key in `keys`, kernel addresses (a
/// range of keys of the same kind, e.g. one per domain), in one pass.
/// Returns how many woke.
pub fn wake_all_in(keys: core::ops::Range<u64>) -> usize {
    debug_assert!(
        mmu::KERNEL_REGION.contains(&(keys.start as usize)) || keys.end - keys.start == 1
    );
    wake_keys(&mut sched(), keys)
}

/// [`wake_all_in`] under a hold of [`SCHED`].
fn wake_keys(t: &mut Threads, keys: core::ops::Range<u64>) -> usize {
    let mut woken = 0;
    for i in 0..t.slots.len() {
        let s = &t.slots[i];
        let hit = s.state == State::Blocked
            && s.wait.is_some_and(|w| keys.contains(&w.key))
            && (keys.end - keys.start > 1 || waits_on(t, s, keys.start));
        if hit {
            resume(t, i, false);
            woken += 1;
        }
    }
    woken
}

/// Moves up to `max` threads blocked on `from` to wait on `to` instead,
/// longest waiters first, without waking them. Returns how many moved.
pub fn requeue(from: u64, to: u64, max: usize) -> usize {
    let mut sched = sched();
    let t = &mut *sched;
    if from == to {
        return t
            .slots
            .iter()
            .filter(|s| waits_on(t, s, from))
            .count()
            .min(max);
    }
    let mut moved = 0;
    while moved < max {
        let next = (0..t.slots.len())
            .filter(|&i| waits_on(t, &t.slots[i], from))
            .min_by_key(|&i| t.slots[i].wait.unwrap().seq);
        let Some(i) = next else { break };
        if let Some(w) = t.slots[i].wait.as_mut() {
            w.key = to;
        }
        moved += 1;
    }
    moved
}

/// Makes a blocked thread runnable, by [`wake`] or because its deadline
/// passed (then x0 holds what the handler returned already). The wake
/// waits in its slot for the core that runs it (`woken`).
fn resume(t: &mut Threads, i: usize, timed_out: bool) {
    let (s, r) = t.slots.both(i);
    resume_slot(s, r, timed_out);
    t.offer = true;
}

/// [`resume`] for a thread outside the table (a stopped process's,
/// [`take_out`]).
fn resume_slot(s: &mut Thread, regs: &Regs, timed_out: bool) {
    let w = s.wait.take().expect("blocked thread without a wait");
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
        let x0 = match w.on_wake {
            OnWake::Return(v) if !timed_out => v as i64,
            _ => regs.frame.x[0] as i64,
        };
        let label = LabelOf(s.process);
        let tid = Tid(process::domain_of(s.process), s.tid);
        if w.on_wake == OnWake::Restart && !timed_out {
            klog!("{label}[{tid}] {name} {how}");
        } else if (-4095..0).contains(&x0) {
            let e = Errno(-x0 as u32);
            klog!(
                "{label}[{tid}] {name} {how} = -{} ({})",
                e.0,
                syscall::errno_name(e)
            );
        } else {
            klog!("{label}[{tid}] {name} {how} = {x0:#x}");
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
        if ctid != 0 && mmu::user_range(ctid as usize, 4, true) {
            // SAFETY: mapped and writable (made so just above); the
            // program's own address, in the current space.
            unsafe { (ctid as *mut u32).write_volatile(0) };
            wake_in(t, ctid, usize::MAX);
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
        OnWake::Return(v) => frame.x[0] = v,
        OnWake::Restart => {
            frame.x[0] = w.x0;
            frame.pc -= 4; // back to the SVC
            *restart_deadline = Some(w.deadline);
        }
    }
}

/// Called after every syscall handler. A restarted syscall that didn't
/// block again is done, so its saved deadline no longer applies.
pub(crate) fn syscall_done() {
    let mut sched = sched();
    let t = &mut *sched;
    let cur = t.current();
    t.slots[cur].restart_deadline = None;
}

/// Called after a syscall handler, before devices are polled. A wake that
/// came meanwhile (`woken`) is applied to the trap frame. A thread still
/// blocked keeps its registers in its slot from now on, where a later
/// wake is applied when it's switched in (`now_runs`).
pub(crate) fn save_blocked(frame: &mut TrapFrame) {
    let mut sched = sched();
    let t = &mut *sched;
    let cur = t.current();
    let (s, r) = t.slots.both(cur);
    if let Some(w) = s.woken.take() {
        woken(frame, &mut s.restart_deadline, w);
    }
    if s.state != State::Blocked {
        return;
    }
    r.frame = *frame;
    simd::save_program(&mut r.fp);
    r.tpidr = read_tpidr();
    s.frame_saved = true;
}

/// Called after every syscall, and by the timer's interrupt ([`preempt`]).
/// Switches threads if the running one blocked, yielded or exited, or its
/// slice is up while another can run (the trap then arms the timer,
/// [`arm_timer`]). `frame` is the trap frame that will be restored.
pub(crate) fn schedule_if_needed(frame: &mut TrapFrame) {
    loop {
        switch_if_needed(frame);
        // A signal for the thread that runs now: its handler first.
        let (cur, sig, blocked) = {
            let mut sched = sched();
            let t = &mut *sched;
            let cur = t.current();
            let ready = t.slots[cur].pending & !t.slots[cur].blocked;
            if t.slots[cur].state != State::Runnable || ready == 0 {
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
/// another. If the thread waits and doesn't block them, the wait ends. A
/// syscall restarting on a wake runs again after the handler; any other
/// returns `EINTR`.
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
    if s.state == State::Blocked && bits & !s.blocked != 0 {
        if let Some(w) = s.wait.as_mut().filter(|w| w.on_wake != OnWake::Restart) {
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
        if s.state == State::Blocked && s.wait.is_some_and(|w| w.deadline.is_some_and(|d| d <= now))
        {
            resume(t, i, true);
        }
    }
}

/// The timer's interrupt from a program (`irq::handle`). Threads whose
/// deadline passed wake, devices are polled if due, and the running thread
/// gives way if its slice is up and another can run. This keeps a thread
/// that computes (or spins, waiting for another) without making syscalls
/// from starving the others.
pub(crate) fn preempt(frame: &mut TrapFrame) {
    {
        wake_expired(&mut sched(), clock::uptime_ns());
    }
    subsystem::poll_devices_if_due();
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
    irq::timer_at(mine.map_or(slice_end, |d| d.min(slice_end)));
    irq::timer_armed();
}

fn switch_if_needed(frame: &mut TrapFrame) {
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
            return;
        }
        t.core().reschedule = false;
        if !gone && !mem::take(&mut t.slots[cur].frame_saved) {
            let r = t.slots.regs_mut(cur);
            r.frame = *frame;
            simd::save_program(&mut r.fp);
            r.tpidr = read_tpidr();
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
        mmu::park();
    }
    // Another core may take the thread once it lets go of its lock.
    domain::leave();
    let next = loop {
        let next = pick(cur);
        if take(next) {
            break next;
        }
    };
    // What other cores did meanwhile is in the slots now. The thread's
    // registers come from its slot, also when it continues (a wake may
    // have changed them, another core may have run it).
    let mut sched = sched();
    let t = &mut *sched;
    t.core().running_since = clock::uptime_ns();
    now_runs(t, next);
    process::switch_process(t.slots[next].process);
    let r = t.slots.regs(next);
    *frame = r.frame;
    simd::load_program(&r.fp);
    write_tpidr(r.tpidr);
    arm_timer_in(t); // a new slice, and maybe a new deadline
}

/// The longest (ns) the subsystems act in a row while no thread can run,
/// before the devices are polled.
const BATCH_NS: u64 = 20_000_000;

/// A deadline closer than this (ns) is just waited for, without asking idle
/// subsystems: a program sleeping briefly isn't idle.
const IDLE_SOON_NS: u64 = 10_000_000;

/// The longest (ns) the idle duty waits between device polls while threads
/// run on other cores.
const IDLE_PAUSE_NS: u64 = 2_000_000;

/// The earliest deadline of the threads core `me` ran last: it sees to
/// those (it wakes for them, `arm_timer`). Threads that never ran don't
/// wait.
fn earliest_of(t: &Threads, me: usize) -> Option<u64> {
    t.slots
        .iter()
        .filter(|s| s.state == State::Blocked && s.last as usize == me)
        .filter_map(|s| s.wait.and_then(|w| w.deadline))
        .min()
}

/// The threads as a core without one sees them, all read under one hold
/// of [`SCHED`] (a `&Threads`): what decides whether the kernel goes on is
/// never put together from moments apart.
struct View {
    /// The earliest deadline of a blocked thread.
    earliest: Option<u64>,
    /// That of the threads this core ran last, whose deadlines it sees to
    /// (`arm_timer`).
    mine: Option<u64>,
    /// Another core runs a thread.
    elsewhere: bool,
    /// A thread is runnable (a core is waking to take it).
    runnable: bool,
    /// A thread waits for the host (`Ctx::block_for_host`): what wakes it
    /// comes from a device poll.
    host_waits: bool,
    /// One that isn't a helper's (its subsystem says if it expects work).
    program_waits_for_host: bool,
}

fn view(t: &Threads, me: usize) -> View {
    let deadline = |s: &Thread| match s.state {
        State::Blocked => s.wait.and_then(|w| w.deadline),
        _ => None,
    };
    let for_host = |s: &Thread| s.state == State::Blocked && s.wait.is_some_and(|w| w.host);
    View {
        earliest: t.slots.iter().filter_map(deadline).min(),
        mine: earliest_of(t, me),
        elsewhere: t
            .slots
            .iter()
            .any(|s| s.on != NOT_ON && s.on as usize != me),
        runnable: t.slots.iter().any(|s| s.state == State::Runnable),
        host_waits: t.slots.iter().any(for_host),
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
            let poll = now + goals::IDLE_POLL_NS;
            wait(v.mine.map_or(poll, |d| d.min(poll)), false);
            continue;
        }
        cores::lock();
        let then = idle_duty(me, now);
        cores::unlock();
        if let Some((until, poll)) = then {
            wait(until, poll);
        }
    }
}

/// True if core `me` may take a thread now.
fn any_takeable(me: usize) -> bool {
    let mut sched = sched();
    let t = &mut *sched;
    (0..t.slots.len()).any(|i| takeable(t, me, i))
}

/// What the core with the idle duty does while it has no thread, under the
/// kernel lock: it polls the devices and lets the subsystems act, and
/// decides whether the kernel goes on ([`decide`]). Returns until when it
/// then waits (and whether it polls the devices meanwhile), or `None` to
/// look for a thread again at once.
fn idle_duty(me: usize, now: u64) -> Option<(u64, bool)> {
    let View {
        earliest,
        mine,
        elsewhere,
        ..
    } = view_now(me);
    // While threads run on other cores, the subsystems' work holds the
    // kernel lock those threads' syscalls may need. So the devices are
    // polled every IDLE_PAUSE_NS, and the subsystems act when something
    // they may act on happened (`cores::event`: a process ended, a poll did
    // something), after each pause while they still do something (a step
    // cut short goes on), at once after they started a thread, and at
    // least every IDLE_POLL_NS. Once they settle, the threads' syscalls
    // don't wake them: what they wait for comes as an event. When they
    // found nothing to do, events wait until twice as long as that took has
    // passed: a step over a big graph, asked at every packet of a transfer,
    // would otherwise hold the lock most of the time. While a thread
    // waits for the host, the devices are polled throughout the pause (its
    // answer would otherwise wait for it, and a pause can last several
    // times as long as asked).
    if elsewhere {
        static SEEN: AtomicU64 = AtomicU64::new(u64::MAX);
        static LAST: AtomicU64 = AtomicU64::new(0);
        // They did something: they look again after the pause.
        static MORE: AtomicBool = AtomicBool::new(false);
        // Before this, events wait (they found nothing to do).
        static RESTED: AtomicU64 = AtomicU64::new(0);
        subsystem::poll_devices();
        let events = cores::events();
        let rested = RESTED.load(Relaxed);
        if (events != SEEN.load(Relaxed) && now >= rested)
            || MORE.swap(false, Relaxed)
            || now >= LAST.load(Relaxed) + goals::IDLE_POLL_NS
        {
            SEEN.store(events, Relaxed);
            LAST.store(now, Relaxed);
            let work = cores::work();
            let more = goals::idle();
            MORE.store(more, Relaxed);
            if !more {
                let took = clock::uptime_ns() - now;
                RESTED.store(now + 3 * took, Relaxed);
            }
            if cores::work() != work {
                return None; // it started something: maybe more at once
            }
        }
        let pause = now + IDLE_PAUSE_NS;
        let pause = match RESTED.load(Relaxed) {
            r if r > now && events != SEEN.load(Relaxed) => pause.min(r),
            _ => pause,
        };
        let host_waits = view_now(me).host_waits;
        return Some((mine.map_or(pause, |d| d.min(pause)), host_waits));
    }
    // Idle. Devices first (a packet may wake a thread).
    if subsystem::poll_devices() {
        return None;
    }
    // Unless a deadline is about to pass, subsystems may act (start a
    // process); they are asked again every IDLE_POLL_NS. They're asked at
    // least that often also when deadlines keep coming soon: a program
    // with a short timer in a loop would starve them. Not again before
    // then if they found nothing and no event came since: a thread that
    // waits a moment for the host (a file, at every open) would otherwise
    // set off a step over the whole graph, under the kernel lock its next
    // syscall needs.
    static LAST_IDLE: AtomicU64 = AtomicU64::new(0);
    let overdue = now >= LAST_IDLE.load(Relaxed) + goals::IDLE_POLL_NS;
    if (earliest.is_none_or(|d| d > now + IDLE_SOON_NS) && !goals::settled()) || overdue {
        LAST_IDLE.store(now, Relaxed);
        if goals::idle() {
            // More steps before the devices are polled, so what they queue
            // for the outside (the action cache's lookups) goes in one
            // round, not a round per step (`Subsystem::idle`). Not while
            // another core waits for the kernel.
            let until = earliest.map_or(now + BATCH_NS, |d| d.min(now + BATCH_NS));
            while !any_takeable(me)
                && clock::uptime_ns() < until
                && !cores::contended()
                && goals::idle()
            {}
            return None;
        }
    }
    // Kept alive only changes under the kernel lock, held here.
    let kept_alive = goals::kept_alive();
    Some((decide(&view_now(me), now, kept_alive), true))
}

/// The one place the kernel decides to go on, exit or report a deadlock,
/// from one [`View`]: until when the idle duty waits, else the end. It
/// goes on while a thread runs on another core or is runnable, a thread
/// waits for the host (not a helper's: its subsystem says if it expects
/// work), a subsystem expects work from outside (`kept_alive`), or a
/// thread has a deadline.
fn decide(v: &View, now: u64, kept_alive: bool) -> u64 {
    let live = v.elsewhere || v.runnable || v.program_waits_for_host || kept_alive;
    let poll = now + goals::IDLE_POLL_NS;
    match (v.earliest, live) {
        (Some(_), false) => v.mine.unwrap_or(poll),
        (Some(_), true) | (None, true) => v.mine.map_or(poll, |d| d.min(poll)),
        (None, false) => finish(),
    }
}

/// How often (ns) the idle duty polls the devices while it waits polling,
/// at first: often enough that an answer from the host isn't kept waiting,
/// seldom enough that it rarely holds the kernel lock when another core's
/// syscall needs it. Each poll that finds nothing doubles the pause, up to
/// [`WAIT_POLL_MAX_NS`]; the core sleeps meanwhile.
const WAIT_POLL_NS: u64 = 10_000;

/// The longest pause between polls while waiting: how late an answer from
/// the host may be seen after a long quiet time.
const WAIT_POLL_MAX_NS: u64 = 250_000;

/// Waits, holding no lock, until `until` (ns since boot), or until another
/// core offers work (`cores::offer`), or a device poll did something. With
/// `poll` (the idle duty's, while no other core runs a thread, so none
/// polls the devices after its syscalls, or while a thread waits for the
/// host) it polls them meanwhile, sleeping between polls
/// ([`WAIT_POLL_NS`]); else it sleeps.
fn wait(until: u64, poll: bool) {
    if cores::has_duty() {
        cores::duty_waits_until(until);
    }
    mmu::park();
    let seen = cores::work();
    if poll {
        let mut pause = WAIT_POLL_NS;
        while cores::work() == seen && clock::uptime_ns() < until {
            // The kernel lock taken elsewhere: that core polls after its
            // syscall, or this one again soon.
            if cores::try_lock() {
                let polled = subsystem::poll_devices();
                cores::unlock();
                if polled {
                    return;
                }
            }
            let next = clock::uptime_ns() + pause;
            pause = (pause * 2).min(WAIT_POLL_MAX_NS);
            cores::sleep_until(next.min(until), seen);
        }
    } else {
        while cores::work() == seen && clock::uptime_ns() < until {
            cores::sleep_until(until, seen);
        }
    }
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
            crate::exit(status);
        }
        let mut behind = false;
        goals::failures(&mut |_| behind = true);
        if behind {
            klog!(
                "STOPPED behind a failure: no thread is left, and the exit code waits; what failed:"
            );
            goals::failures(&mut |why| klog!("  {why}"));
            crate::exit(EXIT_BEHIND_FAILURE)
        }
        klog!("DEADLOCK: no thread is left, and the exit code isn't known");
        crate::exit(EXIT_DEADLOCK)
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
        if s.state != State::Blocked {
            continue;
        }
        let w = s.wait.unwrap();
        let name = nr::name(w.nr).unwrap_or("?");
        process::switch_process(s.process);
        klog!(
            "  {}thread {}: {name} waiting on {:#x}, at pc {}, lr(x30) {}",
            Label,
            Tid(process::domain_of(s.process), s.tid),
            w.key,
            Addr(r.frame.pc - 4),
            Addr(r.frame.x[30])
        );
    }
    crate::exit(EXIT_DEADLOCK)
}

/// True if the calling core holds the thread table's lock.
pub(crate) fn sched_held() -> bool {
    SCHED.held()
}

/// The domain of the calling core's thread, whose lock its trap takes.
pub(crate) fn current_domain() -> Domain {
    match DOMAIN[cores::index()].load(Relaxed) {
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

fn read_tpidr() -> u64 {
    let v: u64;
    // SAFETY: reading a system register has no effect.
    unsafe { asm!("mrs {}, tpidr_el0", out(reg) v, options(nomem, nostack)) };
    v
}

fn write_tpidr(v: u64) {
    // SAFETY: TPIDR_EL0 is the program's thread pointer: writing it affects
    // only the program.
    unsafe { asm!("msr tpidr_el0, {}", in(reg) v, options(nomem, nostack)) };
}
