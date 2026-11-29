//! A mapped build step: a tool run many times over an input tree, each run
//! cached on its own, all outputs merged into the input for the output
//! tree. Or, more generally, a small graph of runs per item: a run's
//! output another's input, the last one's merged.
//!
//! ```ignore
//! let step = purebin_map::Map::new(cache, "codegen", input, |tree, runs| {
//!     for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
//!         runs.run(&["gen", path]);          // just the arguments
//!     }
//! });
//! step.tool(k, purebin::include_aligned!("../bin/gen"), |p, fds, files| {
//!     purebin::syscalls!(p, { OPENAT => files.openat(), READ => fds.read(), /* ... */ });
//! });
//! files.mount("/site", step.reader());       // input + every run's output, read-only; starts once published
//! ```
//!
//! A chain per item ([`Map::build`], [`Tool`], [`Graph`]):
//!
//! ```ignore
//! let generate = Tool::new(k, cache, "gen", GEN, &["/"], |p, fds, files| { /* ... */ });
//! let size = Tool::new(k, cache, "size", LUA, &["/", "/tool"], |p, fds, files| { /* ... */ });
//! let step = Map::build("chain", input, move |tree, g| {
//!     for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
//!         let a = g.run(generate, &["gen", path], &[input.into()]);
//!         let b = g.run(size, &["lua", "/tool/size.lua", &h(path)], &[a.into(), script.into()]);
//!         g.merge(b);                        // only b's output goes into the result
//!     }
//! });
//! ```
//!
//! **The inputs** are variables ([`Var`]: a `Source`, a timeline, another
//! map's reader). The map's own (its mapping looks at it) is merged with
//! the outputs; each run mounts its own inputs at its tool's mount points
//! (with [`Map::new`], the map's input at `/` and the others given with
//! [`mount`](Map::mount)). A change is a different tree (by content hash).
//!
//! **The mapping** (a function in the harness) looks at the map's input
//! tree and says which runs there are, each by its tool, arguments and
//! inputs: what a run reads and writes is seen from the run. It's called
//! again whenever the map's input changes. A run asked for again (the same
//! tool, arguments and inputs) is the same one: its result stays.
//!
//! **A run** (a job) sees its inputs read-only (its reads are tracked,
//! [`Reads`](purebin_posix::fs::Reads)) and writes into `/out`, a fresh
//! empty tree of its own. Runs that don't depend on each other run at once
//! (programs on the one CPU, interleaved). Whenever its inputs change, the
//! action cache ([`purebin_host::cache`]) is asked about it: a record of a
//! run with the same arguments whose reads hold (from this boot or an
//! earlier one) is its result; a run with the same key in flight is waited
//! for, then asked about again; else the tool runs, and its output and
//! reads are stored, whatever its exit status (a failure is a result: a
//! hit on it fails again without running the tool). A run the kernel
//! aborts ([`Program::abort`]) fails without being stored. A run whose
//! input is another run that failed doesn't run. A run whose input
//! recomputes to the same tree is a cache hit: it doesn't run again.
//!
//! **Its result**: once every run has its result, the map's input and the
//! merged runs' `/out` trees are merged (directories may be shared; a path
//! written by two runs, or by a run and the input, is a conflict) and
//! published as a [`Tree`]: [`reader`](Map::reader) is the map as a
//! variable holding it, current while it holds the tree for the inputs as
//! they are; programs that mount it start then, each run given the tree
//! published when it started. A conflict or a failed run is a result too,
//! without a tree: the map's exit code is 1, its readers wait for the next
//! change. Steps that depend on each other's whole outputs are several
//! `Map`s, one's reader the next one's input.
//!
//! Shortcut: the cache key is the kernel identity, the tool's name and the
//! run's arguments (a harness change misses).

#![no_std]

extern crate alloc;

mod job;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use job::{Job, Outcome};
pub use job::{In, JobRef, Tool};
use purebin::hash::sha256;
use purebin::kernel::{Kernel, Node, Program, Step, Subsystem};
use purebin_host::cache::Cache;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{FileSystem, Files, Item, Mounted, Tree, Var, walk};

/// The runs a mapping asks for ([`Map::new`]: its one tool's).
#[derive(Default)]
pub struct Runs {
    argvs: Vec<Vec<String>>,
}

impl Runs {
    /// A run of the tool with `argv` (argv[0] included). Asking twice for
    /// the same arguments is one run.
    pub fn run(&mut self, argv: &[&str]) {
        let argv: Vec<String> = argv.iter().map(|a| String::from(*a)).collect();
        if !self.argvs.contains(&argv) {
            self.argvs.push(argv);
        }
    }
}

/// What identifies a job: its tool, arguments and inputs.
type Id = (usize, Vec<String>, Vec<usize>);

/// The runs a mapping asks for ([`Map::build`]): jobs of any tools, each
/// an input of others or merged into the result.
pub struct Graph<'a> {
    /// The last evaluation's jobs: one asked for again is taken from here.
    old: &'a mut BTreeMap<Id, Box<Job>>,
    jobs: BTreeMap<Id, Box<Job>>,
    merged: Vec<&'static Job>,
}

impl Graph<'_> {
    /// A run of `tool` with `argv` (`argv[0]` included) and `inputs`, one
    /// per mount point of the tool (a variable, or a job's output). Asking
    /// twice for the same is one run.
    pub fn run(&mut self, tool: &'static Tool, argv: &[&str], inputs: &[In]) -> JobRef {
        let argv: Vec<String> = argv.iter().map(|a| String::from(*a)).collect();
        let id: Id = (tool as *const Tool as usize, argv.clone(), inputs.iter().map(|i| i.id()).collect());
        if let Some(job) = self.jobs.get(&id) {
            return JobRef(node(job));
        }
        let job = self.old.remove(&id).unwrap_or_else(|| tool.job(argv, inputs.to_vec()));
        let r = JobRef(node(&job));
        self.jobs.insert(id, job);
        r
    }

    /// Merges `job`'s output into the map's result.
    pub fn merge(&mut self, job: JobRef) {
        if !self.merged.iter().any(|j| core::ptr::eq(*j, job.0)) {
            self.merged.push(job.0);
        }
    }
}

/// The paths of the regular files in `fs` (absolute, sorted): for
/// mappings.
pub fn files(fs: &dyn FileSystem) -> Vec<String> {
    walk(fs, b"").into_iter().filter(|(_, node)| fs.stat(*node).mode & 0o170000 == 0o100000).map(|(p, _)| format!("/{}", String::from_utf8_lossy(&p))).collect()
}

/// How a map says its runs.
enum Mapping {
    /// One tool, by arguments ([`Map::new`]).
    Runs(Box<dyn Fn(&dyn FileSystem, &mut Runs)>),
    /// Jobs of any tools ([`Map::build`]).
    Graph(Box<dyn Fn(&dyn FileSystem, &mut Graph)>),
}

/// A mapped build step (see the [module docs](self)).
pub struct Map {
    name: &'static str,
    input: &'static dyn Var,
    /// What the input shows now (for the mapping).
    input_now: &'static dyn FileSystem,
    mapping: Mapping,
    /// [`Map::new`]'s tool, and the inputs its runs mount besides the
    /// map's own.
    tool: Option<&'static Tool>,
    mounts: RefCell<Vec<&'static dyn Var>>,
    /// The input's tree's hash the evaluation is for.
    seen: Cell<Option<[u8; 32]>>,
    /// The evaluation's jobs (one asked for again is kept; one that isn't
    /// is freed once the kernel is idle), and those merged, in order.
    jobs: RefCell<BTreeMap<Id, Box<Job>>>,
    merged: RefCell<Vec<&'static Job>>,
    /// The result, and what of the merged jobs it was made from.
    result: RefCell<Option<Result<Tree, String>>>,
    made_from: RefCell<Vec<[u8; 32]>>,
    publishes: Cell<u32>,
    reader: core::cell::OnceCell<&'static Reader>,
}

/// A map's tree as a variable ([`Map::reader`]): current while the map has
/// one for the inputs as they are.
struct Reader(&'static Map);

/// A job the map owns, as the graph sees it.
fn node(job: &Job) -> &'static Job {
    // SAFETY: a job is freed only when the kernel is idle, after the map
    // let go of it (`drop_when_idle`); the scheduler keeps no node across
    // an idle point, and a job that's another's input is asked for with
    // it (an evaluation keeps both or neither).
    unsafe { &*(job as *const Job) }
}

impl Map {
    /// A step named `name` (its runs' cache records are under that name)
    /// over `input`: one tool ([`tool`](Self::tool)), its runs by the
    /// arguments `mapping` says, each with `input` at `/` (and the
    /// [`mount`](Self::mount)s), every run's output merged. Lives for the
    /// rest of the run.
    pub fn new(cache: &'static Cache, name: &'static str, input: &'static dyn Var, mapping: impl Fn(&dyn FileSystem, &mut Runs) + 'static) -> &'static Map {
        let tool = Tool::bare(cache, name);
        tool.add_point("/");
        Map::make(name, input, Mapping::Runs(Box::new(mapping)), Some(tool))
    }

    /// A step named `name` over `input` whose `mapping` builds its runs:
    /// jobs of any [`Tool`]s, a job's output another's input, the outputs
    /// it merges ([`Graph`]) merged into `input` for the result.
    pub fn build(name: &'static str, input: &'static dyn Var, mapping: impl Fn(&dyn FileSystem, &mut Graph) + 'static) -> &'static Map {
        Map::make(name, input, Mapping::Graph(Box::new(mapping)), None)
    }

    fn make(name: &'static str, input: &'static dyn Var, mapping: Mapping, tool: Option<&'static Tool>) -> &'static Map {
        let map: &'static Map = Box::leak(Box::new(Map {
            name,
            input,
            input_now: Mounted::Var(input).latest(),
            mapping,
            tool,
            mounts: RefCell::default(),
            seen: Cell::new(None),
            jobs: RefCell::default(),
            merged: RefCell::default(),
            result: RefCell::new(None),
            made_from: RefCell::default(),
            publishes: Cell::new(0),
            reader: core::cell::OnceCell::new(),
        }));
        let _ = map.reader.set(Box::leak(Box::new(Reader(map))));
        purebin::kernel::register_subsystem(map);
        map
    }

    fn own_tool(&self) -> &'static Tool {
        self.tool.unwrap_or_else(|| panic!("map {}: a map with a tool of its own (Map::new)", self.name))
    }

    /// The tool ([`Map::new`]): `elf` (a template named after the step).
    /// Each run is a process of its own, made when it starts and released
    /// when it's stored, with its own descriptors and files (the input at
    /// `/`, its output at `/out`); `setup` gives each its syscall table.
    pub fn tool(&'static self, k: &mut Kernel, elf: &'static [u8], setup: impl Fn(&'static Program, &'static Fds, &'static Files) + 'static) -> &'static Map {
        self.own_tool().set(k.template(self.name, elf), Box::new(setup));
        self
    }

    /// Gives every run `var` at `at` too (absolute; [`Map::new`]),
    /// read-only: an input besides the map's own, whose reads are part of
    /// each run's cache key and whose changes run it again. A tool's setup
    /// mustn't mount inputs itself (the map couldn't check them; it
    /// panics).
    pub fn mount(&'static self, at: &'static str, var: &'static dyn Var) -> &'static Map {
        assert!(at.starts_with('/') && at != "/", "map {}: mount point must be absolute, not /: {at}", self.name);
        self.own_tool().add_point(at);
        self.mounts.borrow_mut().push(var);
        self
    }

    /// The output tree: the input and every merged run's output,
    /// read-only, for the inputs as they are (current then). Mounted with
    /// `files.mount`, a program's run sees one published tree throughout,
    /// also when a new one is published meanwhile.
    pub fn reader(&'static self) -> &'static dyn Var {
        *self.reader.get().expect("map: its reader")
    }

    /// How often its tool ran (cache misses; [`Map::new`]).
    pub fn runs(&self) -> u32 {
        self.tool.map_or(0, |t| t.runs())
    }

    /// How often the action cache answered for a run of its tool (also
    /// one whose reads still held when an input changed; [`Map::new`]).
    pub fn hits(&self) -> u32 {
        self.tool.map_or(0, |t| t.hits())
    }

    /// How often an output tree was published.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }

    /// True if the evaluation is for the input as it is.
    fn evaluated(&self) -> bool {
        self.seen.get() == Some(self.input.tree().hash())
    }

    /// What became of the merged jobs (each current), as hashes.
    fn outcomes(&self) -> Option<Vec<[u8; 32]>> {
        self.merged.borrow().iter().map(|j| match j.outcome()? {
            Outcome::Ran(status, out) => Some(sha256(&[&status.to_le_bytes()[..], &out.hash()].concat())),
            Outcome::Skipped(why) => Some(sha256(why.as_bytes())),
        }).collect()
    }

    /// True if the evaluation is for the input as it is, every job is
    /// current, and the result was made from the merged jobs as they are.
    fn settled(&self) -> bool {
        self.evaluated()
            && self.result.borrow().is_some()
            && self.jobs.borrow().values().all(|j| j.current())
            && self.outcomes().as_ref() == Some(&*self.made_from.borrow())
    }

    /// A new evaluation, for the input as it is now: the jobs the mapping
    /// says (one asked for again is the same job).
    fn evaluate(&self) {
        self.seen.set(Some(self.input.tree().hash()));
        let mut old = core::mem::take(&mut *self.jobs.borrow_mut());
        let mut g = Graph { old: &mut old, jobs: BTreeMap::new(), merged: Vec::new() };
        match &self.mapping {
            Mapping::Graph(f) => f(self.input_now, &mut g),
            Mapping::Runs(f) => {
                let mut runs = Runs::default();
                f(self.input_now, &mut runs);
                let tool = self.own_tool();
                let inputs: Vec<In> = core::iter::once(In::Var(self.input)).chain(self.mounts.borrow().iter().map(|v| In::Var(*v))).collect();
                for argv in runs.argvs {
                    let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
                    let job = g.run(tool, &argv, &inputs);
                    g.merge(job);
                }
            }
        }
        let (jobs, merged) = (g.jobs, g.merged);
        *self.jobs.borrow_mut() = jobs;
        *self.merged.borrow_mut() = merged;
        for (_, job) in old {
            purebin_posix::idle::drop_when_idle(job);
        }
        *self.result.borrow_mut() = None;
    }

    /// Every job has its result: the input and the merged jobs' outputs
    /// merged, or why not (a failed run, one not run, a conflict).
    fn conclude(&self) {
        let merged = self.merged.borrow();
        let mut outputs = Vec::new();
        let mut failed = Vec::new();
        for j in merged.iter() {
            match j.outcome().expect("map: a job with its result") {
                Outcome::Ran(0, out) => outputs.push((j.label(), out)),
                Outcome::Ran(status, _) => failed.push(format!("`{}` failed (exit {status})", j.label())),
                Outcome::Skipped(why) => failed.push(format!("`{}` not run: {why}", j.label())),
            }
        }
        let result = if failed.is_empty() { merge(self.input.tree(), outputs.iter().map(|(label, out)| (label.clone(), out))) } else { Err(failed.join(", ")) };
        match &result {
            Ok(_) => {
                self.publishes.set(self.publishes.get() + 1);
                purebin::klog!("map {}: published ({} runs)", self.name, merged.len());
            }
            Err(why) => purebin::klog!("map {}: no tree: {why}", self.name),
        }
        drop(merged);
        *self.made_from.borrow_mut() = self.outcomes().expect("map: every merged job current");
        *self.result.borrow_mut() = Some(result);
    }
}

/// `input` with each run's output added; a path written twice (by two
/// runs, or by a run and the input) is a conflict. Directories may be
/// shared.
fn merge<'a>(input: Tree, outputs: impl Iterator<Item = (String, &'a Tree)>) -> Result<Tree, String> {
    let mut merged = input;
    // Who wrote each file and link (the input's aren't in it).
    let mut owners: BTreeMap<String, String> = BTreeMap::new();
    for (label, out) in outputs {
        let who = format!("`{label}`");
        for (path, item) in out.walk() {
            let there = merged.get(&path);
            let owner = || owners.get(&path).cloned().unwrap_or_else(|| "the input".into());
            match (item, there) {
                (Item::Dir, None) => merged = merged.dir(&path),
                (Item::Dir, Some(Item::Dir)) => {}
                (Item::Dir, Some(_)) => return Err(format!("conflict at {path}: a directory from {who}, a file from {}", owner())),
                (_, Some(Item::Dir)) => return Err(format!("conflict at {path}: a file from {who}, a directory from another")),
                (_, Some(_)) => return Err(format!("conflict at {path}: from {} and from {who}", owner())),
                (Item::File { bytes, exec }, None) => merged = merged.file_bytes(&path, bytes, exec),
                (Item::Link(target), None) => merged = merged.symlink(&path, &target),
            }
            owners.insert(path, who.clone());
        }
    }
    Ok(merged)
}

impl Node for Map {
    /// The evaluation for the input as it is has its result, made from its
    /// jobs as they are (a tree or none: its reader is current only with
    /// a tree).
    fn current(&self) -> bool {
        self.settled()
    }

    /// Its input, and, once the evaluation is for it, its jobs (so it
    /// evaluates again before any job asks again).
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.input);
        if self.evaluated() {
            for job in self.jobs.borrow().values() {
                each(node(job));
            }
        }
    }

    /// Needed: a new evaluation if the input changed, else (every job
    /// current: its inputs) the result.
    fn advance(&self) -> Step {
        if !self.evaluated() {
            self.evaluate();
        } else {
            self.conclude();
        }
        Step::Moved
    }
}

/// There's a tree for the inputs as they are (every run ended, merged
/// without a conflict). A program mounting it starts then.
impl Node for Reader {
    fn current(&self) -> bool {
        self.0.settled() && matches!(*self.0.result.borrow(), Some(Ok(_)))
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
}

/// The input with every merged run's output in it (empty while there is
/// none: before the first, or after a failed evaluation).
impl Var for Reader {
    fn tree(&self) -> Tree {
        match &*self.0.result.borrow() {
            Some(Ok(tree)) => tree.clone(),
            _ => Tree::empty(),
        }
    }
}

/// Known once the evaluation for the inputs as they are has its result: 0
/// for a tree, 1 for none (a run failed, or a conflict: logged).
impl purebin::exit_code::ExitCode for Map {
    fn status(&self) -> Option<u32> {
        self.settled().then(|| u32::from(matches!(*self.result.borrow(), Some(Err(_)))))
    }
}

impl Subsystem for Map {
    fn summary(&self) {
        match self.tool {
            Some(t) => purebin::klog!("  map {}: ran {} times, {} cache hits, published {} times", self.name, t.runs(), t.hits(), self.publishes.get()),
            None => purebin::klog!("  map {}: published {} times", self.name, self.publishes.get()),
        }
    }
}
