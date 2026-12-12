//! Tools, and the workers that execute their runs.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::sync::atomic::{AtomicUsize, Ordering};
use core::{iter, ptr};

use purebin_graph::{Node, Step};
use purebin_machine::process::{EXIT_ABORTED, NotStopped, Stopped};
use purebin_machine::subsystem::Subsystem;
use purebin_machine::syscall::Errno;
use purebin_machine::{Ended, Kernel, Process, Program, cores, subsystem, syscall};
use purebin_posix::fd::{Fds, Open, OpenFile, Stat};
use purebin_posix::fs::{Files, Mounted, ReadSet, Reads, Tree, Var};
use purebin_posix::{fd, fs};

use super::engine::{RunKey, engine};
use super::execution::{Execution, State as ExecutionState};
use super::{In, Run, State};

/// How many tools the kernel has made ([`Tool`]'s position).
static TOOLS_MADE: AtomicUsize = AtomicUsize::new(0);

/// Each process's worker, by process index (`Process::index`), while the
/// process executes a run.
struct Executing(RefCell<Vec<Option<&'static Worker>>>);

// SAFETY: the kernel lock: the kernel never runs concurrently with itself.
unsafe impl Sync for Executing {}

static EXECUTING: Executing = Executing(RefCell::new(Vec::new()));

fn executing(p: &Process) -> Option<&'static Worker> {
    EXECUTING.0.borrow().get(p.index()).copied().flatten()
}

/// True while a map's mapping runs ([`mapping`]).
struct Mapping(Cell<bool>);

// SAFETY: the kernel lock: the kernel never runs concurrently with itself.
unsafe impl Sync for Mapping {}

static MAPPING: Mapping = Mapping(Cell::new(false));

fn in_mapping() -> bool {
    MAPPING.0.get()
}

/// Runs a map's `mapping`: the runs it asks for are the map's to hold
/// (it holds its layers), not the harness's, which holds every run
/// it asks for itself for good ([`Tool::run`]).
#[doc(hidden)]
pub fn mapping<R>(mapping: impl FnOnce() -> R) -> R {
    let outer = MAPPING.0.replace(true);
    let r = mapping();
    MAPPING.0.set(outer);
    r
}

fn set_executing(p: &Process, worker: Option<&'static Worker>) {
    let mut all = EXECUTING.0.borrow_mut();
    let i = p.index();
    if all.len() <= i {
        all.resize(i + 1, None);
    }
    all[i] = worker;
}

/// A variable standing for another, switched per execution: a pooled
/// image mounts slots, and each execution points them at its run's inputs.
struct Slot(Cell<&'static dyn Var>);

impl Slot {
    fn new(input: In) -> &'static Slot {
        Box::leak(Box::new(Slot(Cell::new(input.var()))))
    }

    fn point(&self, input: In) {
        self.0.set(input.var());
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
    fn lost(&self) -> bool {
        self.0.get().lost()
    }
    fn as_one(&self) -> bool {
        self.0.get().as_one()
    }
}

/// A program, the harness's setup for its processes, and the mount points
/// where each execution gets its inputs (see the [crate docs](crate)).
/// Lives for the rest of the boot.
pub struct Tool {
    /// Its binary's file name: its runs' `argv[0]`, and what reports call
    /// it unless it's [`named`](Self::named).
    pub(super) name: &'static str,
    /// What reports and the dashboard call its runs.
    naming: Cell<Naming>,
    /// The dashboard lists its runs after the others ([`Self::shown_last`]).
    pub(super) last: Cell<bool>,
    /// Its binary's path in an execution's view.
    pub(super) path: &'static str,
    /// Its position among the kernel's tools (the first made is 0): what
    /// tells its runs' records from another tool's ([`RunKey::tool`]).
    position: usize,
    program: &'static Program,
    setup: Box<dyn Fn(&'static Process, &'static Fds, &'static Files)>,
    /// One per input; `/`, if there, is first.
    pub(super) points: Vec<&'static str>,
    /// Its executions' root when no input is at `/`.
    root: Cell<Option<&'static dyn Var>>,
    own: RefCell<Vec<(&'static str, &'static dyn Var)>>,
    identity: Cell<Option<&'static str>>,
    stdout_to: Cell<Option<&'static str>>,
    read_only: RefCell<Vec<&'static str>>,
    /// After an aborted execution: the first wait and the longest (ms).
    pub(super) retry: Cell<(u64, u64)>,
    max_executions: Cell<Option<usize>>,
    most_at_once: Cell<u32>,
    workers: RefCell<Vec<&'static Worker>>,
    /// Its processes' arguments if it snapshots ([`snapshot`](Self::snapshot)).
    snapshot_args: RefCell<Option<Vec<String>>>,
    snapshot: RefCell<Option<Taken>>,
    /// The execution that takes the next snapshot, until it has.
    taking: Cell<Option<&'static Worker>>,
    /// The execution at the snapshot point whose process is being stopped
    /// while its threads leave other cores ([`NotStopped::Yet`]): its
    /// idle asks again.
    stopping: Cell<Option<&'static Worker>>,
    /// Why no snapshot could be taken (then none is tried again).
    refused: RefCell<Option<String>>,
    snapshots: Cell<(u32, u32)>,
    /// Its runs by arguments and input ids, each made when first asked for.
    runs: RefCell<BTreeMap<(Vec<String>, Vec<usize>), &'static Run>>,
}

/// How a tool's runs are named ([`Tool::named`], [`Tool::names_runs`]).
#[derive(Clone, Copy)]
enum Naming {
    Binary,
    Fixed(&'static str),
    ByArgs(fn(&[String]) -> String),
}

impl Tool {
    /// A tool running the binary at `path` in each execution's files: in
    /// one of its inputs (a store path, another run's output) or in its
    /// own files ([`files`](Self::files), e.g. an embedded binary). Reports
    /// call it by the path's last segment. The binary is read like any
    /// file, so it's in a run's reads.
    ///
    /// Each execution is a process of its own, with one input mounted at
    /// each of `mounts` (absolute; see [`run`](Self::run)); `setup` gives
    /// it its syscall table. Without `/` among the mount points, the root
    /// is [`root`](Self::root)'s, empty unless given. An execution writes
    /// into its own layer, empty at its start. Its output is everything it
    /// wrote except under `/tmp`, its scratch space: a harness takes the
    /// part it needs (`run.output().at(dir)`) and can lay it over an input
    /// with [`Tree::overlay`].
    pub fn new(
        k: &mut Kernel,
        path: &'static str,
        mounts: &[&'static str],
        setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static,
    ) -> &'static Tool {
        crate::graph::graph();
        let name = path.rsplit('/').next().unwrap_or(path);
        let program = k.program_at(name, path);
        // Made in setup (it takes the kernel), in the harness's order: the
        // same position at every boot of the same kernel.
        let position = TOOLS_MADE.fetch_add(1, Ordering::Relaxed);
        assert!(
            mounts.iter().skip(1).all(|at| *at != "/"),
            "tool {name}: / is the first mount point, or none"
        );
        for at in mounts {
            assert!(
                at.starts_with('/'),
                "tool {name}: mount point must be absolute: {at}"
            );
        }
        let points = mounts.to_vec();
        let tool: &'static Tool = Box::leak(Box::new(Tool {
            name,
            path,
            position,
            program,
            setup: Box::new(setup),
            points,
            root: Cell::new(None),
            own: RefCell::default(),
            naming: Cell::new(Naming::Binary),
            last: Cell::new(false),
            identity: Cell::new(None),
            stdout_to: Cell::new(None),
            read_only: RefCell::default(),
            retry: Cell::new((super::RETRY_FIRST_MS, super::RETRY_MAX_MS)),
            max_executions: Cell::new(None),
            most_at_once: Cell::new(0),
            workers: RefCell::default(),
            snapshot_args: RefCell::default(),
            snapshot: RefCell::default(),
            taking: Cell::new(None),
            stopping: Cell::new(None),
            refused: RefCell::default(),
            snapshots: Cell::new((0, 0)),
            runs: RefCell::default(),
        }));
        subsystem::register_subsystem(tool);
        tool
    }

    /// Each execution's root, when no input is at `/`. Writes go into the
    /// execution's layer. Its reads are recorded like an input's, after
    /// the inputs'. At setup.
    pub fn root(&'static self, root: Tree) -> &'static Tool {
        assert!(
            self.points.first() != Some(&"/"),
            "tool {}: its root is an input",
            self.name
        );
        self.root.set(Some(root.var()));
        self
    }

    /// Mounts `tree` read-only at `at` (absolute, not `/` or an input's
    /// mount point) in every execution: e.g. its binary
    /// (`Tree::empty().file("/gen", GEN)` at `/bin`, the tool running
    /// `/bin/gen`). Its reads are recorded like an input's, after the
    /// root's. At setup, before its runs.
    pub fn files(&'static self, at: &'static str, tree: Tree) -> &'static Tool {
        assert!(
            at.starts_with('/') && at != "/" && !self.points.contains(&at),
            "tool {}: its own files at {at}: an absolute mount point, not / or an input's",
            self.name
        );
        assert!(
            self.runs.borrow().is_empty(),
            "tool {}: its own files before its runs",
            self.name
        );
        self.own.borrow_mut().push((at, tree.var()));
        self
    }

    pub(super) fn own_files(&self) -> Vec<(&'static str, &'static dyn Var)> {
        self.own.borrow().clone()
    }

    /// The root when no input is at `/`: [`root`](Self::root)'s tree, or
    /// an empty one.
    pub(super) fn root_base(&self) -> Option<&'static dyn Var> {
        if self.points.first() == Some(&"/") {
            return None;
        }
        if self.root.get().is_none() {
            self.root.set(Some(Tree::empty().var()));
        }
        self.root.get()
    }

    /// Its executions start with environment `envp` (part of a run's key).
    /// At setup.
    pub fn env(&'static self, envp: &'static [&'static str]) -> &'static Tool {
        self.program.set_environment(envp);
        self
    }

    /// At most `n` executions at once; a run that must execute waits for
    /// room. The default is the number of cores: each execution takes its
    /// memory (Node's, a dozen threads), and more than keep the cores busy
    /// gain nothing. Raise it for a tool whose executions mostly wait
    /// (sleep, the network) or never end (servers), or whose executions
    /// wait on one another as they run (a server and its clients): with
    /// fewer slots than servers, the clients would never start. At setup.
    pub fn max_executions(&'static self, n: usize) -> &'static Tool {
        assert!(n > 0, "tool {}: at least one execution at once", self.name);
        self.max_executions.set(Some(n));
        self
    }

    /// Room for another execution: fewer than `max_executions`, and no
    /// snapshot on its way. While an execution goes to the snapshot point
    /// ([`snapshot`](Self::snapshot)), the others wait for it: started
    /// beside it, each would start fresh, taking the program's startup
    /// again on a core of its own.
    pub(super) fn has_room(&self) -> bool {
        let n = self.max_executions.get().unwrap_or_else(cores::count);
        self.executing() < n && self.taking.get().is_none()
    }

    fn executing(&self) -> usize {
        self.workers
            .borrow()
            .iter()
            .filter(|w| w.execution.borrow().is_some())
            .count()
    }

    /// The most of its executions there were at once.
    pub fn most_at_once(&self) -> u32 {
        self.most_at_once.get()
    }

    /// After the kernel aborts an execution (it couldn't give it an input),
    /// the run executes again `first_ms` later; the wait doubles with each
    /// abort in a row, up to `max_ms`. Defaults:
    /// [`RETRY_FIRST_MS`](super::RETRY_FIRST_MS),
    /// [`RETRY_MAX_MS`](super::RETRY_MAX_MS). At setup.
    pub fn retry_backoff(&'static self, first_ms: u64, max_ms: u64) -> &'static Tool {
        assert!(
            first_ms > 0 && first_ms <= max_ms,
            "tool {}: retry backoff of {first_ms} ms up to {max_ms} ms",
            self.name
        );
        self.retry.set((first_ms, max_ms));
        self
    }

    /// Keys its runs' records by `label` instead of by the kernel image, so
    /// a record stands for other kernels and later boots: the action cache
    /// keeps such records across `xtask test`s, and a build step happens
    /// once. The label stands for what read sets can't see: this tool's
    /// syscall table and how the library's handlers behave for it. (The
    /// architecture is in the key too: a kernel of another one has other
    /// binaries and other syscall numbers.) Change
    /// it when those change in a way that matters. Inputs, the root and
    /// own files (the binary, if it's there) are in the read sets. At
    /// setup, before its runs.
    pub fn identity(&'static self, label: &'static str) -> &'static Tool {
        assert!(
            self.runs.borrow().is_empty(),
            "tool {}: identity before its runs",
            self.name
        );
        self.identity.set(Some(label));
        self
    }

    /// What reports and the dashboard call its runs, instead of its
    /// binary's file name (`node`): `cspell`. Not part of its runs' keys.
    pub fn named(&'static self, name: &'static str) -> &'static Tool {
        self.naming.set(Naming::Fixed(name));
        self
    }

    /// The dashboard lists its runs after every other entry, for a tool
    /// that serves the others (a fetcher): needed by much, it would come
    /// first in the goals' order, yet says least of what they do.
    pub fn shown_last(&'static self) -> &'static Tool {
        self.last.set(true);
        self
    }

    /// Names each of its runs from its arguments (`argv`, the binary's
    /// name first), for a tool whose runs do different things: Node's
    /// name the script they run (`purebin_node::Node::script_name`). Not
    /// part of their keys.
    pub fn names_runs(&'static self, name: fn(&[String]) -> String) -> &'static Tool {
        self.naming.set(Naming::ByArgs(name));
        self
    }

    /// What reports call it: its [`named`](Self::named) name, else its
    /// binary's file name.
    pub fn shown_name(&self) -> &'static str {
        match self.naming.get() {
            Naming::Fixed(name) => name,
            Naming::Binary | Naming::ByArgs(_) => self.name,
        }
    }

    /// What the syscall summary calls it: its runs' name if they share
    /// one, else the first's and how many others there are.
    fn summary_name(&self) -> String {
        let runs = self.runs.borrow();
        let mut names: Vec<String> = runs.keys().map(|(argv, _)| self.run_name(argv)).collect();
        names.dedup();
        match &names[..] {
            [] => String::from(self.shown_name()),
            [one] => one.clone(),
            [first, rest @ ..] => alloc::format!("{first} and {} others", rest.len()),
        }
    }

    /// What reports call its run with arguments `argv`.
    pub(super) fn run_name(&self, argv: &[String]) -> String {
        match self.naming.get() {
            Naming::ByArgs(name) => name(argv),
            Naming::Binary | Naming::Fixed(_) => String::from(self.shown_name()),
        }
    }

    /// Its input at mount point `at` is mounted read-only (writes fail
    /// with `EROFS`, as on a read-only mount: [`Files::mount_read_only`]).
    /// At setup.
    pub fn read_only(&'static self, at: &'static str) -> &'static Tool {
        assert!(
            self.points.contains(&at),
            "tool {}: {at} isn't one of its mount points",
            self.name
        );
        self.read_only.borrow_mut().push(at);
        self
    }

    /// Sends an execution's stdout to the file at `path` (absolute, e.g.
    /// `/stdout`). Like any file it writes, it's part of the output, so
    /// what it prints is part of the run's result, also on a cache hit. At
    /// setup.
    pub fn stdout_to(&'static self, path: &'static str) -> &'static Tool {
        self.stdout_to.set(Some(path));
        self
    }

    /// Its executions continue a snapshot instead of starting the program
    /// each time. Its processes get `args` instead of their runs'
    /// arguments; descriptor 3 reads the run's arguments joined by
    /// newlines, then end of file. The first read of descriptor 3 is where
    /// a snapshot is taken: the process stops there for good
    /// ([`Process::stop`]), with its memory, threads, descriptors and what
    /// it read so far. Each execution whose inputs still show what the
    /// snapshot read, the one that took it included, is a clone of it
    /// going on from there ([`Stopped::clone_running`]), its descriptor 3
    /// reading its own run's arguments; otherwise it starts fresh and takes
    /// the next snapshot, which releases the last. Until a snapshot is
    /// taken, the tool's other runs wait for it ([`max_executions`](Self::max_executions)
    /// is one): those whose inputs held the last snapshot too.
    ///
    /// The result is the same as starting fresh, only faster: for programs
    /// whose long startup is the same for every run (Node loading a build
    /// tool). A process that wrote a file before that read, or holds a
    /// descriptor that can't be copied (only eventfds, epoll instances and
    /// pipes can), can't be snapshotted: every execution then starts fresh,
    /// and the summary says why. `args` belong to the tool, not to its
    /// runs' keys, like its setup ([`identity`](Self::identity)). At setup.
    pub fn snapshot(&'static self, args: &[&str]) -> &'static Tool {
        *self.snapshot_args.borrow_mut() = Some(args.iter().map(|a| String::from(*a)).collect());
        self
    }

    /// How many snapshots were taken ([`snapshot`](Self::snapshot)), and how
    /// many executions continued one.
    pub fn snapshots(&self) -> (u32, u32) {
        self.snapshots.get()
    }

    /// True if what snapshot `t` read holds in `inputs` (and in its root
    /// and own files, as they are now). The answer is kept for the trees
    /// it was found in, while their contents are here: the runs of a map
    /// continue the snapshot on the same trees, and checking its reads
    /// (hundreds of paths for Node) would take longer than the copy.
    fn holds(&self, t: &Taken, inputs: &[In]) -> bool {
        let mut vars: Vec<&dyn Var> = inputs.iter().map(|i| i.var()).collect();
        vars.extend(self.root_base());
        vars.extend(self.own_files().into_iter().map(|(_, v)| v));
        if vars.len() != t.reads.len() {
            return false;
        }
        let trees: Vec<Tree> = vars.iter().map(|v| v.tree()).collect();
        if let Some((seen, holds)) = &*t.held.borrow()
            && seen.len() == trees.len()
            && seen.iter().zip(&trees).all(|(a, b)| a.is(b))
        {
            return *holds;
        }
        let holds = vars.iter().zip(&t.reads).all(|(v, r)| r.holds_in(*v));
        if trees.iter().all(Tree::is_here) {
            *t.held.borrow_mut() = Some((trees, holds));
        }
        holds
    }

    /// `w`'s execution reached the snapshot point (blocked on its first
    /// read of descriptor 3; every thread's registers saved): stops its
    /// process there, the snapshot, and goes on with the run in a clone of
    /// it. If it can't be stopped, the read goes on.
    /// While its threads leave the other cores they run on, the read waits
    /// and the tool's idle asks again.
    fn take_snapshot(&'static self, w: &'static Worker) {
        self.stopping.set(None);
        let stopped = w.execution.borrow().map(|(process, _)| {
            if w.files.wrote_anything() {
                return Err(Some(String::from("it wrote files before")));
            }
            w.fds.copies(4).map_err(Some)?; // each clone's
            process.stop().map_err(|why| match why {
                NotStopped::Yet => None,
                NotStopped::Never => Some(String::from(
                    "descriptor 3 was read without blocking (O_NONBLOCK), or by a process with children",
                )),
            })
        });
        if let Some(Err(None)) = stopped {
            self.stopping.set(Some(w));
            return;
        }
        self.taking.set(None);
        subsystem::changed(); // room for the runs waiting for it
        if let Some(entry) = w.entry.borrow().as_ref() {
            entry.held.set(false);
        }
        fd::readiness_changed(); // the read goes on
        let Some((process, run)) = *w.execution.borrow() else {
            return;
        };
        let stopped = match stopped {
            Some(Ok(stopped)) => stopped,
            _ => {
                let why = match stopped {
                    Some(Err(Some(why))) => why,
                    _ => unreachable!("not stopped yet, or no execution"),
                };
                process.thaw();
                purebin_machine::klog!("tool {}: no snapshot: {why}", self.shown_name());
                *self.refused.borrow_mut() = Some(why);
                return;
            }
        };
        // `w` keeps the stopped process's image; the run goes on in a clone.
        *w.execution.borrow_mut() = None;
        set_executing(process, None);
        *self.snapshot.borrow_mut() = Some(Taken {
            reads: w.reads.iter().map(|r| r.read_set()).collect(),
            stopped,
            worker: w,
            held: RefCell::new(None),
        });
        self.snapshots
            .set((self.snapshots.get().0 + 1, self.snapshots.get().1));
        let last = run.last.borrow().clone(); // its start and output so far
        let clone = self.spawn(run, &run.inputs);
        *run.last.borrow_mut() = last;
        run.continued_in(w, clone);
    }

    /// Its program: what its processes are (e.g. to decide their
    /// `execve`s: [`Processes::adopt`](purebin_posix::spawn::Processes::adopt)).
    pub fn program(&self) -> &'static Program {
        self.program
    }

    /// How often it executed (cache misses).
    pub fn runs(&self) -> u32 {
        self.runs.borrow().values().map(|r| r.executions()).sum()
    }

    /// How often a stored execution was a run's result.
    pub fn hits(&self) -> u32 {
        self.runs.borrow().values().map(|r| r.hits()).sum()
    }

    /// Its run with arguments `args` on `inputs` (one per mount point),
    /// made on the first ask and the same one after. Asked for by the
    /// harness, it keeps its result for good; asked for by a map's mapping
    /// ([`mapping`]), only while something holds it
    /// ([`Hold`](purebin_posix::fs::Hold)). `argv[0]` is the
    /// binary's file name, as a shell gives it: run a multi-call binary
    /// through a link with the name it needs. Mount the run, or give it to
    /// another run, to use its output; as an exit code it's its status.
    pub fn run(&'static self, args: &[&str], inputs: &[In]) -> &'static Run {
        assert!(
            inputs.len() == self.points.len(),
            "tool {}: {} inputs for {} mount points",
            self.name,
            inputs.len(),
            self.points.len()
        );
        let argv: Vec<String> = iter::once(self.name)
            .chain(args.iter().copied())
            .map(String::from)
            .collect();
        let id = (argv, inputs.iter().map(|i| i.id()).collect::<Vec<_>>());
        let found = self.runs.borrow().get(&id).copied();
        if let Some(run) = found {
            if !in_mapping() {
                run.pin();
            }
            return run;
        }
        let key = RunKey {
            tool: self.position,
            argv: id.0.clone(),
            env: self.program.environment(),
            identity: self.identity.get(),
        };
        let run: &'static Run = Box::leak(Box::new(Run {
            tool: self,
            inputs: inputs.to_vec(),
            key,
            state: RefCell::new(State::Asking),
            seen: RefCell::new(None),
            ready_in: purebin_graph::InPass::new(),
            failed_in: purebin_graph::InPass::new(),
            holds: Cell::new(0),
            inputs_held: RefCell::default(),
            pinned: Cell::new(false),
            me: OnceCell::new(),
            output: OnceCell::new(),
            binary: OnceCell::new(),
            contents: OnceCell::new(),
            executions: Cell::new(0),
            cancels: Cell::new(0),
            next_cause: RefCell::default(),
            aborts: Cell::new((0, 0)),
            hits: Cell::new(0),
            again: Cell::new(false),
            goods: Cell::new(0),
            good: RefCell::new(Tree::empty()),
            last: RefCell::new(Execution::new(ExecutionState::Waiting, None)),
            read: RefCell::new(alloc::vec![None; inputs.len()]),
            started_with: RefCell::default(),
            started_ms: Cell::new(0),
        }));
        let _ = run.me.set(run);
        self.runs.borrow_mut().insert(id, run);
        if !in_mapping() {
            run.pin();
        }
        run
    }

    /// Starts an execution of `run` on `inputs`: a fresh process, or a clone
    /// of the snapshot if it holds.
    pub(super) fn spawn(&'static self, run: &'static Run, inputs: &[In]) -> &'static Worker {
        let program = self.program;
        let set_up = |p: &'static Process| {
            let fds = Fds::new(p);
            let points = &self.points;
            let slots: Vec<&'static Slot> = inputs.iter().map(|i| Slot::new(*i)).collect();
            // Slots, bound to the run's trees at each start: inputs can't
            // change under an execution.
            let root_input = points.first() == Some(&"/");
            let files = if root_input {
                Files::new(fds, Mounted::Var(slots[0]))
            } else {
                Files::new(fds, Mounted::Var(self.root_base().expect("a root")))
            };
            for (at, slot) in points.iter().zip(&slots).skip(usize::from(root_input)) {
                if self.read_only.borrow().contains(at) {
                    files.mount_read_only(at, Mounted::Var(*slot));
                } else {
                    files.mount(at, Mounted::Var(*slot));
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
            if let Some(path) = self.stdout_to.get() {
                fds.stdout(Open::new(files.appender(path), fd::O_WRONLY));
            }
            (self.setup)(p, fds, files);
            assert!(
                files.inputs().len() == reads.len(),
                "tool {}: its setup mounted an input: give it to its runs (its reads must be in their keys)",
                self.name
            );
            let worker: &'static Worker = Box::leak(Box::new(Worker {
                tool: self,
                fds,
                files,
                slots,
                reads,
                execution: RefCell::new(None),
                entry: RefCell::new(None),
            }));
            // Terminal output goes to the run being executed.
            fds.echo(move |bytes| {
                if let Some((_, run)) = *worker.execution.borrow() {
                    run.wrote(bytes);
                }
            });
            self.workers.borrow_mut().push(worker);
        };
        let mut started = None;
        let snapshot_args = self.snapshot_args.borrow().clone();
        let snapshot = self.snapshot.borrow();
        let resume = snapshot
            .as_ref()
            .filter(|t| snapshot_args.is_some() && self.holds(t, inputs));
        // A fresh process (no snapshot holds) takes the next one, unless
        // another is taking it or none can be.
        let take = snapshot_args.is_some()
            && resume.is_none()
            && self.taking.get().is_none()
            && self.refused.borrow().is_none();
        let start = |p: &'static Process| {
            let w = *self
                .workers
                .borrow()
                .iter()
                .find(|w| w.fds.is_for(p))
                .expect("tool: the image's worker");
            for (slot, input) in w.slots.iter().zip(inputs) {
                slot.point(*input);
            }
            w.files.bind_inputs(); // this run's inputs, not the last one's
            if snapshot_args.is_some() {
                if let Some(t) = resume {
                    let fds = t
                        .worker
                        .fds
                        .copies(4)
                        .expect("a stopped process's descriptors can be copied");
                    for (n, file, cloexec) in fds {
                        w.fds.place(n, file, cloexec);
                    }
                    for (r, set) in w.reads.iter().zip(&t.reads) {
                        r.import(set); // what was read before the snapshot
                    }
                }
                let entry = Rc::new(Entry {
                    bytes: run.key.argv[1..].join("\n").into_bytes(),
                    pos: Cell::new(0),
                    held: Cell::new(take),
                    worker: w,
                    stat: fd::new_anon_inode(fd::S_IFIFO | 0o400),
                });
                w.fds
                    .place(3, Open::new(entry.clone(), fd::O_RDONLY), false);
                *w.entry.borrow_mut() = Some(entry);
                if take {
                    self.taking.set(Some(w));
                }
            }
            started = Some(w);
        };
        let program = match (&snapshot_args, resume) {
            (_, Some(t)) => {
                self.snapshots
                    .set((self.snapshots.get().0, self.snapshots.get().1 + 1));
                t.stopped.clone_running(set_up, start)
            }
            (Some(args), None) => {
                let argv: Vec<&str> = iter::once(self.name)
                    .chain(args.iter().map(String::as_str))
                    .collect();
                program.spawn(&argv, set_up, start)
            }
            (None, None) => {
                let argv: Vec<&str> = run.key.argv.iter().map(String::as_str).collect();
                program.spawn(&argv, set_up, start)
            }
        };
        drop(snapshot);
        let w = started.expect("tool: the execution started");
        *w.execution.borrow_mut() = Some((program, run));
        set_executing(program, Some(w));
        self.most_at_once
            .set(self.most_at_once.get().max(self.executing() as u32));
        let mut last = Execution::new(ExecutionState::Running, run.next_cause.take());
        last.started_ms = Some(run.started_ms.get());
        *run.last.borrow_mut() = last;
        // It ended before it was recorded above, so `process_exited` missed
        // it: its launch aborted it (its binary missing or not one).
        if program.ended().is_some() {
            w.finish(program);
        }
        w
    }
}

impl Subsystem for Tool {
    /// A snapshot waiting for its process's threads to leave other cores
    /// is taken once they have.
    fn idle(&self) -> bool {
        let Some(w) = self.stopping.get() else {
            return false;
        };
        w.tool.take_snapshot(w);
        self.stopping.get().is_none()
    }

    fn summary(&self) {
        purebin_machine::klog!(
            "tool {}: ran {} times (at most {} at once), {} cache hits",
            self.summary_name(),
            self.runs(),
            self.most_at_once(),
            self.hits()
        );
        if self.snapshot_args.borrow().is_some() {
            let (taken, resumed) = self.snapshots();
            match &*self.refused.borrow() {
                Some(why) => purebin_machine::klog!(
                    "  snapshots: {taken} taken, {resumed} executions continued one; then none could be: {why}"
                ),
                None => purebin_machine::klog!(
                    "  snapshots: {taken} taken, {resumed} executions continued one"
                ),
            }
        }
    }

    /// A run of it was aborted: it's tried again after a backoff, so the
    /// kernel stays up meanwhile.
    fn keeps_alive(&self) -> bool {
        self.runs.borrow().values().any(|r| r.aborted())
    }

    /// A worker's process exited: its execution is stored (`Worker::finish`).
    fn process_exited(&self, process: &'static Process) {
        if let Some(w) = executing(process).filter(|w| ptr::eq(w.tool, self)) {
            w.finish(process);
        }
    }
}

/// Executes a tool's runs one at a time, in one image of its program
/// (`Program::spawn` reuses images with their descriptors, files and
/// slots). As a node it holds the engine's claim for the run it executes,
/// and it's ready between executions.
pub(super) struct Worker {
    tool: &'static Tool,
    fds: &'static Fds,
    files: &'static Files,
    slots: Vec<&'static Slot>,
    /// One read set per mount point, then the root's and own files'.
    reads: Vec<&'static Reads>,
    /// The current execution's process and run.
    execution: RefCell<Option<(&'static Process, &'static Run)>>,
    /// Its execution's descriptor 3 ([`Tool::snapshot`]).
    entry: RefCell<Option<Rc<Entry>>>,
}

/// A snapshot of an execution ([`Tool::snapshot`]): its process, stopped,
/// the worker whose image it keeps (its descriptors from 4 up are each
/// clone's), and what it had read (one set per input, then the root's and
/// own files', as a worker's reads).
struct Taken {
    stopped: Stopped,
    worker: &'static Worker,
    reads: Vec<ReadSet>,
    /// The trees its reads were last checked in, all here, and whether
    /// they held ([`Tool::holds`]).
    held: RefCell<Option<(Vec<Tree>, bool)>>,
}

/// Descriptor 3 of a snapshotting tool's execution ([`Tool::snapshot`]):
/// the run's arguments joined by newlines. While `held`, a read waits
/// until the snapshot is taken.
struct Entry {
    bytes: Vec<u8>,
    pos: Cell<usize>,
    held: Cell<bool>,
    worker: &'static Worker,
    stat: Stat,
}

impl OpenFile for Entry {
    fn read(&self, buf: &mut [u8], _off: usize) -> Result<usize, Errno> {
        if self.held.get() {
            syscall::after_this_syscall(take_snapshot, self.worker as *const Worker as usize);
            return Err(Errno::EAGAIN);
        }
        let rest = &self.bytes[self.pos.get()..];
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.pos.set(self.pos.get() + n);
        Ok(n)
    }

    fn stat(&self) -> Stat {
        self.stat
    }

    fn readiness(&self) -> Option<u32> {
        Some(if self.held.get() { 0 } else { fd::EPOLLIN })
    }
}

/// [`Tool::take_snapshot`], after the syscall that reached the point.
fn take_snapshot(worker: usize) {
    // SAFETY: a worker lives for the rest of the boot (leaked).
    let w: &'static Worker = unsafe { &*(worker as *const Worker) };
    w.tool.take_snapshot(w);
}

impl Worker {
    /// Its execution's process exited. The execution is stored (any exit
    /// is a result, an abort isn't: [`Engine::store`]), which ends the
    /// engine's claim, and the run gets its result at once, since the
    /// image's next execution may start before the run advances. The
    /// process is released once the kernel is idle. This happens on the
    /// exit itself, even if nothing needs the run any more.
    fn finish(&'static self, process: &'static Process) {
        let Some((_, run)) = self.end_execution() else {
            return;
        };
        let label = run.label();
        let ended = process.ended().expect("an exited execution");
        let terminal = run.last.borrow().terminal.clone();
        let now = crate::now_ms();
        let ms = now - run.started_ms.get();
        purebin_machine::klog!(
            "{}: `{label}` ended ({ended:?}) after {}.{} s",
            run.name(),
            ms / 1000,
            ms % 1000 / 100
        );
        let (status, state) = match ended {
            Ended::Exited(status) => (status, ExecutionState::Exited(status)),
            Ended::Killed(signal) => (128 + signal, ExecutionState::Exited(128 + signal)),
            Ended::Aborted(abort) => {
                purebin_machine::klog!("{}: `{label}` aborted: {}", run.name(), abort.why);
                (EXIT_ABORTED, ExecutionState::Aborted(abort))
            }
        };
        // What it wrote, if it exited: its bytes shared (the tree keeps
        // them when the image's next execution empties its layer).
        let output = if let Ended::Exited(_) = ended {
            for path in self.files.deleted_inputs() {
                purebin_machine::klog!(
                    "{}: `{label}` deleted {path}: not in its output",
                    run.name()
                );
            }
            self.files.output_tree()
        } else {
            Tree::empty()
        };
        if let Err(e) = engine().store(&run.key, ended, &output, &self.reads, &terminal) {
            purebin_machine::klog!("{}: storing `{label}` failed: errno {}", run.name(), e.0);
        }
        process.release_when_idle();
        {
            let mut last = run.last.borrow_mut();
            last.state = state;
            last.ended_ms = Some(now);
        }
        if let Ended::Aborted(a) = ended
            && a.why == fs::INPUT_LOST
        {
            run.again(self); // no result: it decides again once its input is made again
            return;
        }
        run.read(self.reads.iter().map(|r| r.export()).collect());
        run.ran(self, (status, output));
    }

    fn end_execution(&self) -> Option<(&'static Process, &'static Run)> {
        let ended = self.execution.borrow_mut().take()?;
        if self.tool.taking.get().is_some_and(|w| ptr::eq(w, self)) {
            self.tool.taking.set(None); // it ended before the snapshot point
        }
        if self.tool.stopping.get().is_some_and(|w| ptr::eq(w, self)) {
            self.tool.stopping.set(None);
        }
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

    /// How many [`read_lines`](Self::read_lines) there are.
    pub(super) fn read_count(&self) -> usize {
        self.reads.iter().map(|r| r.count()).sum()
    }

    /// Ends its execution without a result (its run's inputs changed
    /// under it): nothing is stored, the engine's claim ends, and the run
    /// isn't given the end. The process is released once the kernel is
    /// idle.
    pub(super) fn cancel(&'static self, key: &RunKey) {
        let Some((program, _)) = self.end_execution() else {
            return;
        };
        // An abort is no result: the engine only ends the claim.
        if let Err(e) = engine().store(
            key,
            Ended::Aborted(purebin_machine::Abort {
                why: CANCELLED,
                retry: true,
            }),
            &Tree::empty(),
            &self.reads,
            &[],
        ) {
            purebin_machine::klog!(
                "tool {}: ending a cancelled execution's claim failed: errno {}",
                self.tool.shown_name(),
                e.0
            );
        }
        program.abort(CANCELLED, true);
        program.release_when_idle();
    }
}

const CANCELLED: &str = "cancelled: an input it read changed";

/// Ready while another execution may start: an input of its runs waiting
/// to execute. An execution ending makes room, not the graph.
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
