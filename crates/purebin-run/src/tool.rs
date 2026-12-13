//! Tools: chains of stages, and the workers that execute their runs.
//!
//! A [`Tool`] is a stage: the empty tool ([`Tool::new`]), or a stage made
//! from another by one of its methods, which adds one thing (a mount, a
//! syscall line, a label, a limit). A stage never changes once made, and
//! is made once per parent and value, so asking again gives the same one.
//!
//! What an execution's image depends on (its mount points, its syscall
//! lines, its environment, where its stdout goes, the arguments of a
//! snapshot) is its stage's [`Shape`]: stages that differ only in a
//! mount's input share one, with its program, its pooled images and its
//! snapshot.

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
use purebin_machine::{
    Ended, Kernel, KernelLocked, Process, Program, cores, hash, subsystem, syscall,
};
use purebin_posix::fd::{Fds, Open, OpenFile, Stat};
use purebin_posix::fs::{Files, Mounted, ReadSet, Reads, Tree, Var};
use purebin_posix::{fd, fs};

use super::engine::{RunKey, engine};
use super::execution::{Execution, State as ExecutionState};
use super::{In, Run, State};

/// How many tools the kernel has made ([`Tool::new`]), and how many
/// [`setup`](Tool::setup) stages: what tells shapes apart in the keys of
/// runs without a label.
static TOOLS_MADE: AtomicUsize = AtomicUsize::new(0);
static SETUPS_MADE: AtomicUsize = AtomicUsize::new(0);

/// Each process's worker, by process index (`Process::index`), while the
/// process executes a run.
static EXECUTING: KernelLocked<RefCell<Vec<Option<&'static Worker>>>> =
    KernelLocked::new(RefCell::new(Vec::new()));

fn executing(p: &Process) -> Option<&'static Worker> {
    EXECUTING.borrow().get(p.index()).copied().flatten()
}

/// True while a map's mapping runs ([`mapping`]).
static MAPPING: KernelLocked<Cell<bool>> = KernelLocked::new(Cell::new(false));

fn in_mapping() -> bool {
    MAPPING.get()
}

/// Runs a map's `mapping`: the runs it asks for are the map's to hold
/// (it holds its layers), not the harness's, which holds every run
/// it asks for itself for good ([`Tool::run`]).
#[doc(hidden)]
pub fn mapping<R>(mapping: impl FnOnce() -> R) -> R {
    let outer = MAPPING.replace(true);
    let r = mapping();
    MAPPING.set(outer);
    r
}

fn set_executing(p: &Process, worker: Option<&'static Worker>) {
    let mut all = EXECUTING.borrow_mut();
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
    /// What it points at now.
    fn parts(&self, each: &mut dyn FnMut(&'static dyn Var)) {
        each(self.0.get());
    }
}

/// The syscall lines a stage adds ([`Tool::new`], [`Tool::setup`]).
type Setup = dyn Fn(&'static Process, &'static Fds, &'static Files);

/// A stage of a tool ([module docs](self)): what it adds to the stage it's
/// made from, and what that resolves to along its chain. Lives for the
/// rest of the boot.
pub struct Tool {
    /// What its image depends on.
    pub(super) shape: &'static Shape,
    /// One per mount point of its shape, in that order: what its runs
    /// mount.
    pub(super) inputs: Vec<In>,
    /// Its labels, from the first stage on.
    labels: Vec<&'static str>,
    /// Every `setup` stage before it, the empty tool's included, has a
    /// label after it ([`identity`](Self::identity)).
    covered: bool,
    /// What reports and the dashboard call its runs.
    naming: Naming,
    /// The dashboard lists its runs after the others ([`Self::shown_last`]).
    pub(super) last: bool,
    /// After an aborted execution: the first wait and the longest (ms).
    pub(super) retry: (u64, u64),
    /// The stages on its chain that limit their executions
    /// ([`max_executions`](Self::max_executions)): its own limits.
    limits: Vec<&'static Tool>,
    /// For a stage that limits: how many it allows, and how many of the
    /// executions below it there are now.
    limit: Option<usize>,
    executing: Cell<usize>,
    /// Stages made from it, by what they add and the value's id.
    children: RefCell<BTreeMap<(String, usize), &'static Tool>>,
    /// Its runs by arguments, each made when first asked for.
    runs: RefCell<BTreeMap<Vec<String>, &'static Run>>,
    /// Its key's label ([`RunKey::identity`]), made once.
    identity: OnceCell<Option<&'static str>>,
}

/// How a tool's runs are named ([`Tool::named`], [`Tool::names_runs`]).
#[derive(Clone, Copy)]
enum Naming {
    Binary,
    Fixed(&'static str),
    ByArgs(fn(&[String]) -> String),
}

/// What an execution's image depends on ([module docs](self)): the chain
/// of its tool's stages without the mounts' inputs. Its own program keeps
/// the images, so each fits the next execution of its shape.
pub(super) struct Shape {
    /// The binary's file name: its runs' `argv[0]`, and what reports call
    /// it unless it's [`named`](Tool::named).
    pub(super) name: &'static str,
    /// The binary's path in an execution's view.
    pub(super) path: &'static str,
    /// Its mount points, `/` among them (if none was given, an empty tree
    /// mounted last), each with whether it is read-only.
    pub(super) points: Vec<(&'static str, bool)>,
    /// The empty tree at `/` if no stage mounted one.
    empty_root: Option<&'static dyn Var>,
    setups: Vec<&'static Setup>,
    env: &'static [&'static str],
    stdout_to: Option<&'static str>,
    /// Its processes' arguments if it snapshots ([`Tool::start`]).
    snapshot_args: Option<Vec<String>>,
    /// What tells it from the kernel's other shapes, for the keys of runs
    /// without a label: the tool's position, then each stage's addition.
    description: String,
    /// Made at its first execution.
    program: OnceCell<&'static Program>,
    /// Shapes made from it, by what they add.
    children: RefCell<BTreeMap<String, &'static Shape>>,
    /// The runs of its stages.
    runs: RefCell<Vec<&'static Run>>,
    most_at_once: Cell<u32>,
    workers: RefCell<Vec<&'static Worker>>,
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
}

/// What a new shape adds to the one it's made from.
enum Grows {
    Mount(&'static str, bool),
    Setup(&'static Setup, usize),
    Env(&'static [&'static str]),
    StdoutTo(&'static str),
    Start(Vec<String>),
}

impl Shape {
    fn grow(&'static self, grows: Grows) -> &'static Shape {
        let what = match &grows {
            Grows::Mount(at, ro) => alloc::format!("mount {at}{}", if *ro { " ro" } else { "" }),
            Grows::Setup(_, n) => alloc::format!("setup {n}"),
            Grows::Env(envp) => alloc::format!("env {}", envp.join("\0")),
            Grows::StdoutTo(path) => alloc::format!("stdout {path}"),
            Grows::Start(args) => alloc::format!("start {}", args.join("\0")),
        };
        if let Some(s) = self.children.borrow().get(&what) {
            return s;
        }
        let mut points: Vec<(&'static str, bool)> = self.mounted().to_vec();
        let mut setups = self.setups.clone();
        let (mut env, mut stdout_to) = (self.env, self.stdout_to);
        let mut snapshot_args = self.snapshot_args.clone();
        match grows {
            Grows::Mount(at, ro) => {
                assert!(
                    at.starts_with('/'),
                    "tool {}: mount point must be absolute: {at}",
                    self.name
                );
                assert!(
                    !points.iter().any(|(p, _)| *p == at),
                    "tool {}: {at} is mounted already",
                    self.name
                );
                assert!(!(at == "/" && ro), "tool {}: / can't be read-only", self.name);
                points.push((at, ro));
            }
            Grows::Setup(f, _) => setups.push(f),
            Grows::Env(envp) => env = envp,
            Grows::StdoutTo(path) => stdout_to = Some(path),
            Grows::Start(args) => snapshot_args = Some(args),
        }
        let s = Shape::leak(
            self.name,
            self.path,
            points,
            setups,
            env,
            stdout_to,
            snapshot_args,
            alloc::format!("{}\0{what}", self.description),
        );
        self.children.borrow_mut().insert(what, s);
        s
    }

    #[allow(clippy::too_many_arguments)]
    fn leak(
        name: &'static str,
        path: &'static str,
        mut points: Vec<(&'static str, bool)>,
        setups: Vec<&'static Setup>,
        env: &'static [&'static str],
        stdout_to: Option<&'static str>,
        snapshot_args: Option<Vec<String>>,
        description: String,
    ) -> &'static Shape {
        let empty_root = (!points.iter().any(|(at, _)| *at == "/")).then(|| {
            points.push(("/", false));
            Tree::empty().var()
        });
        let s: &'static Shape = Box::leak(Box::new(Shape {
            name,
            path,
            points,
            empty_root,
            setups,
            env,
            stdout_to,
            snapshot_args,
            description,
            program: OnceCell::new(),
            children: RefCell::default(),
            runs: RefCell::default(),
            most_at_once: Cell::new(0),
            workers: RefCell::default(),
            snapshot: RefCell::default(),
            taking: Cell::new(None),
            stopping: Cell::new(None),
            refused: RefCell::default(),
            snapshots: Cell::new((0, 0)),
        }));
        s
    }

    /// It and every shape made from it, in the order they were made.
    fn family(&'static self) -> Vec<&'static Shape> {
        let mut all = alloc::vec![self];
        let mut i = 0;
        while let Some(s) = all.get(i).copied() {
            all.extend(s.children.borrow().values().copied());
            i += 1;
        }
        all
    }

    /// Its mount points without the empty root.
    fn mounted(&self) -> &[(&'static str, bool)] {
        let n = self.points.len() - usize::from(self.empty_root.is_some());
        &self.points[..n]
    }

    /// Its program, made at its first use.
    fn program(&self) -> &'static Program {
        self.program.get_or_init(|| {
            let p = Program::at(self.name, self.path);
            p.set_environment(self.env);
            p
        })
    }

    /// Its key's part that tells it from other shapes (unlabelled runs).
    fn key(&self) -> u64 {
        let h = hash::sha256(self.description.as_bytes());
        u64::from_le_bytes(h[..8].try_into().expect("8 bytes"))
    }

    fn executing(&self) -> usize {
        self.workers
            .borrow()
            .iter()
            .filter(|w| w.execution.borrow().is_some())
            .count()
    }
}

impl Tool {
    /// The empty tool: the binary at `path` in each execution's files (in
    /// a mount, e.g. a store path or the tool's own tree), with `setup`
    /// giving its processes their syscall table. Reports call it by the
    /// path's last segment. The binary is read like any file, so it's in a
    /// run's reads. At setup.
    ///
    /// Each method makes a stage from it, with one thing added, and
    /// [`run`](Self::run) a run of a stage. Each execution is a process of
    /// its own with every mount of its stage's chain; without one at `/`,
    /// the root is an empty tree. An execution writes into its own layer,
    /// empty at its start. Its output is everything it wrote except under
    /// `/tmp`, its scratch space: a harness takes the part it needs
    /// (`run.output().at(dir)`) and can lay it over an input with
    /// [`Tree::overlay`].
    pub fn new(
        _k: &mut Kernel,
        path: &'static str,
        setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static,
    ) -> &'static Tool {
        crate::graph::graph();
        let name = path.rsplit('/').next().unwrap_or(path);
        // Made in setup (it takes the kernel), in the harness's order: the
        // same position at every boot of the same kernel.
        let position = TOOLS_MADE.fetch_add(1, Ordering::Relaxed);
        let setup: &'static Setup = Box::leak(Box::new(setup));
        let shape = Shape::leak(
            name,
            path,
            Vec::new(),
            alloc::vec![setup],
            &[],
            None,
            None,
            alloc::format!("tool {position} {path}"),
        );
        // Shapes are made at run time too (a map's mapping mounts an
        // item's input), when subsystems can't be added: the tool's
        // subsystem serves all of its shapes.
        subsystem::register_subsystem(Box::leak(Box::new(Shapes(shape))));
        Tool::leak(Tool {
            shape,
            inputs: shape.empty_root.map(In).into_iter().collect(),
            labels: Vec::new(),
            covered: false,
            naming: Naming::Binary,
            last: false,
            retry: (super::RETRY_FIRST_MS, super::RETRY_MAX_MS),
            limits: Vec::new(),
            limit: None,
            executing: Cell::new(0),
            children: RefCell::default(),
            runs: RefCell::default(),
            identity: OnceCell::new(),
        })
    }

    fn leak(t: Tool) -> &'static Tool {
        Box::leak(Box::new(t))
    }

    /// The stage made from it by what `what` names (with `id`, the
    /// value's), made by `make` the first time.
    fn child(
        &'static self,
        what: String,
        id: usize,
        make: impl FnOnce(&'static Tool) -> Tool,
    ) -> &'static Tool {
        if let Some(t) = self.children.borrow().get(&(what.clone(), id)) {
            return t;
        }
        let t = Tool::leak(make(self));
        self.children.borrow_mut().insert((what, id), t);
        t
    }

    /// A stage like this one, made from it, with `shape` instead, whose
    /// mount points are this one's and maybe `new`'s.
    fn with_shape(&'static self, shape: &'static Shape, new: Option<(&str, In)>) -> Tool {
        let inputs = shape
            .mounted()
            .iter()
            .map(|(at, _)| match new {
                Some((point, input)) if point == *at => input,
                _ => self.input_at(at).expect("an input per mount point"),
            })
            .chain(shape.empty_root.map(In))
            .collect();
        Tool {
            shape,
            inputs,
            labels: self.labels.clone(),
            covered: self.covered,
            naming: self.naming,
            last: self.last,
            retry: self.retry,
            limits: self.limits.clone(),
            limit: None,
            executing: Cell::new(0),
            children: RefCell::default(),
            runs: RefCell::default(),
            identity: OnceCell::new(),
        }
    }

    fn input_at(&self, at: &str) -> Option<In> {
        self.shape
            .mounted()
            .iter()
            .zip(&self.inputs)
            .find(|((p, _), _)| *p == at)
            .map(|(_, i)| *i)
    }

    /// Mounts `input` at `at` (absolute, not mounted already) in each of
    /// its executions: any variable (a tree, a store path, another run's
    /// output, a host directory). Writes go into the execution's layer.
    /// What an execution reads of it is in its run's reads.
    #[must_use]
    pub fn mount(&'static self, at: &'static str, input: impl Into<In>) -> &'static Tool {
        self.mount_as(at, input.into(), false)
    }

    /// As [`mount`](Self::mount), read-only: writes under `at` fail with
    /// `EROFS`, as on a read-only mount ([`Files::mount_read_only`]).
    /// E.g. its binary (`Tree::empty().file("/gen", GEN)` at `/bin`, the
    /// tool running `/bin/gen`).
    #[must_use]
    pub fn mount_read_only(&'static self, at: &'static str, input: impl Into<In>) -> &'static Tool {
        self.mount_as(at, input.into(), true)
    }

    fn mount_as(&'static self, at: &'static str, input: In, ro: bool) -> &'static Tool {
        let what = alloc::format!("mount {at} {ro}");
        self.child(what, input.id(), |me| {
            me.with_shape(me.shape.grow(Grows::Mount(at, ro)), Some((at, input)))
        })
    }

    /// Adds `setup`'s syscall lines (and subsystem instances) to its
    /// executions' processes, after those of the stages before it. A label
    /// ([`identity`](Self::identity)) before it doesn't cover them. Not in
    /// a map's mapping: a closure can't be compared, so each call makes a
    /// stage of its own.
    #[must_use]
    pub fn setup(
        &'static self,
        setup: impl Fn(&'static Process, &'static Fds, &'static Files) + 'static,
    ) -> &'static Tool {
        assert!(
            !in_mapping(),
            "tool {}: setup in a map's mapping (each would be a stage of its own)",
            self.shape.name
        );
        let n = SETUPS_MADE.fetch_add(1, Ordering::Relaxed);
        let setup: &'static Setup = Box::leak(Box::new(setup));
        self.child(alloc::format!("setup {n}"), 0, |me| {
            let mut t = me.with_shape(me.shape.grow(Grows::Setup(setup, n)), None);
            t.covered = false;
            t
        })
    }

    /// Its executions start with environment `envp` instead (part of a
    /// run's key).
    #[must_use]
    pub fn env(&'static self, envp: &'static [&'static str]) -> &'static Tool {
        self.child(alloc::format!("env {}", envp.join("\0")), 0, |me| {
            me.with_shape(me.shape.grow(Grows::Env(envp)), None)
        })
    }

    /// Sends an execution's stdout to the file at `path` (absolute, e.g.
    /// `/stdout`). Like any file it writes, it's part of the output, so
    /// what it prints is part of the run's result, also on a cache hit.
    #[must_use]
    pub fn stdout_to(&'static self, path: &'static str) -> &'static Tool {
        self.child(alloc::format!("stdout {path}"), 0, |me| {
            me.with_shape(me.shape.grow(Grows::StdoutTo(path)), None)
        })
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
    /// taken, the other runs of its shape wait for it
    /// ([`max_executions`](Self::max_executions) is one): those whose
    /// inputs held the last snapshot too.
    ///
    /// The result is the same as starting fresh, only faster: for programs
    /// whose long startup is the same for every run (Node loading a build
    /// tool). A process that wrote a file before that read, or holds a
    /// descriptor that can't be copied (only eventfds, epoll instances and
    /// pipes can), can't be snapshotted: every execution then starts fresh,
    /// and the summary says why. `args` belong to the tool, not to its
    /// runs' keys, like its setup ([`identity`](Self::identity)).
    #[must_use]
    pub fn start(&'static self, args: &[&str]) -> &'static Tool {
        let args: Vec<String> = args.iter().map(|a| String::from(*a)).collect();
        self.child(alloc::format!("start {}", args.join("\0")), 0, |me| {
            me.with_shape(me.shape.grow(Grows::Start(args)), None)
        })
    }

    /// Keys its runs' records by its labels instead of by the kernel image,
    /// so a record stands for other kernels and later boots: the action
    /// cache keeps such records across `xtask test`s, and a build step
    /// happens once. `label` stands for what read sets can't see of the
    /// stages before it: their syscall lines and how the library's
    /// handlers behave for them. (The architecture is in the key too: a
    /// kernel of another one has other binaries and other syscall
    /// numbers.) Change it when those change in a way that matters. Mounts
    /// are in the read sets. The key holds every label on the chain; a
    /// [`setup`](Self::setup) after the last one leaves its lines
    /// uncovered, and its runs are keyed by the kernel image.
    #[must_use]
    pub fn identity(&'static self, label: &'static str) -> &'static Tool {
        self.child(alloc::format!("identity {label}"), 0, |me| {
            let mut t = me.with_shape(me.shape, None);
            t.labels.push(label);
            t.covered = true;
            t
        })
    }

    /// What reports and the dashboard call its runs, instead of its
    /// binary's file name (`node`): `cspell`. Not part of its runs' keys.
    #[must_use]
    pub fn named(&'static self, name: &'static str) -> &'static Tool {
        self.child(alloc::format!("named {name}"), 0, |me| {
            let mut t = me.with_shape(me.shape, None);
            t.naming = Naming::Fixed(name);
            t
        })
    }

    /// Names each of its runs from its arguments (`argv`, the binary's
    /// name first), for a tool whose runs do different things: Node's
    /// name the script they run (`purebin_node::Node::script_name`). Not
    /// part of their keys.
    #[must_use]
    pub fn names_runs(&'static self, name: fn(&[String]) -> String) -> &'static Tool {
        self.child(String::from("names runs"), name as usize, |me| {
            let mut t = me.with_shape(me.shape, None);
            t.naming = Naming::ByArgs(name);
            t
        })
    }

    /// The dashboard lists its runs after every other entry, for a tool
    /// that serves the others (a fetcher): needed by much, it would come
    /// first in the goals' order, yet says least of what they do.
    #[must_use]
    pub fn shown_last(&'static self) -> &'static Tool {
        self.child(String::from("shown last"), 0, |me| {
            let mut t = me.with_shape(me.shape, None);
            t.last = true;
            t
        })
    }

    /// After the kernel aborts an execution (it couldn't give it an input),
    /// the run executes again `first_ms` later; the wait doubles with each
    /// abort in a row, up to `max_ms`. Defaults:
    /// [`RETRY_FIRST_MS`](super::RETRY_FIRST_MS),
    /// [`RETRY_MAX_MS`](super::RETRY_MAX_MS).
    #[must_use]
    pub fn retry_backoff(&'static self, first_ms: u64, max_ms: u64) -> &'static Tool {
        assert!(
            first_ms > 0 && first_ms <= max_ms,
            "tool {}: retry backoff of {first_ms} ms up to {max_ms} ms",
            self.shape.name
        );
        self.child(alloc::format!("retry {first_ms} {max_ms}"), 0, |me| {
            let mut t = me.with_shape(me.shape, None);
            t.retry = (first_ms, max_ms);
            t
        })
    }

    /// At most `n` executions at once of the stages below this one; a run
    /// that must execute waits for room. Without a limit on its chain, a
    /// shape's executions are limited to the number of cores: each takes
    /// its memory (Node's, a dozen threads), and more than keep the cores
    /// busy gain nothing. Raise it for a tool whose executions mostly
    /// wait (sleep, the network) or never end (servers), or whose
    /// executions wait on one another as they run (a server and its
    /// clients): with fewer slots than servers, the clients would never
    /// start. Two calls are two stages, each with its own `n`.
    #[must_use]
    pub fn max_executions(&'static self, n: usize) -> &'static Tool {
        assert!(n > 0, "tool {}: at least one execution at once", self.shape.name);
        self.child(alloc::format!("max {n}"), 0, |me| {
            let mut t = me.with_shape(me.shape, None);
            t.limit = Some(n);
            t
        })
    }

    /// Room for another execution of its runs: under every limit on its
    /// chain (or its shape's default), and no snapshot of its shape on
    /// its way. While an execution goes to the snapshot point
    /// ([`start`](Self::start)), the others wait for it: started beside
    /// it, each would start fresh, taking the program's startup again on a
    /// core of its own.
    pub(super) fn has_room(&self) -> bool {
        let under = if self.limits.is_empty() && self.limit.is_none() {
            self.shape.executing() < cores::count()
        } else {
            self.limit_chain()
                .all(|l| l.executing.get() < l.limit.expect("a limit"))
        };
        under && self.shape.taking.get().is_none()
    }

    /// The limiting stages on its chain, itself included.
    fn limit_chain(&self) -> impl Iterator<Item = &Tool> {
        self.limits
            .iter()
            .map(|l| &**l)
            .chain(self.limit.is_some().then_some(self))
    }

    /// What reports call it: its [`named`](Self::named) name, else its
    /// binary's file name.
    pub fn shown_name(&self) -> &'static str {
        match self.naming {
            Naming::Fixed(name) => name,
            Naming::Binary | Naming::ByArgs(_) => self.shape.name,
        }
    }

    /// What reports call its run with arguments `argv`.
    pub(super) fn run_name(&self, argv: &[String]) -> String {
        match self.naming {
            Naming::ByArgs(name) => name(argv),
            Naming::Binary | Naming::Fixed(_) => String::from(self.shown_name()),
        }
    }

    /// Its program: what its processes are (e.g. to decide their
    /// `execve`s: [`Processes::adopt`](purebin_posix::spawn::Processes::adopt)).
    pub fn program(&self) -> &'static Program {
        self.shape.program()
    }

    /// It and every stage made from it, each once.
    fn below(&'static self) -> Vec<&'static Tool> {
        let mut all = alloc::vec![self];
        let mut i = 0;
        while i < all.len() {
            all.extend(all[i].children.borrow().values().copied());
            i += 1;
        }
        all
    }

    /// The shapes of the stages below it (itself included), each once.
    fn shapes_below(&'static self) -> Vec<&'static Shape> {
        let mut shapes: Vec<&'static Shape> = Vec::new();
        for t in self.below() {
            if !shapes.iter().any(|s| ptr::eq(*s, t.shape)) {
                shapes.push(t.shape);
            }
        }
        shapes
    }

    /// How often its runs and those of the stages below it executed (cache
    /// misses).
    pub fn runs(&'static self) -> u32 {
        self.below()
            .iter()
            .flat_map(|t| t.runs.borrow().values().copied().collect::<Vec<_>>())
            .map(|r| r.executions())
            .sum()
    }

    /// How often a stored execution was the result of its runs and those
    /// of the stages below it.
    pub fn hits(&'static self) -> u32 {
        self.below()
            .iter()
            .flat_map(|t| t.runs.borrow().values().copied().collect::<Vec<_>>())
            .map(|r| r.hits())
            .sum()
    }

    /// The most executions at once of a shape below it.
    pub fn most_at_once(&'static self) -> u32 {
        self.shapes_below()
            .iter()
            .map(|s| s.most_at_once.get())
            .max()
            .unwrap_or(0)
    }

    /// How many snapshots were taken ([`start`](Self::start)), and how
    /// many executions continued one, below it.
    pub fn snapshots(&'static self) -> (u32, u32) {
        self.shapes_below()
            .iter()
            .map(|s| s.snapshots.get())
            .fold((0, 0), |(a, b), (c, d)| (a + c, b + d))
    }

    /// Its runs' key's label: every label on its chain, if they cover its
    /// syscall lines ([`identity`](Self::identity)).
    fn key_identity(&self) -> Option<&'static str> {
        *self.identity.get_or_init(|| {
            if self.labels.is_empty() {
                return None;
            }
            if !self.covered {
                purebin_machine::klog!(
                    "tool {}: a setup after its last identity ({}): \
                     its runs are keyed by the kernel image",
                    self.shown_name(),
                    self.labels.last().expect("a label")
                );
                return None;
            }
            Some(String::leak(self.labels.join("\0")))
        })
    }

    /// Its run with arguments `args`, made on the first ask and the same
    /// one after. Asked for by the harness, it keeps its result for good;
    /// asked for by a map's mapping ([`mapping`]), only while something
    /// holds it ([`Hold`](purebin_posix::fs::Hold)). `argv[0]` is the
    /// binary's file name, as a shell gives it: run a multi-call binary
    /// through a link with the name it needs. Mount the run, or give it to
    /// another run, to use its output; as an exit code it's its status.
    pub fn run(&'static self, args: &[&str]) -> &'static Run {
        let argv: Vec<String> = iter::once(self.shape.name)
            .chain(args.iter().copied())
            .map(String::from)
            .collect();
        let found = self.runs.borrow().get(&argv).copied();
        if let Some(run) = found {
            if !in_mapping() {
                run.pin();
            }
            return run;
        }
        let key = RunKey {
            tool: self.shape.key(),
            argv: argv.clone(),
            env: self.shape.env,
            points: &self.shape.points,
            identity: self.key_identity(),
        };
        let n = self.inputs.len();
        let run: &'static Run = Box::leak(Box::new(Run {
            tool: self,
            inputs: self.inputs.clone(),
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
            read: RefCell::new(alloc::vec![None; n]),
            started_with: RefCell::default(),
            started_ms: Cell::new(0),
        }));
        let _ = run.me.set(run);
        self.runs.borrow_mut().insert(argv, run);
        self.shape.runs.borrow_mut().push(run);
        if !in_mapping() {
            run.pin();
        }
        run
    }

    /// Starts an execution of `run` (one of its own): a fresh process, or
    /// a clone of its shape's snapshot if that holds.
    pub(super) fn spawn(&'static self, run: &'static Run) -> &'static Worker {
        let shape = self.shape;
        let w = shape.spawn(run, &self.inputs);
        for l in self.limit_chain() {
            l.executing.set(l.executing.get() + 1);
        }
        w
    }
}

impl Shape {
    /// True if what snapshot `t` read holds in `inputs` (one per mount
    /// point). The answer is kept for the trees it was found in, while
    /// their contents are here: the runs of a map continue the snapshot
    /// on the same trees, and checking its reads (hundreds of paths for
    /// Node) would take longer than the copy.
    fn holds(&self, t: &Taken, inputs: &[In]) -> bool {
        if inputs.len() != t.reads.len() {
            return false;
        }
        let trees: Vec<Tree> = inputs.iter().map(|i| i.var().tree()).collect();
        if let Some((seen, holds)) = &*t.held.borrow()
            && seen.len() == trees.len()
            && seen.iter().zip(&trees).all(|(a, b)| a.is(b))
        {
            return *holds;
        }
        let holds = inputs.iter().zip(&t.reads).all(|(i, r)| r.holds_in(i.var()));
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
    /// and the shape's idle asks again.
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
                purebin_machine::klog!("tool {}: no snapshot: {why}", run.tool.shown_name());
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

    /// Starts an execution of `run` on `inputs` (one per mount point): a
    /// fresh process, or a clone of the snapshot if it holds.
    fn spawn(&'static self, run: &'static Run, inputs: &[In]) -> &'static Worker {
        let program = self.program();
        let set_up = |p: &'static Process| {
            let fds = Fds::new(p);
            let points = &self.points;
            let slots: Vec<&'static Slot> = inputs.iter().map(|i| Slot::new(*i)).collect();
            // Slots, bound to the run's trees at each start: inputs can't
            // change under an execution.
            let root = points.iter().position(|(at, _)| *at == "/").expect("a root");
            let files = Files::new(fds, Mounted::Var(slots[root]));
            for (i, ((at, ro), slot)) in points.iter().zip(&slots).enumerate() {
                if i == root {
                    continue;
                }
                if *ro {
                    files.mount_read_only(at, Mounted::Var(*slot));
                } else {
                    files.mount(at, Mounted::Var(*slot));
                }
            }
            // One set per mount point, in order: `Files` lists the root's
            // first, then the others as mounted.
            let mut reads = files.inputs();
            let root_reads = reads.remove(0);
            reads.insert(root, root_reads);
            if let Some(path) = self.stdout_to {
                fds.stdout(Open::new(files.appender(path), fd::O_WRONLY));
            }
            for setup in &self.setups {
                setup(p, fds, files);
            }
            assert!(
                files.inputs().len() == reads.len(),
                "tool {}: its setup mounted an input: mount it on the tool \
                 (its reads must be in its runs' keys)",
                self.name
            );
            let worker: &'static Worker = Box::leak(Box::new(Worker {
                shape: self,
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
        let snapshot_args = self.snapshot_args.clone();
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
        let process = match (&snapshot_args, resume) {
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
        *w.execution.borrow_mut() = Some((process, run));
        set_executing(process, Some(w));
        self.most_at_once
            .set(self.most_at_once.get().max(self.executing() as u32));
        let mut last = Execution::new(ExecutionState::Running, run.next_cause.take());
        last.started_ms = Some(run.started_ms.get());
        *run.last.borrow_mut() = last;
        w
    }

    /// What the syscall summary calls it: its runs' name if they share
    /// one, else the first's and how many others there are.
    fn summary_name(&self) -> String {
        let runs = self.runs.borrow();
        let mut names: Vec<String> = runs.iter().map(|r| r.tool.run_name(&r.key.argv)).collect();
        names.sort();
        names.dedup();
        match &names[..] {
            [] => String::from(self.name),
            [one] => one.clone(),
            [first, rest @ ..] => alloc::format!("{first} and {} others", rest.len()),
        }
    }
}

/// A tool's shapes, as one subsystem: its empty tool's and every shape
/// made from it.
struct Shapes(&'static Shape);

impl Subsystem for Shapes {
    fn idle(&self) -> bool {
        let mut acted = false;
        for s in self.0.family() {
            acted |= s.idle();
        }
        acted
    }

    fn summary(&self) {
        for s in self.0.family() {
            s.summary();
        }
    }

    fn keeps_alive(&self) -> bool {
        self.0.family().iter().any(|s| s.keeps_alive())
    }

    /// A worker's process exited: its execution is stored (`Worker::finish`).
    fn process_exited(&self, process: &'static Process) {
        let mine = |w: &&'static Worker| self.0.family().iter().any(|s| ptr::eq(*s, w.shape));
        if let Some(w) = executing(process).filter(mine) {
            w.finish(process);
        }
    }
}

impl Shape {
    /// A snapshot waiting for its process's threads to leave other cores
    /// is taken once they have.
    fn idle(&'static self) -> bool {
        let Some(w) = self.stopping.get() else {
            return false;
        };
        w.shape.take_snapshot(w);
        self.stopping.get().is_none()
    }

    fn summary(&self) {
        let runs = self.runs.borrow();
        if runs.is_empty() {
            return;
        }
        let executions: u32 = runs.iter().map(|r| r.executions()).sum();
        let hits: u32 = runs.iter().map(|r| r.hits()).sum();
        drop(runs);
        purebin_machine::klog!(
            "tool {}: ran {executions} times (at most {} at once), {hits} cache hits",
            self.summary_name(),
            self.most_at_once.get(),
        );
        if self.snapshot_args.is_some() {
            let (taken, resumed) = self.snapshots.get();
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
        self.runs.borrow().iter().any(|r| r.aborted())
    }
}

/// Executes runs of a shape one at a time, in one image of its program
/// (`Program::spawn` reuses images with their descriptors, files and
/// slots). As a node it holds the engine's claim for the run it executes,
/// and it's ready between executions.
pub(super) struct Worker {
    shape: &'static Shape,
    fds: &'static Fds,
    files: &'static Files,
    slots: Vec<&'static Slot>,
    /// One read set per mount point.
    reads: Vec<&'static Reads>,
    /// The current execution's process and run.
    execution: RefCell<Option<(&'static Process, &'static Run)>>,
    /// Its execution's descriptor 3 ([`Tool::start`]).
    entry: RefCell<Option<Rc<Entry>>>,
}

/// A snapshot of an execution ([`Tool::start`]): its process, stopped,
/// the worker whose image it keeps (its descriptors from 4 up are each
/// clone's), and what it had read (one set per mount point, as a
/// worker's reads).
struct Taken {
    stopped: Stopped,
    worker: &'static Worker,
    reads: Vec<ReadSet>,
    /// The trees its reads were last checked in, all here, and whether
    /// they held ([`Shape::holds`]).
    held: RefCell<Option<(Vec<Tree>, bool)>>,
}

/// Descriptor 3 of a snapshotting tool's execution ([`Tool::start`]):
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

/// [`Shape::take_snapshot`], after the syscall that reached the point.
fn take_snapshot(worker: usize) {
    // SAFETY: a worker lives for the rest of the boot (leaked).
    let w: &'static Worker = unsafe { &*(worker as *const Worker) };
    w.shape.take_snapshot(w);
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
        if self.shape.taking.get().is_some_and(|w| ptr::eq(w, self)) {
            self.shape.taking.set(None); // it ended before the snapshot point
        }
        if self.shape.stopping.get().is_some_and(|w| ptr::eq(w, self)) {
            self.shape.stopping.set(None);
        }
        for l in ended.1.tool.limit_chain() {
            l.executing.set(l.executing.get() - 1);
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
                self.shape.name,
                e.0
            );
        }
        program.abort(CANCELLED, true);
        program.release_when_idle();
    }
}

const CANCELLED: &str = "cancelled: an input it read changed";

/// Ready while another execution of its runs may start: an input of its
/// runs waiting to execute. An execution ending makes room, not the
/// graph.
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
