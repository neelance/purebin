//! A tool and its runs as nodes: [`Tool`] (a template, the harness's setup
//! for its processes, the points where each execution mounts its inputs,
//! its pooled workers) and [`Run`]s (a tool with given arguments and
//! inputs: the engine asked, the tool executed or waited for, its exit
//! status and output tree, for its inputs as they are). An execution is a
//! process doing a run; a run may need none (a cache hit).
//!
//! **The engine** decides whether a run needs an execution: the plain one
//! (the default) always executes; the action cache
//! (`purebin_host::cache`, picked once in setup with `cache.use_for_runs()`)
//! answers from a stored execution whose reads hold, or waits for one with
//! the same key in flight. Runs are deterministic by the harness's design:
//! a run's exit status and output tree depend only on its inputs (the
//! terminal output isn't part of the result).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::kernel::{EXIT_ABORTED, Ended, Kernel, Node, Program, Step, Template};
use purebin::syscall::Errno;
use crate::execution::{Execution, State as ExecutionState, TERMINAL_KEPT};
use crate::fd::Fds;
use crate::fd::{OpenFile, Stat};
use crate::fs::{Access, FileSystem, Files, Mounted, Ram, Reads, Tree, Var};
use alloc::rc::Rc;

/// What a run is looked up and stored under: its tool's name, arguments
/// and environment (the engine adds what else says what the run does,
/// such as the kernel's identity). Its inputs are checked separately.
pub struct RunKey {
    pub name: String,
    pub argv: Vec<String>,
    pub env: &'static [&'static str],
}

/// An engine's answer to a run about to decide ([`Engine::decide`]).
pub enum Answer {
    /// A stored execution whose reads hold now: its exit status, output
    /// tree, terminal output and read sets (one per input).
    Hit(u32, Tree, Vec<u8>, Vec<Vec<u8>>),
    /// An execution with the same key is in flight: decide again once
    /// this node is current (that execution stored).
    Wait(&'static dyn Node),
    /// The execution started (`start`).
    Execute,
}

/// What decides whether a run needs an execution, and keeps what one
/// produced (see the [module docs](self)).
pub trait Engine {
    /// A stored execution of `key` whose read sets hold now (`holds`:
    /// true for a record's, one set per input, in order); else, if one
    /// with this key is in flight, wait for it; else `start` starts one
    /// (the node that will store it).
    fn decide(&'static self, key: &RunKey, holds: &dyn Fn(&[Vec<u8>]) -> bool, start: &mut dyn FnMut() -> &'static dyn Node) -> Answer;
    /// Stores an execution of `key` that `ended` (an abort isn't a
    /// result), with its output, reads and terminal output; ends its claim.
    fn store(&'static self, key: &RunKey, ended: Ended, output: &'static dyn FileSystem, reads: &[&Reads], terminal: &[u8]) -> Result<(), Errno>;
}

/// The plain engine: every run is executed, nothing is kept.
struct Plain;

impl Engine for Plain {
    fn decide(&'static self, _key: &RunKey, _holds: &dyn Fn(&[Vec<u8>]) -> bool, start: &mut dyn FnMut() -> &'static dyn Node) -> Answer {
        start();
        Answer::Execute
    }
    fn store(&'static self, _key: &RunKey, _ended: Ended, _output: &'static dyn FileSystem, _reads: &[&Reads], _terminal: &[u8]) -> Result<(), Errno> {
        Ok(())
    }
}

static mut ENGINE: &'static dyn Engine = &Plain;

/// Runs are decided by `engine` from now on (at setup: for every run).
pub fn use_engine(engine: &'static dyn Engine) {
    // SAFETY: one CPU; the kernel never runs concurrently with itself.
    unsafe { ENGINE = engine };
}

fn engine() -> &'static dyn Engine {
    // SAFETY: as in use_engine.
    unsafe { ENGINE }
}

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
    fn kind(&self) -> crate::fs::Kind {
        self.0.get().kind()
    }
}

/// A file system that stands for another, switched per execution: a
/// live input (a host directory) at a pooled image's mount point.
struct FsSlot(Cell<&'static dyn FileSystem>);

impl FileSystem for FsSlot {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        self.0.get().lookup(path)
    }
    fn stat(&self, node: usize) -> Stat {
        self.0.get().stat(node)
    }
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        if access.write {
            return Err(Errno::EROFS);
        }
        self.0.get().open(node, access)
    }
    fn contents(&self, node: usize) -> Option<purebin::Bytes> {
        self.0.get().contents(node)
    }
    fn read_only(&self) -> bool {
        true
    }
    fn readlink(&self, node: usize) -> Option<Rc<[u8]>> {
        self.0.get().readlink(node)
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        self.0.get().children(node)
    }
    fn kind(&self) -> crate::fs::Kind {
        self.0.get().kind()
    }
}

/// What a pooled image mounts at one point: a slot for a variable, or for
/// a live file system.
#[derive(Clone, Copy)]
enum Pointed {
    Var(&'static Slot),
    Fs(&'static FsSlot),
}

impl Pointed {
    fn new(input: In) -> Pointed {
        match input {
            In::Fs(fs) => Pointed::Fs(Box::leak(Box::new(FsSlot(Cell::new(fs))))),
            _ => Pointed::Var(Slot::new(input.var())),
        }
    }

    /// Points it at `input` (of the same kind: a tool's runs have the same
    /// kinds of inputs at each point).
    fn point(self, input: In) {
        match (self, input) {
            (Pointed::Fs(s), In::Fs(fs)) => s.0.set(fs),
            (Pointed::Var(s), In::Var(_) | In::Run(_)) => s.0.set(input.var()),
            _ => panic!("tool: a run's input is a live file system where another run's is a variable"),
        }
    }

    fn mounted(self) -> Mounted {
        match self {
            Pointed::Var(s) => Mounted::Var(s),
            Pointed::Fs(s) => Mounted::Fs(s),
        }
    }
}

/// A tool (see the [module docs](self)): a template and the harness's
/// setup for each of its processes, the points where every execution
/// mounts its inputs, its workers (one per image of the template), its
/// runs, and how they went. Lives for the rest of the boot.
pub struct Tool {
    name: &'static str,
    template: &'static Template,
    setup: Box<dyn Fn(&'static Program, &'static Fds, &'static Files)>,
    /// Where each execution mounts its inputs (`/` first, or a scratch
    /// root).
    points: Vec<&'static str>,
    /// Without an input at `/`: the scratch root's base (each execution
    /// starts from a copy; empty if none).
    scratch: Cell<Option<&'static Ram>>,
    /// Where an execution's output is mounted (`/out` unless set).
    output_at: Cell<&'static str>,
    workers: RefCell<Vec<&'static Worker>>,
    /// Its runs, one per arguments and inputs (their identities), each
    /// made when first asked for and kept for the rest of the boot.
    runs: RefCell<BTreeMap<(Vec<String>, Vec<usize>), &'static Run>>,
    ran: Cell<u32>,
    hits: Cell<u32>,
}

impl Tool {
    /// A tool named `name` (its runs' records are under that name):
    /// `elf` (a template named after it), each execution a process of its
    /// own with its inputs at `mounts` (absolute: one input per point,
    /// [`run`](Self::run)), its output at `/out`
    /// ([`output_at`](Self::output_at)); `setup` gives each its syscall
    /// table. Without `/` among the mount points, an execution's root is a
    /// scratch tree it may write, fresh at each execution and not an input
    /// ([`scratch_root`](Self::scratch_root)).
    pub fn new(k: &mut Kernel, name: &'static str, elf: &'static [u8], mounts: &[&'static str], setup: impl Fn(&'static Program, &'static Fds, &'static Files) + 'static) -> &'static Tool {
        Tool::of(k.template(name, elf), mounts, setup)
    }

    /// As [`new`](Self::new), the binary at `path` in each execution's
    /// files (a store path's, among its inputs).
    pub fn at(k: &mut Kernel, name: &'static str, path: &'static str, mounts: &[&'static str], setup: impl Fn(&'static Program, &'static Fds, &'static Files) + 'static) -> &'static Tool {
        Tool::of(k.template_at(name, path), mounts, setup)
    }

    fn of(template: &'static Template, mounts: &[&'static str], setup: impl Fn(&'static Program, &'static Fds, &'static Files) + 'static) -> &'static Tool {
        let name = template.name();
        assert!(mounts.iter().skip(1).all(|at| *at != "/"), "tool {name}: / is the first mount point, or none");
        for at in mounts {
            assert!(at.starts_with('/'), "tool {name}: mount point must be absolute: {at}");
        }
        let points = mounts.to_vec();
        let tool: &'static Tool = Box::leak(Box::new(Tool {
            name,
            template,
            setup: Box::new(setup),
            points,
            scratch: Cell::new(None),
            output_at: Cell::new("/out"),
            workers: RefCell::default(),
            runs: RefCell::default(),
            ran: Cell::new(0),
            hits: Cell::new(0),
        }));
        purebin::kernel::register_subsystem(tool);
        tool
    }

    /// Without an input at `/`: each execution's root starts as a copy of
    /// `base` (its directories, a `/proc/self/exe` link), which it may
    /// write; what it writes there is gone at the next. At setup.
    pub fn scratch_root(&'static self, base: &'static Ram) -> &'static Tool {
        assert!(self.points.first() != Some(&"/"), "tool {}: its root is an input", self.name);
        self.scratch.set(Some(base));
        self
    }

    /// Mounts each execution's output at `at` (instead of `/out`: where the
    /// program writes it). At setup.
    pub fn output_at(&'static self, at: &'static str) -> &'static Tool {
        assert!(at.starts_with('/') && at != "/", "tool {}: output mount point must be absolute, not /: {at}", self.name);
        self.output_at.set(at);
        self
    }

    /// Its executions start with environment `envp` (part of a run's key).
    /// At setup.
    pub fn env(&'static self, envp: &'static [&'static str]) -> &'static Tool {
        self.template.set_environment(envp);
        self
    }

    /// How often it executed (cache misses).
    pub fn runs(&self) -> u32 {
        self.ran.get()
    }

    /// How often a stored execution was a run's result.
    pub fn hits(&self) -> u32 {
        self.hits.get()
    }

    /// Its run with `argv` (`argv[0]` included) on `inputs` (one per mount
    /// point): made on the first ask, the same one after. A node and a
    /// variable holding its last good output (mount it, or give it to
    /// another run); its status is an exit code.
    pub fn run(&'static self, argv: &[&str], inputs: &[In]) -> &'static Run {
        assert!(inputs.len() == self.points.len(), "tool {}: {} inputs for {} mount points", self.name, inputs.len(), self.points.len());
        let id = (argv.iter().map(|a| String::from(*a)).collect::<Vec<_>>(), inputs.iter().map(|i| i.id()).collect::<Vec<_>>());
        if let Some(run) = self.runs.borrow().get(&id) {
            return run;
        }
        let key = RunKey { name: format!("tool\0{}", self.name), argv: id.0.clone(), env: self.template.environment() };
        let run: &'static Run = Box::leak(Box::new(Run {
            tool: self,
            argv: id.0.clone(),
            inputs: inputs.to_vec(),
            key,
            state: RefCell::new(State::Asking),
            seen: RefCell::new(None),
            users: Cell::new(0),
            me: core::cell::OnceCell::new(),
            executions: Cell::new(0),
            hits: Cell::new(0),
            goods: Cell::new(0),
            good: RefCell::new(Tree::empty()),
            last: RefCell::new(Execution::new(ExecutionState::Waiting, None)),
            last_reads: RefCell::default(),
            read: RefCell::new(alloc::vec![None; inputs.len()]),
        }));
        let _ = run.me.set(run);
        self.runs.borrow_mut().insert(id, run);
        run
    }

    /// A worker executing `run`: a process of the tool with its arguments,
    /// `inputs` at the mount points (the trees they hold now), its output
    /// at its output mount point.
    fn spawn(&'static self, run: &'static Run, inputs: &[In]) -> &'static Worker {
        let template = self.template;
        let set_up = |p: &'static Program| {
            let fds = Fds::new(p);
            let points = &self.points;
            let slots: Vec<Pointed> = inputs.iter().map(|i| Pointed::new(*i)).collect();
            // The execution's own trees of its inputs (bound at each start):
            // they can't change under it. A scratch root is a fresh copy of
            // its base at each start (not an input).
            let root_input = points.first() == Some(&"/");
            let files = if root_input { Files::new(fds, slots[0].mounted()) } else { Files::new(fds, self.scratch.get().unwrap_or_else(Ram::new)) };
            for (at, slot) in points.iter().zip(&slots).skip(usize::from(root_input)) {
                files.mount(at, slot.mounted());
            }
            let out = Ram::new();
            files.mount(self.output_at.get(), out);
            let reads = files.inputs(); // one set per mount point, in order
            (self.setup)(p, fds, files);
            assert!(files.inputs().len() == reads.len(), "tool {}: its setup mounted an input: give it to its runs (its reads must be in their keys)", self.name);
            self.workers.borrow_mut().push(Box::leak(Box::new(Worker { tool: self.name, fds, files, slots, reads, out, execution: RefCell::new(None) })));
        };
        let mut started = None;
        let argv: Vec<&str> = run.argv.iter().map(String::as_str).collect();
        let program = template.spawn(&argv, set_up, |p| {
            let w = *self.workers.borrow().iter().find(|w| w.fds.is_for(p)).expect("tool: the image's worker");
            for (slot, input) in w.slots.iter().zip(inputs) {
                slot.point(*input);
            }
            w.files.bind_inputs(); // this run's inputs, not the last one's
            w.out.clear(); // what the last execution wrote stays with its tree
            started = Some(w);
        });
        let w = started.expect("tool: the execution started");
        *w.execution.borrow_mut() = Some((program, run));
        *run.last.borrow_mut() = Execution::new(ExecutionState::Running, None);
        w
    }
}

impl Tool {
    /// The worker whose execution `program` is.
    fn worker_of(&self, program: &Program) -> Option<&'static Worker> {
        self.workers.borrow().iter().copied().find(|w| w.execution.borrow().as_ref().is_some_and(|(p, _)| core::ptr::eq(*p, program)))
    }
}

impl purebin::kernel::Subsystem for Tool {
    fn summary(&self) {
        purebin::klog!("  tool {}: ran {} times, {} cache hits", self.name, self.ran.get(), self.hits.get());
    }

    /// A worker's program exited: its execution is stored (`Worker::finish`).
    fn program_exited(&self, program: &'static Program) {
        if let Some(w) = self.worker_of(program) {
            w.finish(program);
        }
    }

    /// An execution's terminal output: its run's last execution's.
    fn program_wrote(&self, program: &'static Program, bytes: &[u8]) {
        let run = self.worker_of(program).and_then(|w| w.execution.borrow().map(|(_, run)| run));
        if let Some(run) = run {
            run.wrote(bytes);
        }
    }
}

/// A process executing the tool for one run, as a node: it holds the
/// run's claim with the engine, and is current between executions (once one
/// is stored and its result given to its run). One per image of the tool
/// (a process's descriptors, files, slots and output, made once and
/// reused: `Template::spawn`), for each execution in that image.
struct Worker {
    tool: &'static str,
    /// Its image's descriptor table (whose process it runs).
    fds: &'static Fds,
    files: &'static Files,
    /// What its mount points show: pointed at each execution's run's inputs.
    slots: Vec<Pointed>,
    /// Its image's reads, one set per mount point.
    reads: Vec<&'static Reads>,
    /// The tree behind its `/out`, emptied at each start.
    out: &'static Ram,
    /// This execution's process and run (none between executions).
    execution: RefCell<Option<(&'static Program, &'static Run)>>,
}

impl Worker {
    /// Its execution's `program` exited: it's stored (any exit is a
    /// result, an abort isn't: [`Engine::store`]), which ends the run's claim,
    /// and the run has its result at once (the image's next execution may
    /// start before the run is advanced again); the process is released
    /// once the kernel is idle. On the exit itself, whether or not anything
    /// still needs the run (one no evaluation uses any more).
    fn finish(&'static self, program: &'static Program) {
        let Some((_, run)) = self.execution.borrow_mut().take() else { return };
        let label = run.label();
        let ended = program.ended().expect("an exited execution");
        let terminal = run.last.borrow().terminal.clone();
        if let Err(e) = engine().store(&run.key, ended, self.out, &self.reads, &terminal) {
            purebin::klog!("tool {}: storing `{label}` failed: errno {}", self.tool, e.0);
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
        *run.last_reads.borrow_mut() = self.reads.iter().flat_map(|r| r.lines()).collect();
        run.read(self.reads.iter().map(|r| r.export()).collect());
        run.last.borrow_mut().state = match ended {
            Ended::Exited(status) => ExecutionState::Exited(status),
            Ended::Aborted(why) => ExecutionState::Aborted(why),
        };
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
    /// A live file system (a host directory): what an execution read of
    /// it is checked again to notice a change (it holds no tree).
    Fs(&'static dyn FileSystem),
}

impl In {
    fn var(self) -> &'static dyn Var {
        match self {
            In::Var(v) => v,
            In::Run(r) => r.0,
            In::Fs(_) => unreachable!("a live file system isn't a variable"),
        }
    }

    /// What it is (its identity, for reusing a run asked for again).
    #[doc(hidden)]
    pub fn id(self) -> usize {
        match self {
            In::Var(v) => v as *const dyn Var as *const () as usize,
            In::Run(r) => r.0 as *const Run as usize,
            In::Fs(fs) => fs as *const dyn FileSystem as *const () as usize,
        }
    }
}

/// What a program mounts: a variable, or a file system (live).
impl From<Mounted> for In {
    fn from(m: Mounted) -> In {
        match m {
            Mounted::Var(v) => In::Var(v),
            Mounted::Fs(fs) => In::Fs(fs),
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

/// A run a mapping asked for (`purebin_map::Graph::run`): an
/// input of another, or merged into the map's result. (A wrapper, not the
/// run itself: a run is also a variable, and `.into()` turns a variable
/// into an input of its own kind.)
#[derive(Clone, Copy)]
pub struct RunRef(#[doc(hidden)] pub &'static Run);

enum State {
    /// Not asked yet: its first `advance` asks the engine (a hit, a wait,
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
#[doc(hidden)]
pub enum Outcome {
    Ran(u32, Tree),
    Skipped(String),
}

/// A tool with given arguments and inputs, as a node: current once it has
/// its exit status and output for its inputs as they are. When they
/// change, it asks the engine again (a hit if what it read still holds),
/// and the tool executes only on a miss. If an input is a run that failed,
/// it isn't executed.
pub struct Run {
    tool: &'static Tool,
    argv: Vec<String>,
    inputs: Vec<In>,
    /// What the engine looks it up and stores it under.
    key: RunKey,
    state: RefCell<State>,
    /// The inputs' hashes its state is for.
    seen: RefCell<Option<Vec<[u8; 32]>>>,
    /// How many maps' evaluations use it: with none, it lets go of its
    /// output (asked for again, it asks the engine again).
    users: Cell<u32>,
    /// Itself, for the execution that gives it its result (`Worker::finish`).
    me: core::cell::OnceCell<&'static Run>,
    /// How often it was executed, and answered from a stored execution.
    executions: Cell<u32>,
    hits: Cell<u32>,
    /// How often it had a good output (exit status 0).
    goods: Cell<u32>,
    /// Its last good output (exit status 0): what it holds as a variable.
    good: RefCell<Tree>,
    /// Its last execution (one that happened, or one the engine had kept).
    last: RefCell<Execution>,
    /// What its last execution read (for showing it: the dashboard).
    last_reads: RefCell<Vec<String>>,
    /// What its result read of each input, as exported read sets: an
    /// input that changed elsewhere leaves the result as it is; a live
    /// input's ([`In::Fs`]) are checked again to notice a change.
    read: RefCell<Vec<Option<Vec<u8>>>>,
}

impl Run {
    /// What became of it, once it's current.
    #[doc(hidden)]
    pub fn outcome(&self) -> Option<Outcome> {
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
            self.ended(result.0, result.1);
        }
    }

    /// Its result: exit status `status`, output `out` (its good output if
    /// it succeeded).
    fn ended(&self, status: u32, out: Tree) {
        if status == 0 {
            *self.good.borrow_mut() = out.clone();
            self.goods.set(self.goods.get() + 1);
        }
        *self.state.borrow_mut() = State::Ended(status, out);
    }

    /// What its result read: `sets`, one per input (exported).
    fn read(&self, sets: Vec<Vec<u8>>) {
        *self.read.borrow_mut() = sets.into_iter().map(Some).collect();
    }

    /// True if what its result read of each live input is still so.
    fn live_holds(&self) -> bool {
        self.inputs.iter().zip(self.read.borrow().iter()).all(|(input, seen)| match (input, seen) {
            (In::Fs(fs), Some(set)) => Reads::hold_on(*fs, set),
            (In::Fs(_), None) => false,
            _ => true,
        })
    }

    /// True if what its result read of every input is still so (and no
    /// input run failed): the result stands for the inputs as they are.
    fn still_holds(&self) -> bool {
        self.failed_input().is_none()
            && self.inputs.iter().zip(self.read.borrow().iter()).all(|(input, seen)| match (input, seen) {
                (In::Fs(fs), Some(set)) => Reads::hold_on(*fs, set),
                (_, Some(set)) => Reads::hold_in(input.var(), set),
                (_, None) => false,
            })
    }

    /// Its execution wrote `bytes` to the terminal (the end is kept).
    fn wrote(&self, bytes: &[u8]) {
        let mut last = self.last.borrow_mut();
        last.terminal.extend_from_slice(bytes);
        if last.terminal.len() > TERMINAL_KEPT {
            let cut = last.terminal.len() - TERMINAL_KEPT * 3 / 4;
            last.terminal.drain(..cut);
            last.dropped += cut;
        }
    }

    /// How often it was executed (the engine had nothing that held).
    pub fn executions(&self) -> u32 {
        self.executions.get()
    }

    /// How often a stored execution was its result.
    pub fn hits(&self) -> u32 {
        self.hits.get()
    }

    /// How often it had a good output (exit status 0), from an execution
    /// or the engine: what readers of it saw change (or not).
    pub fn publishes(&self) -> u32 {
        self.goods.get()
    }

    /// Its last execution: one that happened, or one the engine had kept
    /// (`cached`).
    pub fn last_execution(&self) -> Execution {
        self.last.borrow().clone()
    }

    /// What its last execution read, one line per observation (none for a
    /// stored one).
    pub fn last_reads(&self) -> Vec<String> {
        self.last_reads.borrow().clone()
    }

    /// Its tool's name.
    pub fn tool_name(&self) -> &'static str {
        self.tool.name
    }

    /// An evaluation uses it.
    #[doc(hidden)]
    pub fn used(&self) {
        self.users.set(self.users.get() + 1);
    }

    /// An evaluation no longer uses it: with no other, its result goes
    /// (an execution in flight still ends and is stored).
    #[doc(hidden)]
    pub fn unused(&self) {
        self.users.set(self.users.get() - 1);
        if self.users.get() == 0 && matches!(*self.state.borrow(), State::Ended(..) | State::Skipped(_)) {
            *self.state.borrow_mut() = State::Asking;
            *self.seen.borrow_mut() = None;
            *self.good.borrow_mut() = Tree::empty();
        }
    }

    /// Its arguments, as a command line (for messages).
    pub fn label(&self) -> String {
        self.argv.join(" ")
    }

    /// Its inputs as they are now: each variable's tree's hash; an input
    /// run's result (its status and output, which a failure changes even
    /// though its last good output stays).
    fn hashes(&self) -> Vec<[u8; 32]> {
        self.inputs.iter().map(|i| match i {
            In::Var(v) => v.tree().hash(),
            In::Run(r) => r.0.result_hash(),
            In::Fs(_) => [0; 32], // its reads are checked instead (`live_holds`)
        }).collect()
    }

    /// What its result is, as a hash: its output tree's for a success,
    /// else of its status and output (or why it wasn't executed).
    fn result_hash(&self) -> [u8; 32] {
        match &*self.state.borrow() {
            State::Ended(0, out) => out.hash(),
            State::Ended(status, out) => purebin::hash::sha256(&[&status.to_le_bytes()[..], &out.hash()].concat()),
            State::Skipped(why) => purebin::hash::sha256(why.as_bytes()),
            _ => [0; 32],
        }
    }

    /// Why it can't be executed: an input run that failed.
    fn failed_input(&self) -> Option<String> {
        self.inputs.iter().find_map(|i| match i {
            In::Run(r) => match r.0.outcome()? {
                Outcome::Ran(0, _) => None,
                Outcome::Ran(status, _) => Some(format!("`{}` failed (exit {status})", r.0.label())),
                Outcome::Skipped(why) => Some(why),
            },
            In::Var(_) | In::Fs(_) => None,
        })
    }

    /// Asks the engine: its result, an execution in flight to wait for,
    /// or a worker started.
    fn ask(&self) {
        if let Some(why) = self.failed_input() {
            *self.state.borrow_mut() = State::Skipped(why);
            return;
        }
        let label = self.label();
        let inputs = &self.inputs;
        // A record holds if what it read of each input is still so.
        let holds = |sets: &[Vec<u8>]| {
            sets.len() == inputs.len()
                && inputs.iter().zip(sets).all(|(input, set)| match input {
                    In::Fs(fs) => Reads::hold_on(*fs, set),
                    _ => Reads::hold_in(input.var(), set),
                })
        };
        let mut started = None;
        let answer = engine().decide(&self.key, &holds, &mut || {
            purebin::klog!("tool {}: running `{label}`", self.tool.name);
            let me = *self.me.get().expect("a run knows itself");
            let w = self.tool.spawn(me, inputs);
            started = Some(w);
            w
        });
        let state = match answer {
            Answer::Hit(status, tree, terminal, reads) => {
                self.read(reads);
                self.tool.hits.set(self.tool.hits.get() + 1);
                self.hits.set(self.hits.get() + 1);
                let mut last = Execution::new(ExecutionState::Exited(status), None);
                last.terminal = terminal;
                last.cached = true;
                *self.last.borrow_mut() = last;
                *self.last_reads.borrow_mut() = Vec::new();
                self.ended(status, tree);
                return;
            }
            Answer::Wait(flight) => {
                purebin::klog!("tool {}: `{label}` is in flight: waiting for it", self.tool.name);
                State::Waiting(flight)
            }
            Answer::Execute => {
                self.tool.ran.set(self.tool.ran.get() + 1);
                self.executions.set(self.executions.get() + 1);
                State::Running(started.expect("tool: the execution started"))
            }
        };
        *self.state.borrow_mut() = state;
    }
}

impl Node for Run {
    fn current(&self) -> bool {
        matches!(*self.state.borrow(), State::Ended(..) | State::Skipped(_)) && self.seen.borrow().as_ref() == Some(&self.hashes()) && self.live_holds()
    }

    /// Its inputs (variables, other runs), and the execution it waits for.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for i in &self.inputs {
            match *i {
                In::Var(v) => each(v),
                In::Run(r) => each(r.0),
                In::Fs(_) => {}
            }
        }
        match *self.state.borrow() {
            State::Waiting(flight) => each(flight),
            State::Running(w) => each(w),
            _ => {}
        }
    }

    /// Its inputs changed: if what its result read is still so, it
    /// stands; else ask the engine again. A wait is over: ask again. (An
    /// execution gives it its result when it ends: `Worker::finish`.)
    fn advance(&self) -> Step {
        let now = Some(self.hashes());
        if *self.seen.borrow() != now || (matches!(*self.state.borrow(), State::Ended(..)) && !self.live_holds()) {
            let stands = matches!(*self.state.borrow(), State::Ended(..)) && self.still_holds();
            *self.seen.borrow_mut() = now;
            if !stands {
                self.ask();
            }
            return Step::Moved;
        }
        if !matches!(*self.state.borrow(), State::Waiting(flight) if flight.current()) {
            return Step::Waits;
        }
        self.ask();
        Step::Moved
    }
}

/// Its last good output (empty until it has one): an input of another
/// run, or mounted by a program. A failed execution leaves the last good
/// one in place.
impl Var for Run {
    fn tree(&self) -> Tree {
        self.good.borrow().clone()
    }
}

impl From<&'static Run> for Mounted {
    fn from(run: &'static Run) -> Mounted {
        Mounted::Var(run)
    }
}

/// Known once it has its result for its inputs as they are: its exit
/// status (1 if it wasn't executed: an input run failed; an aborted
/// execution's is [`EXIT_ABORTED`]).
impl purebin::exit_code::ExitCode for Run {
    fn status(&self) -> Option<u32> {
        match self.outcome()? {
            Outcome::Ran(status, _) => Some(status),
            Outcome::Skipped(_) => Some(1),
        }
    }
}
