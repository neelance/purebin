//! A mapped build step: tools run per item of an input tree, each run
//! decided on its own, the outputs a mapping merges merged into the input
//! for the output tree. A run's output may be another's input: a chain of
//! runs per item.
//!
//! ```ignore
//! cache.use_for_runs();                      // runs answered from the action cache (else always executed)
//! let generate = purebin_posix::run::Tool::new(k, "gen", GEN, &["/"], |p, fds, files| {
//!     purebin_machine::syscalls!(p, { OPENAT => files.openat(), READ => fds.read(), /* ... */ });
//! });
//! let step = Map::new("codegen", input, move |tree, g| {
//!     for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
//!         let run = g.run(generate, &["gen", path], &[input.into()]);
//!         g.merge(run);
//!     }
//! });
//! let site = serve.run(&["serve"], &[step.reader().into()]); // input + the merged outputs, read-only; executes once published
//! ```
//!
//! A chain per item: a second tool whose input is the first one's output.
//!
//! ```ignore
//! let size = Tool::new(k, "size", SIZE, &["/"], |p, fds, files| { /* ... */ });
//! let a = g.run(generate, &["gen", path], &[input.into()]);
//! let b = g.run(size, &["size", &h], &[a.into()]);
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
//! [`Reads`](purebin_posix::fs::Reads)) and writes into a layer of its
//! own, its result into `/out`, empty at its start. Executions that don't depend on each other go at
//! once (programs on the one CPU, interleaved). Whenever a run's inputs
//! change, the engine the harness picked is asked about it: with the
//! action cache (`purebin_host::cache`), a record with the same arguments
//! whose reads hold (from this boot or an earlier one) is its result; an
//! execution with the same key in flight is waited for, then asked about
//! again; else the tool executes, and its output and reads are stored,
//! whatever its exit status (a failure is a result: a hit on it fails
//! again without executing the tool). An execution the kernel aborts
//! ([`Process::abort`](purebin_machine::Process::abort)) fails without being
//! stored. A run whose input is another run that failed waits (that
//! output isn't ready); the map's result is known as soon as a run
//! failed. A run whose input recomputes to the same tree is a cache hit.
//!
//! **Its result**: once every run has its result, the map's input and the
//! merged runs' `/out` trees are merged (directories may be shared; a path
//! written by two runs, or by a run and the input, is a conflict) and
//! published as a [`Tree`]: [`reader`](Map::reader) is the map as a
//! variable holding it, ready while it holds the tree for the inputs as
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

use purebin_posix::run::{In, Run, Tool};
use purebin_machine::Subsystem;
use purebin_posix::graph::{Node, Step};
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
    pub fn run(&mut self, tool: &'static Tool, argv: &[&str], inputs: &[In]) -> &'static Run {
        let id: Id = (tool as *const Tool as usize, argv.iter().map(|a| String::from(*a)).collect(), inputs.iter().map(|i| i.id()).collect());
        let run = *self.runs.entry(id).or_insert_with(|| tool.run(argv, inputs));
        run
    }

    /// Merges `run`'s output into the map's result.
    pub fn merge(&mut self, run: &'static Run) {
        if !self.merged.iter().any(|r| core::ptr::eq(*r, run)) {
            self.merged.push(run);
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

/// What a result was made from: each merged run's exit status and
/// output tree (its hash), or the runs that failed (label, status).
#[derive(PartialEq)]
enum Made {
    Ran(u32, [u8; 32]),
    Failed(String, u32),
}

/// A map's tree as a variable ([`Map::reader`]): ready while the map has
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
        purebin_machine::subsystem::register_subsystem(map);
        map
    }

    /// The output tree: the input and every merged run's output,
    /// read-only, for the inputs as they are (ready then). Mounted with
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

    /// The runs of its graph that failed (each ready, a nonzero status):
    /// a run behind one waits for its output, so the map can't wait for
    /// every run, and has its result (no tree) as soon as one failed.
    fn failures(&self) -> Vec<Made> {
        self.runs.borrow().values().filter_map(|r| r.outcome().filter(|(status, _)| *status != 0).map(|(status, _)| Made::Failed(r.label(), status))).collect()
    }

    /// What its result is made from as things are: the failures, if any;
    /// else the merged runs' outcomes, once each is ready.
    fn outcomes(&self) -> Option<Vec<Made>> {
        let failures = self.failures();
        if !failures.is_empty() {
            return Some(failures);
        }
        self.merged.borrow().iter().map(|r| r.outcome().map(|(status, out)| Made::Ran(status, out.hash()))).collect()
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

    /// Every merged run has its result, or a run failed: the input and the
    /// merged runs' outputs merged, or why not (failed runs, a conflict).
    fn conclude(&self) {
        let merged = self.merged.borrow();
        let failed: Vec<String> = self.failures().into_iter().map(|f| match f {
            Made::Failed(label, status) => format!("`{label}` failed (exit {status})"),
            Made::Ran(..) => unreachable!(),
        }).collect();
        let result = if failed.is_empty() {
            // What each wrote into `/out`.
            let outputs: Vec<(String, Tree)> = merged.iter().map(|r| (r.label(), r.outcome().expect("map: a run with its result").1.subtree("/out").unwrap_or_else(Tree::empty))).collect();
            merge(self.input.tree(), outputs.iter().map(|(label, out)| (label.clone(), out)))
        } else {
            Err(failed.join(", "))
        };
        match &result {
            Ok(_) => {
                self.publishes.set(self.publishes.get() + 1);
                purebin_machine::klog!("map {}: published ({} runs)", self.name, merged.len());
            }
            Err(why) => purebin_machine::klog!("map {}: no tree: {why}", self.name),
        }
        drop(merged);
        *self.made_from.borrow_mut() = self.outcomes().expect("map: every merged run ready");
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
    /// runs as they are (a tree, every run ready; or none, while the runs
    /// that failed are the same: its reader is ready only with a tree).
    fn ready(&self) -> bool {
        self.evaluated()
            && match &*self.result.borrow() {
                Some(Ok(_)) => self.runs.borrow().values().all(|r| r.ready()),
                Some(Err(_)) => true,
                None => false,
            }
            && self.outcomes().as_ref() == Some(&*self.made_from.borrow())
    }

    /// Its input, and, once the evaluation is for it, its runs (so it
    /// evaluates again before any run asks again); once one failed, only
    /// the failed ones (the rest may wait behind them: its result is
    /// known).
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.input);
        if self.evaluated() {
            let failed = !self.failures().is_empty();
            for run in self.runs.borrow().values() {
                if !failed || run.outcome().is_some_and(|(status, _)| status != 0) {
                    each(*run);
                }
            }
        }
    }

    /// Needed: a new evaluation if the input changed, else (every run
    /// ready: its inputs) the result.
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
    fn ready(&self) -> bool {
        self.0.ready() && matches!(*self.0.result.borrow(), Some(Ok(_)))
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
    /// The map's evaluation has no tree (a run failed, a conflict).
    fn failed(&self, report: &mut dyn FnMut(core::fmt::Arguments)) {
        if self.0.ready()
            && let Some(Err(why)) = &*self.0.result.borrow()
        {
            report(format_args!("map {}: no tree: {why}", self.0.name));
        }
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
impl purebin_posix::graph::ExitCode for Map {
    fn status(&self) -> Option<u32> {
        self.ready().then(|| u32::from(matches!(*self.result.borrow(), Some(Err(_)))))
    }
}

impl Subsystem for Map {
    fn summary(&self) {
        purebin_machine::klog!("  map {}: published {} times", self.name, self.publishes.get());
    }
}
