//! An action cache on the host: a run's result (`purebin_run`) is
//! reused, also in a later boot, when everything it read is still the
//! same.
//!
//! ```ignore
//! let net = purebin_net::Net::new();                 // the harness's one Net
//! let cache = purebin_cache::open(k, net, purebin_cache::host_cache!());
//! cache.use_for_runs();                           // the engine of every run
//! let deps = npm.run(&argv, &[store.into(), app.into()]);   // executed only on a miss
//! ```
//!
//! [`host_cache!`](crate::host_cache) says the kernel uses the cache;
//! xtask then starts a remote cache on the Mac (bazel-remote, its data
//! in `target/purebin-cache/bazel-remote`), which the kernel reaches
//! through a proxy program (`bin/cache-proxy`, in the harness's `Net`,
//! connecting out through gvproxy: `crate::remote`) that carries its
//! gRPC calls, and gives the kernel its identity (fw_cfg,
//! `opt/purebin/identity`; under `xtask test`, new at each boot: no
//! earlier record is filed under it): a hash of the kernel image, which
//! contains
//! everything that isn't tracked as a read (the syscall tables, purebin
//! itself; embedded binaries and argv are in the key too, the
//! harness's trees and files are read).
//!
//! Its entries (bazel-remote's `cas` and `ac`; a record is an action
//! result whose `stdout_raw`, or for a large one its stdout blob, holds
//! its bytes):
//! - `cas/<sha256>`: content-addressed blobs: file contents, packs of
//!   small files (a tree's files of up to 64 KiB, in path order: one
//!   blob for many, as each blob is a write on the server), trees'
//!   manifests (`d`; `f` with its blob; `p` with the file's own hash
//!   and size, its pack and offset; `l` with target; one line per path,
//!   in path order; no modes or times; one over 64 KiB cut into chunks,
//!   listed by `c` lines with their first path: a package removed from
//!   `node_modules` changes a chunk or two, not the whole manifest), and
//!   runs' shapes (below). Records and
//!   manifests refer to a blob by its hash and size (`<sha256> <size>`:
//!   a remote cache reads a blob by both);
//! - `ac/<sha256>`: records under keys made from what they're about:
//!   - a run's key (its tool, arguments and environment, and the
//!     kernel's identity, or a tool's label instead: `Tool::identity`)
//!     gives a level-1 key, whose record lists its executions' shapes
//!     (blobs), one per line. A shape is which ways each
//!     path was read, per input ([`Reads::shape`]), without what was
//!     found: its blob lists a blob per input (`refs`, a reference per
//!     line), so runs that read the same of an input (the same programs'
//!     files) share that one;
//!   - a level-1 key, a shape and what was found in those ways (the read
//!     sets: [`Reads`], paths, kinds, sizes, content hashes, misses; one
//!     per input, each by its hash) give a level-2 key, whose record is the result: its
//!     output tree's hash and how many bytes its files hold, exit status
//!     and terminal output;
//!   - a tree's hash gives the key of its contents' record, `tree
//!     <sha256> <size>` (its manifest), written when the tree is used: a
//!     small output (up to 1 MiB of files) when it's stored, a larger one
//!     once an execution has it as an input (`Engine::keep`), unless the
//!     host has it; an output nobody uses isn't written;
//!   - something fetched, by a key its fetcher makes
//!     ([`Cache::named_blob`], [`Cache::named_tree`]): `blob <sha256>
//!     <size>` (a downloaded file, `purebin_fetch::download`) or `tree
//!     <sha256> <size>` (its manifest: a git commit's checkout,
//!     `purebin_git`).
//!
//! A record is replaced when written again (its key says what it holds:
//! the same, unless an earlier format's); a level-1 key's list is read,
//! extended, replaced (another kernel's addition at the same moment may
//! be lost: a later miss, never a wrong result). Blobs are checked when
//! read: one whose content doesn't hash to its name, or isn't its size,
//! counts as missing.
//! Tests share the remote cache; their kernels' identities are their own.
//!
//! As the engine of runs ([`Cache::use_for_runs`]), a run asks it
//! whenever its inputs changed in a way its result read: for each shape
//! of its key, the run says what its inputs show in those ways now, and
//! a result stored under that is the run's result (no execution; one
//! lookup per shape, however many executions were stored); an execution with the same key in flight (another
//! run's) is waited for, then asked again; else the run is executed and
//! stored, whatever its exit status. A failure is a result too: a hit on
//! it fails again without executing. An aborted execution isn't stored.
//!
//! Shapes and results are kept in memory once read or stored, with
//! results' trees once a hit needs them (a stored one's at once): a
//! lookup that finds a result it has already seen doesn't go to the host
//! (a map asks for every run whenever its input changes); one that
//! doesn't reads the key's list of shapes again, for those of earlier
//! boots or other kernels.
//!
//! Nothing waits for the host where it's asked: reads and writes are
//! queued and done when devices are polled (also while programs run;
//! [`Subsystem::poll`](purebin_machine::Subsystem::poll)), writes first,
//! in order; the kernel stays up until they're done. A lookup ([`Lookup`])
//! is computed again from the start until it needs nothing more: each
//! pass uses what was read and asks for everything it lacks at once (a
//! key's list, then its shapes and results, then a hit's tree's
//! manifest and its chunks), and the one asking waits meanwhile
//! (a run: [`Answer::Asking`]; the downloads, the Nix store and git
//! look again on their next step). What a lookup read goes with it, but
//! for blobs many lookups read (read sets, manifests' chunks): kept for
//! the boot, read once.
//!
//! A large hit's tree is known by its hash alone (`Tree::stored`): a run
//! that needs it (to decide on what it read of it, or to execute) waits
//! while its manifest is read (`TreeLoad`); one that can't be read is
//! lost, its run made again (`Var::lost`). A small hit's is read with
//! the hit. A tree read has its files by hash and size: its hash, and what
//! runs over it read of it, are known without their bytes, and a blob
//! (a pack, a large file) is read when a program opens one of its files
//! (the open waits: `purebin_posix::fs::Fetch`). A tree of up to 1 MiB
//! of blobs is read whole at once: the harness reads results' files
//! (`Tree::read`) and can't wait.
//!
//! Shortcuts: the kernel image hash changes with every rebuild of the
//! kernel, so a harness change misses for every action; nothing is ever
//! removed from the cache, nor from its memory; a hit's manifest is read
//! whole (its directories could be read as they're opened); a blob is
//! read when first opened, one wait each (nothing reads ahead).

#![no_std]

extern crate alloc;

#[doc(hidden)]
pub mod remote;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::task::Poll;

use purebin_graph::Node;
use purebin_machine::Ended;

mod cycle;
use purebin_machine::hash::{hex, sha256};
use purebin_posix::fd::{S_IFDIR, S_IFLNK};
use purebin_posix::fs::{Fetch, FileSystem, Reads, Tree, TreeBuilder};
use purebin_run::{Answer, Engine, RunKey, Set};

/// The kernel uses the cache, declared by [`host_cache!`](crate::host_cache):
/// the record xtask finds in the kernel image.
#[repr(C)]
pub struct HostCache(u8);

impl HostCache {
    pub const fn new() -> HostCache {
        HostCache(1)
    }
}

/// Declares that the kernel uses the action cache: `host_cache!()`, for
/// [`purebin_cache::open`](crate::open). xtask shares the cache
/// directory with QEMU.
#[macro_export]
macro_rules! host_cache {
    () => {{
        ::purebin_machine::record!(
            ".purebin_host_cache",
            $crate::HostCache,
            $crate::HostCache::new()
        )
    }};
}

/// Files of up to this many bytes go into packs ([`Cache::put_tree`]).
const PACKED: usize = 64 << 10;
/// A pack's most bytes.
const PACK_MAX: usize = 4 << 20;
/// A stored tree with up to this many bytes of blobs is read whole at
/// once; a larger one's files when a program opens them ([`Cache::tree`]).
const EAGER: u64 = 1 << 20;
/// A manifest's chunks' expected size ([`Cache::put_lines`]); a manifest
/// of up to this many bytes is one blob.
const CHUNK: usize = 64 << 10;
/// A chunk's most bytes.
const CHUNK_MAX: usize = 1 << 20;

/// The action cache (see the [module docs](self)).
pub struct Cache {
    /// The proxy to the remote cache.
    remote: remote::Remote,
    /// Writes and reads under way ([`cycle`]).
    cycle: RefCell<Option<cycle::Cycle>>,
    /// Counters, for the summary.
    stats: RefCell<cycle::Stats>,
    /// The kernel image's hash (hex), from xtask.
    identity: Vec<u8>,
    temp: Cell<u64>,
    /// Writes not done yet, in order.
    writes: RefCell<Vec<Write>>,
    /// Lookups with entries to read.
    lookups: RefCell<Vec<Rc<Lookup>>>,
    /// Each level-1 key's run in flight and lookup.
    keys: RefCell<BTreeMap<Vec<u8>, &'static PerKey>>,
    /// The shapes seen for each level-1 key (references, [`Ref`]).
    shapes: RefCell<BTreeMap<Vec<u8>, Vec<Vec<u8>>>>,
    /// Shapes read or stored, by reference: one read set's shape per input.
    shape_sets: RefCell<BTreeMap<Vec<u8>, Rc<[Set]>>>,
    /// Blobs many lookups read (read sets, manifests' chunks), by hash:
    /// read once a boot ([`Lookup::shared`]).
    shared: RefCell<BTreeMap<Vec<u8>, Rc<Vec<u8>>>>,
    /// Results read or stored, by level-2 key, with their trees once a
    /// hit read them (a stored one's from the start).
    results: RefCell<BTreeMap<Vec<u8>, Known>>,
    /// Blobs found missing or damaged this boot, by hash: a result whose
    /// tree needs one is no hit (its run executes again).
    lost: RefCell<alloc::collections::BTreeSet<Vec<u8>>>,
    /// Blobs the host is to have lost ([`evict`](Cache::evict)), by hash.
    evicted: RefCell<alloc::collections::BTreeSet<Vec<u8>>>,
    /// Trees whose contents the host has (stored or read this boot), by
    /// hash: not stored again ([`keep`](Engine::keep)).
    kept: RefCell<alloc::collections::BTreeSet<[u8; 32]>>,
    /// Large hits' outputs' contents, read when a run needs them, by hash.
    loads: RefCell<BTreeMap<[u8; 32], Rc<TreeLoad>>>,
    /// The `(hash, path)` records the host has ([`keep_at`](Engine::keep_at)).
    kept_at: RefCell<alloc::collections::BTreeSet<Vec<u8>>>,
    /// How many large outputs' contents were read ([`contents_read`](Cache::contents_read)).
    loaded: Cell<usize>,
}

/// A result in memory, with its tree once a hit read it (a large one's
/// contents to come, `load`), and the blobs that tree's files are in
/// (none for one stored here: its bytes are).
struct Known {
    result: Stored,
    tree: Option<Tree>,
    blobs: Vec<Vec<u8>>,
    load: Option<Rc<TreeLoad>>,
}

/// Bytes to write: a file's (shared) or made here.
enum Data {
    Bytes(purebin_machine::Bytes),
    Vec(Vec<u8>),
}

impl Data {
    fn as_slice(&self) -> &[u8] {
        match self {
            Data::Bytes(b) => b.as_slice(),
            Data::Vec(v) => v,
        }
    }
}

/// A write for the host, done in order ([`Cache::serve`]).
enum Write {
    /// Entry `path`: a blob (`cas/<hash>`) unless it's there (its bytes
    /// are its name's), a record (`ac/<key>`) replacing what's there.
    Put(Vec<u8>, Data),
    /// Line `line` added to the list at `path` (a level-1 key's shapes)
    /// unless it's in it: read, added, replaced.
    Add(Vec<u8>, Vec<u8>),
}

/// What a lookup has read from the host so far (see the [module
/// docs](self)): a lookup is computed again from the start until it
/// needs nothing more, each pass asking for every entry it lacks at once.
/// Its entries go with it.
pub struct Lookup {
    cache: &'static Cache,
    /// Entries read (`cas/<hash>`, `ac/<key>`): `None` if not there (or a
    /// blob that doesn't hash to its name).
    got: RefCell<BTreeMap<Vec<u8>, Option<Rc<Vec<u8>>>>>,
    /// Entries asked for, not read yet, each with its size (a blob's;
    /// 0 for a record).
    want: RefCell<Vec<(Vec<u8>, u64)>>,
    /// Entries sent for, with their sizes (a remote cache's batch): not
    /// asked for again meanwhile.
    want_sizes: RefCell<BTreeMap<Vec<u8>, u64>>,
    /// In the cache's queue: it waits for the host.
    queued: Cell<bool>,
    /// When it was queued (`uptime_ns`), for the summary's waits.
    since: Cell<u64>,
    /// Woken ([`thread::wake`](purebin_machine::thread::wake)) when it's
    /// done: a program waits for it ([`Blob`]).
    wake: Cell<Option<u64>>,
}

impl Lookup {
    /// Entry `path` (a blob's of `size` bytes, or a record), if read;
    /// else asked for (`None`).
    fn get(self: &Rc<Self>, path: Vec<u8>, size: u64) -> Option<Option<Rc<Vec<u8>>>> {
        if let Some(e) = self.got.borrow().get(&path) {
            return Some(e.clone());
        }
        let mut want = self.want.borrow_mut();
        if !want.iter().any(|(p, _)| *p == path) && !self.want_sizes.borrow().contains_key(&path) {
            want.push((path, size));
        }
        if !self.queued.replace(true) {
            self.since.set(purebin_machine::clock::uptime_ns());
            self.cache.lookups.borrow_mut().push(self.clone());
        }
        None
    }

    /// Record `ac/<key>`.
    fn record(self: &Rc<Self>, key: &[u8]) -> Option<Option<Rc<Vec<u8>>>> {
        self.get([&b"ac/"[..], key].concat(), 0)
    }

    /// The blob `r` refers to.
    fn blob(self: &Rc<Self>, r: &Ref) -> Option<Option<Rc<Vec<u8>>>> {
        self.get(r.path(), r.size)
    }

    /// The blob `r` refers to, read once a boot for every lookup: kept
    /// in memory (blobs many runs' lookups share: read sets, manifests'
    /// chunks).
    fn shared(self: &Rc<Self>, r: &Ref) -> Option<Option<Rc<Vec<u8>>>> {
        if let Some(b) = self.cache.shared.borrow().get(&r.hash) {
            return Some(Some(b.clone()));
        }
        let e = self.blob(r)?;
        if let Some(b) = &e {
            self.cache
                .shared
                .borrow_mut()
                .insert(r.hash.clone(), b.clone());
        }
        Some(e)
    }

    /// The blob `r` refers to, if read, given up (the last use of it).
    fn take(self: &Rc<Self>, r: &Ref) -> Option<Option<Vec<u8>>> {
        let e = self.blob(r)?;
        self.got.borrow_mut().remove(&r.path());
        Some(e.map(|e| Rc::try_unwrap(e).unwrap_or_else(|e| (*e).clone())))
    }

    /// True while it waits for the host: compute it again once not.
    pub fn asking(&self) -> bool {
        self.queued.get()
    }
}

/// The action cache on the remote cache xtask starts for a kernel with
/// `_rec`'s record, through a proxy program in `net` (`bin/cache-proxy`;
/// `net` is the harness's: one `Net` reaches the host). Panics if the
/// kernel wasn't started by xtask.
pub fn open(
    k: &mut purebin_machine::Kernel,
    net: &'static purebin_net::Net,
    _rec: &'static HostCache,
) -> &'static Cache {
    let remote = remote::Remote::start(k, net);
    let mut identity = purebin_machine::kernel_args::from_host(b"opt/purebin/identity")
        .expect("cache: no kernel identity from xtask");
    identity.retain(|b| b.is_ascii_hexdigit());
    let c: &'static Cache = Box::leak(Box::new(Cache {
        remote,
        cycle: RefCell::default(),
        stats: RefCell::default(),
        identity,
        temp: Cell::new(0),
        writes: RefCell::default(),
        lookups: RefCell::default(),
        keys: RefCell::default(),
        shapes: RefCell::default(),
        shape_sets: RefCell::default(),
        shared: RefCell::default(),
        results: RefCell::default(),
        lost: RefCell::default(),
        evicted: RefCell::default(),
        kept: RefCell::default(),
        loads: RefCell::default(),
        kept_at: RefCell::default(),
        loaded: Cell::new(0),
    }));
    purebin_machine::register_subsystem(c);
    c
}

impl Cache {
    /// Decides every run from now on ([`purebin_run`]): the
    /// harness picks the cache as the engine once, at setup.
    pub fn use_for_runs(&'static self) {
        purebin_run::use_engine(self);
    }

    /// A new lookup, for [`blob`](Self::blob), [`named_blob`](Self::named_blob)
    /// and [`named_tree`](Self::named_tree): computed again with it until
    /// it's ready, while the cache reads what it asked for.
    #[doc(hidden)]
    pub fn lookup(&'static self) -> Rc<Lookup> {
        Rc::new(Lookup {
            cache: self,
            got: RefCell::default(),
            want: RefCell::default(),
            want_sizes: RefCell::default(),
            queued: Cell::new(false),
            since: Cell::new(0),
            wake: Cell::new(None),
        })
    }

    /// The key of `run` (its tool's position, unless labelled, arguments and environment), and
    /// the kernel image (the cache's identity) and the kernel arguments
    /// given at boot ([`keyed`](purebin_machine::kernel_args::keyed)): everything
    /// that says what the run does but its inputs, whose reads a record
    /// must also match ([`decide`](Engine::decide)): its level-1 key
    /// (hex: `ac/<l1>` lists its shapes) and what every key with it shares.
    fn key(&'static self, run: &RunKey) -> (Vec<u8>, &'static PerKey) {
        let mut id = Vec::new();
        if run.identity.is_none() {
            id.extend_from_slice(format!("tool {}\0", run.tool).as_bytes());
        }
        let argv: Vec<&str> = run.argv.iter().map(String::as_str).collect();
        for part in [&argv[..], run.env] {
            for s in part {
                id.extend_from_slice(s.as_bytes());
                id.push(0);
            }
            id.push(0);
        }
        for arg in purebin_machine::kernel_args::keyed() {
            id.extend_from_slice(arg.as_bytes());
            id.push(0);
        }
        // A labelled tool's records stand for any kernel: keyed by its
        // label instead of the kernel image, kept across tests.
        let identity = match run.identity {
            Some(label) => [b"label\0", label.as_bytes()].concat(),
            None => self.identity.clone(),
        };
        let l1 = hex(&sha256(&[&b"shapes\0"[..], &identity, b"\0", &id].concat())).into_bytes();
        let per = *self.keys.borrow_mut().entry(l1.clone()).or_insert_with(|| {
            Box::leak(Box::new(PerKey {
                flight: Flight {
                    runner: Cell::new(None),
                },
                session: Session {
                    lookup: RefCell::new(None),
                },
            }))
        });
        (l1, per)
    }

    /// A stored result of level-1 key `l1` that holds now: for each shape
    /// the key has (those in memory first, then any the host has that
    /// aren't), what the inputs show in its ways (`observe`), and the
    /// result stored under that; with its tree (one whose tree can't be
    /// read is skipped) and the read sets it holds for. Pending while
    /// `l` waits for entries.
    fn find(
        &self,
        l: &Rc<Lookup>,
        l1: &[u8],
        observe: &dyn Fn(&[Set]) -> Option<Vec<Set>>,
    ) -> Poll<Option<(Stored, Tree, Vec<Set>)>> {
        let mut pending = false;
        for pass in 0..2 {
            let shapes = if pass == 0 {
                self.shapes.borrow().get(l1).cloned().unwrap_or_default()
            } else {
                // The host's list, once in this lookup: shapes this kernel
                // hasn't seen (earlier boots', other kernels').
                let Some(listed) = l.record(l1) else {
                    return Poll::Pending;
                };
                let mut fresh = Vec::new();
                let mut shapes = self.shapes.borrow_mut();
                let known = shapes.entry(l1.to_vec()).or_default();
                for h in listed
                    .as_deref()
                    .map_or(&[][..], |v| &v[..])
                    .split(|&b| b == b'\n')
                    .filter(|h| Ref::parse(h).is_some())
                {
                    if !known.iter().any(|k| k == h) {
                        known.push(h.to_vec());
                        fresh.push(h.to_vec());
                    }
                }
                fresh
            };
            for shape in shapes {
                let sets = match self.shape_sets(l, &shape) {
                    Poll::Pending => {
                        pending = true;
                        continue;
                    }
                    Poll::Ready(None) => continue,
                    Poll::Ready(Some(sets)) => sets,
                };
                let Some(values) = observe(&sets) else {
                    continue;
                };
                match self.result(l, &level2(l1, &shape, values.iter().map(|v| &v.hash))) {
                    Poll::Pending => pending = true,
                    Poll::Ready(None) => {}
                    Poll::Ready(Some((result, tree))) => {
                        return Poll::Ready(Some((result, tree, values)));
                    }
                }
            }
        }
        if pending {
            Poll::Pending
        } else {
            Poll::Ready(None)
        }
    }

    /// The shape `shape` refers to ([`Ref`]): one read set's shape per
    /// input, each a blob of its own (`refs` and a reference per line:
    /// runs over the same inputs share them), or, stored before, all in
    /// the shape's blob ([`parse_sets`]).
    fn shape_sets(&self, l: &Rc<Lookup>, shape: &[u8]) -> Poll<Option<Rc<[Set]>>> {
        if let Some(sets) = self.shape_sets.borrow().get(shape) {
            return Poll::Ready(Some(sets.clone()));
        }
        let Some(r) = Ref::parse(shape) else {
            return Poll::Ready(None);
        };
        let Some(blob) = l.blob(&r) else {
            return Poll::Pending;
        };
        let Some(blob) = blob else {
            return Poll::Ready(None);
        };
        let sets = match blob.strip_prefix(b"refs\n") {
            Some(refs) => {
                let mut sets = Vec::new();
                let mut pending = false;
                for line in refs.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
                    let Some(r) = Ref::parse(line) else {
                        return Poll::Ready(None);
                    };
                    match l.shared(&r) {
                        None => pending = true,
                        Some(None) => return Poll::Ready(None),
                        Some(Some(set)) => sets.push(Set {
                            hash: unhex(&r.hash).expect("a parsed reference's hash"),
                            text: Rc::from(&set[..]),
                        }),
                    }
                }
                if pending {
                    return Poll::Pending;
                }
                Some(sets)
            }
            None => parse_sets(&blob)
                .map(|sets| sets.into_iter().map(|s| Set::new(Rc::from(s))).collect()),
        };
        let Some(sets) = sets else {
            return Poll::Ready(None);
        };
        let sets: Rc<[Set]> = Rc::from(sets);
        self.shape_sets
            .borrow_mut()
            .insert(shape.to_vec(), sets.clone());
        Poll::Ready(Some(sets))
    }

    /// The result stored under level-2 key `l2`, with its tree.
    fn result(&self, l: &Rc<Lookup>, l2: &[u8]) -> Poll<Option<(Stored, Tree)>> {
        if !self.results.borrow().contains_key(l2) {
            let Some(bytes) = l.record(l2) else {
                return Poll::Pending;
            };
            let Some(result) = bytes.and_then(|b| Stored::parse(&b)) else {
                return Poll::Ready(None);
            };
            self.results.borrow_mut().insert(
                l2.to_vec(),
                Known {
                    result,
                    tree: None,
                    blobs: Vec::new(),
                    load: None,
                },
            );
        }
        let (result, tree) = {
            let results = self.results.borrow();
            let k = &results[l2];
            if self.lost_any(&k.blobs) || k.load.as_ref().is_some_and(|l| l.lost()) {
                return Poll::Ready(None); // its files can't all be had
            }
            (k.result.clone(), k.tree.clone())
        };
        if let Some(tree) = tree {
            return Poll::Ready(Some((result, tree)));
        }
        if result.bytes > EAGER {
            // Its contents when a run needs them.
            let load = self
                .loads
                .borrow_mut()
                .entry(result.output)
                .or_insert_with(|| {
                    Rc::new(TreeLoad {
                        cache: self.me(),
                        hash: result.output,
                        lookup: RefCell::new(None),
                        got: core::cell::OnceCell::new(),
                        at: RefCell::new(None),
                    })
                })
                .clone();
            let tree = Tree::stored(result.output, load.clone());
            if let Some(k) = self.results.borrow_mut().get_mut(l2) {
                k.tree = Some(tree.clone());
                k.load = Some(load);
            }
            return Poll::Ready(Some((result, tree)));
        }
        match self.contents(l, &result.output) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some((tree, blobs))) => {
                if let Some(k) = self.results.borrow_mut().get_mut(l2) {
                    k.tree = Some(tree.clone());
                    k.blobs = blobs;
                }
                Poll::Ready(Some((result, tree)))
            }
        }
    }

    /// For tests: as if the host lost the blob with SHA-256 `hash` (hex),
    /// and this boot had just begun: results read or stored are forgotten
    /// (read from the host again), and a tree's files in that blob can't
    /// be had (as after an eviction: [`Var::lost`](purebin_posix::fs::Var::lost)).
    #[doc(hidden)]
    pub fn evict(&self, hash: &[u8]) {
        self.evicted.borrow_mut().insert(hash.to_vec());
        self.results.borrow_mut().clear();
        self.loads.borrow_mut().clear();
    }

    /// For tests: how many large hits' outputs' contents were read (a
    /// run needed them).
    #[doc(hidden)]
    pub fn contents_read(&self) -> usize {
        self.loaded.get()
    }

    /// Itself, as the kernel has it (one cache, made once: [`open`]).
    fn me(&self) -> &'static Cache {
        // SAFETY: a `Cache` is only ever made leaked, in `open`.
        unsafe { &*(self as *const Cache) }
    }

    /// The tree whose hash is `hash`, from its contents' record
    /// ([`put_contents`](Self::put_contents)), with the blobs its files
    /// are in.
    fn contents(&self, l: &Rc<Lookup>, hash: &[u8; 32]) -> Poll<Option<(Tree, Vec<Vec<u8>>)>> {
        match self.named(l, &contents_key(hash), "tree ") {
            Poll::Ready(Some(r)) => match self.tree(l, &r.text()) {
                Poll::Ready(Some((tree, blobs))) if tree.hash() != *hash => {
                    purebin_machine::klog!(
                        "cache: the tree stored as {} doesn't have that hash",
                        hex(hash)
                    );
                    let _ = (tree, blobs);
                    Poll::Ready(None)
                }
                Poll::Ready(Some(got)) => {
                    self.kept.borrow_mut().insert(*hash);
                    Poll::Ready(Some(got))
                }
                other => other,
            },
            other => other.map(|_| None),
        }
    }

    /// Stores `tree`'s contents (its files and manifest), under its hash
    /// in `ac`, unless the host has them.
    fn put_contents(&self, tree: &Tree) -> Result<(), purebin_machine::Errno> {
        let hash = tree.hash();
        if self.kept.borrow().contains(&hash) {
            return Ok(());
        }
        let manifest = self.put_tree(&tree.view())?;
        self.put(
            b"ac",
            &contents_key(&hash),
            [&b"tree "[..], &manifest.text(), b"\n"].concat(),
        );
        self.kept.borrow_mut().insert(hash);
        Ok(())
    }

    /// The blob with SHA-256 `hash` (hex) and `size` bytes, if it's there
    /// (checked).
    #[doc(hidden)]
    pub fn blob(&self, l: &Rc<Lookup>, hash: &[u8], size: u64) -> Poll<Option<Vec<u8>>> {
        match l.take(&Ref {
            hash: hash.to_vec(),
            size,
        }) {
            None => Poll::Pending,
            Some(b) => Poll::Ready(b),
        }
    }

    /// The file stored under `key` ([`put_named_blob`](Self::put_named_blob)).
    #[doc(hidden)]
    pub fn named_blob(&self, l: &Rc<Lookup>, key: &[u8]) -> Poll<Option<Vec<u8>>> {
        match self.named(l, key, "blob ") {
            Poll::Ready(Some(r)) => self.blob(l, &r.hash, r.size),
            other => other.map(|_| None),
        }
    }

    /// Stores `data` as a blob, under `key` in `ac`.
    #[doc(hidden)]
    pub fn put_named_blob(&self, key: &[u8], data: Vec<u8>) {
        let blob = self.put_blob(data);
        self.put(b"ac", key, [&b"blob "[..], &blob.text(), b"\n"].concat());
    }

    /// The tree stored under `key` ([`put_named_tree`](Self::put_named_tree)).
    #[doc(hidden)]
    pub fn named_tree(&self, l: &Rc<Lookup>, key: &[u8]) -> Poll<Option<Tree>> {
        match self.named(l, key, "tree ") {
            Poll::Ready(Some(r)) => self.tree(l, &r.text()).map(|t| t.map(|(tree, _)| tree)),
            other => other.map(|_| None),
        }
    }

    /// Stores the tree in `fs`, under `key` in `ac`.
    #[doc(hidden)]
    pub fn put_named_tree(
        &self,
        key: &[u8],
        fs: &dyn FileSystem,
    ) -> Result<(), purebin_machine::Errno> {
        let tree = self.put_tree(fs)?;
        self.put(b"ac", key, [&b"tree "[..], &tree.text(), b"\n"].concat());
        Ok(())
    }

    /// The blob record `ac/<key>` refers to, of the kind `kind` names.
    fn named(&self, l: &Rc<Lookup>, key: &[u8], kind: &str) -> Poll<Option<Ref>> {
        let Some(record) = l.record(key) else {
            return Poll::Pending;
        };
        Poll::Ready(record.and_then(|r| Ref::parse(r.strip_prefix(kind.as_bytes())?.trim_ascii())))
    }

    /// Stores an execution of level-1 key `l1` (its output, read sets
    /// per input, status and terminal output): its shape in `cas`, the
    /// result under its level-2 key, and the shape in the key's list if
    /// it's new there. In memory at once (with its tree); on the host
    /// once the writes are done.
    fn store_result(
        &self,
        l1: &[u8],
        output: &Tree,
        reads: &[Vec<u8>],
        status: u32,
        terminal: &[u8],
    ) -> Result<(), purebin_machine::Errno> {
        let sets: Vec<Vec<u8>> = reads
            .iter()
            .map(|r| Reads::shape(r).ok_or(purebin_machine::Errno::EINVAL))
            .collect::<Result<_, _>>()?;
        let mut refs = b"refs\n".to_vec();
        let mut shapes = Vec::new();
        for set in sets {
            let r = self.put_blob(set.clone());
            refs.extend_from_slice(&r.text());
            refs.push(b'\n');
            shapes.push(Set {
                hash: unhex(&r.hash).expect("a blob's hash"),
                text: Rc::from(set),
            });
        }
        let shape = self.put_blob(refs).text();
        self.shape_sets
            .borrow_mut()
            .insert(shape.clone(), Rc::from(shapes));
        // Its contents now if it's small (read whole with a hit: the
        // harness reads results' files), else once an execution uses it
        // ([`keep`](Engine::keep)).
        let bytes = tree_bytes(output);
        if bytes <= EAGER {
            self.put_contents(output)?;
        }
        let result = Stored {
            output: output.hash(),
            bytes,
            status,
            terminal: terminal.to_vec(),
        };
        let l2 = level2(
            l1,
            &shape,
            reads.iter().map(|r| sha256(r)).collect::<Vec<_>>().iter(),
        );
        self.put(b"ac", &l2, result.bytes());
        self.results.borrow_mut().insert(
            l2,
            Known {
                result,
                tree: Some(output.clone()),
                blobs: Vec::new(),
                load: None,
            },
        );
        if !self
            .shapes
            .borrow()
            .get(l1)
            .is_some_and(|k| k.contains(&shape))
        {
            // The host's list may have shapes this kernel hasn't seen:
            // read, add, replace (another kernel's addition at the same
            // moment may be lost: a later miss, not a wrong answer).
            self.writes
                .borrow_mut()
                .push(Write::Add([&b"ac/"[..], l1].concat(), shape.clone()));
            self.shapes
                .borrow_mut()
                .entry(l1.to_vec())
                .or_default()
                .push(shape);
        }
        Ok(())
    }

    /// Writes `data` as `dir/name` (once the writes before it are done):
    /// a blob unless it's there, a record replacing what's there.
    #[doc(hidden)]
    pub fn put(&self, dir: &[u8], name: &[u8], data: Vec<u8>) {
        self.writes
            .borrow_mut()
            .push(Write::Put([dir, b"/", name].concat(), Data::Vec(data)));
    }

    /// Stores `data` as a blob in `cas`.
    fn put_blob(&self, data: Vec<u8>) -> Ref {
        let r = Ref::of(&data);
        self.put(b"cas", &r.hash, data);
        r
    }

    /// Stores the tree in `fs` (its files and its manifest as blobs); the
    /// manifest's reference. A file of up to [`PACKED`] bytes goes into a
    /// pack, a blob of several files (each blob a write on the server:
    /// a tree of many small files, `node_modules`, would be as many); a
    /// larger one is its own blob (stored once whichever trees hold it).
    fn put_tree(&self, fs: &dyn FileSystem) -> Result<Ref, purebin_machine::Errno> {
        let mut lines: Vec<Vec<u8>> = Vec::new();
        let mut small = Vec::new();
        for (path, node) in purebin_posix::fs::walk(fs) {
            let st = fs.stat(node);
            lines.push(match st.file_type() {
                S_IFDIR => [&b"d\t"[..], &path].concat(),
                S_IFLNK => [
                    &b"l\t"[..],
                    &fs.readlink(node).unwrap_or_else(|| Rc::from(&b""[..])),
                    b"\t",
                    &path,
                ]
                .concat(),
                _ if let (Some(at), Some(sha)) = (fs.stored_at(node), fs.content_hash(node)) => {
                    // A file of a tree read from here (a hit's output, in
                    // a later run's): where it is already, not its bytes.
                    let file = Ref {
                        hash: hex(&sha).into_bytes(),
                        size: st.size as u64,
                    };
                    [&b"p\t"[..], &file.text(), b"\t", &at, b"\t", &path].concat()
                }
                _ => {
                    // Trees and outputs have their files' bytes in memory:
                    // shared with the write, not copied.
                    let data = fs.contents(node).ok_or(purebin_machine::Errno::EIO)?;
                    let blob = Ref::of(data.as_slice());
                    if data.len() <= PACKED {
                        small.push((path, data, blob));
                        continue;
                    }
                    self.writes
                        .borrow_mut()
                        .push(Write::Put(blob.path(), Data::Bytes(data)));
                    [&b"f\t"[..], &blob.text(), b"\t", &path].concat()
                }
            });
        }
        // Packs, in path order: one ends after a file whose hash begins
        // with `00` (one in 256), or at `PACK_MAX` bytes, so a changed
        // file changes its own pack and the rest are the same blobs again.
        small.sort_by(|a, b| a.0.cmp(&b.0));
        let (mut pack, mut members) = (Vec::new(), Vec::new());
        for (i, (_, data, blob)) in small.iter().enumerate() {
            members.push((i, pack.len()));
            pack.extend_from_slice(data.as_slice());
            if blob.hash.starts_with(b"00") || pack.len() >= PACK_MAX || i + 1 == small.len() {
                let p = self.put_blob(core::mem::take(&mut pack)).text();
                for (i, offset) in members.drain(..) {
                    let (path, _, blob) = &small[i];
                    lines.push(
                        [
                            &b"p\t"[..],
                            &blob.text(),
                            b"\t",
                            &p,
                            format!(" {offset}\t").as_bytes(),
                            path,
                        ]
                        .concat(),
                    );
                }
            }
        }
        lines.sort_by(|a, b| line_path(a).cmp(line_path(b)));
        Ok(self.put_lines(lines, 0))
    }

    /// Stores a manifest's lines (sorted by path); the reference of its
    /// root. A manifest of up to [`CHUNK`] bytes is one blob; a larger one
    /// is cut into chunks, after a line whose path's hash is below its
    /// share (its length over `CHUNK`: chunks of about `CHUNK` bytes,
    /// whatever the lines), or at [`CHUNK_MAX`] bytes. A cut depends on
    /// its line alone, so removing a directory's lines (a package) changes
    /// the chunk around them, and the others are the same blobs again.
    /// The chunks are listed (`c` lines: the chunk and its first path),
    /// and the list is stored the same way (`level` salts its cuts).
    fn put_lines(&self, lines: Vec<Vec<u8>>, level: u8) -> Ref {
        let joined = |lines: &[Vec<u8>]| -> Vec<u8> {
            let mut r = Vec::new();
            for l in lines {
                r.extend_from_slice(l);
                r.push(b'\n');
            }
            r
        };
        if lines.iter().map(|l| l.len() + 1).sum::<usize>() <= CHUNK {
            return self.put_blob(joined(&lines));
        }
        let mut list = Vec::new();
        let (mut chunk, mut first) = (Vec::new(), 0);
        for (i, line) in lines.iter().enumerate() {
            chunk.extend_from_slice(line);
            chunk.push(b'\n');
            let h = sha256(&[&[level][..], line_path(line)].concat());
            let x = u64::from_be_bytes(h[..8].try_into().unwrap_or_default()) as u128;
            let cut = x < ((line.len() + 1) as u128) * (1u128 << 64) / CHUNK as u128;
            if cut || chunk.len() >= CHUNK_MAX || i + 1 == lines.len() {
                let r = self.put_blob(core::mem::take(&mut chunk));
                list.push([&b"c\t"[..], &r.text(), b"\t", line_path(&lines[first])].concat());
                first = i + 1;
            }
        }
        // A list no shorter than half its lines (cuts after most lines:
        // never with these sizes) would not end: one blob instead.
        if list.len() * 2 > lines.len() {
            return self.put_blob(joined(&lines));
        }
        self.put_lines(list, level + 1)
    }

    /// The tree whose manifest `manifest` refers to ([`Ref`]): its
    /// manifest (its chunks, [`put_lines`](Self::put_lines)), its files by
    /// hash and size, their bytes read when a program opens one ([`Blob`]:
    /// a file's own blob, or a pack, read once for all its files). A tree
    /// of up to [`EAGER`] bytes of blobs is read whole at once (the
    /// harness reads results' files, `Tree::read`, and can't wait).
    fn tree(&self, l: &Rc<Lookup>, manifest: &[u8]) -> Poll<Option<(Tree, Vec<Vec<u8>>)>> {
        let Some(r) = Ref::parse(manifest) else {
            return Poll::Ready(None);
        };
        let Some(manifest) = l.blob(&r) else {
            return Poll::Pending;
        };
        let Some(manifest) = manifest else {
            return Poll::Ready(None);
        };
        let mut lines = Vec::new();
        match manifest_lines(l, manifest, &mut lines) {
            None => return Poll::Ready(None),
            Some(true) => return Poll::Pending,
            Some(false) => {}
        }
        let mut tree = TreeBuilder::new();
        let path = |p: &[u8]| String::from_utf8_lossy(&[b"/", p].concat()).into_owned();
        let mut blobs: BTreeMap<Vec<u8>, Rc<Blob>> = BTreeMap::new();
        for (chunk, range) in &lines {
            let line = &chunk[range.clone()];
            let fields = if line.starts_with(b"p\t") { 4 } else { 3 };
            let f: Vec<&[u8]> = line.splitn(fields, |&b| b == b'\t').collect();
            // The file's own reference, the blob it is in, and where in it.
            let (p, file, blob, at) = match f[..] {
                [b"d", p] => {
                    tree.dir(&path(p));
                    continue;
                }
                [b"l", target, p] => {
                    tree.symlink(&path(p), target);
                    continue;
                }
                [b"f", blob, p] => {
                    let Some(blob) = Ref::parse(blob) else {
                        return Poll::Ready(None);
                    };
                    let at = 0..blob.size as usize;
                    (p, blob.clone(), blob, at)
                }
                [b"p", file, pack, p] => {
                    let (Some(file), Some(split)) =
                        (Ref::parse(file), pack.iter().rposition(|&b| b == b' '))
                    else {
                        return Poll::Ready(None);
                    };
                    let (Some(pack), Some(offset)) = (
                        Ref::parse(&pack[..split]),
                        core::str::from_utf8(&pack[split + 1..])
                            .ok()
                            .and_then(|o| o.parse::<usize>().ok()),
                    ) else {
                        return Poll::Ready(None);
                    };
                    let at = offset..offset + file.size as usize;
                    (p, file, pack, at)
                }
                _ => return Poll::Ready(None),
            };
            let Some(sha) = unhex(&file.hash) else {
                return Poll::Ready(None);
            };
            let blob = blobs.entry(blob.hash.clone()).or_insert_with(|| {
                Rc::new(Blob {
                    cache: l.cache,
                    r: blob,
                    parts: RefCell::default(),
                    lookup: RefCell::new(None),
                    got: core::cell::OnceCell::new(),
                })
            });
            let index = {
                let mut parts = blob.parts.borrow_mut();
                parts.push(at);
                parts.len() - 1
            };
            tree.file_fetched(
                &path(p),
                file.size as usize,
                sha,
                Rc::new(Part {
                    blob: blob.clone(),
                    index,
                }),
            );
        }
        let hashes: Vec<Vec<u8>> = blobs.keys().cloned().collect();
        if self.lost_any(&hashes) {
            return Poll::Ready(None);
        }
        if blobs.values().map(|b| b.r.size).sum::<u64>() <= EAGER {
            // Read with the manifest, by this lookup.
            let mut pending = false;
            for b in blobs.values() {
                match l.blob(&b.r) {
                    None => pending = true,
                    Some(data) => {
                        if b.fill(data.as_deref().map(|d| &d[..])).is_none() {
                            return Poll::Ready(None);
                        }
                    }
                }
            }
            if pending {
                return Poll::Pending;
            }
        }
        Poll::Ready(Some((tree.finish(), hashes)))
    }

    /// True if one of `blobs` (hashes) was found missing this boot.
    fn lost_any(&self, blobs: &[Vec<u8>]) -> bool {
        let lost = self.lost.borrow();
        !lost.is_empty() && blobs.iter().any(|b| lost.contains(b))
    }
}

/// The cache does its reads and writes whenever devices are polled (also
/// while programs run), and keeps the kernel up until they're done: what
/// a run stored is on the host before the kernel exits.
impl purebin_machine::Subsystem for Cache {
    fn poll(&self) -> bool {
        self.serve_remote(&self.remote)
    }
    fn idle(&self) -> bool {
        self.serve_remote(&self.remote)
    }
    fn keeps_alive(&self) -> bool {
        !self.writes.borrow().is_empty()
            || !self.lookups.borrow().is_empty()
            || self.cycle.borrow().is_some()
    }
    fn holds_exit(&self) -> bool {
        !self.writes.borrow().is_empty()
            || self.cycle.borrow().as_ref().is_some_and(|c| c.writing())
    }
    fn summary(&self) {
        self.stats.borrow().report(&self.remote);
    }
}

/// The cache as the engine of runs ([`purebin_run`]): a run is
/// answered from a stored execution whose reads hold, or waits for one
/// with its key in flight.
impl Engine for Cache {
    /// A stored execution whose read sets hold now (`observe`: what the
    /// inputs show in a shape's ways); asking the host while the lookup
    /// needs entries; else, if one with this key is in flight, wait for
    /// it; else `start` starts one: the node that will store it, which
    /// holds the claim (without a `start`: a miss, no claim).
    fn decide(
        &'static self,
        key: &RunKey,
        observe: &dyn Fn(&[Set]) -> Option<Vec<Set>>,
        start: Option<&mut dyn FnMut() -> &'static dyn Node>,
    ) -> Answer {
        let (l1, per) = self.key(key);
        let session = &per.session;
        let l = session
            .lookup
            .borrow_mut()
            .get_or_insert_with(|| self.lookup())
            .clone();
        if l.asking() {
            return Answer::Asking(session);
        }
        match self.find(&l, &l1, observe) {
            Poll::Pending => return Answer::Asking(session),
            Poll::Ready(found) => {
                *session.lookup.borrow_mut() = None;
                if let Some((result, tree, reads)) = found {
                    return Answer::Hit(
                        result.status,
                        tree,
                        result.terminal,
                        reads.iter().map(|r| r.text.to_vec()).collect(),
                    );
                }
            }
        }
        let flight = &per.flight;
        if flight.runner.get().is_some() {
            return Answer::Wait(flight);
        }
        let Some(start) = start else {
            return Answer::Miss;
        };
        flight.runner.set(Some(start()));
        Answer::Execute
    }
    /// Stores a run that `ended`: an exit, whatever its status, is a
    /// result (the tree in `output`, its reads, its terminal output); an
    /// abort isn't, and stores nothing. Either way the key's claim
    /// ([`decide`](Engine::decide)) ends.
    fn store(
        &'static self,
        key: &RunKey,
        ended: Ended,
        output: &Tree,
        reads: &[&Reads],
        terminal: &[u8],
    ) -> Result<(), purebin_machine::Errno> {
        let (l1, per) = self.key(key);
        per.flight.runner.set(None);
        let Ended::Exited(status) = ended else {
            return Ok(());
        };
        let exported: Vec<Vec<u8>> = reads.iter().map(|r| r.export()).collect();
        self.store_result(&l1, output, &exported, status, terminal)
    }
    /// Stores its contents unless the host has them (a hit's: read from
    /// there; one whose contents can't be had: a later boot's execution
    /// using it makes it again).
    fn keep(&'static self, output: &Tree) {
        if output.here().is_ok()
            && let Err(e) = self.put_contents(output)
        {
            purebin_machine::klog!("cache: an output's contents can't be stored: {e:?}");
        }
    }
    /// Stores the hash of the tree at `path` of `tree` under `tree`'s hash
    /// and `path`, unless the host has it: a later boot has the identity
    /// there without the contents ([`TreeLoad`]'s `hash_at`).
    fn keep_at(&'static self, tree: &Tree, path: &[u8]) {
        if tree.here().is_err() {
            return;
        }
        let key = at_key(&tree.hash(), path);
        if !self.kept_at.borrow_mut().insert(key.clone()) {
            return;
        }
        let at = tree.at(&String::from_utf8_lossy(path)).hash();
        self.put(b"ac", &key, [hex(&at).as_bytes(), b"\n"].concat());
    }
}

/// A large hit's output's contents, read when a run needs them
/// ([`Tree::stored`]: the run waits).
struct TreeLoad {
    cache: &'static Cache,
    hash: [u8; 32],
    /// Its read, while asked for.
    lookup: RefCell<Option<Rc<Lookup>>>,
    /// The tree and its files' blobs once read; `None` if it can't be had.
    got: core::cell::OnceCell<Option<(Tree, Vec<Vec<u8>>)>>,
    /// Its `(hash, path)` records' reads ([`keep_at`](Engine::keep_at)).
    at: RefCell<Option<Rc<Lookup>>>,
}

impl TreeLoad {
    /// True if it can't be had, or a blob its files are in was lost.
    fn lost(&self) -> bool {
        match self.got.get() {
            Some(None) => true,
            Some(Some((_, blobs))) => self.cache.lost_any(blobs),
            None => false,
        }
    }
}

impl purebin_posix::fs::Load for TreeLoad {
    fn load(&self) -> Result<Tree, Option<u64>> {
        let key = self as *const TreeLoad as u64;
        if self.got.get().is_none() {
            let l = self
                .lookup
                .borrow_mut()
                .get_or_insert_with(|| self.cache.lookup())
                .clone();
            l.wake.set(Some(key));
            let got = match self.cache.contents(&l, &self.hash) {
                Poll::Pending => return Err(Some(key)),
                Poll::Ready(got) => got,
            };
            *self.lookup.borrow_mut() = None;
            if got.is_none() {
                purebin_machine::klog!(
                    "cache: the contents of output {} can't be had",
                    hex(&self.hash)
                );
            } else {
                self.cache.loaded.set(self.cache.loaded.get() + 1);
            }
            let _ = self.got.set(got);
        }
        match self.got.get() {
            Some(Some((tree, _))) => Ok(tree.clone()),
            _ => Err(None),
        }
    }

    /// From its record (one read, no contents), else from its contents.
    fn hash_at(&self, path: &[u8]) -> Result<[u8; 32], Option<u64>> {
        let from_contents = || {
            self.load()
                .map(|t| t.at(&String::from_utf8_lossy(path)).hash())
        };
        if let Some(Some(_)) = self.got.get() {
            return from_contents();
        }
        let key = self as *const TreeLoad as u64;
        let l = self
            .at
            .borrow_mut()
            .get_or_insert_with(|| self.cache.lookup())
            .clone();
        l.wake.set(Some(key));
        match l.record(&at_key(&self.hash, path)) {
            None => Err(Some(key)),
            Some(Some(r)) if let Some(hash) = unhex(r.trim_ascii()) => Ok(hash),
            Some(_) => from_contents(), // no record (or a damaged one)
        }
    }
}

/// The key of a `(hash, path)` record (`ac`): the hash of the tree at
/// `path` (normalized) of the tree whose hash is `hash`.
fn at_key(hash: &[u8; 32], path: &[u8]) -> Vec<u8> {
    hex(&sha256(
        &[&b"at\0"[..], hex(hash).as_bytes(), b"\0", path].concat(),
    ))
    .into_bytes()
}

/// The key of a tree's contents' record (`ac`): its hash's.
fn contents_key(hash: &[u8; 32]) -> Vec<u8> {
    hex(&sha256(
        &[&b"contents\0"[..], hex(hash).as_bytes()].concat(),
    ))
    .into_bytes()
}

/// How many bytes `tree`'s files hold (counted without fetching them).
fn tree_bytes(tree: &Tree) -> u64 {
    let view = tree.view();
    purebin_posix::fs::walk(&view)
        .iter()
        .map(|&(_, node)| view.stat(node))
        .filter(|st| st.file_type() != S_IFDIR && st.file_type() != S_IFLNK)
        .map(|st| st.size as u64)
        .sum()
}

/// A level-1 key's run in flight and lookup going on.
struct PerKey {
    flight: Flight,
    session: Session,
}

/// A key's run in flight, as a node: ready while there is none, so
/// waiting for it is having it as an input. Its input is the node running
/// it (a waiter makes that needed: it will store the run).
struct Flight {
    runner: Cell<Option<&'static dyn Node>>,
}

impl Node for Flight {
    fn ready(&self) -> bool {
        self.runner.get().is_none()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        if let Some(n) = self.runner.get() {
            each(n);
        }
    }
}

/// A key's lookup going on, as a node: ready while it doesn't wait for
/// the host (the run decides again).
struct Session {
    lookup: RefCell<Option<Rc<Lookup>>>,
}

impl Node for Session {
    fn ready(&self) -> bool {
        self.lookup.borrow().as_ref().is_none_or(|l| !l.asking())
    }
    fn advance(&self) -> purebin_graph::Step {
        purebin_graph::Step::WaitsOutside
    }
}

/// A blob's reference: its SHA-256 (hex) and size, `<hash> <size>` in
/// records and manifests (a remote cache reads a blob by both).
#[derive(Clone, PartialEq)]
struct Ref {
    hash: Vec<u8>,
    size: u64,
}

impl Ref {
    fn of(data: &[u8]) -> Ref {
        Ref {
            hash: hex(&sha256(data)).into_bytes(),
            size: data.len() as u64,
        }
    }

    fn parse(text: &[u8]) -> Option<Ref> {
        let at = text.iter().position(|&b| b == b' ')?;
        let (hash, size) = (&text[..at], &text[at + 1..]);
        if hash.len() != 64 || !hash.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        Some(Ref {
            hash: hash.to_vec(),
            size: core::str::from_utf8(size).ok()?.parse().ok()?,
        })
    }

    fn text(&self) -> Vec<u8> {
        [&self.hash[..], format!(" {}", self.size).as_bytes()].concat()
    }

    /// Where it is: `cas/<hash>`.
    fn path(&self) -> Vec<u8> {
        [&b"cas/"[..], &self.hash].concat()
    }
}

/// A blob a stored tree's files are in (a file's own, or a pack), read
/// when a program opens one of them ([`Fetch`]: the open waits): its
/// files' parts, as one block of frames once read (each ELF file on a
/// page of its own: mappable).
struct Blob {
    cache: &'static Cache,
    r: Ref,
    /// Where each of its files is in it.
    parts: RefCell<Vec<core::ops::Range<usize>>>,
    /// Its read, while asked for.
    lookup: RefCell<Option<Rc<Lookup>>>,
    /// Its files' bytes once read; `None` if it's missing or damaged.
    got: core::cell::OnceCell<Option<Vec<purebin_machine::Bytes>>>,
}

impl Blob {
    /// What a program waiting for it waits on.
    fn key(&self) -> u64 {
        self as *const Blob as u64
    }

    /// Its files' bytes, if read; else asked for (`None`).
    fn load(&self) -> Option<&Option<Vec<purebin_machine::Bytes>>> {
        if let Some(got) = self.got.get() {
            return Some(got);
        }
        if self.cache.evicted.borrow().contains(&self.r.hash) {
            return Some(self.fill(None));
        }
        let l = self
            .lookup
            .borrow_mut()
            .get_or_insert_with(|| self.cache.lookup())
            .clone();
        l.wake.set(Some(self.key()));
        let data = l.take(&self.r)?;
        *self.lookup.borrow_mut() = None;
        Some(self.fill(data.as_deref()))
    }

    /// Its files' bytes from `data`, the blob read (`None`: missing).
    fn fill(&self, data: Option<&[u8]>) -> &Option<Vec<purebin_machine::Bytes>> {
        self.got.get_or_init(|| {
            let parts = self.parts.borrow();
            let got = data
                .filter(|d| parts.iter().all(|p| p.end <= d.len()))
                .and_then(|d| {
                    purebin_machine::Bytes::pack(
                        &parts.iter().map(|p| &d[p.clone()]).collect::<Vec<_>>(),
                    )
                });
            if got.is_none() {
                purebin_machine::klog!(
                    "cache: blob {} missing or damaged: its files can't be read",
                    String::from_utf8_lossy(&self.r.hash)
                );
                self.cache.lost.borrow_mut().insert(self.r.hash.clone());
            }
            got
        })
    }
}

/// A file of a stored tree: its part of a [`Blob`].
struct Part {
    blob: Rc<Blob>,
    index: usize,
}

impl Fetch for Part {
    fn get(&self) -> Result<purebin_machine::Bytes, Option<u64>> {
        match self.blob.load() {
            None => Err(Some(self.blob.key())),
            Some(None) => Err(None),
            Some(Some(all)) => Ok(all[self.index].clone()),
        }
    }

    /// Its blob and offset, as a manifest's `p` line has them.
    fn stored_at(&self) -> Option<Vec<u8>> {
        let at = self.blob.parts.borrow()[self.index].start;
        Some([&self.blob.r.text()[..], format!(" {at}").as_bytes()].concat())
    }
}

/// 64 hex digits as 32 bytes.
fn unhex(hex: &[u8]) -> Option<[u8; 32]> {
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let mut out = [0; 32];
    if hex.len() != 64 {
        return None;
    }
    for (i, pair) in hex.chunks(2).enumerate() {
        out[i] = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(out)
}

/// A manifest line's path: its last field (`d`: the second; `l`, `c`:
/// the third; `f`: the fourth; `p`: the fifth).
fn line_path(line: &[u8]) -> &[u8] {
    let fields = match line.first() {
        Some(b'd') => 2,
        Some(b'l' | b'c') => 3,
        Some(b'p') => 5,
        _ => 4,
    };
    line.splitn(fields, |&b| b == b'\t')
        .nth(fields - 1)
        .unwrap_or(&[])
}

/// The lines of manifest blob `data` into `out` (each as its blob and
/// where in it), its chunks' lines in place of their `c` lines
/// ([`Cache::put_lines`]), as far as they're read: `Some(true)` while a
/// chunk is asked for, `None` if one is missing or a line damaged.
fn manifest_lines(
    l: &Rc<Lookup>,
    data: Rc<Vec<u8>>,
    out: &mut Vec<(Rc<Vec<u8>>, core::ops::Range<usize>)>,
) -> Option<bool> {
    let mut pending = false;
    let mut at = 0;
    for line in data.split(|&b| b == b'\n') {
        let range = at..at + line.len();
        at += line.len() + 1;
        if line.is_empty() {
            continue;
        }
        let Some(rest) = line.strip_prefix(b"c\t") else {
            out.push((data.clone(), range));
            continue;
        };
        let r = Ref::parse(rest.split(|&b| b == b'\t').next()?)?;
        match l.shared(&r) {
            None => pending = true,
            Some(chunk) => pending |= manifest_lines(l, chunk?, out)?,
        }
    }
    Some(pending)
}

/// The level-2 key (hex) of a result of level-1 key `l1` with shape
/// `shape` (its reference) whose read sets have the SHA-256s `reads` (one
/// per input): the hash of the two keys and the sets' hashes, so a key
/// hashes 32 bytes per input however much each read (the hash of a set
/// is kept with what the run observed: [`Set`]).
fn level2<'a>(l1: &[u8], shape: &[u8], reads: impl Iterator<Item = &'a [u8; 32]>) -> Vec<u8> {
    let mut h = purebin_machine::hash::Sha256::new();
    for part in [&b"result\0"[..], l1, b"\0", shape, b"\0"] {
        h.update(part);
    }
    for set in reads {
        h.update(set);
    }
    hex(&h.finish()).into_bytes()
}

/// Read sets' shapes, one per input, each as `set <i> <len>\n` and its
/// `len` bytes, back (a shape stored whole in its blob).
fn parse_sets(r: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut sets = Vec::new();
    let mut at = 0;
    while at < r.len() {
        let end = at + r[at..].iter().position(|&b| b == b'\n')?;
        let len: usize = core::str::from_utf8(&r[at..end])
            .ok()?
            .strip_prefix("set ")?
            .split(' ')
            .nth(1)?
            .parse()
            .ok()?;
        at = end + 1;
        sets.push(r.get(at..at + len)?.to_vec());
        at += len;
    }
    Some(sets)
}

/// A stored execution's result: its output tree (its hash, and how many
/// bytes its files hold: its contents are stored under the hash), exit
/// status and terminal output.
#[derive(Clone)]
struct Stored {
    output: [u8; 32],
    bytes: u64,
    status: u32,
    terminal: Vec<u8>,
}

impl Stored {
    /// `output <sha256> <bytes>`, `status <n>`, `terminal <len>` and `len` bytes.
    fn bytes(&self) -> Vec<u8> {
        let mut r = format!(
            "output {} {}\nstatus {}\nterminal {}\n",
            hex(&self.output),
            self.bytes,
            self.status,
            self.terminal.len()
        )
        .into_bytes();
        r.extend_from_slice(&self.terminal);
        r
    }

    fn parse(r: &[u8]) -> Option<Stored> {
        let mut at = 0;
        // The next line (without its `\n`), as text.
        let line = |at: &mut usize| -> Option<&str> {
            let end = *at + r[*at..].iter().position(|&b| b == b'\n')?;
            let text = core::str::from_utf8(&r[*at..end]).ok()?;
            *at = end + 1;
            Some(text)
        };
        let (output, bytes) = line(&mut at)?.strip_prefix("output ")?.split_once(' ')?;
        let output = unhex(output.as_bytes())?;
        let bytes = bytes.parse().ok()?;
        let status = line(&mut at)?.strip_prefix("status ")?.parse().ok()?;
        let len: usize = line(&mut at)?.strip_prefix("terminal ")?.parse().ok()?;
        let terminal = r.get(at..at + len)?.to_vec();
        Some(Stored {
            output,
            bytes,
            status,
            terminal,
        })
    }
}
