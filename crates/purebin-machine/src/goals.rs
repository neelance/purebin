//! The kernel's goals and its idle loop. The goals are what the harness
//! named (what `setup` returns, [`entry!`](crate::entry),
//! [`Kernel::serve`](crate::Kernel::serve)), futures begun at boot and
//! polled in the idle loop, what happens while no thread can run. A
//! graph is evaluated by the futures that wait for it
//! (`purebin_run::wait`).

use core::cell::RefCell;
use core::{fmt, ptr};

use alloc::vec::Vec;

use crate::cores::KernelLocked;
use crate::exit::Failure;
use crate::exit_code;
use crate::kernel::get;
use crate::subsystem::subsystems;

/// Polls the harness's goals once, at boot once setup is done: they
/// begin (a process starts, a graph's node becomes a goal of its
/// evaluator).
pub(crate) fn begin() {
    for &g in get().goals.as_slice() {
        g.poll();
    }
}

/// The kernel's result once nothing can run any more: its exit code's.
/// `None` if it isn't known (a process never ran).
pub(crate) fn final_status() -> Option<Result<(), Failure>> {
    exit_code::code()
}

/// Exits with `result`, the exit code's. Behind a failure
/// ([`Failure::BEHIND_FAILURE`]: a run whose input failed never
/// executed), it names the failures first: its cause's
/// ([`Failure::behind`]), or else those the subsystems know of.
pub(crate) fn exit(result: Result<(), Failure>) -> ! {
    if let Err(failure) = result
        && failure == Failure::BEHIND_FAILURE
    {
        crate::klog!("STOPPED behind a failure; what failed:");
        match failure.cause() {
            Some(cause) => cause.why(&mut |why| crate::klog!("  {why}")),
            None => failures(&mut |why| crate::klog!("  {why}")),
        }
    }
    crate::exit(crate::exit::code(result))
}

/// Tells `each` why the subsystems can't reach what they keep ready
/// ([`Subsystem::failed`](crate::Subsystem::failed)), which keeps the exit
/// code from being known.
pub(crate) fn failures(each: &mut dyn FnMut(fmt::Arguments<'_>)) {
    for s in subsystems() {
        s.failed(each);
    }
}

/// While no thread can run, when the idle duty's pace says so
/// (`purebin_duty::Pace`): asks the subsystems to act
/// ([`Subsystem::idle`](crate::Subsystem::idle): a graph's
/// evaluator takes a step) and polls the pending goals. If nothing did
/// anything and the exit code is known, it exits with it. True if something
/// was done: a subsystem acted, or a goal woke itself ([`exit_code::woken`]).
pub(crate) fn idle() -> bool {
    // By index, read again each time: a hook may add one.
    let mut i = 0;
    // Hooks are only added, never removed.
    while let Some(hook) = IDLE_HOOKS.borrow().get(i).copied() {
        hook();
        i += 1;
    }
    let acted = subsystems().fold(false, |acted, s| s.idle() | acted);
    for &g in get().goals.as_slice() {
        g.poll();
    }
    if exit_code::woken() || acted {
        return true;
    }
    exit_code_known();
    false
}

static IDLE_HOOKS: KernelLocked<RefCell<Vec<fn()>>> = KernelLocked::new(RefCell::new(Vec::new()));

/// Runs `hook` whenever no thread can run, before the subsystems act.
/// Nothing is in flight then (no handler, no subsystem acting), so what it
/// frees can't be in use, e.g. views of trees replaced meanwhile that a
/// handler may still have been reading. A hook added twice runs once.
pub fn at_idle(hook: fn()) {
    let mut hooks = IDLE_HOOKS.borrow_mut();
    if !hooks.iter().any(|h| ptr::fn_addr_eq(*h, hook)) {
        hooks.push(hook);
    }
}

/// Once the exit code is known, the kernel's output is there: it exits with
/// it, whatever else still runs or watches (a server, a run watching its
/// inputs). It waits only while a subsystem holds the exit
/// ([`Subsystem::holds_exit`](crate::Subsystem::holds_exit):
/// writes to the host in flight).
fn exit_code_known() {
    if let Some(result) = exit_code::known()
        && !subsystems().any(|s| s.holds_exit())
    {
        exit(result)
    }
}

/// True if a subsystem keeps the kernel running
/// ([`Subsystem::keeps_alive`](crate::Subsystem::keeps_alive)),
/// e.g. the graph's evaluator while a node waits for something outside.
pub(crate) fn kept_alive() -> bool {
    subsystems().any(|s| s.keeps_alive())
}
