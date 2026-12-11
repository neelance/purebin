//! A mapped build step: tools run per item of an input tree, each run
//! decided on its own, and the outputs the mapping merges make the output
//! tree. A run's output may be another's input, for a chain of runs per
//! item.
//!
//! ```ignore
//! cache.use_for_runs();                      // runs answered from the action cache (else always executed)
//! let generate = purebin_run::Tool::new(k, "/bin/gen", &["/"], |p, fds, files| {
//!     purebin_machine::syscalls!(p, { OPENAT => files.openat(), READ => fds.read(), /* ... */ });
//! }).files("/bin", purebin_posix::fs::Tree::empty().file("/gen", GEN));
//! let step = Map::new("codegen", input, move |tree, g| {
//!     for path in purebin_map::files(tree).iter().filter(|p| p.ends_with(".def")) {
//!         let run = g.run(generate, &[path], &[input.into()]);
//!         g.merge(run);
//!     }
//! });
//! let site = serve.run(&[], &[step.reader().into()]); // the merged outputs, read-only; executes once published
//! ```
//!
//! A chain per item: a second tool whose input is the first one's output.
//!
//! ```ignore
//! let size = Tool::new(k, "/bin/size", &["/"], |p, fds, files| { /* ... */ }).files("/bin", purebin_posix::fs::Tree::empty().file("/size", SIZE));
//! let a = g.run(generate, &[path], &[input.into()]);
//! let b = g.run(size, &[&h], &[a.into()]);
//! g.merge(b);                                // only b's output goes into the result
//! ```
//!
//! **The inputs** are variables ([`Var`]: a `Source`, a timeline, another
//! map's reader). The map's own input is what its mapping looks at. It
//! isn't in the result; a step after the map mounts both. Each run mounts
//! its own inputs at its tool's mount points ([`Tool::new`]). A change is
//! a different tree, by content hash.
//!
//! **The mapping**, a function in the harness, looks at the map's input
//! tree and says which runs there are, each by its tool, arguments and
//! inputs. What a run reads and writes is seen from the run. The mapping is
//! called again whenever the map's input changes. A run asked for again
//! (the same tool, arguments and inputs) is the same one, so its result
//! stays.
//!
//! **A run** ([`Run`]) is decided by the engine the harness picked
//! whenever its inputs change, as any run is. With the action cache
//! (`purebin_cache`), a record whose reads hold, from this boot or an
//! earlier one, is its result, and a failure is a result too: a hit on it
//! fails again without executing the tool. A run whose input recomputes to
//! the same tree is a hit. Executions that don't depend on each other go at
//! once, on all the cores. A run whose input is a failed run's output is
//! behind a failure (`purebin_graph::Node::failed`): it never executes,
//! and the runs beside it go on.
//!
//! **Its result.** Once every run has its result or is behind a failure,
//! the merged runs' outputs
//! are overlaid, each on the ones before. Directories may be shared; of a
//! path written by two runs, the later one's wins. The result is published
//! as a [`Tree`], and [`reader`](Map::reader) is the map as a variable
//! holding it, ready while it holds the tree for the inputs as they are.
//! Programs that mount it start then, each run given the tree published
//! when it started. Failed runs are a result too, without a tree, naming
//! each run that failed (not those behind them): the map's exit code is 1,
//! and its readers fail until the next change. Steps
//! that depend on each other's whole outputs are several `Map`s, one's
//! reader the next one's input.
//!
//! Shortcut: unless a tool has a label (`tool.identity`), the cache key is
//! the kernel identity, the tool's position in the kernel and the run's
//! arguments, so a harness change misses.

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::{fmt, mem, ptr};

use purebin_graph::{ExitCode, Node, Step};
use purebin_posix::fs::{Tree, Var};
use purebin_run::{In, Run, Tool};

/// What identifies a run: its tool, arguments and inputs.
type Id = (usize, Vec<String>, Vec<usize>);

/// The runs a mapping asks for ([`Map::new`]): runs of any tools, each an
/// input of others or merged into the result.
pub struct Graph {
    runs: BTreeMap<Id, &'static Run>,
    merged: Vec<&'static Run>,
}

impl Graph {
    /// The run of `tool` with arguments `args` and `inputs`, one per mount
    /// point of the tool (a variable, or a run's output). [`Tool`] keeps
    /// one run for them, so asking twice for the same is one run.
    pub fn run(&mut self, tool: &'static Tool, args: &[&str], inputs: &[In]) -> &'static Run {
        let id: Id = (
            tool as *const Tool as usize,
            args.iter().map(|a| String::from(*a)).collect(),
            inputs.iter().map(|i| i.id()).collect(),
        );
        self.runs
            .entry(id)
            .or_insert_with(|| tool.run(args, inputs))
    }

    /// Merges `run`'s output into the map's result.
    pub fn merge(&mut self, run: &'static Run) {
        if !self.merged.iter().any(|r| ptr::eq(*r, run)) {
            self.merged.push(run);
        }
    }
}

/// The paths of the regular files in `tree`, absolute and sorted, for
/// mappings. Nothing is fetched.
pub fn files(tree: &Tree) -> Vec<String> {
    tree.files()
}

/// A mapped build step.
pub struct Map {
    name: &'static str,
    input: &'static dyn Var,
    mapping: Box<dyn Fn(&Tree, &mut Graph)>,
    /// The input's tree's hash the evaluation is for.
    seen: Cell<Option<[u8; 32]>>,
    /// The evaluation's runs, and those merged. The scheduler advances
    /// the first that can go, in order.
    runs: RefCell<BTreeMap<Id, &'static Run>>,
    merged: RefCell<Vec<&'static Run>>,
    /// The output tree, or why there's none.
    result: RefCell<Option<Result<Tree, String>>>,
    made_from: RefCell<Vec<Made>>,
    publishes: Cell<u32>,
    reader: OnceCell<&'static Reader>,
    /// Whether it was ready in a graph pass ([`purebin_graph::pass`]):
    /// asking looks at every run.
    ready_in: Cell<Option<(u64, bool)>>,
}

/// What a result was made from: each merged run's exit status and output
/// tree's hash, or the runs that failed (label, status), or else those
/// behind a failure outside the map (label).
#[derive(PartialEq)]
enum Made {
    Ran(u32, [u8; 32]),
    Failed(String, u32),
    Behind(String),
}

struct Reader(&'static Map);

impl Map {
    /// A step named `name` over `input`, whose `mapping` asks the
    /// [`Graph`] for its runs and says which outputs make the result.
    /// Lives for the rest of the run.
    pub fn new(
        name: &'static str,
        input: &'static dyn Var,
        mapping: impl Fn(&Tree, &mut Graph) + 'static,
    ) -> &'static Map {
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
            ready_in: Cell::new(None),
            reader: OnceCell::new(),
        }));
        let _ = map.reader.set(Box::leak(Box::new(Reader(map))));
        map
    }

    /// The output tree, every merged run's output, read-only; ready while
    /// it's for the inputs as they are. Mounted with `files.mount`, a
    /// program's run sees one published tree throughout, even when a new
    /// one is published meanwhile.
    pub fn reader(&'static self) -> &'static dyn Var {
        *self.reader.get().expect("map: its reader")
    }

    /// The runs its mapping asked for when it last looked at its input, in
    /// order: for showing them (`purebin_dashboard`'s groups).
    pub fn runs(&self) -> Vec<&'static Run> {
        self.runs.borrow().values().copied().collect()
    }

    /// How often an output tree was published.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }

    /// True if the evaluation is for the input as it is.
    fn evaluated(&self) -> bool {
        self.seen.get() == Some(self.input.tree().hash())
    }

    /// The runs of its graph that ended with a nonzero status.
    fn failures(&self) -> Vec<Made> {
        self.runs
            .borrow()
            .values()
            .filter_map(|r| {
                r.outcome()
                    .filter(|(status, _)| *status != 0)
                    .map(|(status, _)| Made::Failed(r.label(), status))
            })
            .collect()
    }

    /// What its result would be made from now, once every run is ready or
    /// behind a failure: the runs that failed, if any; else those behind a
    /// failure (of an input from outside the map); else the merged runs'
    /// outcomes.
    fn outcomes(&self) -> Option<Vec<Made>> {
        let runs = self.runs.borrow();
        if !runs.values().all(|r| r.ready() || r.failed()) {
            return None;
        }
        let failures = self.failures();
        if !failures.is_empty() {
            return Some(failures);
        }
        let behind: Vec<Made> = runs
            .values()
            .filter(|r| r.failed())
            .map(|r| Made::Behind(r.label()))
            .collect();
        if !behind.is_empty() {
            return Some(behind);
        }
        drop(runs);
        self.merged
            .borrow()
            .iter()
            .map(|r| {
                r.outcome()
                    .map(|(status, out)| Made::Ran(status, out.hash()))
            })
            .collect()
    }

    /// A new evaluation for the input as it is now, with the runs the
    /// mapping asks for. One asked for again is the same run and keeps its
    /// result; one no evaluation uses lets go of its output.
    fn evaluate(&self) {
        self.seen.set(Some(self.input.tree().hash()));
        let mut g = Graph {
            runs: BTreeMap::new(),
            merged: Vec::new(),
        };
        (self.mapping)(&self.input.tree(), &mut g);
        let old = mem::replace(&mut *self.runs.borrow_mut(), g.runs);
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

    /// Called once every run has its result or is behind a failure: sets
    /// the merged outputs as the result, or the failed runs as why not.
    fn conclude(&self) {
        let made = self.outcomes().expect("map: every run ready or failed");
        let merged = self.merged.borrow();
        let failed: Vec<String> = made
            .iter()
            .filter_map(|m| match m {
                Made::Ran(..) => None,
                Made::Failed(label, status) => Some(format!("`{label}` failed (exit {status})")),
                Made::Behind(label) => Some(format!("`{label}` is behind a failure")),
            })
            .collect();
        let result = if failed.is_empty() {
            let outputs: Vec<Tree> = merged
                .iter()
                .map(|r| r.outcome().expect("map: a run with its result").1)
                .collect();
            Ok(merge(&outputs))
        } else {
            Err(failed.join(", "))
        };
        if result.is_ok() {
            self.publishes.set(self.publishes.get() + 1);
        }
        drop(merged);
        *self.made_from.borrow_mut() = made;
        *self.result.borrow_mut() = Some(result);
    }
}

/// The runs' outputs in one tree, each overlaid on the ones before
/// ([`Tree::overlay`]). Their files are shared, not fetched. Merged in
/// halves, each half's over the one before: overlaying is associative, so
/// the files are the same as one after the other, but the overlays nest
/// only log₂ n deep. Looking into an overlay by path goes through each one
/// below it, and a chain of a thousand outputs overflows the kernel's stack.
fn merge(outputs: &[Tree]) -> Tree {
    match outputs {
        [] => Tree::empty(),
        [one] => Tree::empty().overlay(one),
        _ => {
            let (lower, upper) = outputs.split_at(outputs.len() / 2);
            merge(lower).overlay(&merge(upper))
        }
    }
}

impl Node for Map {
    /// True if the evaluation for the input as it is has its result, made
    /// from its runs as they are: a tree with every run ready, or no tree
    /// while the same runs have failed. Its reader is ready only with a
    /// tree.
    /// Kept for the graph pass under way, as a run's is.
    fn ready(&self) -> bool {
        let pass = purebin_graph::pass();
        if let (Some(p), Some((q, ready))) = (pass, self.ready_in.get())
            && p == q
        {
            return ready;
        }
        let ready = self.evaluated()
            && match &*self.result.borrow() {
                Some(Ok(_)) => self.runs.borrow().values().all(|r| r.ready()),
                Some(Err(_)) => true,
                None => false,
            }
            && self.outcomes().as_ref() == Some(&*self.made_from.borrow());
        if let Some(p) = pass {
            self.ready_in.set(Some((p, ready)));
        }
        ready
    }

    /// Its input and, once the evaluation is for it, its runs, so it
    /// evaluates again before any run asks again. Not those behind a
    /// failure: they never become ready, and are settled.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.input);
        if self.evaluated() {
            for run in self.runs.borrow().values() {
                if !run.failed() {
                    each(*run);
                }
            }
        }
    }

    /// Its name and its runs, as the mapping last asked for them.
    fn group(&self) -> Option<(&'static str, Vec<&'static dyn Node>)> {
        let runs = self
            .runs
            .borrow()
            .values()
            .map(|&r| r as &'static dyn Node)
            .collect();
        Some((self.name, runs))
    }

    /// A new evaluation if the input changed, else the result (its runs,
    /// its inputs, are ready).
    fn advance(&self) -> Step {
        if !self.evaluated() {
            self.evaluate();
        } else {
            self.conclude();
        }
        Step::Moved
    }
}

/// Ready while there's a tree for the inputs as they are: every run ended
/// without failing. A program mounting it starts then.
impl Node for Reader {
    fn ready(&self) -> bool {
        self.0.ready() && matches!(*self.0.result.borrow(), Some(Ok(_)))
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
    /// The map has no tree for the inputs as they are, or is behind a
    /// failure.
    fn failed(&self) -> bool {
        self.0.failed() || (self.0.ready() && matches!(*self.0.result.borrow(), Some(Err(_))))
    }
    /// Reports the runs that failed, when the map's evaluation has no tree.
    fn why_failed(&self, report: &mut dyn FnMut(fmt::Arguments<'_>)) {
        if self.0.ready()
            && let Some(Err(why)) = &*self.0.result.borrow()
        {
            report(format_args!("map {}: no tree: {why}", self.0.name));
        }
    }
}

/// Every merged run's output in one tree. Empty while the map has none:
/// before the first result, while a new evaluation goes on, or after a
/// failed one.
impl Var for Reader {
    fn tree(&self) -> Tree {
        match &*self.0.result.borrow() {
            Some(Ok(tree)) => tree.clone(),
            _ => Tree::empty(),
        }
    }
    /// All its runs decide again, since which one's output lost the file
    /// isn't known. Those whose records hold their files hit.
    fn lost(&self) -> bool {
        let runs: Vec<&'static Run> = self.0.runs.borrow().values().copied().collect();
        runs.iter().fold(false, |any, r| r.lost() | any)
    }
    fn used(&self) {
        let runs: Vec<&'static Run> = self.0.runs.borrow().values().copied().collect();
        for r in runs {
            Var::used(r.output());
        }
    }
}

/// Known once the evaluation for the inputs as they are has its result: 0
/// for a tree, 1 for none. When a run failed, the reader names it
/// ([`Node::why_failed`]).
impl ExitCode for Map {
    fn status(&self) -> Option<u32> {
        self.ready()
            .then(|| u32::from(matches!(*self.result.borrow(), Some(Err(_)))))
    }
}
