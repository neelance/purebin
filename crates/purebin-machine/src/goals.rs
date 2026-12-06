//! The kernel's goals and its idle loop: what the harness named
//! ([`Kernel::exit_code`](crate::Kernel::exit_code), [`Kernel::serve`](crate::Kernel::serve)), begun at
//! boot, and what happens while no thread can run. A graph is evaluated
//! by a subsystem (`purebin_run::graph`), like any other work outside
//! syscalls.

use core::ptr::{addr_of, addr_of_mut};

use crate::kernel::get;
use crate::subsystem::subsystems;

/// Panics at boot if the harness made processes but named nothing:
/// no exit code ([`Kernel::exit_code`](crate::Kernel::exit_code)), nothing served
/// ([`Kernel::serve`](crate::Kernel::serve)), so nothing would ever run.
pub(crate) fn check_goals() {
    let k = get();
    assert!(
        k.processes.len == 0 || k.jobs.len > 0,
        "no goal: say what to compute, e.g. k.exit_code(p) for a process's exit status"
    );
}

/// Begins what the harness named ([`Job::begin`](crate::exit_code::Job::begin)): at boot,
/// once setup is done.
pub(crate) fn begin() {
    for &s in get().jobs.as_slice() {
        s.begin();
    }
}

/// The kernel's exit status once nothing can run any more: its exit code
/// ([`Kernel::exit_code`](crate::Kernel::exit_code); `None`: not known, a process never ran); 0
/// without one.
pub(crate) fn final_status() -> Option<u32> {
    get().result.map_or(Some(0), |c| c.status())
}

/// Tells `each` why the subsystems can't reach what they keep ready
/// ([`Subsystem::failed`](crate::Subsystem::failed)): what keeps the exit
/// code from being known.
pub(crate) fn failures(each: &mut dyn FnMut(core::fmt::Arguments<'_>)) {
    for s in subsystems() {
        s.failed(each);
    }
}

/// How often idle subsystems are asked again while the CPU has nothing to do.
pub const IDLE_POLL_NS: u64 = 100_000_000;

/// While no thread can run: asks the subsystems to act (see
/// [`Subsystem::idle`]: the graph's evaluator takes a step), else, the
/// exit code being known, exits with it (asking it may begin its next
/// phase). True if something was done.
pub(crate) fn idle() -> bool {
    // SAFETY: one CPU; hooks are only added, never removed.
    for hook in unsafe { (*addr_of!(IDLE_HOOKS)).iter().flatten() } {
        hook();
    }
    subsystems().any(|s| s.idle()) || exit_code_known()
}

/// Code run whenever the kernel is idle (see [`at_idle`]).
static mut IDLE_HOOKS: [Option<fn()>; 4] = [None; 4];

/// Runs `hook` whenever no thread can run, before the subsystems act:
/// nothing is in flight then (no handler, no subsystem acting), so what it
/// frees can't be in use (e.g. views of trees replaced meanwhile, which a
/// handler may still have been reading). Once per hook; at most four.
pub fn at_idle(hook: fn()) {
    // SAFETY: one CPU, and the kernel never runs concurrently with itself.
    let hooks = unsafe { &mut *addr_of_mut!(IDLE_HOOKS) };
    if hooks
        .iter()
        .flatten()
        .any(|h| core::ptr::fn_addr_eq(*h, hook))
    {
        return;
    }
    *hooks
        .iter_mut()
        .find(|h| h.is_none())
        .expect("at_idle: at most four hooks") = Some(hook);
}

/// The exit code is known and nothing more can happen: the kernel's output
/// is there, so it exits with it, whatever else still runs or watches (a
/// server, a run watching its inputs), once no subsystem holds the exit
/// ([`Subsystem::holds_exit`]: writes to the host in flight).
fn exit_code_known() -> bool {
    let before = crate::exit_code::phases_begun();
    match get().result.and_then(|c| c.status()) {
        Some(code) if !subsystems().any(|s| s.holds_exit()) => crate::exit(code),
        _ => crate::exit_code::phases_begun() != before,
    }
}

/// True if a subsystem keeps the kernel running (see
/// [`Subsystem::keeps_alive`]: the graph's evaluator while a node waits
/// for something outside).
pub(crate) fn kept_alive() -> bool {
    subsystems().any(|s| s.keeps_alive())
}
