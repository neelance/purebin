//! The kernel's goals and its idle loop: what the harness wants computed
//! ([`Kernel::exit_code`](crate::Kernel::exit_code), [`Kernel::serve`](crate::Kernel::serve), [`goal`]), the
//! scheduler's step over the nodes they need (the graph itself:
//! `purebin_graph`), and what happens while no thread can run.

use core::ptr::{addr_of, addr_of_mut};

use crate::kernel::{Table, get};
use crate::process::{Process, processes};
use crate::subsystem::subsystems;

/// Panics at boot if the harness made processes but named nothing to
/// compute: no exit code ([`Kernel::exit_code`](crate::Kernel::exit_code)), no goal
/// ([`Kernel::serve`](crate::Kernel::serve), [`goal`]), so nothing would ever run.
pub(crate) fn check_goals() {
    let k = get();
    assert!(
        k.setup_processes == 0 || k.goals.len > 0,
        "no goal: say what to compute, e.g. k.exit_code(p) for a program's exit status"
    );
}

/// The kernel's exit status once nothing can run any more: its exit code
/// ([`Kernel::exit_code`](crate::Kernel::exit_code); `None`: not known, a process never ran); 0
/// without one.
pub(crate) fn final_status() -> Option<u32> {
    get().result.map_or(Some(0), |c| c.status())
}

/// The names of the processes still waiting to start, for reports.
pub(crate) struct Waiting;

impl core::fmt::Display for Waiting {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let mut first = true;
        for p in processes().filter(|p| p.is_waiting()) {
            write!(f, "{}{}", if first { "" } else { ", " }, p.name())?;
            first = false;
        }
        Ok(())
    }
}

/// The graph's nodes and steps (`purebin_graph`, re-exported here).
pub use purebin_graph::{Node, Step};

/// A process as a value of the graph: ready once it has started (it runs
/// once), its inputs what it waits for, advanced by starting it.
impl Node for Process {
    fn ready(&self) -> bool {
        !self.is_waiting()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        Process::inputs(self, each);
    }
    fn advance(&self) -> Step {
        self.start();
        Step::Moved
    }
}

/// Makes `node` a goal: it's kept ready whatever the exit code needs.
/// For library nodes that must stay ready on their own: the
/// downloads and git, which serve whoever asks. Harnesses name their goals with [`Kernel::exit_code`](crate::Kernel::exit_code) and
/// [`Kernel::serve`](crate::Kernel::serve).
pub fn goal(node: &'static dyn Node) {
    get().goals.grow(node);
}

/// The kernel's tables hold the nodes the goals need ([`purebin_graph::walk`]).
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

/// The nodes the goals need, each once, inputs before what needs them
/// ([`purebin_graph::walk`]): a table from the page allocator (no heap:
/// every kernel runs the scheduler), as long as the graph is, kept in the
/// kernel between passes so a pass doesn't allocate (and out of it during
/// a pass: a node advancing may walk again).
struct Needed(Table<&'static dyn Node>);

impl Needed {
    fn walk() -> Needed {
        let mut table = core::mem::replace(&mut get().needed, Table::new());
        purebin_graph::walk(get().goals.as_slice(), &mut table);
        Needed(table)
    }
}

/// Its table goes back to the kernel for the next pass.
impl Drop for Needed {
    fn drop(&mut self) {
        get().needed = core::mem::replace(&mut self.0, Table::new());
    }
}

/// Tells `each` why each node the goals need failed ([`Node::failed`]):
/// what keeps the goals from being reached.
pub(crate) fn failures(each: &mut dyn FnMut(core::fmt::Arguments)) {
    let needed = Needed::walk();
    purebin_graph::failures(needed.0.as_slice(), each);
}

/// One step of the scheduler ([`purebin_graph::step`]): the first needed
/// node that isn't ready while its inputs are and makes progress (a goal
/// program starts, a run executes or is answered from the cache). True if
/// something was done.
fn schedule() -> bool {
    let needed = Needed::walk();
    let step = purebin_graph::step(needed.0.as_slice());
    // A pass that moved nothing asked every node that could move.
    if step != Step::Moved {
        WAITS_OUTSIDE.store(step == Step::WaitsOutside, core::sync::atomic::Ordering::Relaxed);
    }
    step == Step::Moved
}

/// How often idle subsystems are asked again while the CPU has nothing to do.
pub const IDLE_POLL_NS: u64 = 100_000_000;

/// While no thread can run: one step of the scheduler (which starts every
/// program), else asks the subsystems to act (see [`Subsystem::idle`]),
/// else, the exit code being known, exits with it. True if something was
/// done.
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
    match get().result.and_then(|c| c.status()) {
        Some(code) => crate::exit(code),
        None => false,
    }
}

/// True if a subsystem keeps the kernel running (see
/// [`Subsystem::keeps_alive`]), or a needed node waits for something
/// outside (the last scheduler pass that moved nothing:
/// [`Step::WaitsOutside`]).
pub(crate) fn kept_alive() -> bool {
    subsystems().any(|s| s.keeps_alive()) || WAITS_OUTSIDE.load(core::sync::atomic::Ordering::Relaxed)
}

/// A node said [`Step::WaitsOutside`] in the last scheduler pass that
/// moved nothing.
static WAITS_OUTSIDE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
