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
//! On a machine whose disk is gone after the run (CI), a copy on it is
//! no use: `xtask run --bucket-only` has the kernel's proxy answer the
//! calls from the bucket itself, in bazel-remote's layout there, so both
//! routes share its entries. A write is answered
//! once the bucket has it, so what the kernel stored is there when it
//! exits; with bazel-remote, xtask waits for its uploads. Its access
//! tokens come from gcloud on the host, through xtask.
//!
//! On either route the proxy also fetches, over HTTPS, files the kernel
//! can't have any other way and checks itself ([`Cache::fetched`]): the
//! downloads' own program's (`purebin_fetch::download`).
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
//!     result: the output tree's hash, the exit status and the terminal
//!     output.
//!   - A tree's hash gives the key of its contents' record, `tree
//!     <sha256> <size>` (its manifest). It's written when the tree is
//!     used, unless the host has it: the part of an output an execution
//!     has as an input and reads (from the first read), a map looks at or
//!     the harness asks for (`purebin_run::tree`), all of it or the tree
//!     at a path of it (`purebin_posix::fs::at`), under that part's own
//!     hash, once the cache is next polled (`Engine::keep`, `Var::used`).
//!     What nobody reads isn't written.
//!   - A tree's hash and a path give the key of a record holding the hash
//!     of the tree at that path, written with that part's contents. A
//!     later boot then knows the part's identity without its contents
//!     (`Tree::part`), which is all a variable cached as one
//!     (`purebin_posix::fs::cache_as_one`) needs to decide: a boot whose
//!     runs all hit reads none of its contents (`programs/as-one-hit`).
//!     A run that needs the part's contents reads them by that hash,
//!     or, with no record, cuts them from the whole tree's.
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
//! - Only a tree that's used is stored: one an execution reads, a map
//!   looks at, or the harness asks for (`purebin_run::tree`).
//! - Only the part that's used: for a consumer of a part of an output
//!   (`purebin_posix::fs::at`), that subtree, under its own hash, not the
//!   whole output.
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
//! **Trees.** A hit's tree is known by its hash alone
//! (`Tree::stored_in_parts`). A run that needs it, to decide or to execute,
//! waits while its manifest is read (`Cache::trees`). What the host lost, a
//! manifest or a blob, is made again while whoever needs it goes on
//! waiting: a run with that output executes again (`Run::make_again`), and
//! what was wanted is found in its new output by hash (`Again`), whatever
//! else that output has. Only if it isn't there, or no run makes that tree
//! any more, can it not be had: the program waiting for it is aborted if
//! its input is another tree by now, and its run decides again for that
//! one, else its call fails with `EIO` (`programs/lost-blob`,
//! `programs/lost-again`). A result whose tree can't be had is a miss from
//! then on, until it's stored again. A tree read has its files by hash and
//! size, so its hash, and what runs read of it, are known without their
//! bytes. A blob (a pack, a large file) is read when a program opens one of
//! its files, and the open waits (`purebin_posix::fs::Fetch`). The harness
//! reads files without waiting (`Tree::read`), so it's given a tree once
//! all of it is here (`purebin_run::tree`). A tree read from the host, or a
//! part of one (a hit's output an execution uses), is stored again by its
//! manifest's lines under that part's path, which say where its files are,
//! not by their bytes: the cache keeps the manifests it read for the boot.
//! Any other tree is stored by its files' bytes: a run's output holds what
//! it wrote, with its bytes. A tree mixing the two is stored only if all
//! its bytes are here, else not (`EIO`).
//!
//! Shortcuts:
//! - The kernel image hash changes with every rebuild of the kernel, so a
//!   harness change misses for every action.
//! - Nothing is removed from the cache's memory. The remote cache evicts
//!   what was used least recently (xtask starts bazel-remote with a size
//!   limit; a bucket's lifecycle rules decide for it): what an evicted
//!   blob held is made again if something reads it.
//! - A hit's manifest is read whole; its directories could be read as
//!   they're opened.
//! - A blob is read when first opened, one wait each; nothing reads ahead.
//! - A harness that reads a run's `output().tree()` itself, not through
//!   `purebin_run::tree`, doesn't count as its use: a tree doesn't know
//!   what made it. A later boot's hit can't have its files then.

#![no_std]

extern crate alloc;

#[doc(hidden)]
pub mod remote;

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::str;
use core::task::{Poll, Waker, ready};

use futures_util::future;
use purebin_graph::{Node, Step};
use purebin_machine::hash::Sha256;
use purebin_machine::{Bytes, Ended, Errno, Kernel, Subsystem, clock, kernel_args};
use purebin_net::{HostOutbound, Net};

mod cycle;
mod msg;
mod trees;
use purebin_machine::hash::{hex, sha256};
use purebin_posix::fs::{ReadSet, Reads, Tree, Use};
use purebin_run::execution::TERMINAL_KEPT;
use purebin_run::{Answer, Engine, Run, RunKey, Shape};
use trees::{Again, Maker, StoredTree};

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

    /// The bucket, if there is one.
    fn bucket(&'static self) -> Option<&'static str> {
        Some(purebin_machine::record::unpadded(&self.bucket)).filter(|b| !b.is_empty())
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
    /// Results read or stored, by level-2 key. Their trees are in `trees`.
    results: RefCell<BTreeMap<Vec<u8>, Stored>>,
    /// Blobs found missing or damaged this boot, by hash: a tree whose
    /// files are in one is stored by its files' bytes, not by where they
    /// are.
    lost: RefCell<BTreeSet<Vec<u8>>>,
    /// Blobs the host is to act as if it had lost
    /// ([`evict`](Cache::evict)), by hash.
    evicted: RefCell<BTreeSet<Vec<u8>>>,
    /// Trees whose contents the host has, stored or read this boot, by
    /// hash, with the blobs their files are in. They aren't stored again
    /// ([`keep`](Engine::keep)) unless one of those blobs was lost.
    kept: RefCell<BTreeMap<[u8; 32], Vec<Vec<u8>>>>,
    /// The trees stored, by hash: each is read once a boot, or here from the
    /// start if a run stored it. One that can't be had stays so until it's
    /// stored again ([`StoredTree::given_up`]).
    trees: RefCell<BTreeMap<[u8; 32], Rc<StoredTree>>>,
    /// The `(hash, path)` records the host has ([`keep`](Engine::keep)).
    kept_at: RefCell<BTreeSet<Vec<u8>>>,
    /// Parts of outputs used, to keep ([`keep`](Engine::keep)): stored
    /// when the cache is next polled, not in the read that used them.
    to_keep: RefCell<Vec<(Tree, Vec<u8>, Use)>>,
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
    /// Woken when it's done: the future that waits for it
    /// ([`Cache::reading`]).
    pub(crate) waker: RefCell<Option<Waker>>,
    /// True if it reads a file's bytes for a program that opened it
    /// (`trees::Blob`): the summary counts those apart.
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
pub fn open(k: &mut Kernel, net: &'static Net, rec: &'static HostCache) -> &'static Cache {
    let remote = remote::Remote::start(k, net, rec.bucket());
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
        trees: RefCell::default(),
        kept_at: RefCell::default(),
        to_keep: RefCell::default(),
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
        let counts =
            [argv.len(), env.len(), keyed.len(), points.len()].map(|n| (n as u64).to_le_bytes());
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
        &'static self,
        l: &Rc<Lookup>,
        l1: &[u8],
        observe: &dyn Fn(&[Shape]) -> Option<Vec<ReadSet>>,
        run: &'static Run,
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
                match self.result(l, &level2(l1, &shape, &values), run) {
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

    /// The result stored under level-2 key `l2`, with its tree, which `run`
    /// makes again if it can't be had ([`Again`]).
    fn result(
        &'static self,
        l: &Rc<Lookup>,
        l2: &[u8],
        run: &'static Run,
    ) -> Poll<Option<(Stored, Tree)>> {
        if !self.results.borrow().contains_key(l2) {
            let Some(result) = ready!(l.record(l2)).and_then(|b| Stored::parse(&b)) else {
                return Poll::Ready(None);
            };
            self.results.borrow_mut().insert(l2.to_vec(), result);
        }
        let result = self.results.borrow()[l2].clone();
        let hash = result.output;
        let tree = self.stored(hash);
        if tree.given_up() {
            return Poll::Ready(None); // making it again didn't help
        }
        tree.again.made_by(Maker::Run(run));
        Poll::Ready(Some((result, tree.tree())))
    }

    /// For tests: acts as if the host lost the blob with SHA-256 `hash`
    /// (hex) and this boot had just begun. Results are read from the host
    /// again, and a tree's files in that blob can't be had.
    #[doc(hidden)]
    pub fn evict(&self, hash: &[u8]) {
        self.evicted.borrow_mut().insert(hash.to_vec());
        self.results.borrow_mut().clear();
        self.trees.borrow_mut().clear();
    }

    /// For tests: how many hits' outputs' contents were read,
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
    pub fn stored_tree(&'static self, l: &Rc<Lookup>, hash: &[u8; 32]) -> Poll<Option<Tree>> {
        let again = Again::new(self);
        again.hash.set(*hash);
        self.contents(l, &again).map(|t| t.map(|(tree, _)| tree))
    }

    /// The file stored under `key` ([`put_named_blob`](Self::put_named_blob)).
    #[doc(hidden)]
    pub fn named_blob(&self, l: &Rc<Lookup>, key: &[u8]) -> Poll<Option<Vec<u8>>> {
        match self.named(l, key, "blob ") {
            Poll::Ready(Some(r)) => self.blob(l, &r.hash, r.size),
            other => other.map(|_| None),
        }
    }

    /// Lets the proxy fetch files from `dest` ([`fetched`](Self::fetched)),
    /// a host on port 443. In setup only.
    #[doc(hidden)]
    pub fn fetch_from(&self, dest: &'static HostOutbound) {
        self.remote.fetch_from(dest);
    }

    /// The file at `url` (`https://<host>/...`, a host named with
    /// [`fetch_from`](Self::fetch_from)), fetched by the proxy: as the
    /// host gave it, unchecked. `None` if it couldn't be had (logged, but
    /// for a 404).
    #[doc(hidden)]
    pub fn fetched(&self, l: &Rc<Lookup>, url: &str) -> Poll<Option<Vec<u8>>> {
        let path = [&b"url/"[..], url.as_bytes()].concat();
        let e = ready!(l.get(path.clone(), 0));
        l.got.borrow_mut().remove(&path);
        Poll::Ready(e.map(|e| Rc::try_unwrap(e).unwrap_or_else(|e| (*e).clone())))
    }

    /// Stores `data` as a blob, under `key` in `ac`.
    #[doc(hidden)]
    pub fn put_named_blob(&self, key: &[u8], data: Vec<u8>) {
        let blob = self.put_blob(data);
        self.put(b"ac", key, [&b"blob "[..], &blob.text(), b"\n"].concat());
    }

    /// The tree stored under `key` ([`put_named_tree`](Self::put_named_tree)).
    #[doc(hidden)]
    pub fn named_tree(&'static self, l: &Rc<Lookup>, key: &[u8]) -> Poll<Option<Tree>> {
        match self.named(l, key, "tree ") {
            Poll::Ready(Some(r)) => {
                let again = Again::new(self);
                let read = self.tree(l, &r.text(), &again);
                read.map(|t| {
                    let (tree, from) = t?;
                    again.hash.set(tree.hash());
                    // What is made of it is stored by its manifest.
                    let here = future::ready(Ok(tree.clone()));
                    let from = Rc::new(OnceCell::from(from));
                    self.put_stored(StoredTree::new(again, here, from));
                    Some(tree)
                })
            }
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
        self.put(
            b"ac",
            key,
            [&b"tree "[..], &manifest.text(), b"\n"].concat(),
        );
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
    ) {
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
        // Its end, as runs keep it: the record stays within one message
        // (`cycle::RESULT_MAX`) whatever the engine is given.
        let terminal = &terminal[terminal.len().saturating_sub(TERMINAL_KEPT)..];
        let result = Stored {
            output: output.hash(),
            status,
            terminal: terminal.to_vec(),
        };
        let l2 = level2(l1, &shape, reads);
        self.put(b"ac", &l2, result.bytes());
        // Its tree is here, also for other results with the same output,
        // and replaces one found lost.
        let here = future::ready(Ok(output.clone()));
        let again = Again::new(self);
        again.hash.set(result.output);
        self.put_stored(StoredTree::new(again, here, Rc::default()));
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
        match self.find(&l, &l1, observe, key.run) {
            Poll::Pending => return Answer::Asking(session),
            Poll::Ready(found) => {
                *session.lookup.borrow_mut() = None;
                if let Some((result, tree, reads)) = found {
                    return Answer::Hit(result.status, tree, result.terminal, reads);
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
    ) {
        let (l1, per) = self.key(key);
        per.flight.runner.set(None);
        let Ended::Exited(status) = ended else {
            return;
        };
        self.store_result(&l1, output, reads, status, terminal);
    }
    /// Stores the hash of the tree at `path` of `output`, if that's a part
    /// of it, under `output`'s hash and `path`; and if its contents were
    /// used, those under the part's own hash; unless the host has them (a
    /// hit's). A later boot then has the part's identity without its
    /// contents, and its contents without the rest
    /// ([`Cache::stored_part`]). If they can't be had, a later boot's
    /// execution using them makes them again.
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

/// The level-2 key (hex) of a result of level-1 key `l1` with shape
/// `shape` (its reference) whose read sets have the SHA-256s `reads`, one
/// per input. It's the hash of the two keys and the sets' hashes, so a key
/// hashes 32 bytes per input however much each read. A set keeps its hash
/// ([`ReadSet::digest`]).
fn level2(l1: &[u8], shape: &[u8], reads: &[ReadSet]) -> Vec<u8> {
    let reads: Vec<[u8; 32]> = reads.iter().map(ReadSet::digest).collect();
    ac_key(
        "result",
        [l1, shape].into_iter().chain(reads.iter().map(|r| &r[..])),
    )
}

/// The version of how [`ac_key`] encodes a key's parts, and of what a
/// record promises: the contents of an output, or of a part of it, are
/// stored under its own hash once used, and a part's `(hash, path)` record
/// holds that hash. A key made in another
/// version is another key, so its record is a miss, never misread.
const KEYS: &str = "contents stored once used";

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
/// output. The tree is its hash, under which its contents are stored.
#[derive(Clone)]
struct Stored {
    output: [u8; 32],
    status: u32,
    terminal: Vec<u8>,
}

impl Stored {
    /// `output <sha256>`, `status <n>`, `terminal <len>` and `len` bytes.
    fn bytes(&self) -> Vec<u8> {
        let mut r = format!(
            "output {}\nstatus {}\nterminal {}\n",
            hex(&self.output),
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
        let output = unhex(line(&mut at)?.strip_prefix("output ")?.as_bytes())?;
        let status = line(&mut at)?.strip_prefix("status ")?.parse().ok()?;
        let len: usize = line(&mut at)?.strip_prefix("terminal ")?.parse().ok()?;
        let terminal = r.get(at..at + len)?.to_vec();
        Some(Stored {
            output,
            status,
            terminal,
        })
    }
}
