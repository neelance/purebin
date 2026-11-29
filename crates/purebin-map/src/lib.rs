//! A mapped build step: a tool run many times over an input tree, each run
//! cached on its own, all outputs merged into the input for the output
//! tree.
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
//! **The inputs** are variables ([`Var`]: a `Source`, a timeline, another
//! map's reader): the map's own at `/`, and any others mounted with
//! [`mount`](Map::mount). The map notices a change as a different tree
//! (by content hash).
//!
//! **The mapping** (a function in the harness) looks at the input tree and
//! says which runs there are, each by its arguments only: what a run reads
//! and writes is seen from the run. It's called again whenever an input
//! changes.
//!
//! **A run** sees the input tree read-only at `/` (its reads are tracked,
//! [`Reads`](purebin_posix::fs::Reads)) and writes into `/out`, a fresh empty tree of its own. Runs
//! don't see each other's output, so their order doesn't matter; all
//! pending runs start at once (programs on the one CPU, interleaved).
//!
//! **An evaluation**, for the inputs as they are: the mapping says the
//! runs, and the action cache ([`purebin_host::cache`]) is asked about
//! each: a record of a run with the same arguments whose reads hold (from
//! this boot or an earlier one) is its result; a run with the same key in
//! flight (also one an earlier evaluation started) is waited for, then
//! asked about again; else the tool runs, and its output and reads are
//! stored, whatever its exit status (a failure is a result: a hit on it
//! fails again without running the tool). A run the kernel aborts
//! ([`Program::abort`]) fails without being stored. An input that changes
//! while runs go starts a new evaluation, which waits for them and asks
//! again (a miss if what a run read changed: it runs again). Every
//! evaluation is the same: nothing of an earlier one is kept but what the
//! cache holds.
//!
//! **Its result**: once every run has its output, the input and all
//! `/out` trees are merged (directories may be shared; a path written by
//! two runs, or by a run and the input, is a conflict) and published as a
//! [`Tree`]: [`reader`](Map::reader) is the map as a variable holding it,
//! current while it holds the tree for the inputs as they are; programs
//! that mount it start then, each run given the tree published when it
//! started. A conflict or a failed run is a result too, without a tree:
//! the map's exit code is 1, its readers wait for the next change of an
//! input. Steps that depend on each other's outputs are several `Map`s,
//! one's reader the next one's input.
//!
//! Shortcut: the cache key is the kernel identity, the step's name and the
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

use job::{Job, Tool};
use purebin::kernel::{Kernel, Node, Program, Step, Subsystem};
use purebin_host::cache::Cache;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{FileSystem, Files, Item, Tree, Var, walk};

/// The runs a mapping asks for.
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

/// The paths of the regular files in `fs` (absolute, sorted): for
/// mappings.
pub fn files(fs: &dyn FileSystem) -> Vec<String> {
    walk(fs, b"").into_iter().filter(|(_, node)| fs.stat(*node).mode & 0o170000 == 0o100000).map(|(p, _)| format!("/{}", String::from_utf8_lossy(&p))).collect()
}

/// A mapped build step (see the [module docs](self)).
pub struct Map {
    name: &'static str,
    /// Its tool, and the inputs every run mounts.
    tool: &'static Tool,
    mapping: Box<dyn Fn(&dyn FileSystem, &mut Runs)>,
    /// The inputs' trees' hashes the evaluation is for.
    seen: RefCell<Option<Vec<[u8; 32]>>>,
    /// The evaluation's jobs, by arguments (one asked for again is kept;
    /// one that isn't is freed once the kernel is idle).
    jobs: RefCell<BTreeMap<Vec<String>, Box<Job>>>,
    /// The evaluation's result, once every job has its own: the merged
    /// tree, or why there is none.
    result: RefCell<Option<Result<Tree, String>>>,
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
    // an idle point.
    unsafe { &*(job as *const Job) }
}

impl Map {
    /// A step named `name` (its runs' cache records are under that name)
    /// over `input`, whose runs `mapping` says. Give it its tool with
    /// [`tool`](Self::tool). Lives for the rest of the run.
    pub fn new(cache: &'static Cache, name: &'static str, input: &'static dyn Var, mapping: impl Fn(&dyn FileSystem, &mut Runs) + 'static) -> &'static Map {
        let tool = Tool::new(cache, name);
        tool.add_input("/", input);
        let map: &'static Map = Box::leak(Box::new(Map {
            name,
            tool,
            mapping: Box::new(mapping),
            seen: RefCell::new(None),
            jobs: RefCell::default(),
            result: RefCell::new(None),
            publishes: Cell::new(0),
            reader: core::cell::OnceCell::new(),
        }));
        let _ = map.reader.set(Box::leak(Box::new(Reader(map))));
        purebin::kernel::register_subsystem(map);
        map
    }

    /// The tool: `elf` (a template named after the step). Each run is a
    /// process of its own, made when it starts and released when it's
    /// stored, with its own descriptors and files (the input at `/`, its
    /// output at `/out`); `setup` gives each its syscall table.
    pub fn tool(&'static self, k: &mut Kernel, elf: &'static [u8], setup: impl Fn(&'static Program, &'static Fds, &'static Files) + 'static) -> &'static Map {
        self.tool.set(k.template(self.name, elf), Box::new(setup));
        self
    }

    /// Gives every run `var` at `at` too (absolute), read-only: an input
    /// besides the map's own, whose reads are part of each run's cache key
    /// and whose changes run it again. A tool's setup mustn't mount inputs
    /// itself (the map couldn't check them; it panics).
    pub fn mount(&'static self, at: &'static str, var: &'static dyn Var) -> &'static Map {
        assert!(at.starts_with('/') && at != "/", "map {}: mount point must be absolute, not /: {at}", self.name);
        self.tool.add_input(at, var);
        self
    }

    /// The output tree: the input and every run's output, read-only, for
    /// the inputs as they are (current then). Mounted with `files.mount`, a
    /// program's run sees one published tree throughout, also when a new
    /// one is published meanwhile.
    pub fn reader(&'static self) -> &'static dyn Var {
        *self.reader.get().expect("map: its reader")
    }

    /// How often the tool ran (cache misses).
    pub fn runs(&self) -> u32 {
        self.tool.ran.get()
    }

    /// How often the action cache answered for a run (also one whose reads
    /// still held when an input changed).
    pub fn hits(&self) -> u32 {
        self.tool.hits.get()
    }

    /// How often an output tree was published.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }

    /// True if the evaluation is for the inputs as they are.
    fn evaluated(&self) -> bool {
        self.seen.borrow().as_ref() == Some(&self.tool.hashes())
    }

    /// True if the evaluation is for the inputs as they are and has its
    /// result.
    fn settled(&self) -> bool {
        self.result.borrow().is_some() && self.evaluated()
    }

    /// A new evaluation, for the inputs as they are now: the jobs the
    /// mapping says (one asked for again is the same job).
    fn evaluate(&self) {
        *self.seen.borrow_mut() = Some(self.tool.hashes());
        let mut asked = Runs::default();
        (self.mapping)(self.tool.inputs.borrow()[0].now, &mut asked);
        let mut old = core::mem::take(&mut *self.jobs.borrow_mut());
        let jobs = asked.argvs.into_iter().map(|argv| {
            let job = old.remove(&argv).unwrap_or_else(|| self.tool.job(argv.clone()));
            (argv, job)
        });
        *self.jobs.borrow_mut() = jobs.collect();
        for (_, job) in old {
            purebin_posix::idle::drop_when_idle(job);
        }
        *self.result.borrow_mut() = None;
    }

    /// Every job has its result: the input and their outputs merged, or
    /// why not (a failed run, a conflict).
    fn conclude(&self) {
        let jobs = self.jobs.borrow();
        let results: Vec<(String, u32, Tree)> = jobs.values().map(|j| {
            let (status, out) = j.result().expect("map: a job with its result");
            (j.argv.join(" "), status, out)
        }).collect();
        let failed: Vec<String> = results.iter().filter(|(_, status, _)| *status != 0).map(|(label, status, _)| format!("`{label}` (exit {status})")).collect();
        let result = if failed.is_empty() {
            merge(self.tool.inputs.borrow()[0].var.tree(), results.iter().map(|(label, _, out)| (label.clone(), out)))
        } else {
            Err(format!("{} failed", failed.join(", ")))
        };
        match &result {
            Ok(_) => {
                self.publishes.set(self.publishes.get() + 1);
                purebin::klog!("map {}: published ({} runs)", self.name, jobs.len());
            }
            Err(why) => purebin::klog!("map {}: no tree: {why}", self.name),
        }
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
    /// The evaluation for the inputs as they are has its result (a tree
    /// or none: its reader is current only with a tree).
    fn current(&self) -> bool {
        self.settled()
    }

    /// Its inputs (variables: a source, another map), and, once the
    /// evaluation is for them, its jobs (so it evaluates again before any
    /// job asks again).
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for i in self.tool.inputs.borrow().iter() {
            each(i.var);
        }
        if self.evaluated() {
            for job in self.jobs.borrow().values() {
                each(node(job));
            }
        }
    }

    /// Needed: a new evaluation if the inputs changed, else (every job
    /// current: its inputs) the result.
    fn advance(&self) -> Step {
        if !self.evaluated() {
            self.evaluate();
            return Step::Moved;
        }
        if self.result.borrow().is_none() {
            self.conclude();
            return Step::Moved;
        }
        Step::Waits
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

/// The input with every run's output merged in (empty while there is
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
    /// A worker's program exited: its run is stored.
    fn program_exited(&self, program: &'static Program) {
        self.tool.program_exited(program);
    }

    fn summary(&self) {
        purebin::klog!("  map {}: ran {} times, {} cache hits, published {} times", self.name, self.tool.ran.get(), self.tool.hits.get(), self.publishes.get());
    }
}
