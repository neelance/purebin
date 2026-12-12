//! The kernel's goals and its idle loop. The goals are what the harness
//! named (what `setup` returns, [`entry!`](crate::entry),
//! [`Kernel::serve`](crate::Kernel::serve)), futures begun at boot and
//! polled in the idle loop, what happens while no thread can run. A
//! graph is evaluated by the futures that wait for it
//! (`purebin_run::wait`).

use core::ptr::{addr_of, addr_of_mut};
use core::{fmt, ptr};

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

/// The kernel's exit status once nothing can run any more: its exit
/// code's. `None` if it isn't known (a process never ran).
pub(crate) fn final_status() -> Option<u32> {
    exit_code::code()
}

/// Exits with `code`, the exit code's. Behind a failure
/// ([`EXIT_BEHIND_FAILURE`](crate::thread::EXIT_BEHIND_FAILURE): a run
/// whose input failed never executed), it names the failures first.
pub(crate) fn exit(code: u32) -> ! {
    if code == crate::thread::EXIT_BEHIND_FAILURE {
        crate::klog!("STOPPED behind a failure; what failed:");
        failures(&mut |why| crate::klog!("  {why}"));
    }
    crate::exit(code)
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
/// ([`Subsystem::idle`]: a graph's evaluator takes a step) and polls the
/// pending goals. If nothing did anything and the exit code is known, it exits
/// with it. True if something was done: a subsystem acted, or a goal woke
/// itself ([`exit_code::woken`]).
pub(crate) fn idle() -> bool {
    // SAFETY: the kernel lock; hooks are only added, never removed.
    for hook in unsafe { (*addr_of!(IDLE_HOOKS)).iter().flatten() } {
        hook();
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
/// ([`Subsystem::holds_exit`]: writes to the host in flight).
fn exit_code_known() {
    if let Some(code) = exit_code::known()
        && !subsystems().any(|s| s.holds_exit())
    {
        exit(code)
    }
}

/// True if a subsystem keeps the kernel running ([`Subsystem::keeps_alive`]),
/// e.g. the graph's evaluator while a node waits for something outside.
pub(crate) fn kept_alive() -> bool {
    subsystems().any(|s| s.keeps_alive())
}
