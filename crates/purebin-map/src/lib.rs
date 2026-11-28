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
//! step.tool(k, purebin::include_aligned!("../bin/gen"), 4, |p, fds, files| {
//!     purebin::syscalls!(p, { OPENAT => files.openat(), READ => fds.read(), /* ... */ });
//! });
//! files.mount("/site", step.reader());       // input + every run's output, read-only; starts once published
//! ```
//!
//! **The mapping** (a function in the harness) looks at the input tree and
//! says which runs there are, each by its arguments only: what a run reads
//! and writes is seen from the run. It's called again whenever the input
//! changes.
//!
//! **A run** sees the input tree read-only at `/` (its reads are tracked,
//! [`Reads`]) and writes into `/out`, a fresh empty tree of its own. Runs
//! don't see each other's output, so their order doesn't matter; up to the
//! number of workers run at once (programs on the one CPU: interleaved, so
//! today this doesn't make CPU-bound tools faster). A run whose arguments
//! were seen before and whose recorded reads still hold isn't run again.
//! Otherwise the action cache ([`purebin_host::cache`](purebin_host::cache)) is asked
//! for a record of a run with the same arguments whose reads hold (also
//! from an earlier boot); only then does the tool run, and its output and
//! reads are stored, whatever its exit status (a failure is a result: a
//! hit on it fails again without running the tool). A run the kernel
//! aborts ([`Program::abort`]) fails without being stored; it's tried again
//! when the input changes.
//!
//! **The output tree**: once every run has its output, the input and all
//! `/out` trees are merged (directories may be shared; a path written by
//! two runs, or by a run and the input, is a conflict) and published as a
//! [`Tree`](purebin_posix::fs::Tree): [`reader`](Map::reader) is the map
//! as a variable holding it, and programs that mount it start once it's
//! published, each run given the tree published when it started. A conflict or a failed run
//! publishes nothing: readers keep the last good tree, the kernel goes on,
//! and the next change of the input tries again. Steps that depend on each
//! other's outputs are several `Map`s, one's reader the next one's input.
//!
//! Shortcuts: the input is compared with how it was (paths, kinds, content
//! hashes) whenever the kernel is idle, and copied for every published
//! tree; the cache key is the kernel identity,
//! the step's name and the run's arguments (a harness change misses).

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::hash::sha256;
use purebin::kernel::{Ended, Kernel, Program, Node, Subsystem, Template};
use purebin_host::cache::{Cache, Key};
use purebin::{leak, leak_str};
use purebin_posix::fd::{Fds, S_IFDIR, S_IFLNK};
use purebin_posix::fs::{FileSystem, Files, Ram, Reads, Swap, read_all, walk};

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

/// What the input looks like: a hash of its paths, kinds, modes, link
/// targets and contents.
fn fingerprint(fs: &'static dyn FileSystem) -> [u8; 32] {
    let mut all = Vec::new();
    for (path, node) in walk(fs, b"") {
        let st = fs.stat(node);
        all.extend_from_slice(&path);
        all.extend_from_slice(format!("\0{:o}\0", st.mode).as_bytes());
        match st.mode & 0o170000 {
            S_IFDIR => {}
            S_IFLNK => all.extend_from_slice(fs.readlink(node).unwrap_or(b"")),
            _ => all.extend_from_slice(&sha256(&read_all(fs, node).unwrap_or_default())),
        }
        all.push(b'\n');
    }
    sha256(&all)
}

/// The tool: its template, how many runs at once, and the harness's
/// setup for each run's process.
struct Tool {
    template: &'static Template,
    max: usize,
    setup: Box<dyn Fn(&'static Program, &'static Fds, &'static Files)>,
}

/// A process running the tool for one run.
struct Worker {
    program: &'static Program,
    /// Its reads of the input and of each other mount ([`Map::mount`]).
    reads: Vec<&'static Reads>,
    /// The tree behind its `/out`.
    out: &'static Ram,
    /// The run it does (its id).
    run: u64,
}

enum State {
    /// To be looked up in the cache, then run.
    Pending,
    /// A worker runs it.
    Running,
    /// Its output, and what it read (one set per input).
    Done(&'static Ram, Vec<Vec<u8>>),
    /// It failed (`exit 1`, or why the kernel aborted it); what it read.
    Failed(String, Vec<Vec<u8>>),
}

struct Run {
    id: u64,
    argv: &'static [&'static str],
    /// What it's looked up and stored under in the cache.
    key: Key,
    state: State,
    /// The mapping still asks for it.
    wanted: bool,
}

impl Run {
    fn label(&self) -> String {
        self.argv.join(" ")
    }
}

/// A mapped build step (see the [module docs](self)).
pub struct Map {
    cache: &'static Cache,
    name: &'static str,
    /// The input: a file system, or a variable each run is given the tree
    /// of; and what it shows now (what the mapping sees).
    input: purebin_posix::fs::Mounted,
    input_now: &'static dyn FileSystem,
    /// The tool's other inputs ([`mount`](Map::mount)).
    /// Each with what it shows now (for the map's own checks).
    mounts: RefCell<Vec<(&'static str, purebin_posix::fs::Mounted, &'static dyn FileSystem)>>,
    /// What says each input is there (the input's, the mounts'): its
    /// inputs in the graph.
    needs: RefCell<Vec<&'static dyn Node>>,
    /// For checking a run's recorded reads: against the input, then each
    /// other input.
    checks: RefCell<Vec<&'static Reads>>,
    mapping: Box<dyn Fn(&dyn FileSystem, &mut Runs)>,
    tool: RefCell<Option<Tool>>,
    workers: RefCell<Vec<Worker>>,
    runs: RefCell<Vec<Run>>,
    next_id: Cell<u64>,
    /// The input as last mapped.
    seen: Cell<Option<[u8; 32]>>,
    /// The inputs' trees then, if they are all variables: while they hold
    /// the same trees, nothing is fingerprinted again.
    seen_trees: RefCell<Option<Vec<purebin_posix::fs::Tree>>>,
    /// Something changed since the last publish (or failure report).
    dirty: Cell<bool>,
    /// The published tree (empty before the first publish).
    merged: RefCell<purebin_posix::fs::Tree>,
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
    pub fn new(cache: &'static Cache, name: &'static str, input: impl Into<purebin_posix::fs::Mounted>, mapping: impl Fn(&dyn FileSystem, &mut Runs) + 'static) -> &'static Map {
        let input = input.into();
        let needs = RefCell::new(input.ready_signal().into_iter().collect());
        let input_now = input.latest();
        let map: &'static Map = Box::leak(Box::new(Map {
            cache,
            name,
            input,
            input_now,
            mounts: RefCell::default(),
            needs,
            checks: RefCell::new(alloc::vec![Reads::new(input_now, input_now, input.var(), b"")]),
            mapping: Box::new(mapping),
            tool: RefCell::new(None),
            workers: RefCell::default(),
            runs: RefCell::default(),
            next_id: Cell::new(0),
            seen: Cell::new(None),
            seen_trees: RefCell::new(None),
            dirty: Cell::new(false),
            merged: RefCell::new(purebin_posix::fs::Tree::empty()),
            ran: Cell::new(0),
            hits: Cell::new(0),
            publishes: Cell::new(0),
            failed: Cell::new(false),
        }));
        purebin::kernel::register_subsystem(map);
        map
    }

    /// The tool: `elf` (a template named after the step), up to `workers`
    /// runs at once. Each run is a process of its own, made when it starts
    /// and released when it's done, with its own descriptors and files
    /// (the input at `/`, its output at `/out`); `setup` gives each its
    /// syscall table.
    pub fn tool(&'static self, k: &mut Kernel, elf: &'static [u8], workers: usize, setup: impl Fn(&'static Program, &'static Fds, &'static Files) + 'static) -> &'static Map {
        assert!(workers > 0 && self.tool.borrow().is_none(), "map: one tool, at least one worker");
        let template = k.template(self.name, elf);
        *self.tool.borrow_mut() = Some(Tool { template, max: workers, setup: Box::new(setup) });
        self
    }

    /// Gives every run `fs` at `at` too (absolute), read-only: an input
    /// besides the map's own, whose reads are part of each run's cache key
    /// and whose changes run it again. A tool's setup mustn't mount inputs
    /// itself (the map couldn't check them; it panics).
    pub fn mount(&'static self, at: &'static str, m: impl Into<purebin_posix::fs::Mounted>) -> &'static Map {
        assert!(at.starts_with('/'), "map {}: mount point must be absolute: {at}", self.name);
        let m = m.into();
        let fs = m.latest();
        self.mounts.borrow_mut().push((at, m, fs));
        self.needs.borrow_mut().extend(m.ready_signal());
        self.checks.borrow_mut().push(Reads::new(fs, fs, m.var(), at.trim_start_matches('/').as_bytes()));
        self
    }

    /// The first input whose reads in `exported` (one set per input) would
    /// be different now: its path.
    fn changed(&self, exported: &[Vec<u8>]) -> Option<Vec<u8>> {
        self.checks.borrow().iter().zip(exported).find_map(|(check, reads)| {
            check.load(reads);
            check.changed()
        })
    }

    /// The trees of the input and the other inputs, if they are all
    /// variables.
    fn trees(&self) -> Option<Vec<purebin_posix::fs::Tree>> {
        let mut v = alloc::vec![self.input.var()?.tree()];
        for (_, m, _) in self.mounts.borrow().iter() {
            v.push(m.var()?.tree());
        }
        Some(v)
    }

    /// The inputs' trees now, and what they look like if that may differ
    /// from when they were last mapped (`None`: they hold the same trees).
    fn look(&self) -> (Option<Vec<purebin_posix::fs::Tree>>, Option<[u8; 32]>) {
        let trees = self.trees();
        let same = match (&trees, &*self.seen_trees.borrow()) {
            (Some(now), Some(then)) => now.len() == then.len() && now.iter().zip(then).all(|(a, b)| a.is(b)),
            _ => false,
        };
        if same {
            return (trees, None);
        }
        (trees, Some(self.fingerprint()))
    }

    /// What the input and the other inputs look like now.
    fn fingerprint(&self) -> [u8; 32] {
        let mut all = fingerprint(self.input_now).to_vec();
        for (_, _, fs) in self.mounts.borrow().iter() {
            all.extend_from_slice(&fingerprint(*fs));
        }
        sha256(&all)
    }

    /// The output tree: the input and every run's output, read-only (empty
    /// until the first publish). Mounted with `files.mount`, a program's
    /// run sees one published tree throughout, also when a new one is
    /// published meanwhile.
    pub fn reader(&'static self) -> &'static dyn purebin_posix::fs::Var {
        self
    }

    /// How often the tool ran (cache misses).
    pub fn runs(&self) -> u32 {
        self.ran.get()
    }

    /// How often a run's output came from the action cache.
    pub fn hits(&self) -> u32 {
        self.hits.get()
    }

    /// How often an output tree was published.
    pub fn publishes(&self) -> u32 {
        self.publishes.get()
    }

    /// True when nothing is left to do for the input as it is now: every
    /// run is done or failed, and the result is published or reported.
    pub fn settled(&self) -> bool {
        self.seen.get().is_some()
            && self.look().1.is_none_or(|now| self.seen.get() == Some(now))
            && !self.dirty.get()
            && self.runs.borrow().iter().all(|r| matches!(r.state, State::Done(..) | State::Failed(..)))
    }

    /// A worker's run ended: it exited with a status (a result, stored
    /// whatever the status, as `sys::run` says), or the kernel aborted it
    /// (not a result: not stored; tried again when the input changes).
    fn finish(&self, w: &Worker, ended: Ended) {
        let mut runs = self.runs.borrow_mut();
        let Some(i) = runs.iter().position(|r| r.id == w.run) else { return };
        // Any exit is a result (stored), an abort isn't (`Key::store`).
        if let Err(e) = runs[i].key.store(ended, w.out, &w.reads, b"") {
            purebin::klog!("map {}: storing `{}` in the cache failed: errno {}", self.name, runs[i].label(), e.0);
        }
        let reads: Vec<Vec<u8>> = w.reads.iter().map(|r| r.export()).collect();
        // An input changed while it ran (in what it read): again.
        let changed = self.changed(&reads).is_some();
        runs[i].state = match ended {
            _ if changed => State::Pending,
            Ended::Exited(0) => State::Done(w.out, reads),
            Ended::Exited(status) => {
                purebin::klog!("map {}: `{}` failed (exit {status})", self.name, runs[i].label());
                State::Failed(format!("exit {status}"), reads)
            }
            Ended::Aborted(why) => {
                purebin::klog!("map {}: `{}` aborted: {why}", self.name, runs[i].label());
                State::Failed(format!("aborted: {why}"), reads)
            }
        };
        if !runs[i].wanted {
            runs.remove(i);
        }
        self.dirty.set(true);
    }

    /// Maps the input again: runs it no longer asks for go, new ones come,
    /// ones whose reads changed run again.
    fn remap(&self) {
        let mut asked = Runs::default();
        (self.mapping)(self.input_now, &mut asked);
        let mut runs = self.runs.borrow_mut();
        for r in runs.iter_mut() {
            r.wanted = false;
        }
        for argv in asked.argvs {
            if let Some(r) = runs.iter_mut().find(|r| r.argv.iter().eq(argv.iter())) {
                r.wanted = true;
                let reads = match &r.state {
                    State::Done(_, reads) | State::Failed(_, reads) => reads,
                    _ => continue,
                };
                if let Some(path) = self.changed(reads) {
                    purebin::klog!("map {}: {} changed: `{}` again", self.name, String::from_utf8_lossy(&path), r.label());
                    r.state = State::Pending;
                }
                continue;
            }
            let id = self.next_id.get();
            self.next_id.set(id + 1);
            let argv = leak_strs(&argv);
            let env = self.tool.borrow().as_ref().map_or(&[][..], |t| t.template.environment());
            let key = self.cache.key(&format!("map\0{}", self.name), argv, env);
            runs.push(Run { id, argv, key, state: State::Pending, wanted: true });
        }
        // Runs not asked for go (a running one once it's done).
        runs.retain(|r| r.wanted || matches!(r.state, State::Running));
        self.dirty.set(true);
    }

    /// Pending runs: from the cache, or started on a free worker. True if
    /// one was.
    fn start_pending(&self) -> bool {
        let mut acted = false;
        let mut runs = self.runs.borrow_mut();
        for r in runs.iter_mut().filter(|r| r.wanted && matches!(r.state, State::Pending)) {
            let hit = r.key.lookup(&self.checks.borrow());
            if let Some((record, tree)) = hit {
                purebin::klog!("map {}: cache hit for `{}` (exit {})", self.name, r.label(), record.status);
                self.hits.set(self.hits.get() + 1);
                let reads = record.reads;
                r.state = match record.status {
                    0 => State::Done(tree, reads),
                    status => State::Failed(format!("exit {status}"), reads),
                };
                acted = true;
                continue;
            }
            let tool = self.tool.borrow();
            let tool = tool.as_ref().unwrap_or_else(|| panic!("map {}: no tool (Map::tool)", self.name));
            if self.workers.borrow().len() >= tool.max {
                continue;
            }
            purebin::klog!("map {}: running `{}`", self.name, r.label());
            let out = Ram::new();
            let mut reads = None;
            let program = tool.template.spawn(r.argv, |p| {
                let fds = Fds::new(p);
                // The run's own tree of a variable input: it can't change under it.
                let root = match self.input {
                    purebin_posix::fs::Mounted::Var(var) => purebin_posix::fs::bound_now(var),
                    purebin_posix::fs::Mounted::Fs(fs) => fs,
                };
                let files = Files::new(fds, root);
                files.mount("/out", Swap::<dyn FileSystem>::writable(out));
                for (at, m, _) in self.mounts.borrow().iter() {
                    files.mount(at, *m);
                }
                let inputs = files.inputs(); // the input (its root), then the others
                (tool.setup)(p, fds, files);
                assert!(files.inputs().len() == inputs.len(), "map {}: the tool's setup mounted an input: mount it with Map::mount (its reads must be in the runs' keys)", self.name);
                reads = Some(inputs);
            });
            let reads = reads.expect("map: spawn ran the setup");
            self.workers.borrow_mut().push(Worker { program, reads, out, run: r.id });
            r.state = State::Running;
            self.ran.set(self.ran.get() + 1);
            acted = true;
        }
        acted
    }

    /// Every run is done: the input and their outputs merged and
    /// published; on a conflict or a failed run, reported instead.
    fn publish(&self) {
        self.dirty.set(false);
        let runs = self.runs.borrow();
        let failed: Vec<String> = runs
            .iter()
            .filter_map(|r| match &r.state {
                State::Failed(why, _) => Some(format!("`{}` ({why})", r.label())),
                _ => None,
            })
            .collect();
        if !failed.is_empty() {
            purebin::klog!("map {}: not published: {} failed", self.name, failed.join(", "));
            self.failed.set(true);
            return;
        }
        let merged = Ram::new();
        // Who wrote each path (files and links; directories may be shared).
        let mut owners: BTreeMap<Vec<u8>, String> = BTreeMap::new();
        let mut add = |fs: &'static dyn FileSystem, who: &str, copy: bool| -> Result<(), String> {
            for (path, node) in walk(fs, b"") {
                let at = leak_str(&[b"/", &path[..]].concat());
                let st = fs.stat(node);
                if st.mode & 0o170000 == S_IFDIR {
                    if merged.lookup(&path).is_ok_and(|n| merged.stat(n).mode & 0o170000 != S_IFDIR) {
                        return Err(format!("{at}: a directory from {who}, a file from {}", owners[&path]));
                    }
                    merged.dir(at);
                    continue;
                }
                if let Some(other) = owners.get(&path) {
                    return Err(format!("{at}: from {other} and from {who}"));
                }
                if merged.lookup(&path).is_ok() {
                    return Err(format!("{at}: a file from {who}, a directory from another"));
                }
                if st.mode & 0o170000 == S_IFLNK {
                    merged.symlink(at, leak_str(fs.readlink(node).unwrap_or(b"")));
                } else {
                    // The input may change under us: a copy. Run outputs stay.
                    let data = match fs.contents(node) {
                        Some(d) if !copy => d,
                        _ => leak(read_all(fs, node).unwrap_or_default()),
                    };
                    merged.file(at, data);
                }
                owners.insert(path, who.into());
            }
            Ok(())
        };
        let mut result = add(self.input_now, "the input", true);
        let mut order: Vec<&Run> = runs.iter().filter(|r| r.wanted).collect();
        order.sort_by(|a, b| a.argv.cmp(b.argv));
        for r in order {
            if result.is_err() {
                break;
            }
            if let State::Done(tree, _) = r.state {
                result = add(tree, &format!("`{}`", r.label()), false);
            }
        }
        if let Err(conflict) = result {
            purebin::klog!("map {}: not published: conflict at {conflict}", self.name);
            self.failed.set(true);
            return;
        }
        *self.merged.borrow_mut() = purebin_posix::fs::Tree::from_fs(merged);
        self.publishes.set(self.publishes.get() + 1);
        self.failed.set(false);
        purebin::klog!("map {}: published ({} runs)", self.name, runs.len());
        drop(runs);
    }
}

/// `argv` with a lifetime as long as the run (the program keeps it).
fn leak_strs(argv: &[String]) -> &'static [&'static str] {
    let v: Vec<&'static str> = argv.iter().map(|a| leak_str(a.as_bytes())).collect();
    Box::leak(v.into_boxed_slice())
}

impl Node for Map {
    /// Its tree is there (published at least once) and up to date: the
    /// inputs are as last mapped and every run is done or failed. A
    /// program mounting its reader starts then.
    fn current(&self) -> bool {
        self.publishes.get() > 0 && self.settled()
    }

    /// Its input's and its mounts' producers (another map, an output).
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for n in self.needs.borrow().iter() {
            each(*n);
        }
    }

    /// Needed: finish ended runs, map the inputs again if they changed,
    /// start pending runs (or take them from the cache), publish once all
    /// are done.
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
        if let (trees, Some(now)) = self.look() {
            if self.seen.get() != Some(now) {
                self.seen.set(Some(now));
                self.remap();
                acted = true;
            }
            *self.seen_trees.borrow_mut() = trees;
        }
        acted |= self.start_pending();
        if self.dirty.get() && self.runs.borrow().iter().all(|r| matches!(r.state, State::Done(..) | State::Failed(..))) {
            self.publish();
            acted = true;
        }
        acted
    }

    /// Work for the inputs as they were last seen; a later change of a
    /// host directory is noticed only while something else keeps the
    /// kernel running.
    fn waits_outside(&self) -> bool {
        self.dirty.get() || self.runs.borrow().iter().any(|r| matches!(r.state, State::Pending))
    }
}

/// Its result: the input with every run's output merged in, as published
/// (a program mounting it starts after the first publish).
impl purebin_posix::fs::Var for Map {
    fn tree(&self) -> purebin_posix::fs::Tree {
        self.merged.borrow().clone()
    }
}

/// Known once it's [settled](Map::settled) for its inputs as they are: 0
/// if its result was published, 1 if not (a run failed, or a conflict:
/// logged; readers keep the last good tree).
impl purebin::exit_code::ExitCode for Map {
    fn status(&self) -> Option<u32> {
        self.settled().then(|| u32::from(self.failed.get()))
    }
}

impl Map {
    /// Makes its tree a goal: for harness code that reads it outside a
    /// mount ([`reader`](Map::reader) in a test's driver).
    pub fn demand(&'static self) {
        purebin::kernel::goal(self);
    }
}

impl Subsystem for Map {
    fn summary(&self) {
        purebin::klog!("  map {}: ran {} times, {} cache hits, published {} times", self.name, self.ran.get(), self.hits.get(), self.publishes.get());
    }
}
