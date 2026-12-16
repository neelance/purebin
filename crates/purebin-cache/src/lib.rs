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
//! [`host_cache!`](crate::host_cache) says the kernel uses the cache.
//! xtask then starts a remote cache on the Mac: bazel-remote, its data in
//! `target/purebin-cache/bazel-remote`. With a Google Cloud Storage
//! bucket (`host_cache!(gcs: "bucket")`) that is a second level behind
//! the Mac's: bazel-remote, its data in
//! `target/purebin-cache/bazel-remote-gcs-<bucket>`, looks up there what
//! it doesn't have and uploads what it stores, with the Mac's Application
//! Default Credentials (`gcloud auth application-default login`). So
//! machines share their results. The kernel reaches it through a
//! proxy program (`bin/cache-proxy`, `crate::remote`) that carries its
//! gRPC calls; the proxy runs in the harness's `Net` and connects out
//! through gvproxy.
//!
//! xtask also gives the kernel its identity (fw_cfg,
//! `opt/purebin/identity`): a hash of the kernel image, which contains
//! everything not tracked as a read, such as the syscall tables and
//! purebin itself. Embedded binaries and argv are in the key too; the
//! harness's trees and files are read. Under `xtask test` the identity is
//! new at each boot, so no earlier record is filed under it.
//!
//! **Entries** are bazel-remote's `cas` and `ac`. A record is an action
//! result whose `stdout_raw`, or for a large one its stdout blob, holds
//! its bytes.
//! - `cas/<sha256>`: content-addressed blobs: file contents, packs of
//!   small files, trees' manifests, and runs' shapes (below).
//!   - A pack holds a tree's files of up to 64 KiB, in path order: one
//!     blob for many, as each blob is a write on the server.
//!   - A manifest has one line per path, in path order: `d`; `f` with its
//!     blob; `p` with the file's own hash and size, its pack and offset;
//!     `l` with its target. No modes or times. One over 64 KiB is cut
//!     into chunks, listed by `c` lines with their first path.
//!   - Records and manifests refer to a blob by its hash and size
//!     (`<sha256> <size>`), since a remote cache reads a blob by both.
//! - `ac/<sha256>`: records under keys made from what they're about.
//!   - A run's key (its tool, arguments and environment, and the kernel's
//!     identity or a tool's label, `Tool::identity`) gives a level-1 key.
//!     Its record lists its executions' shapes, one blob per line. A shape
//!     is the ways each path was read, per input ([`ReadSet::shape`]),
//!     without what was found. Its blob lists a blob per input (`refs`, a
//!     reference per line), so runs that read the same of an input (the
//!     same programs' files) share that one.
//!   - A level-1 key, a shape, and the read sets found in those ways
//!     ([`Reads`]: paths, kinds, sizes, content hashes, misses; one per
//!     input, each by its hash) give a level-2 key. Its record is the
//!     result: the output tree's hash and how many bytes its files hold,
//!     the exit status and the terminal output.
//!   - A tree's hash gives the key of its contents' record, `tree
//!     <sha256> <size>` (its manifest). It's written when the tree is
//!     used, unless the host has it: a small output (up to 1 MiB of files)
//!     when it's stored, else the part of an output an execution has as
//!     an input and reads (`Engine::keep`, from the first read: `Var::used`),
//!     all of it or the tree at a path of it (`purebin_posix::fs::at`),
//!     under that part's own hash, once the cache is next polled. What
//!     nobody reads isn't written.
//!   - A tree's hash and a path give the key of a record holding the hash
//!     of the tree at that path, written with that part's contents. A
//!     later boot then knows the part's identity without its contents
//!     (`Load::hash_at`), which is all a variable cached as one
//!     (`purebin_posix::fs::cache_as_one`) needs to decide: a boot whose
//!     runs all hit reads none of its contents (`programs/as-one-hit`).
//!     A run that needs the part's contents reads them by that hash
//!     (`Load::load_at`), or, with no record, cuts them from the whole
//!     tree's.
//!   - Something fetched, under a key its fetcher makes
//!     ([`Cache::named_blob`], [`Cache::named_tree`]): `blob <sha256>
//!     <size>` for a downloaded file (`purebin_fetch::download`), or
//!     `tree <sha256> <size>`, its manifest, for a git commit's checkout
//!     (`purebin_git`).
//!
//! A record is replaced when written again. Its key says what it holds,
//! so it's the same. The cache makes every key one way (its parts each
//! after its length, `ac_key`), and the version of that encoding and of
//! the read sets' text is part of the key: a record of an earlier format
//! is under another key, a miss, never misread. A level-1 key's list is
//! read, extended and replaced; another kernel's addition at the same
//! moment may be lost, which is a later miss, never a wrong result. Blobs
//! are checked when read: one whose content doesn't hash to its name, or
//! isn't its size, counts as missing, and so does a pack in which a `p`
//! line's file doesn't have its own hash. Tests share the remote cache;
//! their kernels' identities are their own.
//!
//! **The engine.** As the engine of runs ([`Cache::use_for_runs`]), the
//! cache is asked by a run whenever its inputs changed in a way its result
//! read. For each shape of its key, the run says what its inputs show in
//! those ways now, and a result stored under that is the run's result:
//! one lookup per shape, however many executions were stored. Else an
//! execution with the same key in flight (another run's) is waited for,
//! and the cache asked again. Else the run executes and is stored,
//! whatever its exit status. A failure is a result too: a hit on it fails
//! again without executing. An aborted execution isn't stored.
//!
//! Shapes and results are kept in memory once read or stored, results'
//! trees once a hit needs them (a stored result's at once). A lookup that
//! finds a result it has already seen doesn't go to the host; a map asks
//! for every run whenever its input changes. One that doesn't reads the
//! key's list of shapes again, for those of earlier boots or other
//! kernels.
//!
//! **What's stored of a tree.** A tree's contents are stored for a later
//! boot only where something needs them; a hit needs only its record
//! (the output's hash, the read sets).
//! - Only a tree that's used is stored: one an execution reads, or the
//!   harness (`Tree::read`, an export).
//! - Only the part that's used: for a consumer of a part of an output
//!   (`purebin_posix::fs::at`), that subtree, under its own hash, not the
//!   whole output.
//! - Nothing of a part of a small output (up to 1 MiB of files): the
//!   output is stored with its result and read whole with a hit, so its
//!   parts and their identities are known from it.
//! - A part is stored whole once anything in it is read: it's the unit
//!   the harness named, and smaller units are what packs already are.
//! - What made a tree decides: a run's output (executed or a hit) knows
//!   whether it's stored already; a host directory or a constant isn't
//!   stored, since it can be had again. A consumer only says which tree,
//!   and which part of it, it used.
//!
//! **Waiting for the host.** Nothing waits for the host where it's asked.
//! Reads and writes are queued and done when devices are polled, also
//! while programs run ([`Subsystem::poll`]), writes first, in order. The
//! kernel stays up until they're done. A lookup ([`Lookup`]) is computed
//! again from the start until it needs nothing more. Each pass uses what
//! was read and asks at once for everything it lacks: a key's list, then
//! its shapes and results, then a hit's tree's manifest and its chunks.
//! The one asking waits meanwhile: a run with [`Answer::Asking`]; the
//! downloads, the Nix store and git look again on their next step. What a
//! lookup read goes with it, but blobs many lookups read (read sets,
//! manifests' chunks) are kept for the boot and read once.
//!
//! **Trees.** A large hit's tree is known by its hash alone
//! (`Tree::stored`). A run that needs it, to decide or to execute, waits
//! while its manifest is read (`TreeLoad`); if it can't be read, it's
//! lost and its run made again (`Var::lost`). A result whose blob the host
//! lost is a miss. A program that opens a file whose bytes can't be had is
//! aborted; the producer of that file executes again, then the program's
//! run. With nothing to make the file again, the open fails with `EIO`
//! (`programs/lost-blob`). A tree read has its files by hash and size, so
//! its hash, and what runs read of it, are known without their bytes. A
//! blob (a pack, a large file) is read when a program opens one of its
//! files, and the open waits (`purebin_posix::fs::Fetch`). A small hit's
//! tree (up to 1 MiB of files, its result says) is read whole with the
//! hit, and any other tree of up to 1 MiB of blobs at once: the harness
//! reads results' files (`Tree::read`) and can't wait. A tree read from
//! the host, or a part of one (a hit's output an execution uses), is
//! stored again by its manifest's lines under that part's path, which say
//! where its files are, not by their bytes: the cache keeps the manifests
//! it read for the boot. Any other tree is stored by its files' bytes: a
//! run's output holds what it wrote, with its bytes. A tree mixing the
//! two, such as a checkout cut from a hit's clone (`purebin_git`), isn't
//! stored (`EIO`).
//!
//! Shortcuts:
//! - The kernel image hash changes with every rebuild of the kernel, so a
//!   harness change misses for every action.
//! - Nothing is removed from the cache's memory. The remote cache evicts
//!   what was used least recently (xtask starts bazel-remote with a size
//!   limit): an evicted blob reads as lost, a miss for the trees in it, or
//!   a lost input whose producer runs again.
//! - A hit's manifest is read whole; its directories could be read as
//!   they're opened.
//! - A blob is read when first opened, one wait each; nothing reads ahead.
//! - A small output (up to 1 MiB of files) is stored with its result,
//!   used or not, since a hit reads it whole.
//! - The harness's reads of an output (`Tree::read`, an export) don't
//!   count as its use: a tree doesn't know what made it, so that would
//!   take an API that reads through the variable.

#![no_std]

extern crate alloc;

#[doc(hidden)]
pub mod remote;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::future::poll_fn;
use core::ops::Range;
use core::task::{Poll, Waker, ready};
use core::{mem, str};

use futures_util::FutureExt;
use futures_util::future::{LocalBoxFuture, Shared};
use purebin_graph::{Node, Step};
use purebin_machine::hash::Sha256;
use purebin_machine::{Bytes, Ended, Errno, Kernel, Subsystem, clock, kernel_args};
use purebin_net::Net;
use purebin_posix::fs;
use purebin_posix::fs::Load;

mod cycle;
use purebin_machine::hash::{hex, sha256};
use purebin_posix::fd::{S_IFDIR, S_IFLNK};
use purebin_posix::fs::{FileSystem, Lost, ReadSet, Reads, Tree, TreeBuilder, Use};
use purebin_run::execution::TERMINAL_KEPT;
use purebin_run::{Answer, Engine, RunKey, Shape};

/// The kernel uses the cache, declared by [`host_cache!`](crate::host_cache):
/// the record xtask finds in the kernel image. It holds the Google Cloud
/// Storage bucket behind the Mac's cache, NUL-padded; empty for none.
#[repr(C)]
pub struct HostCache {
    bucket: [u8; 64],
}

impl HostCache {
    pub const fn new() -> HostCache {
        HostCache { bucket: [0; 64] }
    }

    pub const fn gcs(bucket: &str) -> HostCache {
        assert!(
            bucket.len() >= 3 && bucket.len() < 64,
            "host_cache!: a bucket's name has 3 to 63 bytes"
        );
        HostCache {
            bucket: purebin_machine::record::padded(bucket),
        }
    }
}

impl Default for HostCache {
    fn default() -> Self {
        Self::new()
    }
}

/// Declares that the kernel uses the action cache: `host_cache!()`, for
/// [`purebin_cache::open`](crate::open). xtask then starts the remote
/// cache and gives the VM a network to reach it.
/// `host_cache!(gcs: "bucket")`: the cache has that Google Cloud Storage
/// bucket behind it (the crate docs).
#[macro_export]
macro_rules! host_cache {
    () => {{
        ::purebin_machine::record!(
            ".purebin_host_cache",
            $crate::HostCache,
            $crate::HostCache::new()
        )
    }};
    (gcs: $bucket:literal) => {{
        ::purebin_machine::record!(
            ".purebin_host_cache",
            $crate::HostCache,
            $crate::HostCache::gcs($bucket)
        )
    }};
}

/// Files of up to this many bytes go into packs ([`Cache::put_tree`]).
const PACKED: usize = 64 << 10;
/// A pack's most bytes.
const PACK_MAX: usize = 4 << 20;
/// A stored tree with up to this many bytes is read whole at once
/// ([`read_whole`]). A larger one's files are read when a program opens
/// them ([`Cache::tree`]).
const EAGER: u64 = 1 << 20;

/// True if a stored tree of `bytes` is read whole with its manifest: a
/// hit's measured by its files ([`Stored`]), any other tree's by its
/// blobs ([`Read::BySize`]).
fn read_whole(bytes: u64) -> bool {
    bytes <= EAGER
}

/// How [`Cache::tree`] reads a tree's files.
#[derive(Clone, Copy)]
enum Read {
    /// All of them, with the manifest: the caller decided. A hit decides
    /// by its result's measure ([`Cache::result`]), and its tree must then
    /// be read whole whatever its blobs hold (files in another tree's
    /// packs), or the harness would find its files missing.
    Whole,
    /// All of them if its blobs hold up to [`EAGER`] bytes, else each when
    /// a program opens it.
    BySize,
}
/// A manifest's chunks' expected size ([`Cache::put_lines`]). A manifest
/// of up to this many bytes is one blob.
const CHUNK: usize = 64 << 10;
/// A chunk's most bytes.
const CHUNK_MAX: usize = 1 << 20;

/// The action cache.
pub struct Cache {
    remote: remote::Remote,
    /// Writes and reads under way.
    cycle: RefCell<Option<cycle::Cycle>>,
    /// Counters, for the summary.
    stats: RefCell<cycle::Stats>,
    /// The kernel image's hash in hex, from xtask.
    identity: Vec<u8>,
    temp: Cell<u64>,
    /// Writes not done yet, in order.
    writes: RefCell<Vec<Write>>,
    /// Lookups waiting for entries.
    lookups: RefCell<Vec<Rc<Lookup>>>,
    /// Each level-1 key's execution in flight and lookup.
    keys: RefCell<BTreeMap<Vec<u8>, &'static PerKey>>,
    /// The shapes seen for each level-1 key, as references ([`Ref`]).
    shapes: RefCell<BTreeMap<Vec<u8>, Vec<Vec<u8>>>>,
    /// Shapes read or stored, by reference. A shape has one read set's
    /// shape per input.
    shape_sets: RefCell<BTreeMap<Vec<u8>, Rc<[Shape]>>>,
    /// Blobs many lookups read (read sets, manifests' chunks), by hash.
    /// Each is read once a boot ([`Lookup::shared`]).
    shared: RefCell<BTreeMap<Vec<u8>, Rc<Vec<u8>>>>,
    /// Results read or stored, by level-2 key. Their trees are in `loads`.
    results: RefCell<BTreeMap<Vec<u8>, Stored>>,
    /// Blobs found missing or damaged this boot, by hash. A result whose
    /// tree needs one is no hit.
    lost: RefCell<BTreeSet<Vec<u8>>>,
    /// Blobs the host is to act as if it had lost
    /// ([`evict`](Cache::evict)), by hash.
    evicted: RefCell<BTreeSet<Vec<u8>>>,
    /// Trees whose contents the host has, stored or read this boot, by
    /// hash, with the blobs their files are in. They aren't stored again
    /// ([`keep`](Engine::keep)) unless one of those blobs was lost.
    kept: RefCell<BTreeMap<[u8; 32], Vec<Vec<u8>>>>,
    /// Results' outputs, by hash: being read, read, or stored this boot.
    /// One entry per output, whichever results have it, is where it is
    /// known to be lost ([`TreeLoad::lost`]); storing it again replaces
    /// it.
    loads: RefCell<BTreeMap<[u8; 32], Rc<TreeLoad>>>,
    /// The outputs a hit reads whole ([`read_whole`]), by hash: their
    /// results' records are all a later boot needs of them, so nothing is
    /// stored of their parts ([`keep`](Engine::keep)).
    whole: RefCell<BTreeSet<[u8; 32]>>,
    /// The `(hash, path)` records the host has ([`keep`](Engine::keep)).
    kept_at: RefCell<BTreeSet<Vec<u8>>>,
    /// Parts of outputs used, to keep ([`keep`](Engine::keep)): stored
    /// when the cache is next polled, not in the read that used them.
    to_keep: RefCell<Vec<(Tree, Vec<u8>, Use)>>,
    /// The manifests of the trees read this boot, by the tree's hash
    /// ([`cut`](Self::cut)). Their blobs are in `shared`.
    manifests: RefCell<BTreeMap<[u8; 32], Ref>>,
    loaded: Cell<usize>,
}

/// Bytes to write: a file's, shared, or made here.
enum Data {
    Bytes(Bytes),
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

/// A write for the host, done in order by a cycle (`cycle.rs`).
enum Write {
    /// Entry `path`. A blob (`cas/<hash>`) is written unless it's there,
    /// since its name says its bytes. A record (`ac/<key>`) replaces
    /// what's there.
    Put(Vec<u8>, Data),
    /// A line added to the list at `path` (a level-1 key's shapes) unless
    /// it's in it: the list is read, added to and replaced.
    Add(Vec<u8>, Vec<u8>),
}

/// What a lookup has read from the host so far. Its entries go with it.
pub struct Lookup {
    cache: &'static Cache,
    /// Entries read (`cas/<hash>`, `ac/<key>`). `None` if not there, or
    /// for a blob that doesn't hash to its name.
    got: RefCell<BTreeMap<Vec<u8>, Option<Rc<Vec<u8>>>>>,
    /// Entries asked for and not read yet, each with its size: a blob's,
    /// or 0 for a record.
    want: RefCell<Vec<(Vec<u8>, u64)>>,
    /// Entries sent for in a remote cache's batch, with their sizes. They
    /// aren't asked for again meanwhile.
    want_sizes: RefCell<BTreeMap<Vec<u8>, u64>>,
    /// True while it's in the cache's queue, waiting for the host.
    queued: Cell<bool>,
    /// When it was queued (`uptime_ns`), for the summary's waits.
    since: Cell<u64>,
    /// Woken when it's done: a [`Blob`]'s load, the one future that
    /// waits for a lookup.
    pub(crate) waker: RefCell<Option<Waker>>,
    /// True if it reads a file's bytes for a program that opened it
    /// ([`Blob`]): the summary counts those apart.
    pub(crate) on_demand: Cell<bool>,
}

impl Lookup {
    /// Entry `path`, a blob of `size` bytes or a record, once read
    /// (`None`: not there). Else it's asked for, and this is pending.
    fn get(self: &Rc<Self>, path: Vec<u8>, size: u64) -> Poll<Option<Rc<Vec<u8>>>> {
        if let Some(e) = self.got.borrow().get(&path) {
            return Poll::Ready(e.clone());
        }
        let mut want = self.want.borrow_mut();
        if !want.iter().any(|(p, _)| *p == path) && !self.want_sizes.borrow().contains_key(&path) {
            want.push((path, size));
        }
        if !self.queued.replace(true) {
            self.since.set(clock::uptime_ns());
            self.cache.lookups.borrow_mut().push(self.clone());
        }
        Poll::Pending
    }

    /// Record `ac/<key>`.
    fn record(self: &Rc<Self>, key: &[u8]) -> Poll<Option<Rc<Vec<u8>>>> {
        self.get([&b"ac/"[..], key].concat(), 0)
    }

    fn blob(self: &Rc<Self>, r: &Ref) -> Poll<Option<Rc<Vec<u8>>>> {
        self.get(r.path(), r.size)
    }

    /// The blob `r` refers to, read once a boot for every lookup and kept
    /// in memory. For blobs many runs' lookups share: read sets,
    /// manifests' chunks.
    fn shared(self: &Rc<Self>, r: &Ref) -> Poll<Option<Rc<Vec<u8>>>> {
        if let Some(b) = self.cache.shared.borrow().get(&r.hash) {
            return Poll::Ready(Some(b.clone()));
        }
        let e = ready!(self.blob(r));
        if let Some(b) = &e {
            self.cache
                .shared
                .borrow_mut()
                .insert(r.hash.clone(), b.clone());
        }
        Poll::Ready(e)
    }

    /// The blob `r` refers to, if read, given up by the lookup: for the
    /// last use of it.
    fn take(self: &Rc<Self>, r: &Ref) -> Poll<Option<Vec<u8>>> {
        let e = ready!(self.blob(r));
        self.got.borrow_mut().remove(&r.path());
        Poll::Ready(e.map(|e| Rc::try_unwrap(e).unwrap_or_else(|e| (*e).clone())))
    }

    /// True while it waits for the host. Compute it again once not.
    pub fn asking(&self) -> bool {
        self.queued.get()
    }
}

/// The action cache on the remote cache xtask starts for a kernel with
/// `_rec`'s record, through a proxy program (`bin/cache-proxy`) in `net`.
/// `net` is the harness's, since one `Net` reaches the host. Panics if the
/// kernel wasn't started by xtask.
pub fn open(k: &mut Kernel, net: &'static Net, _rec: &'static HostCache) -> &'static Cache {
    let remote = remote::Remote::start(k, net);
    let mut identity = kernel_args::from_host(b"opt/purebin/identity")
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
        whole: RefCell::default(),
        kept_at: RefCell::default(),
        to_keep: RefCell::default(),
        manifests: RefCell::default(),
        loaded: Cell::new(0),
    }));
    purebin_machine::register_subsystem(c);
    c
}

impl Cache {
    /// Makes the cache decide every run from now on ([`purebin_run`]). The
    /// harness picks the engine once, at setup.
    pub fn use_for_runs(&'static self) {
        purebin_run::use_engine(self);
    }

    /// A new lookup, for [`blob`](Self::blob), [`named_blob`](Self::named_blob)
    /// and [`named_tree`](Self::named_tree). Call them again with it until
    /// they're ready, while the cache reads what they asked for.
    #[doc(hidden)]
    pub fn lookup(&'static self) -> Rc<Lookup> {
        Rc::new(Lookup {
            cache: self,
            got: RefCell::default(),
            want: RefCell::default(),
            want_sizes: RefCell::default(),
            queued: Cell::new(false),
            since: Cell::new(0),
            waker: RefCell::default(),
            on_demand: Cell::new(false),
        })
    }

    /// The level-1 key of `run`, in hex (`ac/<l1>` lists its shapes), and
    /// what every run with that key shares.
    ///
    /// The key holds everything that says what the run does but its
    /// inputs, whose reads a record must also match
    /// ([`decide`](Engine::decide)): its tool's shape unless the tool
    /// is labelled, its arguments, the values it depends on, its
    /// environment and mount points (which
    /// its read sets follow), the kernel image (the
    /// cache's identity), and the kernel arguments given at boot
    /// ([`keyed`](purebin_machine::kernel_args::keyed)), and the version of
    /// the read sets' text ([`Reads::FORMAT`]).
    fn key(&'static self, key: &RunKey<'_>) -> (Vec<u8>, &'static PerKey) {
        let stage = key.stage;
        let tool = stage.tool.to_le_bytes();
        let keyed = kernel_args::keyed();
        // A labelled tool's records stand for any kernel of the same
        // architecture: they're keyed by its label and the architecture
        // (its programs' binaries) instead of the kernel image and the
        // tool's shape, and kept across tests.
        // A label for its first mounts promises the same output on every
        // architecture: its records are shared by all of them. How many it
        // covers tells which read sets the records hold.
        let covered = (stage.covered as u64).to_le_bytes();
        let mut parts: Vec<&[u8]> = match stage.identity {
            Some(label) if stage.covered > 0 => alloc::vec![b"labels", label.as_bytes(), &covered],
            Some(label) => {
                let platform = purebin_machine::arch::PLATFORM;
                alloc::vec![b"label", platform.as_bytes(), label.as_bytes()]
            }
            None => alloc::vec![b"kernel", &self.identity, &tool],
        };
        // The read sets' format too: a record in another is a miss.
        parts.push(Reads::FORMAT.as_bytes());
        // Each list with its count, so a part can't move between them.
        let argv: Vec<&[u8]> = key.argv.iter().map(|s| s.as_bytes()).collect();
        let env: Vec<&[u8]> = stage.env.iter().map(|s| s.as_bytes()).collect();
        let keyed: Vec<&[u8]> = keyed.iter().map(|s| s.as_bytes()).collect();
        let points: Vec<&[u8]> = stage
            .points
            .iter()
            .flat_map(|(at, ro)| [at.as_bytes(), if *ro { b"ro" } else { b"rw" }])
            .collect();
        let counts = [argv.len(), env.len(), keyed.len(), points.len()]
            .map(|n| (n as u64).to_le_bytes());
        for (count, list) in counts.iter().zip([argv, env, keyed, points]) {
            parts.push(count);
            parts.extend(list);
        }
        // Last, and only if there are any: most runs have none.
        if !key.values.is_empty() {
            parts.push(b"values");
            parts.extend(key.values.iter().map(|v| v.as_bytes()));
        }
        let l1 = ac_key("shapes", parts);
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

    /// A stored result of level-1 key `l1` that holds now, with its tree
    /// and the read sets it holds for. Pending while `l` waits for
    /// entries.
    ///
    /// For each shape the key has, those in memory first, then any the
    /// host has that aren't, `observe` says what the inputs show in its
    /// ways, and the result stored under that is looked up. A result whose
    /// tree can't be read is skipped.
    fn find(
        &self,
        l: &Rc<Lookup>,
        l1: &[u8],
        observe: &dyn Fn(&[Shape]) -> Option<Vec<ReadSet>>,
    ) -> Poll<Option<(Stored, Tree, Vec<ReadSet>)>> {
        let mut pending = false;
        for pass in 0..2 {
            let shapes = if pass == 0 {
                self.shapes.borrow().get(l1).cloned().unwrap_or_default()
            } else {
                // The host's list, read once in this lookup, for shapes
                // this kernel hasn't seen: earlier boots', other kernels'.
                let Poll::Ready(listed) = l.record(l1) else {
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
                match self.result(l, &level2(l1, &shape, &values)) {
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
    /// input. Each is a blob of its own, listed as `refs` and a reference
    /// per line, so runs over the same inputs share them.
    fn shape_sets(&self, l: &Rc<Lookup>, shape: &[u8]) -> Poll<Option<Rc<[Shape]>>> {
        if let Some(sets) = self.shape_sets.borrow().get(shape) {
            return Poll::Ready(Some(sets.clone()));
        }
        let Some(r) = Ref::parse(shape) else {
            return Poll::Ready(None);
        };
        let Some(blob) = ready!(l.blob(&r)) else {
            return Poll::Ready(None);
        };
        let Some(refs) = blob.strip_prefix(b"refs\n") else {
            return Poll::Ready(None);
        };
        let mut sets = Vec::new();
        let mut pending = false;
        for line in refs.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let Some(r) = Ref::parse(line) else {
                return Poll::Ready(None);
            };
            match l.shared(&r) {
                Poll::Pending => pending = true,
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Ready(Some(set)) => sets.push(Shape {
                    hash: unhex(&r.hash).expect("a parsed reference's hash"),
                    text: Rc::from(&set[..]),
                }),
            }
        }
        if pending {
            return Poll::Pending;
        }
        let sets: Rc<[Shape]> = Rc::from(sets);
        self.shape_sets
            .borrow_mut()
            .insert(shape.to_vec(), sets.clone());
        Poll::Ready(Some(sets))
    }

    /// The result stored under level-2 key `l2`, with its tree.
    fn result(&self, l: &Rc<Lookup>, l2: &[u8]) -> Poll<Option<(Stored, Tree)>> {
        if !self.results.borrow().contains_key(l2) {
            let Some(result) = ready!(l.record(l2)).and_then(|b| Stored::parse(&b)) else {
                return Poll::Ready(None);
            };
            self.results.borrow_mut().insert(l2.to_vec(), result);
        }
        let result = self.results.borrow()[l2].clone();
        if read_whole(result.bytes) {
            self.whole.borrow_mut().insert(result.output);
        }
        let load = self
            .loads
            .borrow_mut()
            .entry(result.output)
            .or_insert_with(|| Rc::new(TreeLoad::new(l.cache, result.output, None)))
            .clone();
        if load.lost() {
            return Poll::Ready(None); // its files can't all be had
        }
        let got = match load.got.get() {
            Some(got) => got,
            // Its contents are read when a run needs them.
            None if !read_whole(result.bytes) => {
                let tree = Tree::stored(result.output, load);
                return Poll::Ready(Some((result, tree)));
            }
            None => match load.read(l, Read::Whole) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(got) => got,
            },
        };
        Poll::Ready(got.as_ref().map(|(tree, _)| (result, tree.clone())))
    }

    /// For tests: acts as if the host lost the blob with SHA-256 `hash`
    /// (hex) and this boot had just begun. Results are read from the host
    /// again, and a tree's files in that blob can't be had
    /// ([`Var::lost`](purebin_posix::fs::Var::lost)).
    #[doc(hidden)]
    pub fn evict(&self, hash: &[u8]) {
        self.evicted.borrow_mut().insert(hash.to_vec());
        self.results.borrow_mut().clear();
        self.loads.borrow_mut().clear();
    }

    /// For tests: how many large hits' outputs' contents were read,
    /// because a run needed them.
    #[doc(hidden)]
    pub fn contents_read(&self) -> usize {
        self.loaded.get()
    }

    /// For tests: true if the contents of the tree whose hash is `hash`
    /// were stored or read this boot.
    #[doc(hidden)]
    pub fn contents_kept(&self, hash: &[u8; 32]) -> bool {
        self.kept.borrow().contains_key(hash)
    }

    /// The tree whose hash is `hash`, from its contents' record
    /// ([`put_contents`](Self::put_contents)), with the blobs its files
    /// are in, read as `read` says.
    fn contents(
        &self,
        l: &Rc<Lookup>,
        hash: &[u8; 32],
        read: Read,
    ) -> Poll<Option<(Tree, Vec<Vec<u8>>)>> {
        match self.named(l, &contents_key(hash), "tree ") {
            Poll::Ready(Some(r)) => match self.tree(l, &r.text(), read) {
                Poll::Ready(Some((tree, blobs))) if tree.hash() != *hash => {
                    purebin_machine::klog!(
                        "cache: the tree stored as {} doesn't have that hash",
                        hex(hash)
                    );
                    let _ = (tree, blobs);
                    Poll::Ready(None)
                }
                Poll::Ready(Some(got)) => {
                    self.kept.borrow_mut().insert(*hash, got.1.clone());
                    Poll::Ready(Some(got))
                }
                other => other,
            },
            other => other.map(|_| None),
        }
    }

    /// Stores the contents of `tree`, the tree at `path` of `whole`, its
    /// files and manifest, under its hash in `ac`, unless the host has
    /// them ([`put_manifest`](Self::put_manifest)).
    fn put_contents(&self, tree: &Tree, whole: &Tree, path: &[u8]) -> Result<(), Errno> {
        let hash = tree.hash();
        if self
            .kept
            .borrow()
            .get(&hash)
            .is_some_and(|blobs| !self.lost_any(blobs))
        {
            return Ok(());
        }
        let (manifest, blobs) = self.put_manifest(tree, whole, path)?;
        self.put(
            b"ac",
            &contents_key(&hash),
            [&b"tree "[..], &manifest.text(), b"\n"].concat(),
        );
        self.kept.borrow_mut().insert(hash, blobs);
        Ok(())
    }

    /// Stores `tree`, the tree at `path` of `whole`, and returns its
    /// manifest's reference and the blobs of the host's its files are in.
    /// A tree the cache read this boot, or a part of one, is its manifest's
    /// lines under `path` ([`cut`](Self::cut)): its files are where they
    /// are, and none of their bytes is needed. Any other tree has its
    /// files' bytes (an execution's output, the harness's), which are
    /// stored ([`put_tree`](Self::put_tree)); a file without them can't be
    /// stored (`EIO`), and nothing is.
    fn put_manifest(
        &self,
        tree: &Tree,
        whole: &Tree,
        path: &[u8],
    ) -> Result<(Ref, Vec<Vec<u8>>), Errno> {
        match self.cut(&whole.hash(), path) {
            Some((lines, blobs)) => Ok((self.put_lines(lines, 0), blobs)),
            None => Ok((self.put_tree(&tree.view())?, Vec::new())),
        }
    }

    /// The manifest lines of the tree at `path` (normalized, `""` for all
    /// of it) of the tree whose hash is `hash`, cut from that tree's
    /// manifest if the cache read it this boot ([`tree`](Self::tree):
    /// its blobs are kept for the boot), their paths relative to `path`,
    /// and the blobs its files are in. `None` if it didn't, if `path`
    /// isn't a directory there, or if one of those blobs was lost. A part
    /// of a tree is its lines under the part's path, since a tree's part
    /// is what's at that path, links not followed (`Tree::at`).
    fn cut(&self, hash: &[u8; 32], path: &[u8]) -> Option<(Vec<Vec<u8>>, Vec<Vec<u8>>)> {
        let manifest = self.manifests.borrow().get(hash)?.clone();
        let kept = |r: &Ref| Poll::Ready(self.shared.borrow().get(&r.hash).cloned());
        let mut lines = Vec::new();
        // Every blob of it is here, so the lines are never pending.
        let data = self.shared.borrow().get(&manifest.hash).cloned()?;
        let Poll::Ready(Some(())) = manifest_lines(&kept, data, &mut lines) else {
            return None;
        };
        let (mut cut, mut blobs) = (Vec::new(), BTreeSet::new());
        let mut dir = path.is_empty();
        for (chunk, range) in &lines {
            let line = &chunk[range.clone()];
            let p = line_path(line);
            let rest = match p.strip_prefix(path) {
                _ if path.is_empty() => p,
                Some([]) => {
                    dir = line.starts_with(b"d\t");
                    continue;
                }
                Some([b'/', rest @ ..]) => rest,
                _ => continue,
            };
            // The blob a file is in: an `f` line's second field, a `p`
            // line's third, each beginning with the blob's hash.
            let field = match line.first() {
                Some(b'f') => 1,
                Some(b'p') => 2,
                _ => 0,
            };
            if field > 0 {
                let f = line.splitn(fields(line), |&b| b == b'\t').nth(field)?;
                blobs.insert(f.get(..64)?.to_vec());
            }
            cut.push([&line[..line.len() - p.len()], rest].concat());
        }
        // In path order, as stored (a manifest stored before that order
        // was right has file lines first).
        cut.sort_by(|a, b| line_path(a).cmp(line_path(b)));
        let blobs: Vec<Vec<u8>> = blobs.into_iter().collect();
        (dir && !self.lost_any(&blobs)).then_some((cut, blobs))
    }

    /// The blob with SHA-256 `hash` (hex) and `size` bytes, if it's there.
    /// It's checked against both.
    #[doc(hidden)]
    pub fn blob(&self, l: &Rc<Lookup>, hash: &[u8], size: u64) -> Poll<Option<Vec<u8>>> {
        l.take(&Ref {
            hash: hash.to_vec(),
            size,
        })
    }

    /// For tests: the tree whose contents are stored under its hash
    /// `hash` (a stored output, or a part of one an execution used).
    #[doc(hidden)]
    pub fn stored_tree(&self, l: &Rc<Lookup>, hash: &[u8; 32]) -> Poll<Option<Tree>> {
        self.contents(l, hash, Read::BySize)
            .map(|t| t.map(|(tree, _)| tree))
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
            Poll::Ready(Some(r)) => self
                .tree(l, &r.text(), Read::BySize)
                .map(|t| t.map(|(tree, _)| tree)),
            other => other.map(|_| None),
        }
    }

    /// Stores `tree`, under `key` in `ac`: a tree the cache read by where
    /// its files are, any other by its files' bytes, so a tree with files
    /// of a tree the cache read but not their bytes (a part of a hit's
    /// output, cut and changed) can't be stored (`EIO`), and nothing is.
    #[doc(hidden)]
    pub fn put_named_tree(&self, key: &[u8], tree: &Tree) -> Result<(), Errno> {
        let (manifest, _) = self.put_manifest(tree, tree, b"")?;
        self.put(b"ac", key, [&b"tree "[..], &manifest.text(), b"\n"].concat());
        Ok(())
    }

    /// The blob record `ac/<key>` refers to, of the kind `kind` names.
    fn named(&self, l: &Rc<Lookup>, key: &[u8], kind: &str) -> Poll<Option<Ref>> {
        let record = ready!(l.record(key));
        Poll::Ready(record.and_then(|r| Ref::parse(r.strip_prefix(kind.as_bytes())?.trim_ascii())))
    }

    /// Stores an execution of level-1 key `l1`: its output, read sets per
    /// input, status and terminal output. Its shape goes into `cas`, the
    /// result under its level-2 key, and the shape into the key's list if
    /// it's new there. It's in memory at once, with its tree, and on the
    /// host once the writes are done.
    fn store_result(
        &'static self,
        l1: &[u8],
        output: &Tree,
        reads: &[ReadSet],
        status: u32,
        terminal: &[u8],
    ) -> Result<(), Errno> {
        let mut refs = b"refs\n".to_vec();
        let mut shapes = Vec::new();
        for set in reads.iter().map(ReadSet::shape) {
            let r = self.put_blob(set.clone());
            refs.extend_from_slice(&r.text());
            refs.push(b'\n');
            shapes.push(Shape {
                hash: unhex(&r.hash).expect("a blob's hash"),
                text: Rc::from(set),
            });
        }
        let shape = self.put_blob(refs).text();
        self.shape_sets
            .borrow_mut()
            .insert(shape.clone(), Rc::from(shapes));
        // Small contents are stored now, since a hit reads them whole. A
        // larger output's are stored once an execution uses it
        // ([`keep`](Engine::keep)).
        let bytes = tree_bytes(output)?;
        if read_whole(bytes) {
            self.whole.borrow_mut().insert(output.hash());
            self.put_contents(output, output, b"")?;
        }
        // Its end, as runs keep it: the record stays within one message
        // (`cycle::RESULT_MAX`) whatever the engine is given.
        let terminal = &terminal[terminal.len().saturating_sub(TERMINAL_KEPT)..];
        let result = Stored {
            output: output.hash(),
            bytes,
            status,
            terminal: terminal.to_vec(),
        };
        let l2 = level2(l1, &shape, reads);
        self.put(b"ac", &l2, result.bytes());
        // Its tree is here, also for other results with the same output,
        // and replaces one found lost.
        self.loads.borrow_mut().insert(
            result.output,
            Rc::new(TreeLoad::new(self, result.output, Some(output.clone()))),
        );
        self.results.borrow_mut().insert(l2, result);
        if !self
            .shapes
            .borrow()
            .get(l1)
            .is_some_and(|k| k.contains(&shape))
        {
            // The host's list may have shapes this kernel hasn't seen, so
            // the write reads, adds and replaces.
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

    /// Writes `data` as `dir/name` once the writes before it are done: a
    /// blob unless it's there, a record replacing what's there.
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

    /// Stores the tree in `fs`, its files and its manifest as blobs, and
    /// returns the manifest's reference. Every file's bytes and every
    /// directory's entries must be here (`EIO` if not). A file of up to
    /// [`PACKED`] bytes goes into a pack, so a tree of many small files
    /// (`node_modules`) isn't as many writes. A larger file is its own
    /// blob, stored once whichever trees hold it.
    fn put_tree(&self, fs: &dyn FileSystem) -> Result<Ref, Errno> {
        let mut lines: Vec<Vec<u8>> = Vec::new();
        let mut small = Vec::new();
        for (path, node) in fs::walk(fs)? {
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
                _ => {
                    // Trees and outputs have their files' bytes in memory,
                    // shared with the write, not copied.
                    let data = fs.contents(node).ok_or(Errno::EIO)?;
                    // The tree keeps its files' SHA-256 once computed (its
                    // own hash needed them): not hashed again.
                    let blob = match fs.content_hash(node) {
                        Some(sha) => Ref::with(&sha, data.len()),
                        None => Ref::of(data.as_slice()),
                    };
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
                let p = self.put_blob(mem::take(&mut pack)).text();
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

    /// Stores a manifest's lines, sorted by path, and returns the
    /// reference of its root. A manifest of up to [`CHUNK`] bytes is one
    /// blob.
    ///
    /// A larger one is cut into chunks, after a line whose path's hash is
    /// below its share, or at [`CHUNK_MAX`] bytes. A line's share is its
    /// length over `CHUNK`, which makes chunks of about `CHUNK` bytes
    /// whatever the lines. A cut depends on its line alone, so removing a
    /// directory's lines (a package) changes the chunk around them, and the
    /// others are the same blobs again. The chunks are listed in `c` lines
    /// (the chunk and its first path), and the list is stored the same
    /// way, `level` salting its cuts.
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
                let r = self.put_blob(mem::take(&mut chunk));
                list.push([&b"c\t"[..], &r.text(), b"\t", line_path(&lines[first])].concat());
                first = i + 1;
            }
        }
        // A list no shorter than half its lines would not end, so it's one
        // blob instead. That takes cuts after most lines, which these
        // sizes never make.
        if list.len() * 2 > lines.len() {
            return self.put_blob(joined(&lines));
        }
        self.put_lines(list, level + 1)
    }

    /// The tree whose manifest `manifest` refers to ([`Ref`]), read from
    /// the manifest and its chunks ([`put_lines`](Self::put_lines)). Its
    /// files' bytes are read when a program opens one ([`Blob`]: a file's
    /// own blob, or a pack, read once for all its files), or at once as
    /// `read` says.
    fn tree(
        &self,
        l: &Rc<Lookup>,
        manifest: &[u8],
        read: Read,
    ) -> Poll<Option<(Tree, Vec<Vec<u8>>)>> {
        let Some(r) = Ref::parse(manifest) else {
            return Poll::Ready(None);
        };
        // Kept for the boot, with its chunks: a part of the tree is stored
        // by its lines ([`cut`](Self::cut)).
        let Some(manifest) = ready!(l.shared(&r)) else {
            return Poll::Ready(None);
        };
        let mut lines = Vec::new();
        if ready!(manifest_lines(&|r| l.shared(r), manifest, &mut lines)).is_none() {
            return Poll::Ready(None);
        }
        let mut tree = TreeBuilder::new();
        let path = |p: &[u8]| String::from_utf8_lossy(&[b"/", p].concat()).into_owned();
        // Each blob, and its load, which its files' futures share.
        let mut blobs: BTreeMap<Vec<u8>, (Rc<Blob>, BlobBytes)> = BTreeMap::new();
        for (chunk, range) in &lines {
            let line = &chunk[range.clone()];
            let f: Vec<&[u8]> = line.splitn(fields(line), |&b| b == b'\t').collect();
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
                        str::from_utf8(&pack[split + 1..])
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
            let (blob, load) = blobs.entry(blob.hash.clone()).or_insert_with(|| {
                let blob = Rc::new(Blob {
                    cache: l.cache,
                    r: blob,
                    parts: RefCell::default(),
                    got: OnceCell::new(),
                });
                (blob.clone(), blob.load())
            });
            let index = {
                let mut parts = blob.parts.borrow_mut();
                parts.push((at, sha));
                parts.len() - 1
            };
            let bytes = load.clone().map(move |all| Ok(all?[index].clone()));
            tree.file_fetched(&path(p), file.size as usize, sha, bytes.boxed_local().shared());
        }
        let hashes: Vec<Vec<u8>> = blobs.keys().cloned().collect();
        if self.lost_any(&hashes) {
            return Poll::Ready(None);
        }
        let whole = match read {
            Read::Whole => true,
            Read::BySize => read_whole(blobs.values().map(|(b, _)| b.r.size).sum()),
        };
        if whole {
            // Read with the manifest, by this lookup.
            let mut pending = false;
            for (b, _) in blobs.values() {
                match l.blob(&b.r) {
                    Poll::Pending => pending = true,
                    Poll::Ready(data) => {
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
        let tree = tree.finish();
        self.manifests.borrow_mut().insert(tree.hash(), r);
        Poll::Ready(Some((tree, hashes)))
    }

    /// True if one of `blobs` (hashes) was found missing this boot.
    fn lost_any(&self, blobs: &[Vec<u8>]) -> bool {
        let lost = self.lost.borrow();
        !lost.is_empty() && blobs.iter().any(|b| lost.contains(b))
    }
}

/// What a run stored is on the host before the kernel exits.
impl Subsystem for Cache {
    fn poll(&self) -> bool {
        let kept = self.keep_used();
        self.serve_remote(&self.remote) | kept
    }
    fn idle(&self) -> bool {
        let kept = self.keep_used();
        self.serve_remote(&self.remote) | kept
    }
    fn keeps_alive(&self) -> bool {
        !self.writes.borrow().is_empty()
            || !self.to_keep.borrow().is_empty()
            || !self.lookups.borrow().is_empty()
            || self.cycle.borrow().is_some()
    }
    fn holds_exit(&self) -> bool {
        !self.writes.borrow().is_empty()
            || !self.to_keep.borrow().is_empty()
            || self.cycle.borrow().as_ref().is_some_and(|c| c.writing())
    }
    fn summary(&self) {
        self.stats.borrow().report(&self.remote);
    }
}

/// The cache as the engine of runs ([`purebin_run`]).
impl Engine for Cache {
    /// The key's lookup is kept between calls while it asks the host
    /// (`Session`), and a claim is the key's `Flight`.
    fn decide(
        &'static self,
        key: &RunKey<'_>,
        observe: &dyn Fn(&[Shape]) -> Option<Vec<ReadSet>>,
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
                        reads,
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
    /// Stores a run that `ended`. An exit, whatever its status, is a
    /// result: the tree in `output`, its reads, its terminal output. An
    /// abort isn't, and stores nothing. Either way the key's claim
    /// ([`decide`](Engine::decide)) ends.
    fn store(
        &'static self,
        key: &RunKey<'_>,
        ended: Ended,
        output: &Tree,
        reads: &[ReadSet],
        terminal: &[u8],
    ) -> Result<(), Errno> {
        let (l1, per) = self.key(key);
        per.flight.runner.set(None);
        let Ended::Exited(status) = ended else {
            return Ok(());
        };
        self.store_result(&l1, output, reads, status, terminal)
    }
    /// Stores the hash of the tree at `path` of `output`, if that's a part
    /// of it, under `output`'s hash and `path`; and if its contents were
    /// used, those under the part's own hash; unless the host has them (a
    /// hit's). A later boot then has the part's identity without its
    /// contents (`TreeLoad::hash_at`), and its contents without the rest
    /// (`TreeLoad::load_at`). Nothing is stored of a part of a small
    /// output: a hit reads it whole. If they can't
    /// be had, a later boot's execution using them makes them again.
    /// Called in the read that used it, it only notes it: storing walks
    /// the tree, and is done when the cache is next polled.
    fn keep(&'static self, output: &Tree, path: &[u8], what: Use) {
        if what == Use::Identity && path.is_empty() {
            return; // its result has it
        }
        self.to_keep
            .borrow_mut()
            .push((output.clone(), path.to_vec(), what));
    }
}

impl Cache {
    /// Stores the parts used since it last did ([`keep`](Engine::keep)).
    /// True if there were any.
    fn keep_used(&self) -> bool {
        let used = mem::take(&mut *self.to_keep.borrow_mut());
        for (output, path, what) in &used {
            self.keep_part(output, path, *what);
        }
        !used.is_empty()
    }

    /// Stores the part at `path` of `output` ([`keep`](Engine::keep)).
    fn keep_part(&self, output: &Tree, path: &[u8], what: Use) {
        if !path.is_empty() && self.whole.borrow().contains(&output.hash()) {
            return; // a hit has it with the whole
        }
        // A hit's hash record was read, or made from the contents
        // (`TreeLoad::hash_at`).
        if what == Use::Identity && !output.is_here() {
            return;
        }
        let Poll::Ready(Ok(part)) = output.part(&String::from_utf8_lossy(path)) else {
            return;
        };
        // Here once read (a hit's part, loaded on its own: at once).
        if part.here() != Poll::Ready(Ok(())) {
            return;
        }
        if what == Use::Contents
            && part.hash() != Tree::empty().hash()
            && let Err(e) = self.put_contents(&part, output, path)
        {
            purebin_machine::klog!("cache: an output's contents can't be stored: {e:?}");
            return;
        }
        if !path.is_empty() {
            self.keep_hash(&output.hash(), path, &part.hash());
        }
    }

    /// Stores the `(hash, path)` record that the tree at `path` of the one
    /// whose hash is `whole` has hash `part`, unless the host has it or
    /// a hit reads the whole tree.
    /// Where nothing is, that's an empty directory's.
    fn keep_hash(&self, whole: &[u8; 32], path: &[u8], part: &[u8; 32]) {
        if self.whole.borrow().contains(whole) {
            return;
        }
        let key = at_key(whole, path);
        if self.kept_at.borrow_mut().insert(key.clone()) {
            self.put(b"ac", &key, [hex(part).as_bytes(), b"\n"].concat());
        }
    }
}

/// A result's output's contents: a small hit's read with the hit, a large
/// one's when a run needs them, while it waits ([`Tree::stored`]), or
/// here from the start if a run stored it.
struct TreeLoad {
    cache: &'static Cache,
    hash: [u8; 32],
    /// Its read, while asked for.
    lookup: RefCell<Option<Rc<Lookup>>>,
    /// The tree and its files' blobs once read. `None` if it can't be had.
    got: OnceCell<Option<(Tree, Vec<Vec<u8>>)>>,
    /// Its `(hash, path)` records' reads ([`keep`](Engine::keep)).
    at: RefCell<Option<Rc<Lookup>>>,
    /// The parts read on their own ([`load_at`](Load::load_at)), by path.
    parts: RefCell<BTreeMap<Vec<u8>, Rc<TreeLoad>>>,
}

impl TreeLoad {
    fn new(cache: &'static Cache, hash: [u8; 32], here: Option<Tree>) -> TreeLoad {
        let got = OnceCell::new();
        if let Some(tree) = here {
            let _ = got.set(Some((tree, Vec::new()))); // no blobs: its bytes are here
        }
        TreeLoad {
            cache,
            hash,
            lookup: RefCell::new(None),
            got,
            at: RefCell::new(None),
            parts: RefCell::default(),
        }
    }

    /// Reads it with lookup `l` as `read` says, unless it was read.
    fn read(&self, l: &Rc<Lookup>, read: Read) -> Poll<&Option<(Tree, Vec<Vec<u8>>)>> {
        if let Some(got) = self.got.get() {
            return Poll::Ready(got);
        }
        let Poll::Ready(got) = self.cache.contents(l, &self.hash, read) else {
            return Poll::Pending;
        };
        if got.is_none() {
            purebin_machine::klog!(
                "cache: the contents of output {} can't be had",
                hex(&self.hash)
            );
        }
        Poll::Ready(self.got.get_or_init(|| got))
    }

    /// True if it can't be had, or a blob its files are in was lost, or
    /// either is true of a part read on its own.
    fn lost(&self) -> bool {
        let own = match self.got.get() {
            Some(None) => true,
            Some(Some((_, blobs))) => self.cache.lost_any(blobs),
            None => false,
        };
        own || self.parts.borrow().values().any(|p| p.lost())
    }

    /// The hash its `(hash, path)` record holds, `None` if there's none
    /// (or a damaged one); pending while it's read.
    fn at_record(&self, path: &[u8]) -> Poll<Option<[u8; 32]>> {
        let l = self
            .at
            .borrow_mut()
            .get_or_insert_with(|| self.cache.lookup())
            .clone();
        let record = at_key(&self.hash, path);
        match ready!(l.record(&record)) {
            Some(r) if let Some(hash) = unhex(r.trim_ascii()) => {
                self.cache.kept_at.borrow_mut().insert(record);
                Poll::Ready(Some(hash))
            }
            _ => Poll::Ready(None),
        }
    }
}

impl Load for TreeLoad {
    fn load(&self) -> Poll<Result<Tree, Lost>> {
        if self.got.get().is_none() {
            let l = self
                .lookup
                .borrow_mut()
                .get_or_insert_with(|| self.cache.lookup())
                .clone();
            // Nothing new can come while it asks the host. Every run whose
            // input this is asks at every scheduler step, and computing the
            // answer goes through the whole manifest read so far.
            if l.asking() {
                return Poll::Pending;
            }
            let Poll::Ready(got) = self.read(&l, Read::BySize) else {
                return Poll::Pending;
            };
            *self.lookup.borrow_mut() = None;
            if got.is_some() {
                self.cache.loaded.set(self.cache.loaded.get() + 1);
            }
        }
        Poll::Ready(match self.got.get() {
            Some(Some((tree, _))) => Ok(tree.clone()),
            _ => Err(Lost),
        })
    }

    /// Read from its `(hash, path)` record, one read and no contents, or
    /// else from the tree's contents, and recorded for the next boot.
    fn hash_at(&self, path: &[u8]) -> Poll<Result<[u8; 32], Lost>> {
        let from_contents = || {
            self.load().map_ok(|t| {
                let hash = t.at(&String::from_utf8_lossy(path)).hash();
                self.cache.keep_hash(&self.hash, path, &hash);
                hash
            })
        };
        if let Some(Some(_)) = self.got.get() {
            return from_contents();
        }
        match self.at_record(path) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Some(hash)) => Poll::Ready(Ok(hash)),
            Poll::Ready(None) => from_contents(),
        }
    }

    /// The part's own contents, by the hash its `(hash, path)` record
    /// holds; else, with no record or no contents of the part, cut from
    /// the whole tree's.
    fn load_at(&self, path: &[u8]) -> Poll<Result<Tree, Lost>> {
        let whole = || self.load().map_ok(|t| t.at(&String::from_utf8_lossy(path)));
        if path.is_empty() || self.got.get().is_some() {
            return whole();
        }
        let part = self.parts.borrow().get(path).cloned();
        let part = match part {
            Some(part) => part,
            None => {
                let hash = match self.at_record(path) {
                    Poll::Pending => return Poll::Pending,
                    Poll::Ready(None) => return whole(),
                    // An empty directory: the hash says it all.
                    Poll::Ready(Some(hash)) if hash == Tree::empty().hash() => {
                        return Poll::Ready(Ok(Tree::empty()));
                    }
                    Poll::Ready(Some(hash)) => hash,
                };
                let part = self
                    .cache
                    .loads
                    .borrow_mut()
                    .entry(hash)
                    .or_insert_with(|| Rc::new(TreeLoad::new(self.cache, hash, None)))
                    .clone();
                self.parts.borrow_mut().insert(path.to_vec(), part.clone());
                part
            }
        };
        match part.load() {
            Poll::Ready(Err(Lost)) => {
                // Not stored on its own: the part counts only as a part
                // of the whole from now on.
                self.parts.borrow_mut().remove(path);
                whole()
            }
            other => other,
        }
    }
}

/// The key of a `(hash, path)` record in `ac`. The record holds the hash
/// of the tree at `path` (normalized) of the tree whose hash is `hash`.
fn at_key(hash: &[u8; 32], path: &[u8]) -> Vec<u8> {
    ac_key("at", [&hash[..], path])
}

/// The key in `ac` of the record of the contents of the tree whose hash
/// is `hash`.
fn contents_key(hash: &[u8; 32]) -> Vec<u8> {
    ac_key("contents", [&hash[..]])
}

/// How many bytes `tree`'s files hold, counted without fetching them.
fn tree_bytes(tree: &Tree) -> Result<u64, Errno> {
    let view = tree.view();
    let bytes = fs::walk(&view)?
        .iter()
        .map(|&(_, node)| view.stat(node))
        .filter(|st| st.file_type() != S_IFDIR && st.file_type() != S_IFLNK)
        .map(|st| st.size as u64)
        .sum();
    Ok(bytes)
}

/// A level-1 key's execution in flight and lookup going on.
struct PerKey {
    flight: Flight,
    session: Session,
}

/// A key's execution in flight, as a node. It's ready while there is
/// none, so waiting for it is having it as an input. Its input is the node
/// running it, which a waiter makes needed, since it will store the
/// execution.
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

/// A key's lookup going on, as a node. It's ready while it doesn't wait
/// for the host; then the run decides again.
struct Session {
    lookup: RefCell<Option<Rc<Lookup>>>,
}

impl Node for Session {
    fn ready(&self) -> bool {
        self.lookup.borrow().as_ref().is_none_or(|l| !l.asking())
    }
    fn advance(&self) -> Step {
        Step::WaitsOutside
    }
}

/// A blob's reference: its SHA-256 (hex) and size, `<hash> <size>` in
/// records and manifests. A remote cache reads a blob by both.
#[derive(Clone, PartialEq)]
struct Ref {
    hash: Vec<u8>,
    size: u64,
}

impl Ref {
    fn of(data: &[u8]) -> Ref {
        Ref::with(&sha256(data), data.len())
    }

    /// The blob of `size` bytes whose SHA-256 is `sha`.
    fn with(sha: &[u8; 32], size: usize) -> Ref {
        Ref {
            hash: hex(sha).into_bytes(),
            size: size as u64,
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
            size: str::from_utf8(size).ok()?.parse().ok()?,
        })
    }

    fn text(&self) -> Vec<u8> {
        [&self.hash[..], format!(" {}", self.size).as_bytes()].concat()
    }

    /// `cas/<hash>`.
    fn path(&self) -> Vec<u8> {
        [&b"cas/"[..], &self.hash].concat()
    }
}

/// A blob a stored tree's files are in, a file's own or a pack. Once read,
/// its files' parts are one block of frames, each ELF file on a page of
/// its own so that it can be mapped.
struct Blob {
    cache: &'static Cache,
    r: Ref,
    /// Where each of its files is in it, and its bytes' SHA-256: a
    /// manifest's `p` line names the file and the place apart, so a wrong
    /// offset would be wrong bytes under the file's hash ([`fill`]
    /// checks).
    ///
    /// [`fill`]: Self::fill
    parts: RefCell<Vec<(Range<usize>, [u8; 32])>>,
    /// Its files' bytes once read: by its [`load`](Self::load), or with
    /// the manifest (a tree read whole). `None` if it's missing or damaged.
    got: OnceCell<Option<Rc<[Bytes]>>>,
}

/// A blob's files' bytes, to come ([`Blob::load`]), [`Lost`] if it's
/// missing or damaged.
type BlobBytes = Shared<LocalBoxFuture<'static, Result<Rc<[Bytes]>, Lost>>>;

impl Blob {
    /// Its files' bytes: once a file is opened, read by a lookup of its
    /// own, unless they came with the manifest (filled before any file's
    /// future is polled: in the same [`Cache::tree`] call).
    fn load(self: Rc<Self>) -> BlobBytes {
        async move {
            if self.got.get().is_none() && !self.cache.evicted.borrow().contains(&self.r.hash) {
                let l = self.cache.lookup();
                l.on_demand.set(true);
                let data = poll_fn(|cx| {
                    *l.waker.borrow_mut() = Some(cx.waker().clone());
                    l.take(&self.r)
                })
                .await;
                self.fill(data.as_deref());
            }
            // Already filled, or missing (evicted).
            self.fill(None).clone().ok_or(Lost)
        }
        .boxed_local()
        .shared()
    }

    /// Its files' bytes from `data`, the blob read (checked against its
    /// hash), or `None` if it's missing or a file's part of it doesn't
    /// have the file's hash. Then none of its files can be had, and it's
    /// recorded lost: a miss for every tree in it this boot, never a
    /// wrong byte. A part that is the whole blob under the blob's own
    /// hash (an `f` line) isn't hashed again.
    fn fill(&self, data: Option<&[u8]>) -> &Option<Rc<[Bytes]>> {
        self.got.get_or_init(|| {
            let parts = self.parts.borrow();
            let own = unhex(&self.r.hash);
            let ok = |d: &[u8], (at, sha): &(Range<usize>, [u8; 32])| {
                at.end <= d.len()
                    && (*at == (0..d.len()) && own == Some(*sha) || sha256(&d[at.clone()]) == *sha)
            };
            let got = data.filter(|d| parts.iter().all(|p| ok(d, p))).and_then(|d| {
                Bytes::pack(&parts.iter().map(|(at, _)| &d[at.clone()]).collect::<Vec<_>>())
                    .map(Rc::from)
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

/// How many tab-separated fields a manifest line of its kind has: `d`
/// and its path; `l`, `f` or `c`, one reference or target, and the path;
/// `p`, the file's reference, its pack's and the offset, and the path.
/// The path is the last, and may hold tabs. Whatever reads a line's
/// fields splits it into this many.
fn fields(line: &[u8]) -> usize {
    match line.first() {
        Some(b'd') => 2,
        Some(b'p') => 4,
        _ => 3,
    }
}

/// A manifest line's path: its last field ([`fields`]).
fn line_path(line: &[u8]) -> &[u8] {
    line.splitn(fields(line), |&b| b == b'\t')
        .last()
        .unwrap_or(&[])
}

/// The lines of manifest blob `data` into `out`, each as its blob and
/// where in it, with its chunks' lines in place of their `c` lines
/// ([`Cache::put_lines`]) as far as `get` has them (`None` while one is
/// asked for). `Some(true)` while a
/// chunk is asked for, `None` if one is missing or a line damaged.
fn manifest_lines(
    get: &dyn Fn(&Ref) -> Poll<Option<Rc<Vec<u8>>>>,
    data: Rc<Vec<u8>>,
    out: &mut Vec<(Rc<Vec<u8>>, Range<usize>)>,
) -> Poll<Option<()>> {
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
        let Some(r) = rest.split(|&b| b == b'\t').next().and_then(Ref::parse) else {
            return Poll::Ready(None);
        };
        match get(&r) {
            Poll::Pending => pending = true,
            Poll::Ready(None) => return Poll::Ready(None),
            Poll::Ready(Some(chunk)) => match manifest_lines(get, chunk, out) {
                Poll::Pending => pending = true,
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Ready(Some(())) => {}
            },
        }
    }
    if pending { Poll::Pending } else { Poll::Ready(Some(())) }
}

/// The level-2 key (hex) of a result of level-1 key `l1` with shape
/// `shape` (its reference) whose read sets have the SHA-256s `reads`, one
/// per input. It's the hash of the two keys and the sets' hashes, so a key
/// hashes 32 bytes per input however much each read. A set keeps its hash
/// ([`ReadSet::digest`]).
fn level2(l1: &[u8], shape: &[u8], reads: &[ReadSet]) -> Vec<u8> {
    let reads: Vec<[u8; 32]> = reads.iter().map(ReadSet::digest).collect();
    ac_key("result", [l1, shape].into_iter().chain(reads.iter().map(|r| &r[..])))
}

/// The version of how [`ac_key`] encodes a key's parts, and of what a
/// record promises: the contents of a part read are stored under its own
/// hash, which its `(hash, path)` record holds. A key made in another
/// version is another key, so its record is a miss, never misread.
const KEYS: &str = "parts stored on their own";

/// The key (hex) in `ac` of a record of kind `kind` about `parts`: the
/// hash of [`KEYS`], the kind and the parts, each after its length, so
/// two different lists of parts never hash the same bytes. Every key the
/// cache makes is made here (a fetcher's are its own).
fn ac_key<'a>(kind: &'a str, parts: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut h = Sha256::new();
    for part in [KEYS.as_bytes(), kind.as_bytes()].into_iter().chain(parts) {
        h.update(&(part.len() as u64).to_le_bytes());
        h.update(part);
    }
    hex(&h.finish()).into_bytes()
}

/// A stored execution's result: its output tree, exit status and terminal
/// output. The tree is its hash, under which its contents are stored, and
/// how many bytes its files hold.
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
            let text = str::from_utf8(&r[*at..end]).ok()?;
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
