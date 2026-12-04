//! Tools and their executions (see the [module docs](super)): a tool's
//! program and setup, the pooled workers executing its runs, and the
//! slots a worker's mount points show (pointed at each execution's
//! inputs).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin_machine::process::EXIT_ABORTED;
use purebin_machine::{Ended, Kernel, Process, Program};
use purebin_graph::{Node, Step};
use super::execution::{Execution, State as ExecutionState};
use crate::fd::Fds;
use crate::fs::{Files, Mounted, OutputEntry, Reads, Tree, Var};
use super::engine::{RunKey, engine};
use super::{In, Run, State};

/// How many tools the kernel has made ([`Tool`]'s position).
static TOOLS_MADE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// The worker whose execution each process is, by the process's index
/// in the kernel's process list (`Process::index`): set when the
/// execution starts, cleared when it ends.
struct Executing(RefCell<Vec<Option<&'static Worker>>>);

// SAFETY: one CPU, and the kernel never runs concurrently with itself.
unsafe impl Sync for Executing {}

static EXECUTING: Executing = Executing(RefCell::new(Vec::new()));

/// The worker whose execution `p` is, if any.
fn executing(p: &Process) -> Option<&'static Worker> {
    EXECUTING.0.borrow().get(p.index()).copied().flatten()
}

/// `p` is `worker`'s execution from now on, or no longer (`None`).
fn set_executing(p: &Process, worker: Option<&'static Worker>) {
    let mut all = EXECUTING.0.borrow_mut();
    let i = p.index();
    if all.len() <= i {
        all.resize(i + 1, None);
    }
    all[i] = worker;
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
    fn ready(&self) -> bool {
        self.0.get().ready()
    }
}

impl Var for Slot {
    fn tree(&self) -> Tree {
        self.0.get().tree()
    }
}

/// What a pooled image mounts at one point: a slot pointed at each
/// execution's run's input.
#[derive(Clone, Copy)]
struct Pointed(&'static Slot);

impl Pointed {
    fn new(input: In) -> Pointed {
        Pointed(Slot::new(input.var()))
    }

    /// Points it at `input`.
    fn point(self, input: In) {
        self.0.0.set(input.var());
    }

    fn mounted(self) -> Mounted {
        Mounted::Var(self.0)
    }
}

/// A tool (see the [module docs](super)): a program and the harness's
/// setup for each of its processes, the points where every execution
/// mounts its inputs, its workers (one per image of the program), its
/// runs, and how they went. Lives for the rest of the boot.
pub struct Tool {
    /// Its binary's file name: what reports call it.
    pub(super) name: &'static str,
    /// Its binary's path in an execution's view.
    pub(super) path: &'static str,
    /// Its position among the kernel's tools (the first made is 0): what
    /// tells its runs' records from another tool's ([`RunKey::tool`]).
    position: usize,
    template: &'static Program,
    setup: Box<dyn Fn(&'static Process, &'static Fds, &'static Files)>,
    /// Where each execution mounts its inputs (`/` first, or none there:
    /// its root is [`root`](Self::root)'s).
    pub(super) points: Vec<&'static str>,
    /// Without an input at `/`: its executions' root (each writes in its
    /// layer over it; empty if none given).
    root: Cell<Option<&'static dyn Var>>,
    /// What of an execution's view its output keeps ([`keep`](Self::keep)).
    keep: Cell<&'static dyn Fn(&[u8], OutputEntry) -> bool>,
    /// Its own files, the same in every execution ([`files`](Self::files)):
    /// where, and what.
    own: RefCell<Vec<(&'static str, &'static dyn Var)>>,
    /// What its runs' records are keyed by instead of the kernel image
    /// ([`identity`](Self::identity)).
    identity: Cell<Option<&'static str>>,
    /// Where an execution's stdout goes in its layer ([`stdout_to`](Self::stdout_to)).
    stdout_to: Cell<Option<&'static str>>,
    /// Mount points whose inputs can't be written ([`read_only`](Self::read_only)).
    read_only: RefCell<Vec<&'static str>>,
    /// Mount points whose inputs are read as one ([`cache_as_one`](Self::cache_as_one)).
    as_one: RefCell<Vec<&'static str>>,
    /// After an aborted execution: the first wait and the longest (ms).
    pub(super) retry: Cell<(u64, u64)>,
    /// Most executions at once ([`max_executions`](Self::max_executions)).
    max_executions: Cell<Option<usize>>,
    /// The most of its executions there were at once.
    most_at_once: Cell<u32>,
    workers: RefCell<Vec<&'static Worker>>,
    /// Its runs, one per arguments and inputs (their identities), each
    /// made when first asked for and kept for the rest of the boot.
    runs: RefCell<BTreeMap<(Vec<String>, Vec<usize>), &'static Run>>,
}

impl Tool {
    /// A tool running the binary at `path` in each execution's files
    /// (reports call it by the path's last segment): a store
    /// path's among its inputs, another run's output, or one of its own
    /// files ([`files`](Self::files): an embedded binary, `Tree::executable`).
    /// Each execution is a process of its own with its inputs at `mounts`
    /// (absolute: one input per point, [`run`](Self::run)); `setup` gives
    /// each its syscall table. The binary is read like any file: what a run
    /// read of it is in its reads. Without `/` among the mount points, an
    /// execution's root is [`root`](Self::root)'s (empty unless given).
    /// Whatever an execution writes goes into its layer, empty at its
    /// start; its output is what [`keep`](Self::keep) keeps of its
    /// view when it ends (by default what it wrote, but under `/tmp`).
    pub fn new(k: &mut Kernel, path: &'static str, mounts: &[&'static str], setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static) -> &'static Tool {
        let name = path.rsplit('/').next().unwrap_or(path);
        let template = k.program_at(name, path);
        // Made in setup (it takes the kernel), in the harness's order: the
        // same position at every boot of the same kernel.
        let position = TOOLS_MADE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        assert!(mounts.iter().skip(1).all(|at| *at != "/"), "tool {name}: / is the first mount point, or none");
        for at in mounts {
            assert!(at.starts_with('/'), "tool {name}: mount point must be absolute: {at}");
        }
        let points = mounts.to_vec();
        let tool: &'static Tool = Box::leak(Box::new(Tool {
            name,
            path,
            position,
            template,
            setup: Box::new(setup),
            points,
            root: Cell::new(None),
            keep: Cell::new(&crate::fs::written_except_tmp),
            own: RefCell::default(),
            identity: Cell::new(None),
            stdout_to: Cell::new(None),
            read_only: RefCell::default(),
            as_one: RefCell::default(),
            retry: Cell::new((super::RETRY_FIRST_MS, super::RETRY_MAX_MS)),
            max_executions: Cell::new(None),
            most_at_once: Cell::new(0),
            workers: RefCell::default(),
            runs: RefCell::default(),
        }));
        purebin_machine::subsystem::register_subsystem(tool);
        tool
    }

    /// Without an input at `/`: each execution's root is `root` (its
    /// directories and files), which it may write: into its
    /// layer, gone at the next. An input too: its reads are recorded,
    /// after the inputs'. At setup.
    pub fn root(&'static self, root: Tree) -> &'static Tool {
        assert!(self.points.first() != Some(&"/"), "tool {}: its root is an input", self.name);
        self.root.set(Some(root.var()));
        self
    }

    /// Its own files at mount point `at` (absolute, not `/`, none of its
    /// inputs'), the same in every execution: e.g. its binary
    /// (`Tree::empty().executable("/gen", GEN)` at `/bin`, the tool running
    /// `/bin/gen`). Read-only; its reads are recorded after the root's,
    /// like an input's. At setup, before its runs.
    pub fn files(&'static self, at: &'static str, tree: Tree) -> &'static Tool {
        assert!(at.starts_with('/') && at != "/" && !self.points.contains(&at), "tool {}: its own files at {at}: an absolute mount point, not / or an input's", self.name);
        assert!(self.runs.borrow().is_empty(), "tool {}: its own files before its runs", self.name);
        self.own.borrow_mut().push((at, tree.var()));
        self
    }

    /// Its own files ([`files`](Self::files)): where, and what.
    pub(super) fn own_files(&self) -> Vec<(&'static str, &'static dyn Var)> {
        self.own.borrow().clone()
    }

    /// Its executions' root when none of its inputs is at `/` (an empty
    /// one unless [`root`](Self::root) gave one).
    pub(super) fn root_base(&self) -> Option<&'static dyn Var> {
        if self.points.first() == Some(&"/") {
            return None;
        }
        if self.root.get().is_none() {
            self.root.set(Some(Tree::empty().var()));
        }
        self.root.get()
    }

    /// What of an execution's view, when it ends, its output keeps:
    /// `filter` says for each path (absolute) and what is there
    /// ([`OutputEntry`]: written by the run or not, a directory or not);
    /// a directory it doesn't keep goes with everything in it. By default
    /// what the execution wrote, but under `/tmp`
    /// ([`written_except_tmp`](crate::fs::written_except_tmp)); e.g.
    /// [`written_under`](crate::fs::written_under)`(&["/out"])` for a tool
    /// whose programs keep caches elsewhere. At setup.
    pub fn keep(&'static self, filter: impl Fn(&[u8], OutputEntry) -> bool + 'static) -> &'static Tool {
        self.keep.set(Box::leak(Box::new(filter)));
        self
    }

    /// Its executions start with environment `envp` (part of a run's key).
    /// At setup.
    pub fn env(&'static self, envp: &'static [&'static str]) -> &'static Tool {
        self.template.set_environment(envp);
        self
    }

    /// At most `n` of its executions at once (by default no limit): a run
    /// that must execute waits while `n` others do. For a program whose
    /// executions are many and heavy (Node's: a dozen threads each; the
    /// kernel has [`MAX_THREADS`](purebin_machine::thread::MAX_THREADS)),
    /// on the one CPU nothing is gained by more. At setup.
    pub fn max_executions(&'static self, n: usize) -> &'static Tool {
        assert!(n > 0, "tool {}: at least one execution at once", self.name);
        self.max_executions.set(Some(n));
        self
    }

    /// Another execution may start ([`max_executions`](Self::max_executions)).
    pub(super) fn has_room(&self) -> bool {
        self.max_executions.get().is_none_or(|n| self.executing() < n)
    }

    /// How many of its executions there are now.
    fn executing(&self) -> usize {
        self.workers.borrow().iter().filter(|w| w.execution.borrow().is_some()).count()
    }

    /// The most of its executions there were at once.
    pub fn most_at_once(&self) -> u32 {
        self.most_at_once.get()
    }

    /// After an execution the kernel aborted (it couldn't give it an
    /// input), its run executes again `first_ms` later, the wait doubling
    /// with each abort in a row up to `max_ms` (by default 5 s, up to a
    /// minute: [`RETRY_FIRST_MS`](super::RETRY_FIRST_MS),
    /// [`RETRY_MAX_MS`](super::RETRY_MAX_MS)). At setup.
    pub fn retry_backoff(&'static self, first_ms: u64, max_ms: u64) -> &'static Tool {
        assert!(first_ms > 0 && first_ms <= max_ms, "tool {}: retry backoff of {first_ms} ms up to {max_ms} ms", self.name);
        self.retry.set((first_ms, max_ms));
        self
    }

    /// Its runs' records are keyed by `label` instead of by the kernel image
    /// (what the engine keys runs by by default: everything the kernel
    /// gives a process). A record then stands for other kernels too, and
    /// for later boots: the action cache keeps such records across
    /// `xtask test`s (keyed by the label), so a build step happens once. The label
    /// stands for what its read sets can't see: this tool's syscall table
    /// and how the library's handlers behave for it; change it when those
    /// change in a way that matters. Its inputs, its root and its own
    /// files (its binary, if it's one of them) are in the read sets (a
    /// store path by its name). At setup, before its runs.
    pub fn identity(&'static self, label: &'static str) -> &'static Tool {
        assert!(self.runs.borrow().is_empty(), "tool {}: identity before its runs", self.name);
        self.identity.set(Some(label));
        self
    }

    /// Its input at mount point `at` is mounted read-only (writes fail
    /// with `EROFS`, as on a read-only mount: [`Files::mount_read_only`]).
    /// At setup.
    pub fn read_only(&'static self, at: &'static str) -> &'static Tool {
        assert!(self.points.contains(&at), "tool {}: {at} isn't one of its mount points", self.name);
        self.read_only.borrow_mut().push(at);
        self
    }

    /// Its runs' results are cached by the input at mount point `at` as
    /// one: an execution that reads anything there has read all of it,
    /// its tree (by hash). Checking a result again is one comparison
    /// instead of one per path (a Node tool's `node_modules`: thousands),
    /// and its record is that much smaller; but a change anywhere in it
    /// misses (and cancels an execution reading it), whether a run read
    /// that part or not. For an input that changes rarely and as a whole.
    /// At setup.
    pub fn cache_as_one(&'static self, at: &'static str) -> &'static Tool {
        assert!(self.points.contains(&at), "tool {}: {at} isn't one of its mount points", self.name);
        self.as_one.borrow_mut().push(at);
        self
    }

    /// An execution's stdout goes to the file at `path` in its layer
    /// (absolute, its directory there: `/stdout`), part of its output
    /// as any file it writes (keep it: [`keep`](Self::keep)): what it
    /// prints is then the run's result too, also when the run is answered
    /// from the action cache. At setup.
    pub fn stdout_to(&'static self, path: &'static str) -> &'static Tool {
        self.stdout_to.set(Some(path));
        self
    }

    /// Its program: what its processes are (e.g. to decide their
    /// `execve`s: [`Processes::adopt`](crate::spawn::Processes::adopt)).
    pub fn program(&self) -> &'static Program {
        self.template
    }

    /// How often it executed (cache misses).
    pub fn runs(&self) -> u32 {
        self.runs.borrow().values().map(|r| r.executions()).sum()
    }

    /// How often a stored execution was a run's result.
    pub fn hits(&self) -> u32 {
        self.runs.borrow().values().map(|r| r.hits()).sum()
    }

    /// Its run with arguments `args` (`argv[0]` is the binary's file name,
    /// as a shell gives it: a multi-call binary is run through a link of
    /// the name it needs) on `inputs` (one per mount point): made on the
    /// first ask, the same one after. A node and a variable holding its
    /// last good output (mount it, or give it to another run); its status
    /// is an exit code.
    pub fn run(&'static self, args: &[&str], inputs: &[In]) -> &'static Run {
        assert!(inputs.len() == self.points.len(), "tool {}: {} inputs for {} mount points", self.name, inputs.len(), self.points.len());
        let argv: Vec<String> = core::iter::once(self.name).chain(args.iter().copied()).map(String::from).collect();
        let id = (argv, inputs.iter().map(|i| i.id()).collect::<Vec<_>>());
        if let Some(run) = self.runs.borrow().get(&id) {
            return run;
        }
        let key = RunKey { tool: self.position, argv: id.0.clone(), env: self.template.environment(), identity: self.identity.get() };
        let run: &'static Run = Box::leak(Box::new(Run {
            tool: self,
            argv: id.0.clone(),
            inputs: inputs.to_vec(),
            key,
            state: RefCell::new(State::Asking),
            seen: RefCell::new(None),
            users: Cell::new(0),
            me: core::cell::OnceCell::new(),
            output: core::cell::OnceCell::new(),
            binary: core::cell::OnceCell::new(),
            executions: Cell::new(0),
            cancels: Cell::new(0),
            next_cause: RefCell::default(),
            aborts: Cell::new((0, 0)),
            hits: Cell::new(0),
            goods: Cell::new(0),
            good: RefCell::new(Tree::empty()),
            last: RefCell::new(Execution::new(ExecutionState::Waiting, None)),
            read: RefCell::new(alloc::vec![None; inputs.len()]),
            started_with: RefCell::default(),
        }));
        let _ = run.me.set(run);
        self.runs.borrow_mut().insert(id, run);
        run
    }

    /// A worker executing `run`: a process of the tool with its arguments,
    /// `inputs` at the mount points (the trees they hold now), its output
    /// at its output mount point.
    pub(super) fn spawn(&'static self, run: &'static Run, inputs: &[In]) -> &'static Worker {
        let template = self.template;
        let set_up = |p: &'static Process| {
            let fds = Fds::new(p);
            let points = &self.points;
            let slots: Vec<Pointed> = inputs.iter().map(|i| Pointed::new(*i)).collect();
            // The execution's own trees of its inputs (bound at each start):
            // they can't change under it. What an execution writes goes
            // into its layer, empty at each start (its root's base,
            // like its inputs, stays as it is).
            let root_input = points.first() == Some(&"/");
            let files = if root_input { Files::new(fds, slots[0].mounted()) } else { Files::new(fds, Mounted::Var(self.root_base().expect("a root"))) };
            for (at, slot) in points.iter().zip(&slots).skip(usize::from(root_input)) {
                if self.read_only.borrow().contains(at) {
                    files.mount_read_only(at, slot.mounted());
                } else {
                    files.mount(at, slot.mounted());
                }
            }
            for (at, var) in self.own_files() {
                files.mount_read_only(at, Mounted::Var(var));
            }
            // One set per mount point, in order, then the root's (mounted
            // first) if it isn't an input, then its own files'.
            let mut reads = files.inputs();
            if !root_input {
                let root = reads.remove(0);
                reads.insert(points.len(), root);
            }
            for (at, r) in points.iter().zip(&reads) {
                if self.as_one.borrow().contains(at) {
                    r.cache_as_one();
                }
            }
            if let Some(path) = self.stdout_to.get() {
                fds.stdout(crate::fd::Open::new(files.appender(path), crate::fd::O_WRONLY));
            }
            (self.setup)(p, fds, files);
            assert!(files.inputs().len() == reads.len(), "tool {}: its setup mounted an input: give it to its runs (its reads must be in their keys)", self.name);
            let worker: &'static Worker = Box::leak(Box::new(Worker { tool: self, fds, files, slots, reads, keep: self.keep.get(), execution: RefCell::new(None) }));
            // What its executions print: their runs' terminal output.
            fds.echo(move |bytes| {
                if let Some((_, run)) = *worker.execution.borrow() {
                    run.wrote(bytes);
                }
            });
            self.workers.borrow_mut().push(worker);
        };
        let mut started = None;
        let argv: Vec<&str> = run.argv.iter().map(String::as_str).collect();
        let program = template.spawn(&argv, set_up, |p| {
            let w = *self.workers.borrow().iter().find(|w| w.fds.is_for(p)).expect("tool: the image's worker");
            for (slot, input) in w.slots.iter().zip(inputs) {
                slot.point(*input);
            }
            w.files.bind_inputs(); // this run's inputs, not the last one's
            started = Some(w);
        });
        let w = started.expect("tool: the execution started");
        *w.execution.borrow_mut() = Some((program, run));
        set_executing(program, Some(w));
        self.most_at_once.set(self.most_at_once.get().max(self.executing() as u32));
        *run.last.borrow_mut() = Execution::new(ExecutionState::Running, run.next_cause.take());
        w
    }
}

impl purebin_machine::subsystem::Subsystem for Tool {
    fn summary(&self) {
        purebin_machine::klog!("  tool {}: ran {} times (at most {} at once), {} cache hits", self.name, self.runs(), self.most_at_once(), self.hits());
    }

    /// A run of it was aborted: it's tried again after a backoff, so the
    /// kernel stays up meanwhile.
    fn keeps_alive(&self) -> bool {
        self.runs.borrow().values().any(|r| r.aborted())
    }

    /// A worker's program exited: its execution is stored (`Worker::finish`).
    fn process_exited(&self, program: &'static Process) {
        if let Some(w) = executing(program).filter(|w| core::ptr::eq(w.tool, self)) {
            w.finish(program);
        }
    }
}

/// A process executing the tool for one run, as a node: it holds the
/// run's claim with the engine, and is ready between executions (once one
/// is stored and its result given to its run). One per image of the tool
/// (a process's descriptors, files, slots and output, made once and
/// reused: `Program::spawn`), for each execution in that image.
pub(super) struct Worker {
    tool: &'static Tool,
    /// Its image's descriptor table (whose process it runs).
    fds: &'static Fds,
    files: &'static Files,
    /// What its mount points show: pointed at each execution's run's inputs.
    slots: Vec<Pointed>,
    /// Its image's reads, one set per mount point.
    reads: Vec<&'static Reads>,
    /// What of an execution's view its output keeps.
    keep: &'static dyn Fn(&[u8], OutputEntry) -> bool,
    /// This execution's process and run (none between executions).
    execution: RefCell<Option<(&'static Process, &'static Run)>>,
}

impl Worker {
    /// Its execution's `program` exited: it's stored (any exit is a
    /// result, an abort isn't: [`Engine::store`]), which ends the run's claim,
    /// and the run has its result at once (the image's next execution may
    /// start before the run is advanced again); the process is released
    /// once the kernel is idle. On the exit itself, whether or not anything
    /// still needs the run (one no evaluation uses any more).
    fn finish(&'static self, program: &'static Process) {
        let Some((_, run)) = self.end_execution() else { return };
        let label = run.label();
        let ended = program.ended().expect("an exited execution");
        let terminal = run.last.borrow().terminal.clone();
        // Its bytes shared: the tree keeps them when the image's next
        // execution empties its layer.
        let output = if matches!(ended, Ended::Exited(_)) { self.files.output_tree(self.keep) } else { Tree::empty() };
        if let Err(e) = engine().store(&run.key, ended, &output, &self.reads, &terminal) {
            purebin_machine::klog!("tool {}: storing `{label}` failed: errno {}", self.tool.name, e.0);
        }
        let done = match ended {
            Ended::Exited(status) => (status, output),
            Ended::Aborted(why) => {
                purebin_machine::klog!("tool {}: `{label}` aborted: {why}", self.tool.name);
                (EXIT_ABORTED, Tree::empty())
            }
        };
        program.release_when_idle();
        run.read(self.reads.iter().map(|r| r.export()).collect());
        run.last.borrow_mut().state = match ended {
            Ended::Exited(status) => ExecutionState::Exited(status),
            Ended::Aborted(why) => ExecutionState::Aborted(why),
        };
        run.ran(self, done);
    }

    /// Its execution's process and run, now that it ends.
    fn end_execution(&self) -> Option<(&'static Process, &'static Run)> {
        let ended = self.execution.borrow_mut().take()?;
        set_executing(ended.0, None);
        Some(ended)
    }

    /// The first path its execution read that would look different now
    /// (with its mount point); `None` if all it read so far still holds.
    pub(super) fn changed(&self) -> Option<Vec<u8>> {
        self.reads.iter().find_map(|r| r.changed())
    }

    /// What its execution has read so far, one line per observation,
    /// with its mount point.
    pub(super) fn read_lines(&self) -> Vec<String> {
        self.reads.iter().flat_map(|r| r.lines()).collect()
    }

    /// Ends its execution without a result (its run's inputs changed
    /// under it): nothing is stored, the engine's claim ends, and the run
    /// isn't given the end. The process is released once the kernel is
    /// idle.
    pub(super) fn cancel(&'static self, key: &RunKey) {
        let Some((program, _)) = self.end_execution() else { return };
        // An abort is no result: the engine only ends the claim.
        if let Err(e) = engine().store(key, Ended::Aborted(CANCELLED), &Tree::empty(), &self.reads, &[]) {
            purebin_machine::klog!("tool {}: ending a cancelled execution's claim failed: errno {}", self.tool.name, e.0);
        }
        program.abort(CANCELLED);
        program.release_when_idle();
    }
}

/// Why a cancelled execution ended.
const CANCELLED: &str = "cancelled: an input it read changed";

/// Ready while another execution may start: an input of each of its runs
/// waiting to execute. One ending makes room, not the graph.
impl Node for Tool {
    fn ready(&self) -> bool {
        self.has_room()
    }
    fn advance(&self) -> Step {
        Step::Waits
    }
}

/// Ready between executions: one ends on its program's exit, not
/// through the graph ([`Worker::finish`]).
impl Node for Worker {
    fn ready(&self) -> bool {
        self.execution.borrow().is_none()
    }
}
