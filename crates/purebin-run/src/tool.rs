//! Tools and their executions (see the [module docs](super)): a tool's
//! program and setup, the pooled workers executing its runs, and the
//! slots a worker's mount points show (pointed at each execution's
//! inputs).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin_graph::{Node, Step};
use purebin_machine::process::EXIT_ABORTED;
use purebin_machine::{Ended, Kernel, Process, Program};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Mounted, Reads, Tree, Var};

use super::engine::{RunKey, engine};
use super::execution::{Execution, State as ExecutionState};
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
    /// Pointed at `input` until [`point`](Self::point)ed elsewhere.
    fn new(input: In) -> &'static Slot {
        Box::leak(Box::new(Slot(Cell::new(input.var()))))
    }

    /// Points it at `input`.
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
    program: &'static Program,
    setup: Box<dyn Fn(&'static Process, &'static Fds, &'static Files)>,
    /// Where each execution mounts its inputs (`/` first, or none there:
    /// its root is [`root`](Self::root)'s).
    pub(super) points: Vec<&'static str>,
    /// Without an input at `/`: its executions' root (each writes in its
    /// layer over it; empty if none given).
    root: Cell<Option<&'static dyn Var>>,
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
    /// After an aborted execution: the first wait and the longest (ms).
    pub(super) retry: Cell<(u64, u64)>,
    /// Most executions at once ([`max_executions`](Self::max_executions)).
    max_executions: Cell<Option<usize>>,
    /// The most of its executions there were at once.
    most_at_once: Cell<u32>,
    workers: RefCell<Vec<&'static Worker>>,
    /// Its executions continue a snapshot ([`snapshot`](Self::snapshot)):
    /// its processes' arguments.
    snapshot_args: RefCell<Option<Vec<String>>>,
    /// The last snapshot taken.
    snapshot: RefCell<Option<Taken>>,
    /// The execution that takes the next snapshot, until it has.
    taking: Cell<Option<&'static Worker>>,
    /// Why no snapshot could be taken (then none is tried again).
    refused: RefCell<Option<String>>,
    /// How many snapshots were taken, and how many executions continued one.
    snapshots: Cell<(u32, u32)>,
    /// Its runs, one per arguments and inputs (their identities), each
    /// made when first asked for and kept for the rest of the boot.
    runs: RefCell<BTreeMap<(Vec<String>, Vec<usize>), &'static Run>>,
}

impl Tool {
    /// A tool running the binary at `path` in each execution's files
    /// (reports call it by the path's last segment): a store
    /// path's among its inputs, another run's output, or one of its own
    /// files ([`files`](Self::files): an embedded binary, `Tree::file`).
    /// Each execution is a process of its own with its inputs at `mounts`
    /// (absolute: one input per point, [`run`](Self::run)); `setup` gives
    /// each its syscall table. The binary is read like any file: what a run
    /// read of it is in its reads. Without `/` among the mount points, an
    /// execution's root is [`root`](Self::root)'s (empty unless given).
    /// Whatever an execution writes goes into its layer, empty at its
    /// start; its output is what it wrote, but under `/tmp` (its scratch
    /// space): a harness takes the part it needs (`run.output().at(dir)`),
    /// and puts it over an input with [`Tree::overlay`].
    pub fn new(
        k: &mut Kernel,
        path: &'static str,
        mounts: &[&'static str],
        setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static,
    ) -> &'static Tool {
        let name = path.rsplit('/').next().unwrap_or(path);
        let program = k.program_at(name, path);
        // Made in setup (it takes the kernel), in the harness's order: the
        // same position at every boot of the same kernel.
        let position = TOOLS_MADE.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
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
            refused: RefCell::default(),
            snapshots: Cell::new((0, 0)),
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
        assert!(
            self.points.first() != Some(&"/"),
            "tool {}: its root is an input",
            self.name
        );
        self.root.set(Some(root.var()));
        self
    }

    /// Its own files at mount point `at` (absolute, not `/`, none of its
    /// inputs'), the same in every execution: e.g. its binary
    /// (`Tree::empty().file("/gen", GEN)` at `/bin`, the tool running
    /// `/bin/gen`). Read-only; its reads are recorded after the root's,
    /// like an input's. At setup, before its runs.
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

    /// Its executions start with environment `envp` (part of a run's key).
    /// At setup.
    pub fn env(&'static self, envp: &'static [&'static str]) -> &'static Tool {
        self.program.set_environment(envp);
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
        self.max_executions
            .get()
            .is_none_or(|n| self.executing() < n)
    }

    /// How many of its executions there are now.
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

    /// After an execution the kernel aborted (it couldn't give it an
    /// input), its run executes again `first_ms` later, the wait doubling
    /// with each abort in a row up to `max_ms` (by default 5 s, up to a
    /// minute: [`RETRY_FIRST_MS`](super::RETRY_FIRST_MS),
    /// [`RETRY_MAX_MS`](super::RETRY_MAX_MS)). At setup.
    pub fn retry_backoff(&'static self, first_ms: u64, max_ms: u64) -> &'static Tool {
        assert!(
            first_ms > 0 && first_ms <= max_ms,
            "tool {}: retry backoff of {first_ms} ms up to {max_ms} ms",
            self.name
        );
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
        assert!(
            self.runs.borrow().is_empty(),
            "tool {}: identity before its runs",
            self.name
        );
        self.identity.set(Some(label));
        self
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

    /// An execution's stdout goes to the file at `path` in its layer
    /// (absolute, its directory there: `/stdout`), part of its output
    /// as any file it writes: what it
    /// prints is then the run's result too, also when the run is answered
    /// from the action cache. At setup.
    pub fn stdout_to(&'static self, path: &'static str) -> &'static Tool {
        self.stdout_to.set(Some(path));
        self
    }

    /// Its executions continue a snapshot instead of starting the program
    /// each time: its processes get arguments `args` (not their runs'),
    /// and descriptor 3 reads what tells one run from another, the run's
    /// arguments joined by newlines, then end of file. The first read of
    /// descriptor 3 is where a snapshot is taken (memory, threads,
    /// descriptors, what it read so far: [`Process::snapshot`]); a later
    /// execution continues a copy of it there, its descriptor 3 reading its
    /// own run's arguments, if what the snapshot read holds in its run's
    /// inputs, else it's a fresh process that takes the next snapshot. The
    /// same as a fresh process each time, only faster: for a program whose
    /// startup is long and the same for every run (Node loading a build
    /// tool). A process that wrote a file or holds a descriptor that can't
    /// be copied (only eventfds, epoll instances and pipes can) before then can't
    /// be snapshotted: the tool's executions are then fresh processes (the
    /// summary says why). The arguments are part of the tool, not of its
    /// runs' keys, as its setup is ([`identity`](Self::identity)). At setup.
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
    /// and own files, as they are now).
    fn holds(&self, t: &Taken, inputs: &[In]) -> bool {
        let mut vars: Vec<&dyn Var> = inputs.iter().map(|i| i.var()).collect();
        vars.extend(self.root_base());
        vars.extend(self.own_files().into_iter().map(|(_, v)| v));
        vars.len() == t.reads.len()
            && vars
                .iter()
                .zip(&t.reads)
                .all(|(v, r)| Reads::hold_in(*v, r))
    }

    /// `w`'s execution reached the snapshot point (blocked on its first
    /// read of descriptor 3; every thread's registers saved): takes the
    /// snapshot, then lets the read go on.
    fn take_snapshot(&'static self, w: &'static Worker) {
        self.taking.set(None);
        if let Some(entry) = w.entry.borrow().as_ref() {
            entry.held.set(false);
        }
        purebin_posix::fd::readiness_changed(); // the read goes on
        let Some((process, _)) = *w.execution.borrow() else {
            return;
        };
        let taken = (|| {
            if w.files.wrote_anything() {
                return Err(String::from("it wrote files before"));
            }
            let fds = w.fds.copies(4)?;
            let process = process.snapshot().ok_or_else(|| {
                String::from("descriptor 3 was read without blocking (O_NONBLOCK)")
            })?;
            Ok(Taken {
                process,
                fds,
                reads: w.reads.iter().map(|r| r.export()).collect(),
            })
        })();
        match taken {
            Ok(t) => {
                *self.snapshot.borrow_mut() = Some(t);
                self.snapshots
                    .set((self.snapshots.get().0 + 1, self.snapshots.get().1));
            }
            Err(why) => {
                purebin_machine::klog!("tool {}: no snapshot: {why}", self.name);
                *self.refused.borrow_mut() = Some(why);
            }
        }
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

    /// Its run with arguments `args` (`argv[0]` is the binary's file name,
    /// as a shell gives it: a multi-call binary is run through a link of
    /// the name it needs) on `inputs` (one per mount point): made on the
    /// first ask, the same one after. A node and a variable holding its
    /// last good output (mount it, or give it to another run); its status
    /// is an exit code.
    pub fn run(&'static self, args: &[&str], inputs: &[In]) -> &'static Run {
        assert!(
            inputs.len() == self.points.len(),
            "tool {}: {} inputs for {} mount points",
            self.name,
            inputs.len(),
            self.points.len()
        );
        let argv: Vec<String> = core::iter::once(self.name)
            .chain(args.iter().copied())
            .map(String::from)
            .collect();
        let id = (argv, inputs.iter().map(|i| i.id()).collect::<Vec<_>>());
        if let Some(run) = self.runs.borrow().get(&id) {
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
            ready_in: Cell::new(None),
            users: Cell::new(0),
            me: core::cell::OnceCell::new(),
            output: core::cell::OnceCell::new(),
            binary: core::cell::OnceCell::new(),
            contents: core::cell::OnceCell::new(),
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
        let program = self.program;
        let set_up = |p: &'static Process| {
            let fds = Fds::new(p);
            let points = &self.points;
            let slots: Vec<&'static Slot> = inputs.iter().map(|i| Slot::new(*i)).collect();
            // The execution's own trees of its inputs (bound at each start):
            // they can't change under it. What an execution writes goes
            // into its layer, empty at each start (its root's base,
            // like its inputs, stays as it is).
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
                fds.stdout(purebin_posix::fd::Open::new(
                    files.appender(path),
                    purebin_posix::fd::O_WRONLY,
                ));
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
            // What its executions print: their runs' terminal output.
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
                    w.fds.place_copies(&t.fds);
                    for (r, exported) in w.reads.iter().zip(&t.reads) {
                        r.import(exported); // what was read before the snapshot
                    }
                }
                let entry = Rc::new(Entry {
                    bytes: run.key.argv[1..].join("\n").into_bytes(),
                    pos: Cell::new(0),
                    held: Cell::new(take),
                    worker: w,
                    stat: purebin_posix::fd::new_anon_inode(purebin_posix::fd::S_IFIFO | 0o400),
                });
                w.fds.place(
                    3,
                    purebin_posix::fd::Open::new(entry.clone(), purebin_posix::fd::O_RDONLY),
                    false,
                );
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
                t.process.resume(set_up, start)
            }
            (Some(args), None) => {
                let argv: Vec<&str> = core::iter::once(self.name)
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
        *run.last.borrow_mut() = Execution::new(ExecutionState::Running, run.next_cause.take());
        w
    }
}

impl purebin_machine::subsystem::Subsystem for Tool {
    fn summary(&self) {
        purebin_machine::klog!(
            "  tool {}: ran {} times (at most {} at once), {} cache hits",
            self.name,
            self.runs(),
            self.most_at_once(),
            self.hits()
        );
        if self.snapshot_args.borrow().is_some() {
            let (taken, resumed) = self.snapshots();
            match &*self.refused.borrow() {
                Some(why) => purebin_machine::klog!(
                    "    snapshots: {taken} taken, {resumed} executions continued one; then none could be: {why}"
                ),
                None => purebin_machine::klog!(
                    "    snapshots: {taken} taken, {resumed} executions continued one"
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
        if let Some(w) = executing(process).filter(|w| core::ptr::eq(w.tool, self)) {
            w.finish(process);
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
    slots: Vec<&'static Slot>,
    /// Its image's reads, one set per mount point.
    reads: Vec<&'static Reads>,
    /// This execution's process and run (none between executions).
    execution: RefCell<Option<(&'static Process, &'static Run)>>,
    /// Its execution's descriptor 3 ([`Tool::snapshot`]).
    entry: RefCell<Option<Rc<Entry>>>,
}

/// A snapshot of an execution ([`Tool::snapshot`]): its process, copies of
/// its descriptors from 4 up, and what it had read (one set per input,
/// then the root's and own files', as a worker's reads).
struct Taken {
    process: purebin_machine::process::Snapshot,
    fds: Vec<(usize, Rc<purebin_posix::fd::Open>, bool)>,
    reads: Vec<Vec<u8>>,
}

/// Descriptor 3 of a tool's execution that continues a snapshot
/// ([`Tool::snapshot`]): its run's arguments, joined by newlines. Held
/// at the first read of the execution that takes the snapshot: the read
/// waits until it's taken.
struct Entry {
    bytes: Vec<u8>,
    pos: Cell<usize>,
    held: Cell<bool>,
    worker: &'static Worker,
    stat: purebin_posix::fd::Stat,
}

impl purebin_posix::fd::OpenFile for Entry {
    fn read(&self, buf: &mut [u8], _off: usize) -> Result<usize, purebin_machine::syscall::Errno> {
        if self.held.get() {
            purebin_machine::syscall::after_this_syscall(
                take_snapshot,
                self.worker as *const Worker as usize,
            );
            return Err(purebin_machine::syscall::Errno::EAGAIN);
        }
        let rest = &self.bytes[self.pos.get()..];
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.pos.set(self.pos.get() + n);
        Ok(n)
    }

    fn stat(&self) -> purebin_posix::fd::Stat {
        self.stat
    }

    fn readiness(&self) -> Option<u32> {
        Some(if self.held.get() {
            0
        } else {
            purebin_posix::fd::EPOLLIN
        })
    }
}

/// [`Tool::take_snapshot`], after the syscall that reached the point.
fn take_snapshot(worker: usize) {
    // SAFETY: a worker lives for the rest of the boot (leaked).
    let w: &'static Worker = unsafe { &*(worker as *const Worker) };
    w.tool.take_snapshot(w);
}

impl Worker {
    /// Its execution's `program` exited: it's stored (any exit is a
    /// result, an abort isn't: [`Engine::store`]), which ends the run's claim,
    /// and the run has its result at once (the image's next execution may
    /// start before the run is advanced again); the process is released
    /// once the kernel is idle. On the exit itself, whether or not anything
    /// still needs the run (one no evaluation uses any more).
    fn finish(&'static self, process: &'static Process) {
        let Some((_, run)) = self.end_execution() else {
            return;
        };
        let label = run.label();
        let ended = process.ended().expect("an exited execution");
        let terminal = run.last.borrow().terminal.clone();
        let (status, state) = match ended {
            Ended::Exited(status) => (status, ExecutionState::Exited(status)),
            Ended::Killed(signal) => (128 + signal, ExecutionState::Exited(128 + signal)),
            Ended::Aborted(why) => {
                purebin_machine::klog!("tool {}: `{label}` aborted: {why}", self.tool.name);
                (EXIT_ABORTED, ExecutionState::Aborted(why))
            }
        };
        // What it wrote, if it exited: its bytes shared (the tree keeps
        // them when the image's next execution empties its layer).
        let output = if let Ended::Exited(_) = ended {
            for path in self.files.deleted_inputs() {
                purebin_machine::klog!(
                    "tool {}: `{label}` deleted {path}: not in its output",
                    self.tool.name
                );
            }
            self.files.output_tree()
        } else {
            Tree::empty()
        };
        if let Err(e) = engine().store(&run.key, ended, &output, &self.reads, &terminal) {
            purebin_machine::klog!(
                "tool {}: storing `{label}` failed: errno {}",
                self.tool.name,
                e.0
            );
        }
        process.release_when_idle();
        run.last.borrow_mut().state = state;
        if ended == Ended::Aborted(purebin_posix::fs::INPUT_LOST) {
            run.again(self); // no result: it decides again once its input is made again
            return;
        }
        run.read(self.reads.iter().map(|r| r.export()).collect());
        run.ran(self, (status, output));
    }

    /// Its execution's process and run, now that it ends.
    fn end_execution(&self) -> Option<(&'static Process, &'static Run)> {
        let ended = self.execution.borrow_mut().take()?;
        if self
            .tool
            .taking
            .get()
            .is_some_and(|w| core::ptr::eq(w, self))
        {
            self.tool.taking.set(None); // it ended before the snapshot point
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
            Ended::Aborted(CANCELLED),
            &Tree::empty(),
            &self.reads,
            &[],
        ) {
            purebin_machine::klog!(
                "tool {}: ending a cancelled execution's claim failed: errno {}",
                self.tool.name,
                e.0
            );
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
