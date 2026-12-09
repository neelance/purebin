//! The kernel's goals and its idle loop. The goals are what the harness
//! named ([`Kernel::exit_code`](crate::Kernel::exit_code),
//! [`Kernel::serve`](crate::Kernel::serve)), begun at boot. The idle loop
//! is what happens while no thread can run. A graph is evaluated by a
//! subsystem (`purebin_run::graph`), like any other work outside syscalls.

use core::ptr::{addr_of, addr_of_mut};
use core::sync::atomic::Ordering::Relaxed;
use core::sync::atomic::{AtomicBool, AtomicU64};
use core::{fmt, ptr};

use crate::kernel::get;
use crate::subsystem::subsystems;
use crate::{cores, exit_code};

/// Panics at boot if the harness made processes but named no job (no exit
/// code, nothing served), so nothing would ever run.
pub(crate) fn check_goals() {
    let k = get();
    assert!(
        k.processes.len() == 0 || k.jobs.len() > 0,
        "no goal: say what to compute, e.g. k.exit_code(p) for a process's exit status"
    );
}

/// Begins the harness's jobs, at boot once setup is done.
pub(crate) fn begin() {
    for &s in get().jobs.as_slice() {
        s.begin();
    }
}

/// The kernel's exit status once nothing can run any more: its exit code's,
/// or 0 without one. `None` if it isn't known (a process never ran).
pub(crate) fn final_status() -> Option<u32> {
    get().result.get(0).map_or(Some(0), |c| c.status())
}

/// Tells `each` why the subsystems can't reach what they keep ready
/// ([`Subsystem::failed`](crate::Subsystem::failed)), which keeps the exit
/// code from being known.
pub(crate) fn failures(each: &mut dyn FnMut(fmt::Arguments<'_>)) {
    for s in subsystems() {
        s.failed(each);
    }
}

/// How often (ns) idle subsystems are asked again while the CPU has nothing
/// to do.
pub const IDLE_POLL_NS: u64 = 100_000_000;

/// While no thread can run: asks the subsystems to act
/// ([`Subsystem::idle`]; the graph's evaluator takes a step). If none does
/// and the exit code is known, it exits with it. Asking for the exit code
/// may begin its next phase. True if something was done.
///
/// The exit code is asked for only if something may have changed it since
/// it was last: a subsystem acted, or an event came ([`cores::event`]: a
/// process ended, a device poll woke a thread). Asking can take long (a
/// map's status looks at each of its runs), and while threads run on
/// other cores the idle duty asks after every pause, under the kernel
/// lock.
pub(crate) fn idle() -> bool {
    let events = cores::events();
    let did = act();
    SETTLED_AT.store(if did { u64::MAX } else { events }, Relaxed);
    did
}

fn act() -> bool {
    // SAFETY: the kernel lock; hooks are only added, never removed.
    for hook in unsafe { (*addr_of!(IDLE_HOOKS)).iter().flatten() } {
        hook();
    }
    if subsystems().any(|s| s.idle()) {
        ACTED.store(true, Relaxed);
        return true;
    }
    let acted = ACTED.swap(false, Relaxed);
    let events = cores::events();
    if !acted && CHECKED_AT.swap(events, Relaxed) == events {
        return false;
    }
    CHECKED_AT.store(events, Relaxed);
    exit_code_known()
}

/// True if the subsystems last found nothing to do ([`idle`]) and no
/// event came since: asked again, they'd find nothing again, since what
/// their work waits for comes as an event (or with time: they're asked at
/// least every [`IDLE_POLL_NS`] regardless).
pub(crate) fn settled() -> bool {
    SETTLED_AT.load(Relaxed) == cores::events()
}

/// The count of events when the subsystems last found nothing to do;
/// `u64::MAX` after they did something.
static SETTLED_AT: AtomicU64 = AtomicU64::new(u64::MAX);

/// A subsystem acted since the exit code was last asked for.
static ACTED: AtomicBool = AtomicBool::new(true);

/// The count of events ([`cores::events`]) when the exit code was last
/// asked for.
static CHECKED_AT: AtomicU64 = AtomicU64::new(u64::MAX);

static mut IDLE_HOOKS: [Option<fn()>; 4] = [None; 4];

/// Runs `hook` whenever no thread can run, before the subsystems act.
/// Nothing is in flight then (no handler, no subsystem acting), so what it
/// frees can't be in use, e.g. views of trees replaced meanwhile that a
/// handler may still have been reading. A hook added twice runs once; at
/// most four.
pub fn at_idle(hook: fn()) {
    // SAFETY: the kernel lock: the kernel never runs concurrently with itself.
    let hooks = unsafe { &mut *addr_of_mut!(IDLE_HOOKS) };
    if hooks.iter().flatten().any(|h| ptr::fn_addr_eq(*h, hook)) {
        return;
    }
    *hooks
        .iter_mut()
        .find(|h| h.is_none())
        .expect("at_idle: at most four hooks") = Some(hook);
}

/// Once the exit code is known, the kernel's output is there: it exits with
/// it, whatever else still runs or watches (a server, a run watching its
/// inputs). It waits only while a subsystem holds the exit
/// ([`Subsystem::holds_exit`]: writes to the host in flight). True if a
/// phase began.
fn exit_code_known() -> bool {
    let before = exit_code::phases_begun();
    match get().result.get(0).and_then(|c| c.status()) {
        Some(code) if !subsystems().any(|s| s.holds_exit()) => crate::exit(code),
        _ => exit_code::phases_begun() != before,
    }
}

/// True if a subsystem keeps the kernel running ([`Subsystem::keeps_alive`]),
/// e.g. the graph's evaluator while a node waits for something outside.
pub(crate) fn kept_alive() -> bool {
    subsystems().any(|s| s.keeps_alive())
}
