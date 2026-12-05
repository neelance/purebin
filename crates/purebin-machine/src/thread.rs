//! Threads on the single CPU: a fixed table of program threads, preemptive
//! switching, and blocking with timeouts.
//!
//! How it works: the kernel has one stack and never blocks inside a handler.
//! Every trap saves the program's registers in a [`TrapFrame`] on that stack
//! and restores them on return. Switching threads therefore means: after a
//! syscall handler ran, copy the frame (plus the FP/SIMD registers and
//! `TPIDR_EL0`, which traps don't save) into the current thread's slot and
//! load another thread's into it.
//!
//! A thread runs until it blocks ([`Ctx::block`](crate::Ctx::block)),
//! yields ([`Ctx::yield_now`](crate::Ctx::yield_now)) or exits, or until it
//! has run for [`SLICE_NS`] while another thread is runnable: then it gives
//! way at its next syscall, or when the timer interrupts it (`preempt`:
//! always armed while a program runs, for the end of the slice or a
//! sleeping thread's deadline; it also polls devices during a long
//! computation). So a program busy with syscalls that
//! never block (npm installing) doesn't keep a woken server from
//! answering, and a thread computing without syscalls doesn't starve the
//! others (V8's compiler threads, a spinning lock). When every thread
//! is blocked, the CPU waits for the earliest deadline. With no deadline,
//! no thread waiting for the host ([`Ctx::block_for_host`](crate::Ctx::block_for_host))
//! and no subsystem expecting work from outside
//! ([`Subsystem::keeps_alive`](crate::Subsystem::keeps_alive)), the kernel
//! exits if no thread is left, else reports a deadlock and exits with
//! [`EXIT_DEADLOCK`] (`pick`, the one place this is decided). With no
//! thread left and the exit code unknown because what it needs waits
//! behind a failure, it names the failures and exits with
//! [`EXIT_BEHIND_FAILURE`].
//!
//! A program's main thread has its pid as thread id. Single-threaded
//! programs take the same path (the timer included): most kernels run
//! more than one thread, and one path is the one the tests exercise.

use core::arch::{asm, global_asm};
use core::sync::atomic::Ordering::Relaxed;

use crate::klog;
use crate::trap::TrapFrame;

/// Most threads alive at once.
pub const MAX_THREADS: usize = 32;
/// Exit code when every thread is blocked and nothing can wake any of them.
pub const EXIT_DEADLOCK: u32 = 103;
/// Exit code when nothing can run and the exit code isn't known because
/// something it needs waits behind a failure (a program mounting a failed
/// run's output): the failures are reported ([`Subsystem::failed`](crate::Subsystem::failed)).
pub const EXIT_BEHIND_FAILURE: u32 = 105;
/// How long a thread runs before giving way to another runnable one (at
/// its next syscall).
pub const SLICE_NS: u64 = 10_000_000;

/// What the thread sees when it is woken by [`wake`] (rather than by its
/// deadline, in which case it sees what the blocking handler returned).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnWake {
    /// The syscall returns this value (e.g. 0 for `futex` wait).
    Return(u64),
    /// The syscall runs again from the start, with its original arguments
    /// (e.g. `epoll_pwait`: re-checks which descriptors are ready). The
    /// handler must be able to compute its result from scratch. If it
    /// blocks again, the original deadline still applies (like Starnix: a
    /// relative timeout doesn't start over on every wake-up).
    Restart,
}

/// Why a thread is blocked.
#[derive(Clone, Copy, Debug)]
pub struct Wait {
    /// What it waits for: [`wake`] with the same key ends the wait. Futexes
    /// use the user address; kernel objects use a kernel address (never a
    /// user address, so the two can't collide).
    pub key: u64,
    /// Nanoseconds since boot ([`uptime_ns`](crate::clock::uptime_ns))
    /// after which the thread wakes anyway; `None` = no timeout.
    pub deadline: Option<u64>,
    pub on_wake: OnWake,
    /// Only the host can end the wait (a packet from a device), not another
    /// thread: the kernel keeps polling for it instead of reporting a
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
    frame: TrapFrame,
    fp: FpState,
    tpidr: u64,
    /// `CLONE_CHILD_CLEARTID` / `set_tid_address`: zeroed and futex-woken at exit.
    clear_child_tid: u64,
    wait: Option<Wait>,
    /// Set when woken with [`OnWake::Restart`]: the deadline of the wait,
    /// reused if the restarted syscall blocks again.
    restart_deadline: Option<Option<u64>>,
    /// Its registers were saved when it blocked ([`save_blocked`]): the
    /// slot's frame is newer than the trap frame (a wake may have changed it).
    frame_saved: bool,
    /// Signals raised for it, not yet delivered ([`interrupt`]), and those
    /// blocked while a handler runs (bit `n - 1` for signal `n`).
    pending: u64,
    blocked: u64,
}

const EMPTY: Thread = Thread {
    tid: 0,
    process: 0,
    state: State::Free,
    frame: TrapFrame { x: [0; 31], sp: 0, pc: 0, pstate: 0 },
    fp: FpState::ZERO,
    tpidr: 0,
    clear_child_tid: 0,
    wait: None,
    restart_deadline: None,
    frame_saved: false,
    pending: 0,
    blocked: 0,
};

struct Threads {
    slots: [Thread; MAX_THREADS],
    /// Index of the running thread.
    current: usize,
    next_tid: u64,
    seq: u64,
    /// Set when the running thread blocked, yielded or exited: switch after
    /// the current syscall.
    reschedule: bool,
    /// When the running thread got the CPU (for [`SLICE_NS`]).
    running_since: u64,
}

static mut THREADS: Threads = Threads {
    slots: [EMPTY; MAX_THREADS],
    current: 0,
    next_tid: 2,
    seq: 0,
    reschedule: false,
    running_since: 0,
};

#[allow(static_mut_refs)]
fn threads() -> &'static mut Threads {
    // Single core; only used from the kernel, which never runs concurrently.
    unsafe { &mut THREADS }
}

/// The running thread's id (1 for the main thread).
pub fn current_tid() -> u64 {
    let t = threads();
    t.slots[t.current].tid
}

/// Number of threads alive.
pub fn count() -> usize {
    threads().slots.iter().filter(|s| s.state != State::Free).count()
}

/// A free slot for a new thread, but never the running thread's: if it
/// just ended during this syscall (its program restarted), the scheduler
/// still has to switch away from it, and must not mistake a new thread in
/// the same slot for it.
fn free_slot(t: &Threads) -> Option<usize> {
    (0..MAX_THREADS).find(|&i| t.slots[i].state == State::Free && i != t.current)
}

/// A new runnable thread `tid` of process `process` (index) starting with
/// registers `frame`, in a free slot; `None` if there's none.
fn new_thread(process: usize, tid: u64, frame: TrapFrame) -> Option<&'static mut Thread> {
    let t = threads();
    let slot = free_slot(t)?;
    let s = &mut t.slots[slot];
    *s = Thread { tid, process, state: State::Runnable, frame, ..EMPTY };
    Some(s)
}

/// A new thread (or process) id.
pub fn new_tid() -> u64 {
    let t = threads();
    t.next_tid += 1;
    t.next_tid - 1
}

/// At boot, with no thread yet: waits, as the scheduler does when idle,
/// until a thread can run (a subsystem starts what the goals need: the
/// graph's runs); returns that thread's registers to enter it.
pub(crate) fn first_runnable() -> TrapFrame {
    let t = threads();
    let next = pick(0);
    t.current = next;
    crate::process::switch_process(t.slots[next].process);
    t.slots[next].frame
}

/// Creates the main thread of process `process` (index), id `tid`: it
/// starts with registers `frame`, zeroed FP/SIMD registers and TLS, and
/// runs once the running thread blocks, yields or exits.
pub(crate) fn spawn_main(frame: TrapFrame, process: usize, tid: u64) {
    new_thread(process, tid, frame).expect("too many threads (MAX_THREADS)");
}

/// Creates a thread that starts with registers `frame` (typically a copy of
/// the caller's, with x0 = 0 and a new sp) and the caller's FP/SIMD
/// registers, and `TPIDR_EL0` = `tls` (or the caller's). It belongs to the
/// caller's program and runs once the current thread blocks or yields.
/// Returns its id, or `None` if the table is full.
pub fn spawn(frame: TrapFrame, tls: Option<u64>, clear_child_tid: u64) -> Option<u64> {
    let tid = new_tid();
    let t = threads();
    let s = new_thread(t.slots[t.current].process, tid, frame)?;
    crate::simd::save_program(&mut s.fp); // the creating thread's
    s.tpidr = tls.unwrap_or_else(read_tpidr);
    s.clear_child_tid = clear_child_tid;
    Some(tid)
}

/// Creates the first thread of process `process` (index), id `tid`, which
/// runs in the caller's address space: registers `frame`, the caller's
/// FP/SIMD registers and TLS (a `vfork` child, `process::Process::fork_vm`).
pub(crate) fn spawn_into(process: usize, tid: u64, frame: TrapFrame) {
    let s = new_thread(process, tid, frame).expect("too many threads (MAX_THREADS)");
    crate::simd::save_program(&mut s.fp);
    s.tpidr = read_tpidr();
}

/// A thread of a process as it was when the process's snapshot was taken
/// ([`Snapshot`](crate::process::Snapshot)): its registers, TLS and wait.
#[derive(Clone, Copy)]
pub(crate) struct Saved(Thread);

/// The threads of process `process` (index) as they are now, to start
/// copies of them later ([`adopt`]). Each must have its registers in its
/// slot: none is the running thread, unless that one blocked and was
/// saved (after its syscall's handler). A thread waiting to run its
/// syscall again on a wake ([`OnWake::Restart`]) is saved as woken: a
/// copy runs it again, so it sees the copy's descriptors (a spurious
/// wake, which such a syscall allows). A wait for a futex (an address in
/// the process) stays, with its deadline.
/// `None` if one of them runs (a handler that didn't block).
pub(crate) fn save_process(process: usize) -> Option<alloc::vec::Vec<Saved>> {
    let t = threads();
    let mut saved = alloc::vec::Vec::new();
    for (i, s) in t.slots.iter().enumerate().filter(|(_, s)| s.process == process && s.state != State::Free) {
        if i == t.current && !s.frame_saved {
            return None;
        }
        let mut copy = *s;
        copy.frame_saved = false;
        if copy.state == State::Blocked && copy.wait.is_some_and(|w| w.on_wake == OnWake::Restart) {
            resume(&mut copy, false);
        }
        saved.push(Saved(copy));
    }
    Some(saved)
}

/// Starts copies of `saved` as the threads of process `process` (index):
/// the same ids, registers, TLS and waits.
pub(crate) fn adopt(process: usize, saved: &[Saved]) {
    for s in saved {
        let slot = new_thread(process, s.0.tid, s.0.frame).expect("too many threads (MAX_THREADS)");
        *slot = Thread { process, ..s.0 };
    }
}

/// Sets the running thread's clear-child-tid address (`set_tid_address`).
pub fn set_clear_child_tid(addr: u64) {
    let t = threads();
    t.slots[t.current].clear_child_tid = addr;
}

/// Sets the clear-child-tid address of thread `tid` (a fork child's main
/// thread, `CLONE_CHILD_CLEARTID`).
#[doc(hidden)]
pub fn set_clear_child_tid_of(tid: u64, addr: u64) {
    let t = threads();
    if let Some(s) = t.slots.iter_mut().find(|s| s.tid == tid && s.state != State::Free) {
        s.clear_child_tid = addr;
    }
}

/// Blocks the running thread once the current syscall handler returns.
/// Called through [`Ctx::block`](crate::Ctx::block).
pub(crate) fn block(key: u64, deadline: Option<u64>, on_wake: OnWake, host: bool, nr: usize, x0: u64) {
    let t = threads();
    t.seq += 1;
    let cur = t.current;
    let deadline = t.slots[cur].restart_deadline.take().unwrap_or(deadline);
    t.slots[cur].state = State::Blocked;
    t.slots[cur].wait = Some(Wait { key, deadline, on_wake, host, nr, x0, seq: t.seq });
    t.reschedule = true;
}

/// True if the running thread blocked during the current syscall.
pub(crate) fn current_blocked() -> bool {
    let t = threads();
    t.slots[t.current].state == State::Blocked
}

/// Lets other runnable threads run before the current one continues.
pub fn yield_now() {
    threads().reschedule = true;
}

/// True if `s` waits on `key` as seen from the running thread: a key that
/// is a user address (a futex) means that address in the running thread's
/// program only (each program has its own address space); a kernel
/// address (pipes, epoll) is the same object for every program.
fn waits_on(t: &Threads, s: &Thread, key: u64) -> bool {
    let kernel_key = crate::mmu::KERNEL_REGION.contains(&(key as usize));
    s.state == State::Blocked
        && s.wait.is_some_and(|w| w.key == key)
        && (kernel_key || s.process == t.slots[t.current].process)
}

/// Wakes up to `max` threads blocked on `key`, longest waiter first. Returns
/// how many woke.
pub fn wake(key: u64, max: usize) -> usize {
    let t = threads();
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
        resume(&mut t.slots[i], false);
        woken += 1;
    }
    woken
}

/// Moves up to `max` threads blocked on `from` to wait on `to` instead
/// (longest waiters first), without waking them. Returns how many moved.
pub fn requeue(from: u64, to: u64, max: usize) -> usize {
    let t = threads();
    if from == to {
        return t.slots.iter().filter(|s| waits_on(t, s, from)).count().min(max);
    }
    let mut moved = 0;
    while moved < max {
        let next = (0..MAX_THREADS).filter(|&i| waits_on(t, &t.slots[i], from)).min_by_key(|&i| t.slots[i].wait.unwrap().seq);
        let Some(i) = next else { break };
        if let Some(w) = t.slots[i].wait.as_mut() {
            w.key = to;
        }
        moved += 1;
    }
    moved
}

/// Makes a blocked thread runnable: by [`wake`], or because its deadline passed.
fn resume(s: &mut Thread, timed_out: bool) {
    let w = s.wait.take().expect("blocked thread without a wait");
    s.state = State::Runnable;
    if timed_out {
        // x0 already holds what the handler returned.
    } else {
        match w.on_wake {
            OnWake::Return(v) => s.frame.x[0] = v,
            OnWake::Restart => {
                s.frame.x[0] = w.x0;
                s.frame.pc -= 4; // back to the SVC
                s.restart_deadline = Some(w.deadline);
            }
        }
    }
    if crate::syscall::TRACE {
        let name = crate::nr::name(w.nr).unwrap_or("?");
        let how = if timed_out { "timed out" } else if w.on_wake == OnWake::Restart { "woken, restarting" } else { "woken" };
        let x0 = s.frame.x[0] as i64;
        let label = crate::process::LabelOf(s.process);
        if w.on_wake == OnWake::Restart && !timed_out {
            klog!("{label}[t{}] {name} {how}", s.tid);
        } else if (-4095..0).contains(&x0) {
            let e = crate::syscall::Errno(-x0 as u32);
            klog!("{label}[t{}] {name} {how} = -{} ({})", s.tid, e.0, crate::syscall::errno_name(e));
        } else {
            klog!("{label}[t{}] {name} {how} = {x0:#x}", s.tid);
        }
    }
}

/// The running thread exits (`exit`, not `exit_group`). Its clear-child-tid
/// word is zeroed and futex-woken. When it was its program's last thread,
/// the program ends with `status`.
pub fn exit_current(status: u32) {
    let t = threads();
    let cur = t.current;
    let process = t.slots[cur].process;
    let ctid = t.slots[cur].clear_child_tid;
    if ctid != 0 && crate::mmu::is_user_range_mapped(ctid as usize, 4) {
        crate::mmu::make_writable(ctid as usize, 4);
        unsafe { (ctid as *mut u32).write_volatile(0) };
        wake(ctid, usize::MAX);
    }
    t.slots[cur].state = State::Free;
    t.slots[cur].wait = None;
    t.reschedule = true;
    if !t.slots.iter().any(|s| s.state != State::Free && s.process == process) {
        crate::process::end_current_process(status);
    }
}

/// Ends every thread of process `process` (it exited).
pub(crate) fn end_process(process: usize) {
    let t = threads();
    for s in t.slots.iter_mut().filter(|s| s.process == process && s.state != State::Free) {
        s.state = State::Free;
        s.wait = None;
    }
    t.reschedule = true;
}

/// Called after every syscall handler: a restarted syscall that didn't block
/// again is done, so its saved deadline no longer applies.
pub(crate) fn syscall_done() {
    let t = threads();
    t.slots[t.current].restart_deadline = None;
}

/// Called after a syscall handler, before devices are polled: a thread that
/// blocked keeps its registers in its slot now, so a wake that comes before
/// [`schedule_if_needed`] (a packet that readies its descriptor) changes
/// them there (`resume`: restart or return value) and isn't overwritten.
pub(crate) fn save_blocked(frame: &TrapFrame) {
    let t = threads();
    if t.slots[t.current].state != State::Blocked {
        return;
    }
    let s = &mut t.slots[t.current];
    s.frame = *frame;
    crate::simd::save_program(&mut s.fp);
    s.tpidr = read_tpidr();
    s.frame_saved = true;
}

/// Called after every syscall, and by the timer's interrupt ([`preempt`]):
/// switches threads if the running one blocked, yielded or exited, or its
/// slice is up while another can run; then arms the timer for the next
/// preemption point. `frame` is the trap frame that will be restored.
pub(crate) fn schedule_if_needed(frame: &mut TrapFrame) {
    loop {
        switch_if_needed(frame);
        // A signal for the thread that runs now: its handler first.
        let t = threads();
        let cur = t.current;
        let ready = t.slots[cur].pending & !t.slots[cur].blocked;
        if t.slots[cur].state != State::Runnable || ready == 0 {
            break;
        }
        let sig = ready.trailing_zeros() + 1;
        t.slots[cur].pending &= !(1 << (sig - 1));
        let blocked = t.slots[cur].blocked;
        match crate::signal::deliver(frame, sig, blocked) {
            Some(b) => threads().slots[cur].blocked = b,
            None => {} // the process ended: switch again
        }
    }
    arm_timer();
}

/// Signals `bits` for process `process` (index) with pid `pid`
/// ([`Process::raise`](crate::Process::raise)): for its main thread, else
/// another. If the thread waits and doesn't block them, the wait ends:
/// a syscall restarting on a wake runs again after the handler, any other
/// returns `EINTR`.
pub(crate) fn interrupt(process: usize, pid: u64, bits: u64) {
    let t = threads();
    let mine = |s: &Thread| s.process == process && s.state != State::Free;
    let Some(i) = (0..MAX_THREADS).find(|&i| mine(&t.slots[i]) && t.slots[i].tid == pid).or_else(|| (0..MAX_THREADS).find(|&i| mine(&t.slots[i]))) else {
        return;
    };
    let current = i == t.current;
    let s = &mut t.slots[i];
    s.pending |= bits;
    // A thread blocking in the syscall running now has its registers in
    // the trap frame, not its slot: it gets them once its wait ends.
    if s.state == State::Blocked && bits & !s.blocked != 0 && (!current || s.frame_saved) {
        let restart = s.wait.is_some_and(|w| w.on_wake == OnWake::Restart);
        resume(s, !restart);
        if !restart {
            s.frame.x[0] = (-(crate::syscall::Errno::EINTR.0 as i64)) as u64;
        }
    }
}

/// The running thread's blocked signals become `mask` (`rt_sigreturn`).
pub(crate) fn set_blocked(mask: u64) {
    let t = threads();
    t.slots[t.current].blocked = mask;
}

/// Wakes the blocked threads whose deadline has passed.
fn wake_expired(t: &mut Threads, now: u64) {
    for s in t.slots.iter_mut() {
        if s.state == State::Blocked && s.wait.is_some_and(|w| w.deadline.is_some_and(|d| d <= now)) {
            resume(s, true);
        }
    }
}

/// The timer's interrupt from a program (`irq::handle`): threads whose
/// deadline passed wake, devices are polled if due, and the running thread
/// gives way if its slice is up and another can run. This is what keeps a
/// thread that computes (or spins, waiting for another) without making
/// syscalls from starving the others.
pub(crate) fn preempt(frame: &mut TrapFrame) {
    wake_expired(threads(), crate::clock::uptime_ns());
    crate::subsystem::poll_devices_if_due();
    schedule_if_needed(frame);
}

/// Arms the timer for the next preemption point: the end of the running
/// thread's slice, or a sleeping thread's deadline if that comes first.
fn arm_timer() {
    let t = threads();
    let slice_end = t.running_since + SLICE_NS;
    let deadlines = t.slots.iter().filter(|s| s.state == State::Blocked).filter_map(|s| s.wait.and_then(|w| w.deadline));
    crate::irq::timer_at(deadlines.fold(slice_end, u64::min));
}

fn switch_if_needed(frame: &mut TrapFrame) {
    let t = threads();
    if !t.reschedule {
        // Its slice is up and another thread could run: round-robin.
        let now = crate::clock::uptime_ns();
        if now >= t.running_since + SLICE_NS {
            let cur = t.current;
            if t.slots.iter().enumerate().any(|(i, s)| i != cur && s.state == State::Runnable) {
                t.reschedule = true;
            } else {
                t.running_since = now; // alone: a new slice
            }
        }
    }
    if !t.reschedule {
        return;
    }
    t.reschedule = false;
    let cur = t.current;
    if t.slots[cur].state != State::Free && !core::mem::take(&mut t.slots[cur].frame_saved) {
        let s = &mut t.slots[cur];
        s.frame = *frame;
        crate::simd::save_program(&mut s.fp);
        s.tpidr = read_tpidr();
    }
    let next = pick(cur);
    t.running_since = crate::clock::uptime_ns();
    if next != cur || t.slots[cur].state == State::Free {
        t.current = next;
        if t.slots[next].process != t.slots[cur].process || t.slots[cur].state == State::Free {
            crate::process::switch_process(t.slots[next].process);
        }
        let s = &t.slots[next];
        *frame = s.frame;
        crate::simd::load_program(&s.fp);
        write_tpidr(s.tpidr);
    } else {
        // Same thread continues; its frame may have been changed by resume().
        *frame = t.slots[cur].frame;
    }
}

/// The longest the subsystems act in a row while no thread can run,
/// before the devices are polled ([`pick`]).
const BATCH_NS: u64 = 20_000_000;

/// A deadline closer than this is just waited for, without asking idle
/// subsystems (a program sleeping briefly isn't idle).
const IDLE_SOON_NS: u64 = 10_000_000;

/// Chooses the next thread to run: round-robin after `cur` among runnable
/// threads; waits for the earliest deadline if none is runnable.
fn pick(cur: usize) -> usize {
    let t = threads();
    loop {
        let now = crate::clock::uptime_ns();
        wake_expired(t, now);
        for i in 1..=MAX_THREADS {
            let idx = (cur + i) % MAX_THREADS;
            if t.slots[idx].state == State::Runnable {
                return idx;
            }
        }
        let earliest = t
            .slots
            .iter()
            .filter(|s| s.state == State::Blocked)
            .filter_map(|s| s.wait.and_then(|w| w.deadline))
            .min();
        // Idle. Devices first (a packet may wake a thread).
        if crate::subsystem::poll_devices() {
            continue;
        }
        // Unless a deadline is about to pass, subsystems may act
        // (restart a process); they are asked again every IDLE_POLL_NS.
        // At least that often also when deadlines keep coming soon (a
        // program with a short timer in a loop would starve them).
        static LAST_IDLE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
        let overdue = now >= LAST_IDLE.load(Relaxed) + crate::goals::IDLE_POLL_NS;
        if earliest.is_none_or(|d| d > now + IDLE_SOON_NS) || overdue {
            LAST_IDLE.store(now, Relaxed);
            if crate::goals::idle() {
                // More steps before the devices are polled, so what they
                // queue for the outside (the action cache's lookups) goes
                // in one round, not a round per step: until a thread can
                // run, nothing moves, a thread's deadline comes, or BATCH_NS
                // passed (devices wait meanwhile).
                let until = earliest.map_or(now + BATCH_NS, |d| d.min(now + BATCH_NS));
                while !t.slots.iter().any(|s| s.state == State::Runnable) && crate::clock::uptime_ns() < until && crate::goals::idle() {}
                continue;
            }
        }
        // The one place the kernel decides to go on, exit or report a
        // deadlock. It goes on while a thread waits for the host or a
        // subsystem expects work from outside.
        let host_waits = t.slots.iter().any(|s| s.state == State::Blocked && s.wait.is_some_and(|w| w.host));
        let live = host_waits || crate::goals::kept_alive();
        let poll = now + crate::goals::IDLE_POLL_NS;
        let until = match (earliest, live) {
            (Some(d), false) => d,
            (Some(d), true) => d.min(poll),
            (None, true) => poll,
            (None, false) => finish(),
        };
        // Nothing but devices can change anything before then (no interrupts).
        while crate::clock::uptime_ns() < until {
            if crate::subsystem::poll_devices() {
                break;
            }
            core::hint::spin_loop();
        }
    }
}

/// Nothing can happen any more: with no thread left, every program has
/// exited (or waits for a start that can't come); the kernel exits with
/// its exit code (`Kernel::exit_code`). Otherwise threads are blocked for good.
fn finish() -> ! {
    let t = threads();
    if t.slots.iter().all(|s| s.state == State::Free) {
        if let Some(status) = crate::goals::final_status() {
            crate::exit(status);
        }
        let mut behind = false;
        crate::goals::failures(&mut |_| behind = true);
        if behind {
            klog!("STOPPED behind a failure: no thread is left, and the exit code waits; what failed:");
            crate::goals::failures(&mut |why| klog!("  {why}"));
            crate::exit(EXIT_BEHIND_FAILURE)
        }
        klog!("DEADLOCK: no thread is left, and the exit code isn't known");
        crate::exit(EXIT_DEADLOCK)
    }
    deadlock()
}

fn deadlock() -> ! {
    let t = threads();
    klog!("DEADLOCK: every thread is blocked and none has a timeout");
    for s in t.slots.iter().filter(|s| s.state == State::Blocked) {
        let w = s.wait.unwrap();
        let name = crate::nr::name(w.nr).unwrap_or("?");
        crate::process::switch_process(s.process);
        klog!("  {}thread {}: {name} waiting on {:#x}, at pc {}, lr(x30) {}", crate::process::Label, s.tid, w.key, crate::process::Addr(s.frame.pc - 4), crate::process::Addr(s.frame.x[30]));
    }
    crate::exit(EXIT_DEADLOCK)
}

fn read_tpidr() -> u64 {
    let v: u64;
    unsafe { asm!("mrs {}, tpidr_el0", out(reg) v, options(nomem, nostack)) };
    v
}

fn write_tpidr(v: u64) {
    unsafe { asm!("msr tpidr_el0, {}", in(reg) v, options(nomem, nostack)) };
}


// The kernel is built soft-float and never touches FP/SIMD registers, so
// while a trap is handled they still hold the program's values. Only thread
// switches save and restore them, here in assembly.
global_asm!(
    r#"
.arch_extension fp
.arch_extension simd
.text
.global __purebin_fp_save
__purebin_fp_save:
    stp     q0, q1, [x0, #0]
    stp     q2, q3, [x0, #32]
    stp     q4, q5, [x0, #64]
    stp     q6, q7, [x0, #96]
    stp     q8, q9, [x0, #128]
    stp     q10, q11, [x0, #160]
    stp     q12, q13, [x0, #192]
    stp     q14, q15, [x0, #224]
    stp     q16, q17, [x0, #256]
    stp     q18, q19, [x0, #288]
    stp     q20, q21, [x0, #320]
    stp     q22, q23, [x0, #352]
    stp     q24, q25, [x0, #384]
    stp     q26, q27, [x0, #416]
    stp     q28, q29, [x0, #448]
    stp     q30, q31, [x0, #480]
    mrs     x1, fpcr
    mrs     x2, fpsr
    add     x3, x0, #512
    stp     x1, x2, [x3]
    ret

.global __purebin_fp_load
__purebin_fp_load:
    ldp     q0, q1, [x0, #0]
    ldp     q2, q3, [x0, #32]
    ldp     q4, q5, [x0, #64]
    ldp     q6, q7, [x0, #96]
    ldp     q8, q9, [x0, #128]
    ldp     q10, q11, [x0, #160]
    ldp     q12, q13, [x0, #192]
    ldp     q14, q15, [x0, #224]
    ldp     q16, q17, [x0, #256]
    ldp     q18, q19, [x0, #288]
    ldp     q20, q21, [x0, #320]
    ldp     q22, q23, [x0, #352]
    ldp     q24, q25, [x0, #384]
    ldp     q26, q27, [x0, #416]
    ldp     q28, q29, [x0, #448]
    ldp     q30, q31, [x0, #480]
    add     x3, x0, #512
    ldp     x1, x2, [x3]
    msr     fpcr, x1
    msr     fpsr, x2
    ret
"#
);

const _: () = assert!(core::mem::size_of::<FpState>() == 528);
