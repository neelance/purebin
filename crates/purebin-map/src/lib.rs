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
//! [`Reads`]) and writes into `/out`, a fresh empty tree of its own. Runs
//! don't see each other's output, so their order doesn't matter; all
//! pending runs start at once (programs on the one CPU, interleaved).
//! Whenever an input changes, the map asks the action cache
//! ([`purebin_host::cache`]) about every run the mapping says: a record of
//! a run with the same arguments whose reads hold (from this boot, from
//! memory, or an earlier one) is its result; a run with the same key in
//! flight is waited for; else the tool runs, and its output and reads are
//! stored, whatever its exit status (a failure is a result: a hit on it
//! fails again without running the tool). The map keeps no runs of its
//! own beyond the ones going: an input that changed while a run went
//! makes the cache miss when it's asked again, and the run goes again. A
//! run the kernel aborts ([`Program::abort`]) fails without being stored;
//! it's tried again when an input changes.
//!
//! **The output tree**: once every run has its output, the input and all
//! `/out` trees are merged (directories may be shared; a path written by
//! two runs, or by a run and the input, is a conflict) and published as a
//! [`Tree`]: [`reader`](Map::reader) is the map as a variable holding it,
//! and programs that mount it start once it's published, each run given
//! the tree published when it started. A conflict or a failed run
//! publishes nothing: readers keep the last good tree, the kernel goes on,
//! and the next change of an input tries again. Steps that depend on each
//! other's outputs are several `Map`s, one's reader the next one's input.
//!
//! Shortcut: the cache key is the kernel identity, the step's name and the
//! run's arguments (a harness change misses).

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};


use purebin::kernel::{EXIT_ABORTED, Ended, Kernel, Node, Program, Subsystem, Template};
use purebin_host::cache::{Answer, Cache, Key};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{FileSystem, Files, Item, Mounted, Ram, Reads, Tree, Var, walk};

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

/// The tool: its template, and the harness's setup for each run's process.
struct Tool {
    template: &'static Template,
    setup: Box<dyn Fn(&'static Program, &'static Fds, &'static Files)>,
}

/// An input of every run: where it's mounted (`/` for the map's own).
struct Input {
    at: &'static str,
    var: &'static dyn Var,
    /// What it shows now (for the mapping, and checking recorded reads).
    now: &'static dyn FileSystem,
    /// Checks a run's reads of it.
    check: &'static Reads,
}

/// A process running the tool for one run.
struct Worker {
    program: &'static Program,
    /// Its reads, one set per input.
    reads: Vec<&'static Reads>,
    /// The tree behind its `/out`.
    out: &'static Ram,
    /// The run it does, and what it's stored under.
    argv: Vec<String>,
    key: Key,
}

enum State {
    /// To ask the cache about: a hit, a wait, or a run.
    Asking,
    /// A run with its key is in flight elsewhere: ask again once this
    /// node is current.
    Waiting(&'static dyn Node),
    /// A worker runs it.
    Running,
    /// Its exit status (an abort's: [`EXIT_ABORTED`]) and output.
    Ended(u32, Tree),
}

/// A run the mapping asks for (by its arguments, in [`Map`]'s `runs`).
struct Run {
    /// What it's looked up and stored under in the cache.
    key: Key,
    state: State,
}

/// A mapped build step (see the [module docs](self)).
pub struct Map {
    cache: &'static Cache,
    name: &'static str,
    /// The map's own input first, then the others ([`mount`](Map::mount)).
    inputs: RefCell<Vec<Input>>,
    mapping: Box<dyn Fn(&dyn FileSystem, &mut Runs)>,
    tool: RefCell<Option<Tool>>,
    workers: RefCell<Vec<Worker>>,
    /// The runs the mapping asks for now, by arguments.
    runs: RefCell<BTreeMap<Vec<String>, Run>>,
    /// Itself, as the node that runs what it claims.
    me: Cell<Option<&'static Map>>,
    /// The inputs' trees' hashes as last mapped.
    seen: RefCell<Option<Vec<[u8; 32]>>>,
    /// Something changed since the last publish (or failure report).
    dirty: Cell<bool>,
    /// The published tree (empty before the first publish).
    merged: RefCell<Tree>,
    ran: Cell<u32>,
    hits: Cell<u32>,
    publishes: Cell<u32>,
    /// The last result wasn't published (a run failed, or a conflict).
    failed: Cell<bool>,
}

impl Map {
    /// A step named `name` (its runs' cache records are under that name)
    /// over `input`, whose runs `mapping` says. Give it its tool with
    /// [`tool`](Self::tool). Lives for the rest of the run.
    pub fn new(cache: &'static Cache, name: &'static str, input: &'static dyn Var, mapping: impl Fn(&dyn FileSystem, &mut Runs) + 'static) -> &'static Map {
        let map: &'static Map = Box::leak(Box::new(Map {
            cache,
            name,
            inputs: RefCell::default(),
            mapping: Box::new(mapping),
            tool: RefCell::new(None),
            workers: RefCell::default(),
            runs: RefCell::default(),
            me: Cell::new(None),
            seen: RefCell::new(None),
            dirty: Cell::new(false),
            merged: RefCell::new(Tree::empty()),
            ran: Cell::new(0),
            hits: Cell::new(0),
            publishes: Cell::new(0),
            failed: Cell::new(false),
        }));
        map.me.set(Some(map));
        map.add_input("/", input);
        purebin::kernel::register_subsystem(map);
        map
    }

    fn add_input(&self, at: &'static str, var: &'static dyn Var) {
        let now = Mounted::Var(var).latest();
        let check = Reads::new(now, now, Some(var), at.trim_start_matches('/').as_bytes());
        self.inputs.borrow_mut().push(Input { at, var, now, check });
    }

    /// The tool: `elf` (a template named after the step). Each run is a
    /// process of its own, made when it starts and released when it's
    /// done, with its own descriptors and files (the input at `/`, its
    /// output at `/out`); `setup` gives each its syscall table.
    pub fn tool(&'static self, k: &mut Kernel, elf: &'static [u8], setup: impl Fn(&'static Program, &'static Fds, &'static Files) + 'static) -> &'static Map {
        assert!(self.tool.borrow().is_none(), "map {}: one tool", self.name);
        let template = k.template(self.name, elf);
        *self.tool.borrow_mut() = Some(Tool { template, setup: Box::new(setup) });
        self
    }

    /// Gives every run `var` at `at` too (absolute), read-only: an input
    /// besides the map's own, whose reads are part of each run's cache key
    /// and whose changes run it again. A tool's setup mustn't mount inputs
    /// itself (the map couldn't check them; it panics).
    pub fn mount(&'static self, at: &'static str, var: &'static dyn Var) -> &'static Map {
        assert!(at.starts_with('/') && at != "/", "map {}: mount point must be absolute, not /: {at}", self.name);
        self.add_input(at, var);
        self
    }

    /// The inputs' trees' hashes now.
    fn hashes(&self) -> Vec<[u8; 32]> {
        self.inputs.borrow().iter().map(|i| i.var.tree().hash()).collect()
    }

    /// The output tree: the input and every run's output, read-only (empty
    /// until the first publish). Mounted with `files.mount`, a program's
    /// run sees one published tree throughout, also when a new one is
    /// published meanwhile.
    pub fn reader(&'static self) -> &'static dyn Var {
        self
    }

    /// How often the tool ran (cache misses).
    pub fn runs(&self) -> u32 {
        self.ran.get()
    }

    /// How often the action cache answered for a run: also one whose reads
    /// still held when an input changed, and each run that ran, once
    /// stored.
    pub fn hits(&self) -> u32 {
        self.hits.get()
    }

    /// How often an output tree was published.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }

    fn all_ended(&self) -> bool {
        self.runs.borrow().values().all(|r| matches!(r.state, State::Ended(..)))
    }

    /// True when nothing is left to do for the inputs as they are now:
    /// every run ended, and the result is published or reported.
    fn settled(&self) -> bool {
        self.seen.borrow().as_ref() == Some(&self.hashes()) && !self.dirty.get() && self.all_ended()
    }

    /// A worker's run ended: it exited with a status (a result, stored
    /// whatever the status, as `sys::run` says; the cache is asked again,
    /// and misses if an input it read changed meanwhile), or the kernel
    /// aborted it (not a result: not stored; tried again when an input
    /// changes).
    fn finish(&self, w: &Worker, ended: Ended) {
        let label = w.argv.join(" ");
        let stored = w.key.store(ended, w.out, &w.reads, b"");
        if let Err(e) = stored {
            purebin::klog!("map {}: storing `{label}` in the cache failed: errno {}", self.name, e.0);
        }
        let mut runs = self.runs.borrow_mut();
        let Some(run) = runs.get_mut(&w.argv) else { return }; // not asked for any more
        run.state = match ended {
            Ended::Exited(_) if stored.is_ok() => State::Asking,
            Ended::Exited(status) => State::Ended(status, Tree::from_fs(w.out)),
            Ended::Aborted(why) => {
                purebin::klog!("map {}: `{label}` aborted: {why}", self.name);
                State::Ended(EXIT_ABORTED, Tree::empty())
            }
        };
    }

    /// Maps the input again: the runs it asks for, each to be asked about
    /// (one with a worker going is that worker's).
    fn remap(&self) {
        let mut asked = Runs::default();
        (self.mapping)(self.inputs.borrow()[0].now, &mut asked);
        let env = self.tool.borrow().as_ref().map_or(&[][..], |t| t.template.environment());
        let workers = self.workers.borrow();
        let runs = asked.argvs.into_iter().map(|argv| {
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            let key = self.cache.key(&format!("map\0{}", self.name), &refs, env);
            let state = if workers.iter().any(|w| w.argv == argv) { State::Running } else { State::Asking };
            (argv, Run { key, state })
        });
        *self.runs.borrow_mut() = runs.collect();
        self.dirty.set(true);
    }

    /// Asks the cache about runs to ask about (or done waiting): a hit, a
    /// wait, or a worker started. True if one was.
    fn ask(&self) -> bool {
        let mut acted = false;
        let me: &'static dyn Node = self.me.get().expect("map: itself");
        let checks: Vec<&Reads> = self.inputs.borrow().iter().map(|i| i.check).collect();
        for (argv, r) in self.runs.borrow_mut().iter_mut() {
            match r.state {
                State::Asking => {}
                State::Waiting(run) if run.current() => {}
                _ => continue,
            }
            acted = true;
            let label = argv.join(" ");
            match r.key.decide(&checks, me) {
                Answer::Hit(record, tree) => {
                    self.hits.set(self.hits.get() + 1);
                    r.state = State::Ended(record.status, Tree::from_fs(tree));
                }
                Answer::Wait(run) => {
                    purebin::klog!("map {}: `{label}` is in flight: waiting for it", self.name);
                    r.state = State::Waiting(run);
                }
                Answer::Run => {
                    purebin::klog!("map {}: running `{label}`", self.name);
                    self.workers.borrow_mut().push(self.spawn(argv, r.key.clone()));
                    r.state = State::Running;
                    self.ran.set(self.ran.get() + 1);
                }
            }
        }
        acted
    }

    /// A worker for the run `argv`: a process of the tool, the input at
    /// `/` (the tree it holds now), its output at `/out`, the other inputs.
    fn spawn(&self, argv: &[String], key: Key) -> Worker {
        let tool = self.tool.borrow();
        let tool = tool.as_ref().unwrap_or_else(|| panic!("map {}: no tool (Map::tool)", self.name));
        let out = Ram::new();
        let mut reads = None;
        let program = tool.template.spawn(leak_strs(argv), |p| {
            let fds = Fds::new(p);
            let inputs = self.inputs.borrow();
            // The run's own tree of the input: it can't change under it.
            let files = Files::new(fds, purebin_posix::fs::bound_now(inputs[0].var));
            files.mount("/out", out);
            for i in &inputs[1..] {
                files.mount(i.at, i.var);
            }
            let tracked = files.inputs(); // the input (its root), then the others
            (tool.setup)(p, fds, files);
            assert!(files.inputs().len() == tracked.len(), "map {}: the tool's setup mounted an input: mount it with Map::mount (its reads must be in the runs' keys)", self.name);
            reads = Some(tracked);
        });
        Worker { program, reads: reads.expect("map: spawn ran the setup"), out, argv: argv.to_vec(), key }
    }

    /// Every run ended: the input and their outputs merged and published;
    /// on a conflict or a failed run, reported instead.
    fn publish(&self) {
        self.dirty.set(false);
        let runs = self.runs.borrow();
        let failed: Vec<String> = runs
            .iter()
            .filter_map(|(argv, r)| match r.state {
                State::Ended(status, _) if status != 0 => Some(format!("`{}` (exit {status})", argv.join(" "))),
                _ => None,
            })
            .collect();
        let outputs = runs.iter().filter_map(|(argv, r)| match &r.state {
            State::Ended(_, out) => Some((argv.join(" "), out)),
            _ => None,
        });
        let result = if failed.is_empty() { merge(self.inputs.borrow()[0].var.tree(), outputs) } else { Err(format!("{} failed", failed.join(", "))) };
        match result {
            Ok(tree) => {
                *self.merged.borrow_mut() = tree;
                self.publishes.set(self.publishes.get() + 1);
                self.failed.set(false);
                purebin::klog!("map {}: published ({} runs)", self.name, runs.len());
            }
            Err(why) => {
                purebin::klog!("map {}: not published: {why}", self.name);
                self.failed.set(true);
            }
        }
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
                (Item::File { bytes, exec: false }, None) => merged = merged.file(&path, bytes),
                (Item::File { bytes, exec: true }, None) => merged = merged.executable(&path, bytes),
                (Item::Link(target), None) => merged = merged.symlink(&path, target),
            }
            owners.insert(path, who.clone());
        }
    }
    Ok(merged)
}

/// `argv` with a lifetime as long as the run (the program keeps it).
fn leak_strs(argv: &[String]) -> &'static [&'static str] {
    let v: Vec<&'static str> = argv.iter().map(|a| purebin::leak_str(a.as_bytes())).collect();
    Box::leak(v.into_boxed_slice())
}

impl Node for Map {
    /// Its tree is there (published at least once) and up to date: the
    /// inputs are as last mapped and every run ended. A program mounting
    /// its reader starts then.
    fn current(&self) -> bool {
        self.publishes.get() > 0 && self.settled()
    }

    /// Its inputs (variables: a source, another map), and runs in flight
    /// elsewhere that it waits for.
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for i in self.inputs.borrow().iter() {
            each(i.var);
        }
        for r in self.runs.borrow().values() {
            if let State::Waiting(run) = r.state {
                each(run);
            }
        }
    }

    /// Needed: finish ended runs, map the inputs again if they changed,
    /// ask the cache about runs (a hit, a wait, or a worker started),
    /// publish once all ended.
    fn advance(&self) -> bool {
        let mut acted = false;
        let done: Vec<Worker> = {
            let mut workers = self.workers.borrow_mut();
            let (done, going) = core::mem::take(&mut *workers).into_iter().partition(|w| w.program.ended().is_some());
            *workers = going;
            done
        };
        for w in done {
            self.finish(&w, w.program.ended().expect("an ended run"));
            w.program.release();
            acted = true;
        }
        let now = Some(self.hashes());
        if *self.seen.borrow() != now {
            *self.seen.borrow_mut() = now;
            self.remap();
            acted = true;
        }
        acted |= self.ask();
        if self.dirty.get() && self.all_ended() {
            self.publish();
            acted = true;
        }
        acted
    }

    /// Work for the inputs as they were last seen.
    fn waits_outside(&self) -> bool {
        self.dirty.get() || self.runs.borrow().values().any(|r| matches!(r.state, State::Asking | State::Waiting(_)))
    }
}

/// Its result: the input with every run's output merged in, as published
/// (a program mounting it starts after the first publish).
impl Var for Map {
    fn tree(&self) -> Tree {
        self.merged.borrow().clone()
    }
}

/// Known once it has settled (every run ended, the result published or
/// reported) for its inputs as they are: 0 if its result was published, 1
/// if not (a run failed, or a conflict: logged; readers keep the last good
/// tree).
impl purebin::exit_code::ExitCode for Map {
    fn status(&self) -> Option<u32> {
        self.settled().then(|| u32::from(self.failed.get()))
    }
}

impl Subsystem for Map {
    fn summary(&self) {
        purebin::klog!("  map {}: ran {} times, {} cache hits, published {} times", self.name, self.ran.get(), self.hits.get(), self.publishes.get());
    }
}
