//! A tool and its runs as nodes: [`Tool`] (a template, the harness's setup
//! for its processes, the points where each execution mounts its inputs,
//! its pooled workers) and runs (a tool with given arguments and inputs: the
//! cache asked, the tool executed or waited for, its exit status and output
//! tree, for its inputs as they are). An execution is a process doing a
//! run; a run may need none (a cache hit).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::kernel::{EXIT_ABORTED, Ended, Kernel, Node, Program, Step, Template};
use purebin_host::cache::{Answer, Cache, Key};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Ram, Reads, Tree, Var};

/// A variable that stands for another, switched per execution: a pooled
/// image mounts these, and each execution points them at its run's inputs.
struct Slot(Cell<&'static dyn Var>);

impl Slot {
    fn new(var: &'static dyn Var) -> &'static Slot {
        Box::leak(Box::new(Slot(Cell::new(var))))
    }
}

impl Node for Slot {
    fn current(&self) -> bool {
        self.0.get().current()
    }
}

impl Var for Slot {
    fn tree(&self) -> Tree {
        self.0.get().tree()
    }
    fn kind(&self) -> purebin_posix::fs::Kind {
        self.0.get().kind()
    }
}

/// A tool (see the [crate docs](crate)): a template and the harness's
/// setup for each of its processes, the points where every execution
/// mounts its inputs (`/` first), its workers (one per image of the
/// template), its runs, and how they went. Lives for the rest of the boot.
pub struct Tool {
    name: &'static str,
    cache: &'static Cache,
    template: &'static Template,
    setup: Box<dyn Fn(&'static Program, &'static Fds, &'static Files)>,
    /// Where each execution mounts its inputs (`/` first).
    points: Vec<&'static str>,
    workers: RefCell<Vec<&'static Worker>>,
    /// Its runs, one per arguments and inputs (their identities), each
    /// made when first asked for and kept for the rest of the boot.
    runs: RefCell<BTreeMap<(Vec<String>, Vec<usize>), &'static Run>>,
    ran: Cell<u32>,
    hits: Cell<u32>,
}

impl Tool {
    /// A tool named `name` (its runs' cache records are under that name):
    /// `elf` (a template named after it), each execution a process of its
    /// own with its inputs at `mounts` (absolute, `/` first: one input per
    /// point, [`Graph::run`](crate::Graph::run)), its output at `/out`;
    /// `setup` gives each its syscall table.
    pub fn new(k: &mut Kernel, cache: &'static Cache, name: &'static str, elf: &'static [u8], mounts: &[&'static str], setup: impl Fn(&'static Program, &'static Fds, &'static Files) + 'static) -> &'static Tool {
        assert!(mounts.first() == Some(&"/"), "tool {name}: its first mount point is /");
        for at in mounts {
            assert!(at.starts_with('/'), "tool {name}: mount point must be absolute: {at}");
        }
        let points = mounts.to_vec();
        let tool: &'static Tool = Box::leak(Box::new(Tool {
            name,
            cache,
            template: k.template(name, elf),
            setup: Box::new(setup),
            points,
            workers: RefCell::default(),
            runs: RefCell::default(),
            ran: Cell::new(0),
            hits: Cell::new(0),
        }));
        purebin::kernel::register_subsystem(tool);
        tool
    }

    /// How often it executed (cache misses).
    pub fn runs(&self) -> u32 {
        self.ran.get()
    }

    /// Its run with `argv` (`argv[0]` included) on `inputs` (one per mount
    /// point): made on the first ask, the same one after.
    pub(crate) fn run(&'static self, argv: Vec<String>, inputs: &[In]) -> &'static Run {
        assert!(inputs.len() == self.points.len(), "tool {}: {} inputs for {} mount points", self.name, inputs.len(), self.points.len());
        let id = (argv, inputs.iter().map(|i| i.id()).collect::<Vec<_>>());
        if let Some(run) = self.runs.borrow().get(&id) {
            return run;
        }
        let env = self.template.environment();
        let refs: Vec<&str> = id.0.iter().map(String::as_str).collect();
        let key = self.cache.key(&format!("tool\0{}", self.name), &refs, env);
        let run: &'static Run = Box::leak(Box::new(Run {
            tool: self,
            argv: id.0.clone(),
            inputs: inputs.to_vec(),
            key,
            state: RefCell::new(State::Asking),
            seen: RefCell::new(None),
            users: Cell::new(0),
            me: core::cell::OnceCell::new(),
        }));
        let _ = run.me.set(run);
        self.runs.borrow_mut().insert(id, run);
        run
    }

    /// A worker executing `run`: a process of the tool with its arguments,
    /// `inputs` at the mount points (the trees they hold now), its output
    /// at `/out`.
    fn spawn(&'static self, run: &'static Run, inputs: &[&'static dyn Var]) -> &'static Worker {
        let template = self.template;
        let set_up = |p: &'static Program| {
            let fds = Fds::new(p);
            let points = &self.points;
            let slots: Vec<&'static Slot> = inputs.iter().map(|v| Slot::new(*v)).collect();
            // The execution's own trees of its inputs (bound at each start):
            // they can't change under it.
            let files = Files::new(fds, slots[0] as &'static dyn Var);
            let out = Ram::new();
            files.mount("/out", out);
            for (at, slot) in points.iter().zip(&slots).skip(1) {
                files.mount(at, *slot as &'static dyn Var);
            }
            let reads = files.inputs(); // one set per mount point, in order
            (self.setup)(p, fds, files);
            assert!(files.inputs().len() == reads.len(), "tool {}: its setup mounted an input: give it to its runs (its reads must be in their keys)", self.name);
            self.workers.borrow_mut().push(Box::leak(Box::new(Worker { tool: self.name, fds, files, slots, reads, out, execution: RefCell::new(None) })));
        };
        let mut started = None;
        let argv: Vec<&str> = run.argv.iter().map(String::as_str).collect();
        let program = template.spawn(&argv, set_up, |p| {
            let w = *self.workers.borrow().iter().find(|w| w.fds.is_for(p)).expect("tool: the image's worker");
            for (slot, var) in w.slots.iter().zip(inputs) {
                slot.0.set(*var);
            }
            w.files.bind_inputs(); // this run's inputs, not the last one's
            w.out.clear(); // what the last execution wrote stays with its tree
            started = Some(w);
        });
        let w = started.expect("tool: the execution started");
        *w.execution.borrow_mut() = Some((program, run));
        w
    }
}

impl purebin::kernel::Subsystem for Tool {
    fn summary(&self) {
        purebin::klog!("  tool {}: ran {} times, {} cache hits", self.name, self.ran.get(), self.hits.get());
    }

    /// A worker's program exited: its execution is stored (`Worker::finish`).
    fn program_exited(&self, program: &'static Program) {
        let worker = self.workers.borrow().iter().copied().find(|w| w.execution.borrow().as_ref().is_some_and(|(p, _)| core::ptr::eq(*p, program)));
        if let Some(w) = worker {
            w.finish(program);
        }
    }
}

/// A process executing the tool for one run, as a node: it holds the
/// run's claim in the cache, and is current between executions (once one
/// is stored and its result given to its run). One per image of the tool
/// (a process's descriptors, files, slots and output, made once and
/// reused: `Template::spawn`), for each execution in that image.
struct Worker {
    tool: &'static str,
    /// Its image's descriptor table (whose process it runs).
    fds: &'static Fds,
    files: &'static Files,
    /// What its mount points show: pointed at each execution's run's inputs.
    slots: Vec<&'static Slot>,
    /// Its image's reads, one set per mount point.
    reads: Vec<&'static Reads>,
    /// The tree behind its `/out`, emptied at each start.
    out: &'static Ram,
    /// This execution's process and run (none between executions).
    execution: RefCell<Option<(&'static Program, &'static Run)>>,
}

impl Worker {
    /// Its execution's `program` exited: it's stored (any exit is a
    /// result, an abort isn't: `Key::store`), which ends the run's claim,
    /// and the run has its result at once (the image's next execution may
    /// start before the run is advanced again); the process is released
    /// once the kernel is idle. On the exit itself, whether or not anything
    /// still needs the run (one no evaluation uses any more).
    fn finish(&'static self, program: &'static Program) {
        let Some((_, run)) = self.execution.borrow_mut().take() else { return };
        let (label, key) = (run.label(), &run.key);
        let ended = program.ended().expect("an exited execution");
        if let Err(e) = key.store(ended, self.out, &self.reads, b"") {
            purebin::klog!("tool {}: storing `{label}` in the cache failed: errno {}", self.tool, e.0);
        }
        let done = match ended {
            // Its bytes shared: the tree keeps them when the image's next
            // execution empties its output.
            Ended::Exited(status) => (status, Tree::from_fs(self.out)),
            Ended::Aborted(why) => {
                purebin::klog!("tool {}: `{label}` aborted: {why}", self.tool);
                (EXIT_ABORTED, Tree::empty())
            }
        };
        program.release_when_idle();
        run.ran(self, done);
    }
}

/// Current between executions: one ends on its program's exit, not
/// through the graph ([`Worker::finish`]).
impl Node for Worker {
    fn current(&self) -> bool {
        self.execution.borrow().is_none()
    }
}

/// An input of a run (at one of its tool's mount points): a variable, or
/// another run's output ([`RunRef`]).
#[derive(Clone, Copy)]
pub enum In {
    Var(&'static dyn Var),
    Run(RunRef),
}

impl In {
    fn var(self) -> &'static dyn Var {
        match self {
            In::Var(v) => v,
            In::Run(r) => r.0,
        }
    }

    /// What it is (its identity, for reusing a run asked for again).
    pub(crate) fn id(self) -> usize {
        match self {
            In::Var(v) => v as *const dyn Var as *const () as usize,
            In::Run(r) => r.0 as *const Run as usize,
        }
    }
}

impl From<&'static dyn Var> for In {
    fn from(v: &'static dyn Var) -> In {
        In::Var(v)
    }
}

/// A variable (a `Source`, a timeline, a map's reader).
impl<T: Var + 'static> From<&'static T> for In {
    fn from(v: &'static T) -> In {
        In::Var(v)
    }
}

impl From<RunRef> for In {
    fn from(r: RunRef) -> In {
        In::Run(r)
    }
}

/// A run a mapping asked for ([`Graph::run`](crate::Graph::run)): an
/// input of another, or merged into the map's result. (A wrapper, not the
/// run itself: a run is also a variable, and `.into()` turns a variable
/// into an input of its own kind.)
#[derive(Clone, Copy)]
pub struct RunRef(pub(crate) &'static Run);

enum State {
    /// Not asked yet: its first `advance` asks the cache (a hit, a wait,
    /// or an execution).
    Asking,
    /// An execution with its key is in flight (a worker, for these inputs
    /// or earlier ones, or another run's): ask again once it's current.
    Waiting(&'static dyn Node),
    /// A worker executes it.
    Running(&'static Worker),
    /// Its exit status (an abort's: [`EXIT_ABORTED`]) and output.
    Ended(u32, Tree),
    /// Not executed: a run it takes its input from failed (why).
    Skipped(String),
}

/// What became of a run (once it's current).
pub(crate) enum Outcome {
    Ran(u32, Tree),
    Skipped(String),
}

/// A tool with given arguments and inputs, as a node: current once it has
/// its exit status and output for its inputs as they are. When they
/// change, it asks the cache again (a hit if what it read still holds),
/// and the tool executes only on a miss. If an input is a run that failed,
/// it isn't executed.
pub(crate) struct Run {
    tool: &'static Tool,
    argv: Vec<String>,
    inputs: Vec<In>,
    /// What it's looked up and stored under in the cache.
    key: Key,
    state: RefCell<State>,
    /// The inputs' hashes its state is for.
    seen: RefCell<Option<Vec<[u8; 32]>>>,
    /// How many maps' evaluations use it: with none, it lets go of its
    /// output (asked for again, it asks the cache again).
    users: Cell<u32>,
    /// Itself, for the execution that gives it its result ([`Worker::finish`]).
    me: core::cell::OnceCell<&'static Run>,
}

impl Run {
    /// What became of it, once it's current.
    pub(crate) fn outcome(&self) -> Option<Outcome> {
        if !self.current() {
            return None;
        }
        match &*self.state.borrow() {
            State::Ended(status, out) => Some(Outcome::Ran(*status, out.clone())),
            State::Skipped(why) => Some(Outcome::Skipped(why.clone())),
            _ => None,
        }
    }

    /// Its execution in `worker` ended with `result` (exit status, output):
    /// its result, unless it has asked again since (its inputs changed).
    fn ran(&self, worker: &'static Worker, result: (u32, Tree)) {
        let mine = matches!(*self.state.borrow(), State::Running(w) if core::ptr::eq(w, worker));
        if mine {
            *self.state.borrow_mut() = State::Ended(result.0, result.1);
        }
    }

    /// An evaluation uses it.
    pub(crate) fn used(&self) {
        self.users.set(self.users.get() + 1);
    }

    /// An evaluation no longer uses it: with no other, its result goes
    /// (an execution in flight still ends and is stored).
    pub(crate) fn unused(&self) {
        self.users.set(self.users.get() - 1);
        if self.users.get() == 0 && matches!(*self.state.borrow(), State::Ended(..) | State::Skipped(_)) {
            *self.state.borrow_mut() = State::Asking;
            *self.seen.borrow_mut() = None;
        }
    }

    pub(crate) fn label(&self) -> String {
        self.argv.join(" ")
    }

    /// Its inputs' trees' hashes now.
    fn hashes(&self) -> Vec<[u8; 32]> {
        self.inputs.iter().map(|i| i.var().tree().hash()).collect()
    }

    /// Why it can't be executed: an input run that failed.
    fn failed_input(&self) -> Option<String> {
        self.inputs.iter().find_map(|i| match i {
            In::Run(r) => match r.0.outcome()? {
                Outcome::Ran(0, _) => None,
                Outcome::Ran(status, _) => Some(format!("`{}` failed (exit {status})", r.0.label())),
                Outcome::Skipped(why) => Some(why),
            },
            In::Var(_) => None,
        })
    }

    /// Asks the cache: its result, an execution in flight to wait for, or
    /// a worker started.
    fn ask(&self) {
        if let Some(why) = self.failed_input() {
            *self.state.borrow_mut() = State::Skipped(why);
            return;
        }
        let label = self.label();
        let inputs: Vec<&'static dyn Var> = self.inputs.iter().map(|i| i.var()).collect();
        // A record holds if what it read of each input is still so.
        let holds = |sets: &[Vec<u8>]| sets.len() == inputs.len() && inputs.iter().zip(sets).all(|(var, set)| Reads::hold_in(*var, set));
        let mut started = None;
        let answer = self.key.decide(holds, || {
            purebin::klog!("tool {}: running `{label}`", self.tool.name);
            let me = *self.me.get().expect("a run knows itself");
            let w = self.tool.spawn(me, &inputs);
            started = Some(w);
            w
        });
        *self.state.borrow_mut() = match answer {
            Answer::Hit(record, tree) => {
                self.tool.hits.set(self.tool.hits.get() + 1);
                State::Ended(record.status, tree)
            }
            Answer::Wait(flight) => {
                purebin::klog!("tool {}: `{label}` is in flight: waiting for it", self.tool.name);
                State::Waiting(flight)
            }
            Answer::Run => {
                self.tool.ran.set(self.tool.ran.get() + 1);
                State::Running(started.expect("tool: the execution started"))
            }
        };
    }
}

impl Node for Run {
    fn current(&self) -> bool {
        matches!(*self.state.borrow(), State::Ended(..) | State::Skipped(_)) && self.seen.borrow().as_ref() == Some(&self.hashes())
    }

    /// Its inputs (variables, other runs), and the execution it waits for.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for i in &self.inputs {
            match *i {
                In::Var(v) => each(v),
                In::Run(r) => each(r.0),
            }
        }
        match *self.state.borrow() {
            State::Waiting(flight) => each(flight),
            State::Running(w) => each(w),
            _ => {}
        }
    }

    /// Its inputs changed: ask the cache again. A wait is over: ask
    /// again. (An execution gives it its result when it ends:
    /// [`Worker::finish`].)
    fn advance(&self) -> Step {
        let now = Some(self.hashes());
        if *self.seen.borrow() != now {
            *self.seen.borrow_mut() = now;
            self.ask();
            return Step::Moved;
        }
        if !matches!(*self.state.borrow(), State::Waiting(flight) if flight.current()) {
            return Step::Waits;
        }
        self.ask();
        Step::Moved
    }
}

/// Its output tree (empty until it has one: an input of another run).
impl Var for Run {
    fn tree(&self) -> Tree {
        match &*self.state.borrow() {
            State::Ended(_, out) => out.clone(),
            _ => Tree::empty(),
        }
    }
}
