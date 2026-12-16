//! A mapped build step: tools run per item of an input tree, each run
//! decided on its own, and the layers the mapping returns, overlaid, make
//! the output tree. A run's output may be another's input, for a chain of
//! runs per item. The map knows only the layers: what they read is pulled
//! through their inputs, as everywhere in the graph.
//!
//! ```ignore
//! cache.use_for_runs();                      // runs answered from the action cache (else always executed)
//! let generate = purebin_run::Tool::new(k, "/bin/gen", |p, fds, files| {
//!     purebin_machine::syscalls!(p, { OPENAT => files.openat(), READ => fds.read(), /* ... */ });
//! })
//! .mount_read_only("/bin", purebin_posix::fs::Tree::empty().file("/gen", GEN))
//! .mount("/", input);
//! let step = Map::new("codegen", input, move |tree| {
//!     tree.files().into_iter().filter_map(|p| String::from_utf8(p).ok()) // an argument is text
//!         .filter(|p| p.ends_with(".def"))
//!         .map(|path| generate.run(&[&path]).into()) // each run's output, a layer
//!         .collect()
//! });
//! let site = serve.mount("/", step.reader()).run(&[]); // the layers overlaid; runs once published
//! ```
//!
//! A chain per item: a second tool whose input is the first one's output.
//!
//! ```ignore
//! let size = Tool::new(k, "/bin/size", |p, fds, files| { /* ... */ })
//!     .mount_read_only("/bin", purebin_posix::fs::Tree::empty().file("/size", SIZE));
//! let a = generate.run(&[path]);
//! let b = size.mount("/", a.output()).run(&[&h]);
//! b.into()                                   // the layer: only b's output goes into the result; a runs as b's input
//! ```
//!
//! **The inputs** are variables ([`Var`]: a `Source`, another
//! map's reader). The map's own input is what its mapping looks at. It
//! isn't in the result; a step after the map mounts both. Each run mounts
//! its own inputs, mounted on its tool ([`Tool::mount`]). A change is
//! a different tree, by content hash.
//!
//! **The mapping**, a function in the harness, looks at the map's input
//! tree and returns the layers ([`In`]: variables, each overlaid on the
//! ones before), usually runs' outputs, each run made by its tool with
//! its inputs mounted and arguments (`tool.mount(..).run(..)`); a layer may also be a part of a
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
//! behind): its readers fail until the next change (`purebin_run::tree`
//! of one answers with a failure). Steps that depend on each other's whole outputs are several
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
use alloc::vec::Vec;
use core::any::Any;
use core::cell::{Cell, OnceCell, RefCell};
use core::task::Poll;
use core::{fmt, mem};

use purebin_graph::{List, Node, Step};
use purebin_posix::fs::{Hold, Lost, MadeOf, Tree, Use, Var};
use purebin_run::{In, Run};

/// A mapped build step.
pub struct Map {
    name: &'static str,
    input: &'static dyn Var,
    mapping: Box<dyn Fn(&Tree) -> Vec<In>>,
    /// The input's tree the evaluation is for.
    seen: Cell<Option<MadeOf>>,
    /// The evaluation's layers, in order. The scheduler advances what the
    /// first that can go needs.
    layers: RefCell<Vec<Layer>>,
    /// The output tree, or why there's none.
    result: RefCell<Option<Result<Tree, String>>>,
    made_from: RefCell<Vec<Made>>,
    publishes: Cell<u32>,
    reader: OnceCell<&'static Reader>,
    /// Whether it was ready, kept for the revision
    /// ([`purebin_graph::revision`]): asking looks at every layer.
    kept_ready: purebin_graph::Kept<bool>,
}

/// A variable the mapping returned, with the holds that keep what makes
/// its tree ([`Var::hold`]): the runs behind it.
struct Layer {
    var: &'static dyn Var,
    _holds: Vec<Hold>,
}

/// What a result was made from, per layer: its tree, or none if it
/// failed.
type Made = Option<MadeOf>;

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
            kept_ready: purebin_graph::Kept::new(),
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
        self.seen.get() == Some(MadeOf::now(&self.input.tree()))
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
                .map(|l| (!l.failed()).then(|| MadeOf::now(&l.tree())))
                .collect(),
        )
    }

    /// A new evaluation for the input as it is now, with the layers the
    /// mapping returns. The last evaluation's holds stay while the mapping
    /// runs, so a run it asks for again is the same one with its result.
    /// Then they go: a run no layer holds any more lets go of its result.
    fn evaluate(&self, tree: &Tree) {
        self.input.used(tree, b"", Use::Contents);
        let returned = purebin_run::mapping(|| (self.mapping)(tree));
        let mut layers: Vec<Layer> = Vec::new();
        for i in returned {
            let var = i.var();
            if !layers.iter().any(|l| same(l.var, var)) {
                let mut holds = Vec::new();
                var.hold(&mut holds);
                layers.push(Layer { var, _holds: holds });
            }
        }
        self.evaluated_to(tree, layers, None);
    }

    /// It has `layers` for its input's `tree`, and `result` for now.
    fn evaluated_to(&self, tree: &Tree, layers: Vec<Layer>, result: Option<Result<Tree, String>>) {
        self.seen.set(Some(MadeOf::now(tree)));
        let old = mem::replace(&mut *self.layers.borrow_mut(), layers);
        drop(old);
        self.made_from.borrow_mut().clear();
        *self.result.borrow_mut() = result;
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
            Ok(Tree::overlay(&trees))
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
    purebin_graph::address(a) == purebin_graph::address(b)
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
        let at = purebin_graph::address(node);
        if !parts_.iter().any(|&p| purebin_graph::address(p) == at) {
            parts_.push(node);
        }
    } else {
        node.inputs(&mut |i| parts(i, parts_));
    }
}

impl Node for Map {
    /// True if the evaluation for the input as it is has its result, made
    /// from its layers as they are: a tree with every one ready, or no
    /// tree while the same ones have failed. Its reader is ready only with a
    /// tree.
    /// Kept for the revision, as a run's is.
    fn ready(&self) -> bool {
        self.kept_ready.get(|| {
            self.evaluated()
                && match &*self.result.borrow() {
                    Some(Ok(_)) => self.layers().iter().all(|l| l.ready()),
                    Some(Err(_)) => true,
                    None => false,
                }
                && self.outcomes().as_ref() == Some(&*self.made_from.borrow())
        })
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

    /// A new evaluation if the input changed, once its contents are here
    /// for the mapping to look at, else the result (its layers, its inputs,
    /// are ready or failed).
    fn advance(&self) -> Step {
        if self.evaluated() {
            self.conclude();
            return Step::Moved;
        }
        let tree = self.input.tree();
        match tree.here() {
            Poll::Pending => return Step::WaitsOutside,
            Poll::Ready(Ok(())) => self.evaluate(&tree),
            Poll::Ready(Err(Lost)) if self.input.lost() => {} // made again
            Poll::Ready(Err(Lost)) => {
                let why = Err(String::from("its input can't be had"));
                self.evaluated_to(&tree, Vec::new(), Some(why));
            }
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
    /// The layers. A lost file reaches every one, since which one lost it
    /// isn't known: its runs decide again, and those whose records hold
    /// their files hit.
    fn parts(&self, each: &mut dyn FnMut(&'static dyn Var)) {
        for l in self.0.layers() {
            each(l);
        }
    }
    /// Goes to its layers
    /// ([`used_in_layers`](purebin_posix::fs::used_in_layers)), if `tree`
    /// is the map's tree now.
    fn used(&self, tree: &Tree, at: &[u8], what: Use) {
        if !matches!(&*self.0.result.borrow(), Some(Ok(t)) if t.is(tree)) {
            return;
        }
        let layers = self.0.layers();
        let trees: Vec<Tree> = layers.iter().map(|l| l.tree()).collect();
        purebin_posix::fs::used_in_layers(&layers, &trees, tree, at, what);
    }
    /// Nothing: the map holds its layers, and lets go of one its mapping
    /// no longer returns.
    fn hold(&self, _holds: &mut Vec<Hold>) {}
}
