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
//! files.mount("/site", step.reader());       // input + every run's output, read-only
//! next.start_after(step);                    // starts once it's published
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
//! reads are stored. A run that exits with a non-zero status is logged.
//!
//! **The output tree**: once every run has its output, the input and all
//! `/out` trees are merged (directories may be shared; a path written by
//! two runs, or by a run and the input, is a conflict) and published as a
//! snapshot: [`reader`](Map::reader) shows it read-only, programs waiting
//! for it ([`Program::start_after`]) start. A conflict or a failed run
//! publishes nothing: readers keep the last good tree, the kernel goes on,
//! and the next change of the input tries again. Steps that depend on each
//! other's outputs are several `Map`s, one's reader the next one's input.
//!
//! Shortcuts: the input is compared with how it was (paths, kinds, content
//! hashes) whenever the kernel is idle, and copied for every published
//! tree; snapshots are never freed; the cache key is the kernel identity,
//! the step's name and the run's arguments (a harness change misses).

#![no_std]

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::hash::sha256;
use purebin::kernel::{Kernel, Program, StartSignal, Subsystem, Template};
use purebin_host::cache::Cache;
use purebin::{leak, leak_str};
use purebin_posix::fd::{Fds, OpenFile, S_IFDIR, S_IFLNK, Stat};
use purebin_posix::fs::{Access, FileSystem, Files, Ram, Reads};
use purebin::syscall::{Ctx, Errno};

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
    walk(fs).into_iter().filter(|(_, node)| fs.stat(*node).mode & 0o170000 == 0o100000).map(|(p, _)| format!("/{}", String::from_utf8_lossy(&p))).collect()
}

/// Every entry under the root of `fs`: path (relative) and node, sorted.
fn walk(fs: &dyn FileSystem) -> Vec<(Vec<u8>, usize)> {
    let mut out = Vec::new();
    let mut todo: Vec<Vec<u8>> = alloc::vec![Vec::new()];
    while let Some(dir) = todo.pop() {
        let Ok(node) = fs.lookup(&dir) else { continue };
        for (name, child) in fs.children(node) {
            let path = if dir.is_empty() { name } else { [&dir[..], b"/", &name[..]].concat() };
            if fs.stat(child).mode & 0o170000 == S_IFDIR {
                todo.push(path.clone());
            }
            out.push((path, child));
        }
    }
    out.sort();
    out
}

/// The contents of file `node` in `fs`.
fn read_all(fs: &'static dyn FileSystem, node: usize) -> Vec<u8> {
    if let Some(d) = fs.contents(node) {
        return d.to_vec();
    }
    let mut out = Vec::new();
    if let Ok(f) = fs.open(node, Access::READ) {
        let mut buf = alloc::vec![0u8; 64 << 10];
        while let Ok(n @ 1..) = f.read(&mut buf, out.len()) {
            out.extend_from_slice(&buf[..n]);
        }
    }
    out
}

/// What the input looks like: a hash of its paths, kinds, modes, link
/// targets and contents.
fn fingerprint(fs: &'static dyn FileSystem) -> [u8; 32] {
    let mut all = Vec::new();
    for (path, node) in walk(fs) {
        let st = fs.stat(node);
        all.extend_from_slice(&path);
        all.extend_from_slice(format!("\0{:o}\0", st.mode).as_bytes());
        match st.mode & 0o170000 {
            S_IFDIR => {}
            S_IFLNK => all.extend_from_slice(fs.readlink(node).unwrap_or(b"")),
            _ => all.extend_from_slice(&sha256(&read_all(fs, node))),
        }
        all.push(b'\n');
    }
    sha256(&all)
}

/// A file system shown through another, which can be swapped (a run's
/// fresh `/out`, the published tree); read-only unless made writable.
struct View {
    fs: Cell<&'static dyn FileSystem>,
    write: bool,
}

impl View {
    fn new(fs: &'static dyn FileSystem, write: bool) -> &'static View {
        Box::leak(Box::new(View { fs: Cell::new(fs), write }))
    }

    /// The view, for writing calls: `EROFS` if it's read-only.
    fn w(&self) -> Result<&'static dyn FileSystem, Errno> {
        if self.write { Ok(self.fs.get()) } else { Err(Errno::EROFS) }
    }
}

impl FileSystem for View {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        self.fs.get().lookup(path)
    }
    fn stat(&self, node: usize) -> Stat {
        self.fs.get().stat(node)
    }
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        if access.write && !self.write {
            return Err(Errno::EROFS);
        }
        self.fs.get().open(node, access)
    }
    fn contents(&self, node: usize) -> Option<&'static [u8]> {
        self.fs.get().contents(node)
    }
    fn create(&self, path: &[u8]) -> Result<usize, Errno> {
        self.w()?.create(path)
    }
    fn mkdir(&self, path: &[u8]) -> Result<usize, Errno> {
        self.w()?.mkdir(path)
    }
    fn unlink(&self, path: &[u8]) -> Result<(), Errno> {
        self.w()?.unlink(path)
    }
    fn rmdir(&self, path: &[u8]) -> Result<(), Errno> {
        self.w()?.rmdir(path)
    }
    fn rename(&self, ctx: &mut Ctx, from: &[u8], to: &[u8]) -> Result<(), Errno> {
        self.w()?.rename(ctx, from, to)
    }
    fn truncate(&self, node: usize, len: usize) -> Result<(), Errno> {
        self.w()?.truncate(node, len)
    }
    fn take_limit(&self) -> Option<&'static str> {
        self.fs.get().take_limit()
    }
    fn read_only(&self) -> bool {
        !self.write || self.fs.get().read_only()
    }
    /// The input (a run's root): its reads are the run's cache key.
    fn tracked(&self) -> bool {
        !self.write
    }
    fn readlink(&self, node: usize) -> Option<&'static [u8]> {
        self.fs.get().readlink(node)
    }
    fn symlink(&self, path: &[u8], target: &'static [u8]) -> Result<usize, Errno> {
        self.w()?.symlink(path, target)
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        self.fs.get().children(node)
    }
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
    /// Its reads of the input.
    reads: &'static Reads,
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
    /// Its output, and what it read.
    Done(&'static Ram, Vec<u8>),
    /// It failed (exit status); what it read.
    Failed(u32, Vec<u8>),
}

struct Run {
    id: u64,
    argv: &'static [&'static str],
    /// Its action directory in the cache.
    dir: Vec<u8>,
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
    /// The input, read-only: what the mapping and the runs see.
    input: &'static View,
    /// For checking a run's recorded reads against the input.
    check: &'static Reads,
    mapping: Box<dyn Fn(&dyn FileSystem, &mut Runs)>,
    tool: RefCell<Option<Tool>>,
    workers: RefCell<Vec<Worker>>,
    runs: RefCell<Vec<Run>>,
    next_id: Cell<u64>,
    /// The input as last mapped.
    seen: Cell<Option<[u8; 32]>>,
    /// Something changed since the last publish (or failure report).
    dirty: Cell<bool>,
    merged: &'static View,
    waiting: RefCell<Vec<&'static Program>>,
    ran: Cell<u32>,
    hits: Cell<u32>,
    publishes: Cell<u32>,
}

impl Map {
    /// A step named `name` (its runs' cache records are under that name)
    /// over `input`, whose runs `mapping` says. Give it its tool with
    /// [`tool`](Self::tool). Lives for the rest of the run.
    pub fn new(cache: &'static Cache, name: &'static str, input: &'static dyn FileSystem, mapping: impl Fn(&dyn FileSystem, &mut Runs) + 'static) -> &'static Map {
        let input = View::new(input, false);
        let map: &'static Map = Box::leak(Box::new(Map {
            cache,
            name,
            input,
            check: Reads::new(input, b""),
            mapping: Box::new(mapping),
            tool: RefCell::new(None),
            workers: RefCell::default(),
            runs: RefCell::default(),
            next_id: Cell::new(0),
            seen: Cell::new(None),
            dirty: Cell::new(false),
            merged: View::new(Ram::new(), false),
            waiting: RefCell::default(),
            ran: Cell::new(0),
            hits: Cell::new(0),
            publishes: Cell::new(0),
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

    /// The output tree: the input and every run's output, read-only (empty
    /// until the first publish).
    pub fn reader(&self) -> &'static dyn FileSystem {
        self.merged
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
        self.seen.get() == Some(fingerprint(self.input))
            && !self.dirty.get()
            && self.runs.borrow().iter().all(|r| matches!(r.state, State::Done(..) | State::Failed(..)))
    }

    /// A worker's run ended with `status`: store or report it.
    fn finish(&self, w: &Worker, status: u32) {
        let mut runs = self.runs.borrow_mut();
        let Some(i) = runs.iter().position(|r| r.id == w.run) else { return };
        let reads = w.reads.export();
        if status == 0 {
            let tree = w.out;
            if let Err(e) = self.cache.store_record(&runs[i].dir, tree, core::slice::from_ref(&reads), 0, b"") {
                purebin::klog!("map {}: storing `{}` in the cache failed: errno {}", self.name, runs[i].label(), e.0);
            }
            // The input changed while it ran (in what it read): again.
            self.check.load(&reads);
            runs[i].state = if self.check.changed().is_some() { State::Pending } else { State::Done(tree, reads) };
        } else {
            purebin::klog!("map {}: `{}` failed (exit {status})", self.name, runs[i].label());
            runs[i].state = State::Failed(status, reads);
        }
        if !runs[i].wanted {
            runs.remove(i);
        }
        self.dirty.set(true);
    }

    /// Maps the input again: runs it no longer asks for go, new ones come,
    /// ones whose reads changed run again.
    fn remap(&self) {
        let mut asked = Runs::default();
        (self.mapping)(self.input, &mut asked);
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
                self.check.load(reads);
                if let Some(path) = self.check.changed() {
                    purebin::klog!("map {}: {} changed: `{}` again", self.name, String::from_utf8_lossy(&path), r.label());
                    r.state = State::Pending;
                }
                continue;
            }
            let id = self.next_id.get();
            self.next_id.set(id + 1);
            let argv = leak_strs(&argv);
            let dir = self.cache.action_dir(format!("map\0{}\0{}", self.name, argv.join("\0")).as_bytes());
            runs.push(Run { id, argv, dir, state: State::Pending, wanted: true });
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
            if let Some(record) = self.cache.find_record(&r.dir, &[self.check])
                && let Some(tree) = self.cache.get_tree(&record.tree)
            {
                purebin::klog!("map {}: cache hit for `{}`", self.name, r.label());
                self.hits.set(self.hits.get() + 1);
                r.state = State::Done(tree, record.reads.into_iter().next().unwrap_or_default());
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
                let fds = Fds::new();
                let files = Files::new(fds, self.input);
                files.mount("/out", View::new(out, true));
                reads = Some(files.inputs()[0]); // the input, its root
                (tool.setup)(p, fds, files);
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
            .filter_map(|r| match r.state {
                State::Failed(status, _) => Some(format!("`{}` (exit {status})", r.label())),
                _ => None,
            })
            .collect();
        if !failed.is_empty() {
            purebin::klog!("map {}: not published: {} failed", self.name, failed.join(", "));
            return;
        }
        let merged = Ram::new();
        // Who wrote each path (files and links; directories may be shared).
        let mut owners: BTreeMap<Vec<u8>, String> = BTreeMap::new();
        let mut add = |fs: &'static dyn FileSystem, who: &str, copy: bool| -> Result<(), String> {
            for (path, node) in walk(fs) {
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
                        _ => leak(read_all(fs, node)),
                    };
                    merged.file(at, data);
                }
                owners.insert(path, who.into());
            }
            Ok(())
        };
        let mut result = add(self.input, "the input", true);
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
            return;
        }
        self.merged.fs.set(merged);
        self.publishes.set(self.publishes.get() + 1);
        purebin::klog!("map {}: published ({} runs)", self.name, runs.len());
        drop(runs);
        let waiting: Vec<_> = self.waiting.borrow_mut().drain(..).collect();
        for p in waiting {
            p.start();
        }
    }
}

/// `argv` with a lifetime as long as the run (the program keeps it).
fn leak_strs(argv: &[String]) -> &'static [&'static str] {
    let v: Vec<&'static str> = argv.iter().map(|a| leak_str(a.as_bytes())).collect();
    Box::leak(v.into_boxed_slice())
}

impl StartSignal for Map {
    fn add_waiting(&self, program: &'static Program) {
        self.waiting.borrow_mut().push(program);
    }

    /// Published at least once.
    fn ready(&self) -> bool {
        self.publishes.get() > 0
    }
}

impl Subsystem for Map {
    fn idle(&self) -> bool {
        let mut acted = false;
        let done: Vec<Worker> = {
            let mut workers = self.workers.borrow_mut();
            let (done, going) = core::mem::take(&mut *workers).into_iter().partition(|w| w.program.exit_status().is_some());
            *workers = going;
            done
        };
        for w in done {
            self.finish(&w, w.program.exit_status().unwrap_or(0));
            w.program.release();
            acted = true;
        }
        let now = fingerprint(self.input);
        if self.seen.get() != Some(now) {
            self.seen.set(Some(now));
            self.remap();
            acted = true;
        }
        acted |= self.start_pending();
        if self.dirty.get() && self.runs.borrow().iter().all(|r| matches!(r.state, State::Done(..) | State::Failed(..))) {
            self.publish();
            acted = true;
        }
        acted
    }

    fn keeps_alive(&self) -> bool {
        // Work for the input as it was last seen; a later change of a
        // host directory is noticed only while something else keeps the
        // kernel running.
        self.dirty.get() || self.runs.borrow().iter().any(|r| matches!(r.state, State::Pending))
    }

    fn summary(&self) {
        purebin::klog!("  map {}: ran {} times, {} cache hits, published {} times", self.name, self.ran.get(), self.hits.get(), self.publishes.get());
    }
}
