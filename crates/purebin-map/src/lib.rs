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

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};


use purebin::kernel::{EXIT_ABORTED, Ended, Kernel, Node, Program, Step, Subsystem, Template};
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

/// A process running the tool for one run, as a node: it holds the run's
/// claim in the cache, and is current once the run is stored (its process
/// released). One per image of the tool (a process's descriptors, files
/// and output, made once and reused: `Template::spawn`), for each run of
/// a process with that image.
struct Worker {
    map: &'static str,
    /// Its image's descriptor table (whose process it runs).
    fds: &'static Fds,
    /// Its image's reads, one set per input.
    reads: Vec<&'static Reads>,
    /// The tree behind its `/out`, emptied at each start.
    out: &'static Ram,
    /// This run's process, arguments and key (none between runs).
    run: RefCell<Option<(&'static Program, String, Key)>>,
    /// Once it's stored: the run's exit status (an abort's:
    /// [`EXIT_ABORTED`]) and output.
    done: RefCell<Option<(u32, Tree)>>,
}

impl Worker {
    /// Its run's `program` exited: the run is stored (any exit is a
    /// result, an abort isn't: `Key::store`), which ends its claim; the
    /// process is released once the kernel is idle. On the exit itself,
    /// whether or not anything still needs the run (an evaluation that no
    /// longer asks for it).
    fn finish(&self, program: &'static Program) {
        let Some((_, label, key)) = self.run.borrow_mut().take() else { return };
        let ended = program.ended().expect("an exited run");
        if let Err(e) = key.store(ended, self.out, &self.reads, b"") {
            purebin::klog!("map {}: storing `{label}` in the cache failed: errno {}", self.map, e.0);
        }
        let done = match ended {
            // Its bytes shared: the tree keeps them when the image's next
            // run empties its output.
            Ended::Exited(status) => (status, Tree::from_fs(self.out)),
            Ended::Aborted(why) => {
                purebin::klog!("map {}: `{label}` aborted: {why}", self.map);
                (EXIT_ABORTED, Tree::empty())
            }
        };
        program.release_when_idle();
        *self.done.borrow_mut() = Some(done);
    }
}

/// Current once its run is stored (it ends on its program's exit, not
/// through the graph: [`Worker::finish`]).
impl Node for Worker {
    fn current(&self) -> bool {
        self.done.borrow().is_some()
    }
}

enum State {
    /// To ask the cache about: a hit, a wait, or a run.
    Asking,
    /// A run with its key is in flight (a worker, this evaluation's or an
    /// earlier one's, or another asker's): ask again once it's current.
    Waiting(&'static dyn Node),
    /// This evaluation's worker runs it.
    Running(&'static Worker),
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
    /// The inputs' trees' hashes the evaluation is for.
    seen: RefCell<Option<Vec<[u8; 32]>>>,
    /// The evaluation's runs, by arguments.
    runs: RefCell<BTreeMap<Vec<String>, Run>>,
    /// Its workers, one per image of the tool.
    workers: RefCell<Vec<&'static Worker>>,
    /// The evaluation's result, once every run ended: the merged tree, or
    /// why there is none.
    result: RefCell<Option<Result<Tree, String>>>,
    ran: Cell<u32>,
    hits: Cell<u32>,
    publishes: Cell<u32>,
    reader: core::cell::OnceCell<&'static Reader>,
}

/// A map's tree as a variable ([`Map::reader`]): current while the map has
/// one for the inputs as they are.
struct Reader(&'static Map);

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
            seen: RefCell::new(None),
            runs: RefCell::default(),
            workers: RefCell::default(),
            result: RefCell::new(None),
            ran: Cell::new(0),
            hits: Cell::new(0),
            publishes: Cell::new(0),
            reader: core::cell::OnceCell::new(),
        }));
        let _ = map.reader.set(Box::leak(Box::new(Reader(map))));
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
    /// stored, with its own descriptors and files (the input at `/`, its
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

    /// The output tree: the input and every run's output, read-only, for
    /// the inputs as they are (current then). Mounted with `files.mount`, a
    /// program's run sees one published tree throughout, also when a new
    /// one is published meanwhile.
    pub fn reader(&'static self) -> &'static dyn Var {
        *self.reader.get().expect("map: its reader")
    }

    /// How often the tool ran (cache misses).
    pub fn runs(&self) -> u32 {
        self.ran.get()
    }

    /// How often the action cache answered for a run (also one whose reads
    /// still held when an input changed).
    pub fn hits(&self) -> u32 {
        self.hits.get()
    }

    /// How often an output tree was published.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }

    /// True if the evaluation is for the inputs as they are and has its
    /// result.
    fn settled(&self) -> bool {
        self.result.borrow().is_some() && self.seen.borrow().as_ref() == Some(&self.hashes())
    }

    /// A new evaluation, for the inputs as they are now: the runs the
    /// mapping says, each to be asked about.
    fn evaluate(&self) {
        *self.seen.borrow_mut() = Some(self.hashes());
        let mut asked = Runs::default();
        (self.mapping)(self.inputs.borrow()[0].now, &mut asked);
        let env = self.tool.borrow().as_ref().map_or(&[][..], |t| t.template.environment());
        let runs = asked.argvs.into_iter().map(|argv| {
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            let key = self.cache.key(&format!("map\0{}", self.name), &refs, env);
            (argv, Run { key, state: State::Asking })
        });
        *self.runs.borrow_mut() = runs.collect();
        *self.result.borrow_mut() = None;
    }

    /// Moves runs on: a worker that's done (its result), a wait that's
    /// over, the cache asked (a hit, a wait, or a worker
    /// started). True if one moved.
    fn ask(&self) -> bool {
        let mut acted = false;
        let checks: Vec<&Reads> = self.inputs.borrow().iter().map(|i| i.check).collect();
        for (argv, r) in self.runs.borrow_mut().iter_mut() {
            match r.state {
                // Its result, for the inputs as the evaluation has them
                // (a change makes a new evaluation).
                State::Running(w) if w.current() => {
                    acted = true;
                    let (status, out) = w.done.borrow().clone().expect("map: a stored run");
                    r.state = State::Ended(status, out);
                    continue;
                }
                State::Asking => {}
                State::Waiting(run) if run.current() => {}
                _ => continue,
            }
            acted = true;
            let label = argv.join(" ");
            let mut started = None;
            let key = r.key.clone();
            let answer = r.key.decide(&checks, || {
                purebin::klog!("map {}: running `{label}`", self.name);
                let w = self.spawn(argv, label.clone(), key);
                started = Some(w);
                w
            });
            r.state = match answer {
                Answer::Hit(record, tree) => {
                    self.hits.set(self.hits.get() + 1);
                    State::Ended(record.status, tree)
                }
                Answer::Wait(run) => {
                    purebin::klog!("map {}: `{label}` is in flight: waiting for it", self.name);
                    State::Waiting(run)
                }
                Answer::Run => {
                    self.ran.set(self.ran.get() + 1);
                    State::Running(started.expect("map: the run started"))
                }
            };
        }
        acted
    }

    /// A worker for the run `argv`: a process of the tool, the input at
    /// `/` (the tree it holds now), its output at `/out`, the other inputs.
    fn spawn(&self, argv: &[String], label: String, key: Key) -> &'static Worker {
        let tool = self.tool.borrow();
        let tool = tool.as_ref().unwrap_or_else(|| panic!("map {}: no tool (Map::tool)", self.name));
        let set_up = |p: &'static Program| {
            let fds = Fds::new(p);
            let inputs = self.inputs.borrow();
            // The run's own tree of the input (bound at each start): it
            // can't change under it.
            let files = Files::new(fds, inputs[0].var);
            let out = Ram::new();
            files.mount("/out", out);
            for i in &inputs[1..] {
                files.mount(i.at, i.var);
            }
            let reads = files.inputs(); // the input (its root), then the others
            (tool.setup)(p, fds, files);
            assert!(files.inputs().len() == reads.len(), "map {}: the tool's setup mounted an input: mount it with Map::mount (its reads must be in the runs' keys)", self.name);
            let done = RefCell::new(None);
            self.workers.borrow_mut().push(Box::leak(Box::new(Worker { map: self.name, fds, reads, out, run: RefCell::new(None), done })));
        };
        let mut started = None;
        let argv: Vec<&str> = argv.iter().map(String::as_str).collect();
        let program = tool.template.spawn(&argv, set_up, |p| {
            let w = *self.workers.borrow().iter().find(|w| w.fds.is_for(p)).expect("map: the image's worker");
            w.out.clear(); // what the last run wrote stays with its tree
            *w.done.borrow_mut() = None;
            started = Some(w);
        });
        let w = started.expect("map: the run started");
        *w.run.borrow_mut() = Some((program, label, key));
        w
    }

    /// Every run ended: the input and their outputs merged, or why not (a
    /// failed run, a conflict).
    fn conclude(&self) {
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
        match &result {
            Ok(_) => {
                self.publishes.set(self.publishes.get() + 1);
                purebin::klog!("map {}: published ({} runs)", self.name, runs.len());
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

    /// Its inputs (variables: a source, another map), and the runs in
    /// flight it waits for (its workers, or another asker's).
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for i in self.inputs.borrow().iter() {
            each(i.var);
        }
        for r in self.runs.borrow().values() {
            match r.state {
                State::Waiting(run) => each(run),
                State::Running(w) => each(w),
                _ => {}
            }
        }
    }

    /// Needed: a new evaluation if the inputs changed, the runs moved on,
    /// the result once every run ended.
    fn advance(&self) -> Step {
        let mut acted = false;
        if self.seen.borrow().as_ref() != Some(&self.hashes()) {
            self.evaluate();
            acted = true;
        }
        acted |= self.ask();
        if self.result.borrow().is_none() && self.runs.borrow().values().all(|r| matches!(r.state, State::Ended(..))) {
            self.conclude();
            acted = true;
        }
        if acted { Step::Moved } else { Step::Waits }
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
    /// A worker's program exited: its run is stored (`Worker::finish`).
    fn program_exited(&self, program: &'static Program) {
        let worker = self.workers.borrow().iter().copied().find(|w| w.run.borrow().as_ref().is_some_and(|(p, ..)| core::ptr::eq(*p, program)));
        if let Some(w) = worker {
            w.finish(program);
        }
    }

    fn summary(&self) {
        purebin::klog!("  map {}: ran {} times, {} cache hits, published {} times", self.name, self.ran.get(), self.hits.get(), self.publishes.get());
    }
}
