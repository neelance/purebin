//! A mapped build step: tools run per item of an input tree, each run
//! decided on its own, and the layers the mapping returns, overlaid, make
//! the output tree. A run's output may be another's input, for a chain of
//! runs per item. The map knows only the layers: what they read is pulled
//! through their inputs, as everywhere in the graph.
//!
//! ```ignore
//! cache.use_for_runs();                      // runs answered from the action cache (else always executed)
//! let generate = purebin_run::Tool::new(k, "/bin/gen", &["/"], |p, fds, files| {
//!     purebin_machine::syscalls!(p, { OPENAT => files.openat(), READ => fds.read(), /* ... */ });
//! }).files("/bin", purebin_posix::fs::Tree::empty().file("/gen", GEN));
//! let step = Map::new("codegen", input, move |tree| {
//!     purebin_map::files(tree).filter(|p| p.ends_with(".def"))
//!         .map(|path| generate.run(&[&path], &[input.into()]).into()) // each run's output, a layer
//!         .collect()
//! });
//! let site = serve.run(&[], &[step.reader().into()]); // the layers overlaid, read-only; executes once published
//! ```
//!
//! A chain per item: a second tool whose input is the first one's output.
//!
//! ```ignore
//! let size = Tool::new(k, "/bin/size", &["/"], |p, fds, files| { /* ... */ }).files("/bin", purebin_posix::fs::Tree::empty().file("/size", SIZE));
//! let a = generate.run(&[path], &[input.into()]);
//! let b = size.run(&[&h], &[a.output().into()]);
//! b.into()                                   // the layer: only b's output goes into the result; a runs as b's input
//! ```
//!
//! **The inputs** are variables ([`Var`]: a `Source`, another
//! map's reader). The map's own input is what its mapping looks at. It
//! isn't in the result; a step after the map mounts both. Each run mounts
//! its own inputs at its tool's mount points ([`Tool::new`]). A change is
//! a different tree, by content hash.
//!
//! **The mapping**, a function in the harness, looks at the map's input
//! tree and returns the layers ([`In`]: variables, each overlaid on the
//! ones before), usually runs' outputs, each run made by its tool with
//! arguments and inputs (`tool.run`); a layer may also be a part of a
//! run's output (`run.output().at(..)`) or another map's reader. A run
//! made but neither a layer nor read by one isn't needed, so it doesn't
//! run. What a run reads
//! and writes is seen from the run. The mapping is called again whenever
//! the map's input changes. A run asked for again (the same tool,
//! arguments and inputs) is the same one, so its result stays: the map
//! holds its layers ([`Hold`]: the runs behind them), and each run holds
//! the runs it reads, and the last evaluation's holds stay while the
//! mapping runs. Then they go, and a run no layer needs any more lets go
//! of its result (asked for again later, it decides again: a cache hit,
//! or an execution with the plain engine). The runs the harness asks for
//! itself, outside a mapping, keep theirs for good.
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
//! **Its result.** Once every layer is ready or has failed, the layers
//! are overlaid, each on the ones before. Directories may be shared; of a
//! path in two layers, the later one's wins. The result is published as
//! a [`Tree`], and [`reader`](Map::reader) is the map as a variable
//! holding it, ready while it holds the tree for the inputs as they are.
//! Programs that mount it start then, each run given the tree published
//! when it started. Failed layers are a result too, without a tree, saying
//! where each one's failure starts (a run that failed, one a layer is
//! behind): the map's exit code is 1, and its readers fail until the next
//! change. Steps that depend on each other's whole outputs are several
//! `Map`s, one's reader the next one's input.
//!
//! Shortcut: unless a tool has a label (`tool.identity`), the cache key is
//! the kernel identity, the tool's position in the kernel and the run's
//! arguments, so a harness change misses.

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::{self, Vec};
use core::any::Any;
use core::cell::{Cell, OnceCell, RefCell};
use core::{fmt, mem, ptr};

use purebin_graph::{ExitCode, List, Node, Step};
use purebin_posix::fs::{Hold, Tree, Var};
use purebin_run::{In, Run};

/// The paths of the regular files in `tree`, absolute and sorted, for
/// mappings. Nothing is fetched.
pub fn files(tree: &Tree) -> vec::IntoIter<String> {
    tree.files().into_iter()
}

/// A mapped build step.
pub struct Map {
    name: &'static str,
    input: &'static dyn Var,
    mapping: Box<dyn Fn(&Tree) -> Vec<In>>,
    /// The input's tree's hash the evaluation is for.
    seen: Cell<Option<[u8; 32]>>,
    /// The evaluation's layers, in order. The scheduler advances what the
    /// first that can go needs.
    layers: RefCell<Vec<Layer>>,
    /// The output tree, or why there's none.
    result: RefCell<Option<Result<Tree, String>>>,
    made_from: RefCell<Vec<Made>>,
    publishes: Cell<u32>,
    reader: OnceCell<&'static Reader>,
    /// Whether it was ready in a graph pass ([`purebin_graph::pass`]):
    /// asking looks at every layer.
    ready_in: Cell<Option<(u64, bool)>>,
}

/// A variable the mapping returned, with the holds that keep what makes
/// its tree ([`Var::hold`]): the runs behind it.
struct Layer {
    var: &'static dyn Var,
    _holds: Vec<Hold>,
}

/// What a result was made from, per layer: its tree's hash, or none if it
/// failed.
type Made = Option<[u8; 32]>;

struct Reader(&'static Map);

impl Map {
    /// A step named `name` over `input`, whose `mapping` returns the layers
    /// of the result for the input's tree: variables, each overlaid on the
    /// ones before (a run's output, `run.into()`; a part of one; another
    /// map's reader). Lives for the rest of the run.
    pub fn new(
        name: &'static str,
        input: &'static dyn Var,
        mapping: impl Fn(&Tree) -> Vec<In> + 'static,
    ) -> &'static Map {
        let map: &'static Map = Box::leak(Box::new(Map {
            name,
            input,
            mapping: Box::new(mapping),
            seen: Cell::new(None),
            layers: RefCell::default(),
            result: RefCell::new(None),
            made_from: RefCell::default(),
            publishes: Cell::new(0),
            ready_in: Cell::new(None),
            reader: OnceCell::new(),
        }));
        let _ = map.reader.set(Box::leak(Box::new(Reader(map))));
        map
    }

    /// The output tree, every layer overlaid, read-only; ready while it's
    /// for the inputs as they are. Mounted with `files.mount`, a program's
    /// run sees one published tree throughout, even when a new one is
    /// published meanwhile.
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

    /// The layers, a copy: asking them may ask the map again.
    fn layers(&self) -> Vec<&'static dyn Var> {
        self.layers.borrow().iter().map(|l| l.var).collect()
    }

    /// What its result would be made from now, once every layer is ready
    /// or failed.
    fn outcomes(&self) -> Option<Vec<Made>> {
        let layers = self.layers();
        if !layers.iter().all(|l| l.ready() || l.failed()) {
            return None;
        }
        Some(
            layers
                .iter()
                .map(|l| (!l.failed()).then(|| l.tree().hash()))
                .collect(),
        )
    }

    /// A new evaluation for the input as it is now, with the layers the
    /// mapping returns. The last evaluation's holds stay while the mapping
    /// runs, so a run it asks for again is the same one with its result.
    /// Then they go: a run no layer holds any more lets go of its result.
    fn evaluate(&self) {
        let tree = self.input.tree();
        self.seen.set(Some(tree.hash()));
        let returned = purebin_run::mapping(|| (self.mapping)(&tree));
        let mut layers: Vec<Layer> = Vec::new();
        for i in returned {
            let var = i.var();
            if !layers.iter().any(|l| same(l.var, var)) {
                let mut holds = Vec::new();
                var.hold(&mut holds);
                layers.push(Layer { var, _holds: holds });
            }
        }
        let old = mem::replace(&mut *self.layers.borrow_mut(), layers);
        drop(old);
        *self.result.borrow_mut() = None;
    }

    /// Called once every layer is ready or failed: sets them overlaid as
    /// the result, or where the failures start as why not.
    fn conclude(&self) {
        let made = self.outcomes().expect("map: every layer ready or failed");
        let layers = self.layers();
        let mut why: Vec<String> = Vec::new();
        for (l, m) in layers.iter().zip(&made) {
            if m.is_none() {
                let start = failure_start(*l);
                if !why.contains(&start) {
                    why.push(start);
                }
            }
        }
        let result = if why.is_empty() {
            let trees: Vec<Tree> = layers.iter().map(|l| l.tree()).collect();
            Ok(merge(&trees))
        } else {
            Err(why.join("; "))
        };
        if result.is_ok() {
            self.publishes.set(self.publishes.get() + 1);
        }
        *self.made_from.borrow_mut() = made;
        *self.result.borrow_mut() = Some(result);
    }
}

/// True if `a` and `b` are the same variable.
fn same(a: &'static dyn Var, b: &'static dyn Var) -> bool {
    ptr::addr_eq(a as *const dyn Var, b as *const dyn Var)
}

/// Where the failure of `layer` starts: what it and its inputs, all the
/// way down, say of their own failures ([`Node::why_failed`]), inside the
/// map or not.
fn failure_start(layer: &'static dyn Var) -> String {
    let mut list = List::new();
    purebin_graph::walk(&[layer], &mut list);
    let mut why = Vec::new();
    purebin_graph::failures(&list, &mut |w| why.push(format!("{w}")));
    why.join("; ")
}

/// Puts into `parts` the runs and steps (nodes with [`Node::group`]) that
/// `node` is made of: itself if it's one, else those of its inputs.
fn parts(node: &'static dyn Node, parts_: &mut Vec<&'static dyn Node>) {
    let is_run = (node as &'static dyn Any).downcast_ref::<Run>().is_some();
    if is_run || node.group().is_some() {
        if !parts_.iter().any(|p| ptr::addr_eq(*p, node)) {
            parts_.push(node);
        }
    } else {
        node.inputs(&mut |i| parts(i, parts_));
    }
}

/// The layers' trees in one tree, each overlaid on the ones before
/// ([`Tree::overlay`]). Their files are shared, not fetched. Merged in
/// halves, each half's over the one before: overlaying is associative, so
/// the files are the same as one after the other, but the overlays nest
/// only log₂ n deep. Looking into an overlay by path goes through each one
/// below it, and a chain of a thousand layers overflows the kernel's stack.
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
    /// from its layers as they are: a tree with every one ready, or no
    /// tree while the same ones have failed. Its reader is ready only with a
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
                Some(Ok(_)) => self.layers().iter().all(|l| l.ready()),
                Some(Err(_)) => true,
                None => false,
            }
            && self.outcomes().as_ref() == Some(&*self.made_from.borrow());
        if let Some(p) = pass {
            self.ready_in.set(Some((p, ready)));
        }
        ready
    }

    /// Its input and, once the evaluation is for it, its layers (and
    /// through them what they read), so it evaluates again before any run
    /// asks again. Not those that failed: they never become ready, and are
    /// settled.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.input);
        if self.evaluated() {
            for layer in self.layers() {
                if !layer.failed() {
                    each(layer);
                }
            }
        }
    }

    /// Its name and the runs and steps its layers are made of, as the
    /// mapping last returned them.
    fn group(&self) -> Option<(&'static str, Vec<&'static dyn Node>)> {
        let mut found = Vec::new();
        for layer in self.layers() {
            parts(layer, &mut found);
        }
        Some((self.name, found))
    }

    /// A new evaluation if the input changed, else the result (its layers,
    /// its inputs, are ready or failed).
    fn advance(&self) -> Step {
        if !self.evaluated() {
            self.evaluate();
        } else {
            self.conclude();
        }
        Step::Moved
    }
}

/// Ready while there's a tree for the inputs as they are: every layer is
/// ready. A program mounting it starts then.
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
    /// Reports where its layers' failures start, when the map's evaluation
    /// has no tree.
    fn why_failed(&self, report: &mut dyn FnMut(fmt::Arguments<'_>)) {
        if self.0.ready()
            && let Some(Err(why)) = &*self.0.result.borrow()
        {
            report(format_args!("map {}: no tree: {why}", self.0.name));
        }
    }
}

/// Every layer overlaid in one tree. Empty while the map has none:
/// before the first result, while a new evaluation goes on, or after a
/// failed one.
impl Var for Reader {
    fn tree(&self) -> Tree {
        match &*self.0.result.borrow() {
            Some(Ok(tree)) => tree.clone(),
            _ => Tree::empty(),
        }
    }
    /// Every layer is told, since which one lost the file isn't known: its
    /// runs decide again, and those whose records hold their files hit.
    fn lost(&self) -> bool {
        self.0.layers().iter().fold(false, |any, l| l.lost() | any)
    }
    fn used(&self) {
        for l in self.0.layers() {
            l.used();
        }
    }
}

/// Known once the evaluation for the inputs as they are has its result: 0
/// for a tree, 1 for none. When a layer failed, the reader says why
/// ([`Node::why_failed`]).
impl ExitCode for Map {
    fn status(&self) -> Option<u32> {
        self.ready()
            .then(|| u32::from(matches!(*self.result.borrow(), Some(Err(_)))))
    }
}
