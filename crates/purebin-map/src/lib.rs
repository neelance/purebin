//! A mapped build step: tools run per item of an input tree, each run
//! decided on its own, the outputs a mapping merges merged into the input
//! for the output tree. A run's output may be another's input: a chain of
//! runs per item.
//!
//! ```ignore
//! cache.use_for_runs();                      // runs answered from the action cache (else always executed)
//! let generate = sys::run::Tool::new(k, "gen", GEN, &["/"], |p, fds, files| {
//!     purebin::syscalls!(p, { OPENAT => files.openat(), READ => fds.read(), /* ... */ });
//! });
//! let step = Map::new("codegen", input, move |tree, g| {
//!     for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
//!         let run = g.run(generate, &["gen", path], &[input.into()]);
//!         g.merge(run);
//!     }
//! });
//! files.mount("/site", step.reader());       // input + the merged outputs, read-only; starts once published
//! ```
//!
//! A chain per item: a second tool whose input is the first one's output.
//!
//! ```ignore
//! let size = Tool::new(k, "size", LUA, &["/", "/tool"], |p, fds, files| { /* ... */ });
//! let a = g.run(generate, &["gen", path], &[input.into()]);
//! let b = g.run(size, &["lua", "/tool/size.lua", &h], &[a.into(), script.into()]);
//! g.merge(b);                                // only b's output goes into the result
//! ```
//!
//! **The inputs** are variables ([`Var`]: a `Source`, a timeline, another
//! map's reader). The map's own (its mapping looks at it) is merged with
//! the outputs; each run mounts its own inputs at its tool's mount points
//! ([`Tool::new`], `purebin_posix::run`). A change is a different tree (by
//! content hash).
//!
//! **The mapping** (a function in the harness) looks at the map's input
//! tree and says which runs there are, each by its tool, arguments and
//! inputs: what a run reads and writes is seen from the run. It's called
//! again whenever the map's input changes. A run asked for again (the same
//! tool, arguments and inputs) is the same one: its result stays.
//!
//! **A run** ([`Run`]: `purebin_posix::run`) is its tool with its
//! arguments and inputs; an execution is a process doing it, which sees
//! the inputs read-only (its reads are tracked,
//! [`Reads`](purebin_posix::fs::Reads)) and writes into `/out`, a fresh
//! empty tree of its own. Executions that don't depend on each other go at
//! once (programs on the one CPU, interleaved). Whenever a run's inputs
//! change, the engine the harness picked is asked about it: with the
//! action cache (`purebin_host::cache`), a record with the same arguments
//! whose reads hold (from this boot or an earlier one) is its result; an
//! execution with the same key in flight is waited for, then asked about
//! again; else the tool executes, and its output and reads are stored,
//! whatever its exit status (a failure is a result: a hit on it fails
//! again without executing the tool). An execution the kernel aborts
//! ([`Program::abort`](purebin::Program::abort)) fails without being
//! stored. A run whose input is another run that failed isn't executed. A
//! run whose input recomputes to the same tree is a cache hit.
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

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin_posix::run::{In, Outcome, Run, RunRef, Tool};
use purebin::kernel::{Node, Step, Subsystem};
use purebin_posix::fs::{Item, Tree, Var};

/// What identifies a run: its tool, arguments and inputs.
type Id = (usize, Vec<String>, Vec<usize>);

/// The runs a mapping asks for ([`Map::new`]): runs of any tools, each
/// an input of others or merged into the result.
pub struct Graph {
    runs: BTreeMap<Id, &'static Run>,
    merged: Vec<&'static Run>,
}

impl Graph {
    /// A run of `tool` with `argv` (`argv[0]` included) and `inputs`, one
    /// per mount point of the tool (a variable, or a run's output): the
    /// tool's one run for them ([`Tool`] keeps it). Asking twice for the
    /// same is one run.
    pub fn run(&mut self, tool: &'static Tool, argv: &[&str], inputs: &[In]) -> RunRef {
        let argv: Vec<String> = argv.iter().map(|a| String::from(*a)).collect();
        let id: Id = (tool as *const Tool as usize, argv.clone(), inputs.iter().map(|i| i.id()).collect());
        let run = *self.runs.entry(id).or_insert_with(|| tool.run(argv, inputs));
        RunRef(run)
    }

    /// Merges `run`'s output into the map's result.
    pub fn merge(&mut self, run: RunRef) {
        if !self.merged.iter().any(|r| core::ptr::eq(*r, run.0)) {
            self.merged.push(run.0);
        }
    }
}

/// The paths of the regular files in `tree` (absolute, sorted): for
/// mappings.
pub fn files(tree: &Tree) -> Vec<String> {
    tree.walk().into_iter().filter(|(_, item)| matches!(item, Item::File { .. })).map(|(path, _)| path).collect()
}

/// A mapped build step (see the [module docs](self)).
pub struct Map {
    name: &'static str,
    input: &'static dyn Var,
    mapping: Box<dyn Fn(&Tree, &mut Graph)>,
    /// The input's tree's hash the evaluation is for.
    seen: Cell<Option<[u8; 32]>>,
    /// The evaluation's runs (in order: the scheduler advances the first
    /// that can go), and those merged.
    runs: RefCell<BTreeMap<Id, &'static Run>>,
    merged: RefCell<Vec<&'static Run>>,
    /// The result, and what of the merged runs it was made from.
    result: RefCell<Option<Result<Tree, String>>>,
    made_from: RefCell<Vec<Made>>,
    publishes: Cell<u32>,
    reader: core::cell::OnceCell<&'static Reader>,
}

/// What became of a merged run, as a result is made from it: its exit
/// status and output tree (its hash), or why it didn't run.
#[derive(PartialEq)]
enum Made {
    Ran(u32, [u8; 32]),
    Skipped(String),
}

/// A map's tree as a variable ([`Map::reader`]): current while the map has
/// one for the inputs as they are.
struct Reader(&'static Map);

impl Map {
    /// A step named `name` over `input` whose `mapping` says its runs:
    /// runs of [`Tool`]s ([`Graph`]), a run's output another's input, the
    /// outputs it merges merged into `input` for the result. Lives for the
    /// rest of the run.
    pub fn new(name: &'static str, input: &'static dyn Var, mapping: impl Fn(&Tree, &mut Graph) + 'static) -> &'static Map {
        let map: &'static Map = Box::leak(Box::new(Map {
            name,
            input,
            mapping: Box::new(mapping),
            seen: Cell::new(None),
            runs: RefCell::default(),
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

    /// The output tree: the input and every merged run's output,
    /// read-only, for the inputs as they are (current then). Mounted with
    /// `files.mount`, a program's run sees one published tree throughout,
    /// also when a new one is published meanwhile.
    pub fn reader(&'static self) -> &'static dyn Var {
        *self.reader.get().expect("map: its reader")
    }

    /// How often an output tree was published.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }

    /// True if the evaluation is for the input as it is.
    fn evaluated(&self) -> bool {
        self.seen.get() == Some(self.input.tree().hash())
    }

    /// What became of the merged runs (each current).
    fn outcomes(&self) -> Option<Vec<Made>> {
        self.merged.borrow().iter().map(|r| match r.outcome()? {
            Outcome::Ran(status, out) => Some(Made::Ran(status, out.hash())),
            Outcome::Skipped(why) => Some(Made::Skipped(why)),
        }).collect()
    }

    /// A new evaluation, for the input as it is now: the runs the mapping
    /// says (one asked for again is the same run, its result kept; one no
    /// evaluation uses lets go of its output).
    fn evaluate(&self) {
        self.seen.set(Some(self.input.tree().hash()));
        let mut g = Graph { runs: BTreeMap::new(), merged: Vec::new() };
        (self.mapping)(&self.input.tree(), &mut g);
        let old = core::mem::replace(&mut *self.runs.borrow_mut(), g.runs);
        let runs = self.runs.borrow();
        for (id, run) in runs.iter() {
            if !old.contains_key(id) {
                run.used();
            }
        }
        for (id, run) in old {
            if !runs.contains_key(&id) {
                run.unused();
            }
        }
        drop(runs);
        *self.merged.borrow_mut() = g.merged;
        *self.result.borrow_mut() = None;
    }

    /// Every run has its result: the input and the merged runs' outputs
    /// merged, or why not (a failed run, one not run, a conflict).
    fn conclude(&self) {
        let merged = self.merged.borrow();
        let mut outputs = Vec::new();
        let mut failed = Vec::new();
        for r in merged.iter() {
            match r.outcome().expect("map: a run with its result") {
                Outcome::Ran(0, out) => outputs.push((r.label(), out)),
                Outcome::Ran(status, _) => failed.push(format!("`{}` failed (exit {status})", r.label())),
                Outcome::Skipped(why) => failed.push(format!("`{}` not run: {why}", r.label())),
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
        *self.made_from.borrow_mut() = self.outcomes().expect("map: every merged run current");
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
    /// runs as they are (a tree or none: its reader is current only with
    /// a tree).
    fn current(&self) -> bool {
        self.evaluated()
            && self.result.borrow().is_some()
            && self.runs.borrow().values().all(|r| r.current())
            && self.outcomes().as_ref() == Some(&*self.made_from.borrow())
    }

    /// Its input, and, once the evaluation is for it, its runs (so it
    /// evaluates again before any run asks again).
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.input);
        if self.evaluated() {
            for run in self.runs.borrow().values() {
                each(*run);
            }
        }
    }

    /// Needed: a new evaluation if the input changed, else (every run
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
        self.0.current() && matches!(*self.0.result.borrow(), Some(Ok(_)))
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
        self.current().then(|| u32::from(matches!(*self.result.borrow(), Some(Err(_)))))
    }
}

impl Subsystem for Map {
    fn summary(&self) {
        purebin::klog!("  map {}: published {} times", self.name, self.publishes.get());
    }
}
