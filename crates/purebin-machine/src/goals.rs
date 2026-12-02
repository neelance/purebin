//! The kernel's goals and its idle loop: what the harness named
//! ([`Kernel::exit_code`](crate::Kernel::exit_code), [`Kernel::serve`](crate::Kernel::serve)), begun at
//! boot; the nodes kept ready (evaluated graphs', [`goal`]s), evaluated
//! by `purebin_graph`'s `Evaluator` in the kernel's tables; and what
//! happens while no thread can run.

use core::ptr::{addr_of, addr_of_mut};

use crate::kernel::{Table, get};
use crate::subsystem::subsystems;

/// Panics at boot if the harness made processes but named nothing:
/// no exit code ([`Kernel::exit_code`](crate::Kernel::exit_code)), nothing served
/// ([`Kernel::serve`](crate::Kernel::serve)), no [`goal`], so nothing would ever run.
pub(crate) fn check_goals() {
    let k = get();
    assert!(
        k.setup_processes == 0 || k.sources.len > 0 || k.evaluator.has_goals(),
        "no goal: say what to compute, e.g. k.exit_code(p) for a process's exit status"
    );
}

/// Begins what the harness named ([`ExitSource::begin`](crate::exit_code::ExitSource::begin)): at boot,
/// once setup is done.
pub(crate) fn begin() {
    for &s in get().sources.as_slice() {
        s.begin();
    }
}

/// The kernel's exit status once nothing can run any more: its exit code
/// ([`Kernel::exit_code`](crate::Kernel::exit_code); `None`: not known, a process never ran); 0
/// without one.
pub(crate) fn final_status() -> Option<u32> {
    get().result.map_or(Some(0), |c| c.status())
}

/// The graph's nodes and steps (`purebin_graph`, re-exported here).
pub use purebin_graph::{Node, Step};

/// Makes `node` a goal: it's kept ready whatever the exit code needs.
/// For library nodes that must stay ready on their own: the
/// downloads and git, which serve whoever asks. Harnesses name their goals with [`Kernel::exit_code`](crate::Kernel::exit_code) and
/// [`Kernel::serve`](crate::Kernel::serve).
pub fn goal(node: &'static dyn Node) {
    get().evaluator.goal(node);
}

/// The kernel's tables hold the goals and the nodes they need
/// ([`purebin_graph::Evaluator`]).
impl purebin_graph::NodeList for Table<&'static dyn Node> {
    fn clear(&mut self) {
        self.len = 0;
    }
    fn push(&mut self, node: &'static dyn Node) -> usize {
        self.grow(node)
    }
    fn as_mut_slice(&mut self) -> &mut [&'static dyn Node] {
        Table::as_mut_slice(self)
    }
}

/// An empty table (the evaluator takes its list out during a pass).
impl Default for Table<&'static dyn Node> {
    fn default() -> Self {
        Table::new()
    }
}

/// Tells `each` why each node the goals need failed ([`Node::failed`]):
/// what keeps the goals from being reached.
pub(crate) fn failures(each: &mut dyn FnMut(core::fmt::Arguments)) {
    get().evaluator.failures(each);
}

/// One step of the scheduler ([`purebin_graph::step`]): the first needed
/// node that isn't ready while its inputs are and makes progress (a run
/// executes or is answered from the cache, a fetch starts). True if
/// something was done.
fn schedule() -> bool {
    get().evaluator.step() == Step::Moved
}

/// How often idle subsystems are asked again while the CPU has nothing to do.
pub const IDLE_POLL_NS: u64 = 100_000_000;

/// While no thread can run: one step of the scheduler (which starts every
/// program), else asks the subsystems to act (see [`Subsystem::idle`]),
/// else, the exit code being known, exits with it (asking it may begin
/// its next phase). True if something was done.
pub(crate) fn idle() -> bool {
    // SAFETY: one CPU; hooks are only added, never removed.
    for hook in unsafe { (*addr_of!(IDLE_HOOKS)).iter().flatten() } {
        hook();
    }
    schedule() || subsystems().any(|s| s.idle()) || exit_code_known()
}

/// Code run whenever the kernel is idle (see [`at_idle`]).
static mut IDLE_HOOKS: [Option<fn()>; 4] = [None; 4];

/// Runs `hook` whenever no thread can run, before the scheduler's step:
/// nothing is in flight then (no handler, no node advancing), so what it
/// frees can't be in use (e.g. views of trees replaced meanwhile, which a
/// handler may still have been reading). Once per hook; at most four.
pub fn at_idle(hook: fn()) {
    // SAFETY: one CPU, and the kernel never runs concurrently with itself.
    let hooks = unsafe { &mut *addr_of_mut!(IDLE_HOOKS) };
    if hooks.iter().flatten().any(|h| core::ptr::fn_addr_eq(*h, hook)) {
        return;
    }
    *hooks.iter_mut().find(|h| h.is_none()).expect("at_idle: at most four hooks") = Some(hook);
}

/// The exit code is known and nothing more can happen: the kernel's output
/// is there, so it exits with it, whatever else still runs or watches (a
/// server, a run watching its inputs).
fn exit_code_known() -> bool {
    let before = crate::exit_code::phases_begun();
    match get().result.and_then(|c| c.status()) {
        Some(code) => crate::exit(code),
        None => crate::exit_code::phases_begun() != before,
    }
}

/// True if a subsystem keeps the kernel running (see
/// [`Subsystem::keeps_alive`]), or a needed node waits for something
/// outside (the last scheduler pass that moved nothing:
/// [`Step::WaitsOutside`]).
pub(crate) fn kept_alive() -> bool {
    subsystems().any(|s| s.keeps_alive()) || get().evaluator.waits_outside()
}
