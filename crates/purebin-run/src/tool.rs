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
//! mount's input share one, with its program and its pooled images. A
//! stage made by [`Tool::start`] has a startup, a [`Run`] of its own
//! that its runs wait for and are clones of.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::sync::atomic::{AtomicUsize, Ordering};
use core::{iter, ptr};

use purebin_graph::{Node, Step};
use purebin_machine::Failure;
use purebin_machine::process::{NotStopped, Stopped};
use purebin_machine::subsystem::Subsystem;
use purebin_machine::syscall::Errno;
use purebin_machine::{
    Ended, Kernel, KernelLocked, Process, Program, cores, hash, subsystem, syscall,
};
use purebin_posix::fd::{Fds, Open, OpenFile, Stat};
use purebin_posix::fs::{Files, Mounted, ReadSet, Reads, Tree, Var};
use purebin_posix::{fd, fs};

use super::engine::{StageKey, engine};
use super::execution::{Execution, State as ExecutionState};
use super::{In, Run, State, Value};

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

/// At most `most` executions at once of the stages under it
/// ([`Tool::max_executions`]).
struct Limit {
    most: usize,
    executing: Cell<usize>,
}

/// A stage of a tool ([module docs](self)): what it adds to the stage it's
/// made from, and what that resolves to along its chain. Lives for the
/// rest of the boot.
pub struct Tool {
    /// What its image depends on.
    pub(super) shape: &'static Shape,
    /// One per mount point of its shape, in that order: what its runs
    /// mount.
    pub(super) inputs: Vec<In>,
    /// The values its runs depend on ([`depends_on`](Self::depends_on)).
    pub(super) values: Vec<&'static dyn Value>,
    /// Its labels, from the first stage on.
    labels: Vec<&'static str>,
    /// Every `setup` stage before it, the empty tool's included, has a
    /// label after it ([`identity`](Self::identity)).
    covered: bool,
    /// How many of its mounts, the first ones, a label covers
    /// ([`mounts_identity`](Self::mounts_identity)).
    mounts_covered: usize,
    /// What reports and the dashboard call its runs.
    naming: Naming,
    /// The dashboard lists its runs after the others ([`Self::shown_last`]).
    pub(super) last: bool,
    /// After an aborted execution: the first wait and the longest (ms),
    /// and how many retries.
    pub(super) retry: (u64, u64, u32),
    /// The limits its executions are under: those set on its chain
    /// ([`max_executions`](Self::max_executions)), each shared by every
    /// stage made from the one that set it.
    limits: Vec<&'static Limit>,
    /// Stages made from it, by what they add and the value's id.
    children: RefCell<BTreeMap<(String, usize), &'static Tool>>,
    /// Its runs by arguments, each made when first asked for.
    runs: RefCell<BTreeMap<Vec<String>, &'static Run>>,
    /// Its runs' keys' part, made once.
    key: OnceCell<&'static StageKey>,
    /// The startup of the [`start`](Self::start) stage on its chain, if
    /// any: its runs are clones of it.
    startup: Cell<Option<&'static Run>>,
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
    /// The startups of its stages ([`Tool::start`]).
    startups: RefCell<Vec<&'static Run>>,
    /// How long its startups' executions took (ms), all together.
    startup_ms: Cell<u64>,
    /// Snapshots its startups took, and executions that continued one.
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
        let started = snapshot_args.is_some();
        let after_start = |what: &str| {
            assert!(
                !started,
                "tool {}: {what} after start (its startup has its own already)",
                self.name
            );
        };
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
                if at == "/" {
                    after_start("a root");
                }
                points.push((at, ro));
            }
            Grows::Setup(f, _) => {
                after_start("setup");
                setups.push(f)
            }
            Grows::Env(envp) => {
                after_start("env");
                env = envp
            }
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
            startups: RefCell::default(),
            startup_ms: Cell::new(0),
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
            values: Vec::new(),
            labels: Vec::new(),
            covered: false,
            mounts_covered: 0,
            naming: Naming::Binary,
            last: false,
            retry: (super::RETRY_FIRST_MS, super::RETRY_MAX_MS, super::RETRIES),
            limits: Vec::new(),
            children: RefCell::default(),
            runs: RefCell::default(),
            key: OnceCell::new(),
            startup: Cell::new(None),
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
            values: self.values.clone(),
            labels: self.labels.clone(),
            covered: self.covered,
            mounts_covered: self.mounts_covered,
            naming: self.naming,
            last: self.last,
            retry: self.retry,
            limits: self.limits.clone(),
            children: RefCell::default(),
            runs: RefCell::default(),
            key: OnceCell::new(),
            startup: Cell::new(self.startup.get()),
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

    /// Its runs depend on `value` too, which isn't a file
    /// ([`Value`]): the state of the world, what a server answers. The
    /// program doesn't see it. Its runs are for the value as it is,
    /// whatever they read: when it changes, they are decided again, and an
    /// execution in flight is cancelled. They execute only while it's
    /// ready.
    #[must_use]
    pub fn depends_on(&'static self, value: &'static dyn Value) -> &'static Tool {
        let id = value as *const dyn Value as *const () as usize;
        self.child(String::from("depends on"), id, |me| {
            let mut t = me.with_shape(me.shape, None);
            t.values.push(value);
            t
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

    /// Its runs continue a startup instead of starting the program each
    /// time. The startup is a run of this stage of its own, with `args` as
    /// its process's arguments, executed to its first read of descriptor 3
    /// and stopped there for good ([`Process::stop`]), with its memory,
    /// threads, descriptors and what it read so far. It executes once a
    /// run below needs to, and again when what it read changes; a run
    /// waits for it. Its runs hold it while they're held: with the last
    /// one let go of (a map's item gone), so is its process. Each execution
    /// is then a clone of it going on from there
    /// ([`Stopped::clone_running`]), its descriptor 3 reading its run's
    /// arguments joined by newlines, then end of file. Each clone begins
    /// with what the startup wrote and deleted (a copy of its file layer,
    /// bytes shared until written), so its output has the startup's files
    /// too. A startup that exits before that read is stopped at its exit
    /// instead ([`Process::hold_exit`]): each clone runs that exit, so each
    /// run ends with its status and the startup's files, as a fresh
    /// execution would, since the runs differ only in descriptor 3. One that
    /// crashes first is aborted: its runs are behind that failure.
    ///
    /// The result is the same as starting fresh, only faster: for programs
    /// whose long startup is the same for every run (Node loading a build
    /// tool). A startup that holds a descriptor that can't be copied (only
    /// eventfds, epoll instances and pipes can; not an open file) is aborted,
    /// and the summary says why; so is one the kernel aborts. Its runs are
    /// then behind that failure, until what it read changes (or, for an
    /// abort to be retried, until its retry). Stages below it may mount
    /// more (mounted in each clone), but not add syscall lines, an
    /// environment or a root: the startup has its own. `args` belong to
    /// the tool, not to its runs' keys, like its setup
    /// ([`identity`](Self::identity)).
    ///
    /// A `start` below another makes a startup that continues the one
    /// above, as a run would: its descriptor 3 reads `args` (joined by
    /// newlines), and its next read stops it. Its runs read theirs from
    /// there, then end of file: a chain of reads, one per level, each
    /// snapshot shared by every level below it (a build tool loaded once,
    /// a configuration per project).
    #[must_use]
    pub fn start(&'static self, args: &[&str]) -> &'static Tool {
        let args: Vec<String> = args.iter().map(|a| String::from(*a)).collect();
        let t = self.child(alloc::format!("start {}", args.join("\0")), 0, |me| {
            me.with_shape(me.shape.grow(Grows::Start(args)), None)
        });
        if t.startup.get().is_none_or(|s| !ptr::eq(s.tool, t)) {
            let args = t.shape.snapshot_args.iter().flatten().map(String::as_str);
            let argv = iter::once(t.shape.name).chain(args).map(String::from);
            t.startup.set(Some(t.leak_run(argv.collect(), true)));
        }
        t
    }

    /// Keys its runs' records by its labels instead of by the kernel image,
    /// so a record stands for other kernels and later boots: the action
    /// cache keeps such records across `xtask test`s, and a build step
    /// happens once. `label` stands for what read sets can't see of the
    /// stages before it: their syscall lines and how the library's
    /// handlers behave for them. (The architecture is in the key too: a
    /// kernel of another one has other binaries and other syscall
    /// numbers; unless a [`mounts_identity`](Self::mounts_identity)
    /// promises the same output on all.) Change it when those change in a
    /// way that matters. Mounts are in the read sets. The key holds every
    /// label on the chain; a [`setup`](Self::setup) after the last one
    /// leaves its lines uncovered, and its runs are keyed by the kernel
    /// image.
    #[must_use]
    pub fn identity(&'static self, label: &'static str) -> &'static Tool {
        self.child(alloc::format!("identity {label}"), 0, |me| {
            let mut t = me.with_shape(me.shape, None);
            t.labels.push(label);
            t.covered = true;
            t
        })
    }

    /// Keys its runs' records by `label` instead of by what they read of
    /// the mounts before it, and by no architecture: `label` stands for
    /// those mounts, the tool's implementation (its binary, its libraries,
    /// a bundler's package), and their records are shared by the kernels
    /// of every architecture. Only under an [`identity`](Self::identity)
    /// that covers the syscall lines (else the kernel image keys them, and
    /// every read is in the key).
    ///
    /// It promises that the tool's output depends on nothing of those
    /// mounts but what `label` names, and is the same on every
    /// architecture: true of a bundler, not of a native compiler or of
    /// anything that prints `uname -m`. Mount what a run works on (the
    /// project's files, its config, a lockfile) after it: an edit of a
    /// file mounted before it never reaches the key, and a run answered
    /// from the cache keeps the result its label was recorded with. Change
    /// `label` when those mounts change in a way that matters. Deciding a
    /// run needs nothing of them: an answer from the cache fetches,
    /// starts and sets up nothing of the tool. Within a boot, a run whose
    /// covered mounts change keeps its result too; one that executes uses
    /// them as they are.
    #[must_use]
    pub fn mounts_identity(&'static self, label: &'static str) -> &'static Tool {
        self.child(alloc::format!("mounts identity {label}"), 0, |me| {
            let mut t = me.with_shape(me.shape, None);
            t.labels.push(String::leak(alloc::format!("mounts {label}")));
            t.mounts_covered = me.shape.mounted().len();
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
    /// the run executes again `first_ms` later, at most `retries` times in
    /// a row; the wait doubles with each abort, up to `max_ms`. Meanwhile
    /// a wait for the run goes on; after the last retry the abort is its
    /// result (104). Defaults: [`RETRY_FIRST_MS`](super::RETRY_FIRST_MS),
    /// [`RETRY_MAX_MS`](super::RETRY_MAX_MS), [`RETRIES`](super::RETRIES).
    #[must_use]
    pub fn retry_backoff(&'static self, first_ms: u64, max_ms: u64, retries: u32) -> &'static Tool {
        assert!(
            first_ms > 0 && first_ms <= max_ms,
            "tool {}: retry backoff of {first_ms} ms up to {max_ms} ms",
            self.shape.name
        );
        self.child(alloc::format!("retry {first_ms} {max_ms} {retries}"), 0, |me| {
            let mut t = me.with_shape(me.shape, None);
            t.retry = (first_ms, max_ms, retries);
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
    ///
    /// Executions waiting for a file that another run makes again don't
    /// block it: what that run needs may execute in their places.
    #[must_use]
    pub fn max_executions(&'static self, n: usize) -> &'static Tool {
        assert!(n > 0, "tool {}: at least one execution at once", self.shape.name);
        self.child(alloc::format!("max {n}"), 0, |me| {
            let mut t = me.with_shape(me.shape, None);
            let limit = Limit { most: n, executing: Cell::new(0) };
            t.limits.push(Box::leak(Box::new(limit)));
            t
        })
    }

    /// Room for another execution of its runs: under every limit on its
    /// chain, or its shape's default (one per core).
    pub(super) fn has_room(&self) -> bool {
        if self.limits.is_empty() {
            self.shape.executing() < cores::count()
        } else {
            self.limits.iter().all(|l| l.executing.get() < l.most)
        }
    }

    /// [`has_room`](Self::has_room), if its executions that wait for an
    /// input's contents gave up their place.
    pub(super) fn has_room_beside_waiting(&self) -> bool {
        let waiting = |within: &dyn Fn(&Worker, &'static Run) -> bool| {
            let mut n = 0;
            for s in self.shape.family() {
                for w in s.workers.borrow().iter() {
                    if let Some((p, run)) = *w.execution.borrow()
                        && within(w, run)
                        && fs::waits_for_contents(p)
                    {
                        n += 1;
                    }
                }
            }
            n
        };
        if self.limits.is_empty() {
            let here = waiting(&|w, _| ptr::eq(w.shape, self.shape));
            self.shape.executing() - here < cores::count()
        } else {
            self.limits.iter().all(|l| {
                let under = waiting(&|_, run| run.tool.limits.iter().any(|m| ptr::eq(*m, *l)));
                l.executing.get() - under < l.most
            })
        }
    }

    /// The startup its runs wait for and are clones of
    /// ([`start`](Self::start)), if any.
    pub(super) fn startup(&self) -> Option<&'static Run> {
        self.startup.get()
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

    /// Its runs' keys' part: its shape, environment and mount points, and
    /// its labels if they cover its syscall lines
    /// ([`identity`](Self::identity)).
    fn stage_key(&self) -> &'static StageKey {
        self.key.get_or_init(|| {
            let identity = self.key_identity();
            Box::leak(Box::new(StageKey {
                tool: self.shape.key(),
                env: self.shape.env,
                points: &self.shape.points,
                identity,
                covered: if identity.is_some() { self.mounts_covered } else { 0 },
            }))
        })
    }

    /// Every label on its chain, if they cover its syscall lines.
    fn key_identity(&self) -> Option<&'static str> {
        if self.labels.is_empty() {
            return None;
        }
        if !self.covered {
            purebin_machine::klog!(
                "tool {}: a setup no identity covers (its last label: {}): \
                 its runs are keyed by the kernel image and every read",
                self.shown_name(),
                self.labels.last().expect("a label")
            );
            return None;
        }
        Some(String::leak(self.labels.join("\0")))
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
        let run = self.leak_run(argv.clone(), false);
        self.runs.borrow_mut().insert(argv, run);
        if !in_mapping() {
            run.pin();
        }
        run
    }

    /// A new run of it with `argv`; for a startup (`stops`), its own.
    fn leak_run(&'static self, argv: Vec<String>, stops: bool) -> &'static Run {
        let n = self.inputs.len();
        let run: &'static Run = Box::leak(Box::new(Run {
            tool: self,
            stage: self.stage_key(),
            argv,
            stops,
            // A startup is made before its stage's startup is set to it:
            // this is the one above it.
            continues: self.startup(),
            stopping: Cell::new(None),
            state: RefCell::new(State::Asking),
            seen: RefCell::new(None),
            kept_ready: purebin_graph::Kept::new(),
            kept_failed: purebin_graph::Kept::new(),
            holds: Cell::new(0),
            inputs_held: RefCell::default(),
            pinned: Cell::new(false),
            me: OnceCell::new(),
            output: OnceCell::new(),
            binary: OnceCell::new(),
            binary_found: Cell::new(false),
            contents: OnceCell::new(),
            executions: Cell::new(0),
            cancels: Cell::new(0),
            next_cause: RefCell::default(),
            aborts: Cell::new(0),
            hits: Cell::new(0),
            deciding_again: Cell::new(false),
            goods: Cell::new(0),
            good: RefCell::new(Tree::empty()),
            making_again: RefCell::default(),
            making_again_node: OnceCell::new(),
            last: RefCell::new(Execution::new(ExecutionState::Waiting, None)),
            read: RefCell::new(alloc::vec![None; n]),
            started_with: RefCell::default(),
            started_ms: Cell::new(0),
        }));
        let _ = run.me.set(run);
        if stops {
            self.shape.startups.borrow_mut().push(run);
        } else {
            self.shape.runs.borrow_mut().push(run);
        }
        run
    }

    /// Starts an execution of `run` (one of its own, or its startup): a
    /// fresh process, or a clone of its startup.
    pub(super) fn spawn(&'static self, run: &'static Run) -> &'static Worker {
        let w = self.shape.spawn(run, &self.inputs);
        for l in &self.limits {
            l.executing.set(l.executing.get() + 1);
        }
        w
    }
}

impl Shape {
    /// Makes the worker of a new image of its program, for `p`: its
    /// descriptors, its files with a slot per mount point (pointed at
    /// `inputs`, then at each execution's), its read sets, its setup's
    /// syscall lines.
    fn set_up(&'static self, p: &'static Process, inputs: &[In]) {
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
        }));
        // Terminal output goes to the run being executed.
        fds.echo(move |bytes| {
            if let Some((_, run)) = *worker.execution.borrow() {
                run.wrote(bytes);
            }
        });
        self.workers.borrow_mut().push(worker);
    }

    /// The worker of `p`'s image, its slots pointed at `inputs`.
    fn bind(&self, p: &'static Process, inputs: &[In]) -> &'static Worker {
        let w = *self
            .workers
            .borrow()
            .iter()
            .find(|w| w.fds.is_for(p))
            .expect("tool: the image's worker");
        for (slot, input) in w.slots.iter().zip(inputs) {
            slot.point(*input);
        }
        w.files.bind_inputs(); // these inputs, not the last execution's
        w
    }

    /// Starts an execution of `run` on `inputs` (one per mount point): a
    /// fresh process, or for a stage after [`Tool::start`] a clone of its
    /// startup, which has its domain ([`Run::has_domain`]). A startup's
    /// process stops at its first read of descriptor 3 or at its exit
    /// ([`Run::take`]).
    fn spawn(&'static self, run: &'static Run, inputs: &[In]) -> &'static Worker {
        let startup = run.continues;
        let program = self.program();
        let mut started = None;
        let mut terminal = Vec::new();
        let argv: Vec<&str> = run.argv.iter().map(String::as_str).collect();
        let args = run.argv[1..].join("\n").into_bytes();
        let state = startup.map(|s| s.state.borrow());
        let process = match state.as_deref() {
            None => program.spawn(&argv, |p| self.set_up(p, inputs), |p| {
                let w = self.bind(p, inputs);
                if run.stops {
                    give_entry(w, Vec::new(), true);
                    p.hold_exit(take_at_exit, w as *const Worker as usize);
                }
                started = Some(w);
            }),
            // A clone of the stopped startup, going on with its read of
            // descriptor 3 (this run's arguments) or its exit.
            Some(State::Stopped(t)) => {
                let startup = startup.expect("a startup");
                terminal = startup.last.borrow().terminal.clone();
                self.snapshots
                    .set((self.snapshots.get().0, self.snapshots.get().1 + 1));
                t.stopped.clone_running(program, |p| self.set_up(p, inputs), |p| {
                    let w = self.bind(p, inputs);
                    // One stopped at its exit goes on only to exit: it
                    // needs no descriptors and reads no arguments.
                    if t.at == StopsAt::Read {
                        let fds = t
                            .worker
                            .fds
                            .copies(4)
                            .expect("a stopped process's descriptors can be copied");
                        for (n, file, cloexec) in fds {
                            w.fds.place(n, file, cloexec);
                        }
                        give_entry(w, args, run.stops);
                    }
                    self.import(w, startup.tool.shape, &t.reads);
                    w.files.continue_writes(t.worker.files); // as if it wrote them
                    if run.stops {
                        p.hold_exit(take_at_exit, w as *const Worker as usize);
                    }
                    started = Some(w);
                })
            }
            Some(_) => unreachable!("tool {}: a run started before its startup", self.name),
        };
        drop(state);
        let w = started.expect("tool: the execution started");
        *w.execution.borrow_mut() = Some((process, run));
        set_executing(process, Some(w));
        self.most_at_once
            .set(self.most_at_once.get().max(self.executing() as u32));
        let mut last = Execution::new(ExecutionState::Running, run.next_cause.take());
        last.started_ms = Some(run.started_ms.get());
        last.terminal = terminal; // the startup's, as a fresh execution's would begin
        *run.last.borrow_mut() = last;
        w
    }

    /// Gives `w`'s read sets what a startup of shape `from` read (`reads`,
    /// one per its mount point), by mount point.
    fn import(&self, w: &Worker, from: &Shape, reads: &[ReadSet]) {
        for ((at, _), set) in from.points.iter().zip(reads) {
            let i = self
                .points
                .iter()
                .position(|(p, _)| p == at)
                .expect("a startup's mount points are its runs'");
            w.reads[i].import(set);
        }
    }

    /// What the syscall summary calls it: its runs' name if they share
    /// one, else the first's and how many others there are.
    fn summary_name(&self) -> String {
        let runs = self.runs.borrow();
        let mut names: Vec<String> = runs.iter().map(|r| r.tool.run_name(&r.argv)).collect();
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

    /// A worker's process exited: its execution is stored (`Worker::finish`).
    fn process_exited(&self, process: &'static Process) {
        let mine = |w: &&'static Worker| self.0.family().iter().any(|s| ptr::eq(*s, w.shape));
        if let Some(w) = executing(process).filter(mine) {
            w.finish(process);
        }
    }
}

impl Shape {
    /// Stops a startup whose threads have left the other cores.
    fn idle(&'static self) -> bool {
        let mut acted = false;
        for s in self.startups.borrow().clone() {
            let taking = match (&*s.state.borrow(), s.stopping.get()) {
                (State::Running(w), Some(at)) => Some((*w, at)),
                _ => None,
            };
            if let Some((w, at)) = taking {
                s.take(w, at);
                acted |= s.stopping.get().is_none();
            }
        }
        acted
    }

    fn summary(&self) {
        let runs = self.runs.borrow();
        let startups = self.startups.borrow();
        let executions: u32 = runs.iter().map(|r| r.executions()).sum();
        let hits: u32 = runs.iter().map(|r| r.hits()).sum();
        let empty = runs.is_empty();
        drop(runs);
        if !empty {
            purebin_machine::klog!(
                "tool {}: ran {executions} times (at most {} at once), {hits} cache hits",
                self.summary_name(),
                self.most_at_once.get(),
            );
        } else if !startups.is_empty() {
            purebin_machine::klog!("tool {}: no runs of its own", self.summary_name());
        }
        if !startups.is_empty() {
            let executed: u32 = startups.iter().map(|s| s.executions()).sum();
            let ms = self.startup_ms.get();
            let (taken, resumed) = self.snapshots.get();
            purebin_machine::klog!(
                "  startups: executed {executed} times, {}.{:03} s in all; \
                 {taken} snapshots taken, {resumed} executions continued one",
                ms / 1000,
                ms % 1000
            );
            for s in startups.iter() {
                if let ExecutionState::Aborted(a) = s.last_execution().state {
                    purebin_machine::klog!("  `{}` was aborted: {}", s.label(), a.why);
                }
            }
        }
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
    /// The current execution's process and run (a startup's too).
    execution: RefCell<Option<(&'static Process, &'static Run)>>,
}

/// Where a startup's process stops: its first read of descriptor 3, or
/// its exit ([`Process::hold_exit`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum StopsAt {
    Read,
    Exit,
}

/// A stopped startup ([`State::Stopped`]): its process, where it stopped,
/// the worker whose image it keeps (its descriptors from 4 up are each
/// clone's, its files each clone's start), and what it had read (one set
/// per mount point of its shape, as a worker's reads).
pub(super) struct Taken {
    stopped: Stopped,
    at: StopsAt,
    worker: &'static Worker,
    reads: Vec<ReadSet>,
}

impl Run {
    /// For a startup: `w`'s execution reached `at`, its first read of
    /// descriptor 3 or its exit (blocked; every thread's registers saved).
    /// Stops its process there, its value: each clone goes on from there,
    /// with its run's arguments, or to the same exit. If it can't be
    /// stopped, it's aborted, and its runs are behind that failure. While
    /// its threads leave the other cores they run on, it waits and the
    /// shape's idle asks again.
    fn take(&'static self, w: &'static Worker, at: StopsAt) {
        self.stopping.set(None);
        let Some((process, _)) = *w.execution.borrow() else {
            return;
        };
        // One stopped at its exit gives its clones no descriptors.
        let copies = match at {
            StopsAt::Read => w.fds.copies(4).map(drop),
            StopsAt::Exit => Ok(()),
        };
        let stopped = copies.and_then(|()| {
            process.stop().map_err(|why| match (why, at) {
                (NotStopped::Yet, _) => String::new(),
                (NotStopped::Never, StopsAt::Read) => String::from(
                    "descriptor 3 was read without blocking (O_NONBLOCK), \
                     or by a process with children",
                ),
                (NotStopped::Never, StopsAt::Exit) => String::from("it exits with children"),
            })
        });
        let stopped = match stopped {
            Err(why) if why.is_empty() => {
                self.stopping.set(Some(at));
                return;
            }
            Err(why) => {
                // Ended on its exit, as an aborted execution
                // ([`Worker::finish`]).
                purebin_machine::klog!("tool {}: no snapshot: {why}", self.tool.shown_name());
                process.thaw();
                let why = alloc::format!("its startup can't be a snapshot: {why}");
                process.abort(String::leak(why), false);
                return;
            }
            Ok(stopped) => stopped,
        };
        w.end_execution();
        let shape = self.tool.shape;
        shape
            .snapshots
            .set((shape.snapshots.get().0 + 1, shape.snapshots.get().1));
        let reads: Vec<ReadSet> = w.reads.iter().map(|r| r.read_set()).collect();
        self.read(reads.iter().cloned().map(Some).collect());
        {
            let mut last = self.last.borrow_mut();
            last.state = ExecutionState::Stopped;
            last.ended_ms = Some(crate::now_ms());
        }
        shape.startup_ms.set(shape.startup_ms.get() + crate::now_ms() - self.started_ms.get());
        *self.state.borrow_mut() = State::Stopped(Taken {
            at,
            reads,
            stopped,
            worker: w,
        });
        self.state_changed(); // its runs may start
    }
}

/// Places descriptor 3 in `w`'s image: `bytes`, arguments joined by
/// newlines, then end of file; or for a startup (`stops`), then a read
/// that stops its process there ([`Run::take`]).
///
/// A first startup's `bytes` are empty (its arguments are its process's);
/// one below another `start` reads its own, then stops.
fn give_entry(w: &'static Worker, bytes: Vec<u8>, stops: bool) {
    let entry = Entry {
        bytes,
        pos: Cell::new(0),
        stops,
        worker: w,
        stat: fd::new_anon_inode(fd::S_IFIFO | 0o400),
    };
    w.fds.place(3, Open::new(Rc::new(entry), fd::O_RDONLY), false);
}

/// Descriptor 3 of an execution below [`Tool::start`]: a run's arguments,
/// or for a startup its own (if any), then a read that stops it
/// ([`Run::take`]).
struct Entry {
    bytes: Vec<u8>,
    pos: Cell<usize>,
    /// Once `bytes` are read, the next read stops the process (a
    /// startup's) instead of reading end of file.
    stops: bool,
    worker: &'static Worker,
    stat: Stat,
}

impl OpenFile for Entry {
    fn read(&self, buf: &mut [u8], _off: usize) -> Result<usize, Errno> {
        let rest = &self.bytes[self.pos.get()..];
        if rest.is_empty() && self.stops {
            syscall::after_this_syscall(take_snapshot, self.worker as *const Worker as usize);
            return Err(Errno::EAGAIN);
        }
        let n = rest.len().min(buf.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.pos.set(self.pos.get() + n);
        Ok(n)
    }

    fn stat(&self) -> Stat {
        self.stat
    }

    fn readiness(&self) -> Option<u32> {
        let blocks = self.stops && self.pos.get() == self.bytes.len();
        Some(if blocks { 0 } else { fd::EPOLLIN })
    }
}

/// [`Run::take`], after the syscall that reached descriptor 3.
fn take_snapshot(worker: usize) {
    take_worker(worker, StopsAt::Read);
}

/// [`Run::take`], after the syscall that would have exited
/// ([`Process::hold_exit`]).
fn take_at_exit(worker: usize) {
    take_worker(worker, StopsAt::Exit);
}

fn take_worker(worker: usize, at: StopsAt) {
    // SAFETY: a worker lives for the rest of the boot (leaked).
    let w: &'static Worker = unsafe { &*(worker as *const Worker) };
    let run = w.execution.borrow().map(|(_, run)| run);
    if let Some(run) = run.filter(|r| r.stops) {
        run.take(w, at);
    }
}

impl Worker {
    /// Its execution's process exited. The execution is stored (any exit is a
    /// result, an abort isn't: [`Engine::store`](super::Engine::store)),
    /// which ends the engine's claim, and the run gets its result at once,
    /// since the image's next execution may start before the run advances.
    /// The process is released once the kernel is idle. This happens on the
    /// exit itself, even if nothing needs the run any more.
    ///
    /// A startup ends only when aborted: its exit is held, a stop point
    /// ([`Run::take`]). One that crashed is aborted too: its runs are
    /// behind that failure, as a fresh execution would crash again.
    fn finish(&'static self, process: &'static Process) {
        let Some((_, run)) = self.end_execution() else {
            return;
        };
        let label = run.label();
        let ended = match process.ended().expect("an exited execution") {
            Ended::Aborted(a) => Ended::Aborted(a),
            Ended::Killed(signal) if run.stops => Ended::Aborted(purebin_machine::Abort {
                why: String::leak(alloc::format!("its startup crashed (signal {signal})")),
                retry: false,
            }),
            Ended::Exited(_) if run.stops => Ended::Aborted(purebin_machine::Abort {
                why: "its startup ended without stopping at its exit",
                retry: false,
            }),
            ended => ended,
        };
        let terminal = run.last.borrow().terminal.clone();
        let now = crate::now_ms();
        let ms = now - run.started_ms.get();
        if run.stops {
            run.tool.shape.startup_ms.set(run.tool.shape.startup_ms.get() + ms);
        }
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
                (Failure::ABORTED.get(), ExecutionState::Aborted(abort))
            }
        };
        // What it wrote, if it exited: its bytes shared (the tree keeps
        // them when the image's next execution empties its layer).
        let output = if let Ended::Exited(_) = ended {
            for path in self.files.deleted_inputs() {
                let path = String::from_utf8_lossy(&path);
                purebin_machine::klog!(
                    "{}: `{label}` deleted {path}: not in its output",
                    run.name()
                );
            }
            self.files.output_tree()
        } else {
            Tree::empty()
        };
        let reads: Vec<ReadSet> = self.reads.iter().map(|r| r.read_set()).collect();
        let stored = &reads[run.stage.covered..];
        if !run.stops {
            engine().store(&run.started_key(), ended, &output, stored, &terminal);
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
            run.decide_again(self); // it has no result
            return;
        }
        let reads: Vec<_> = reads.into_iter().map(Some).collect();
        if !run.made_again(self, (status, &output), &reads) {
            run.read(reads);
            run.ran(self, (status, output));
        }
    }

    fn end_execution(&self) -> Option<(&'static Process, &'static Run)> {
        let ended = self.execution.borrow_mut().take()?;
        for l in &ended.1.tool.limits {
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
    pub(super) fn cancel(&'static self) {
        let Some((program, run)) = self.end_execution() else {
            return;
        };
        // An abort is no result: the engine only ends the claim (a
        // startup has none).
        if !run.stops {
            let cancelled = Ended::Aborted(purebin_machine::Abort {
                why: CANCELLED,
                retry: true,
            });
            engine().store(&run.started_key(), cancelled, &Tree::empty(), &[], &[]);
        }
        program.abort(CANCELLED, true);
        program.release_when_idle();
    }
}

const CANCELLED: &str = "cancelled: an input it read, or a value it depends on, changed";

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
