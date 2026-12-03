//! An action cache on the host: a run's result (`purebin_posix::run`) is
//! reused, also in a later boot, when everything it read is still the
//! same.
//!
//! ```ignore
//! let cache = purebin_host::cache::open(purebin_host::host_cache!());
//! cache.use_for_runs();                           // the engine of every run
//! let deps = npm.run(&argv, &[store.into(), app.into()]);   // executed only on a miss
//! ```
//!
//! [`host_cache!`](crate::host_cache) says the kernel uses the cache;
//! xtask then shares its cache directory (`target/purebin-cache`)
//! writable over 9P, and gives the kernel its identity (fw_cfg,
//! `opt/purebin/identity`; under `xtask test`, new at each boot: no
//! earlier record is filed under it): a hash of the kernel image, which
//! contains
//! everything that isn't tracked as a read (the syscall tables, purebin
//! itself; embedded binaries and argv are in the key too, the
//! harness's trees and files are read).
//!
//! The directory: what a network cache would hold (bazel-remote's
//! `/cas` and `/ac`):
//! - `cas/<sha256>`: content-addressed blobs: file contents, trees'
//!   manifests (`d`, `f` with mode and blob, `l` with target, one line
//!   per path, sorted; no times), and runs' shapes (below). Records and
//!   manifests refer to a blob by its hash and size (`<sha256> <size>`:
//!   a remote cache reads a blob by both);
//! - `ac/<sha256>`: records under keys made from what they're about:
//!   - a run's key (its tool, arguments and environment, and the
//!     kernel's identity, or a tool's label instead: `Tool::identity`)
//!     gives a level-1 key, whose record lists its executions' shapes
//!     (blobs), one per line. A shape is which ways each
//!     path was read, per input ([`Reads::shape`]), without what was
//!     found;
//!   - a level-1 key, a shape and what was found in those ways (the read
//!     sets: [`Reads`], paths, kinds, sizes, content hashes, misses; one
//!     per input) give a level-2 key, whose record is the result: its
//!     output tree, exit status and terminal output;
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
//! Tests share the directory; their kernels' identities are their own.
//!
//! As the engine of runs ([`Cache::use_for_runs`]), a run asks it
//! whenever its inputs changed in a way its result read: for each shape
//! of its key, the run says what its inputs show in those ways now, and
//! a result stored under that is the run's result (no execution; one
//! lookup per shape, however many executions were stored); an execution with the same key in flight (another
//! run's) is waited for, then asked again; else the run is executed and
//! stored, whatever its exit status. A failure is a result too: a hit on
//! it fails again without executing. An aborted execution isn't stored.
//! Every write goes to a temporary name first and is renamed into place,
//! so readers never see half a file.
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
//! manifest, then every file of it), and the one asking waits meanwhile
//! (a run: [`Answer::Asking`]; the downloads, the Nix store and git
//! look again on their next step). What a lookup read goes with it.
//!
//! Shortcuts: the kernel image hash changes with every rebuild of the
//! kernel, so a harness change misses for every action; nothing is ever
//! removed from the cache, nor from its memory; a cached tree is copied
//! into RAM.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::task::Poll;

use purebin_machine::Ended;
use purebin_graph::Node;
use crate::p9::Client;
use purebin_posix::run::{Answer, Engine, RunKey};
use purebin_posix::fd::{S_IFDIR, S_IFLNK};
use purebin_posix::fs::{FileSystem, Reads, Tree, TreeBuilder};
use purebin_machine::hash::{hex, sha256};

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
/// [`purebin_host::cache::open`](crate::cache::open). xtask shares the cache
/// directory with QEMU.
#[macro_export]
macro_rules! host_cache {
    () => {{
        ::purebin_machine::record!(".purebin_host_cache", $crate::cache::HostCache, $crate::cache::HostCache::new())
    }};
}

/// The 9P mount tag of the cache directory (see xtask).
const TAG: &[u8] = b"purebin-cache";

/// The cache directory on the host (see the [module docs](self)).
pub struct Cache {
    client: RefCell<Client>,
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
    shape_sets: RefCell<BTreeMap<Vec<u8>, Vec<Vec<u8>>>>,
    /// Results read or stored, by level-2 key, with their trees once a
    /// hit read them (a stored one's from the start).
    results: RefCell<BTreeMap<Vec<u8>, Known>>,
}

/// A result in memory, with its tree once a hit read it.
struct Known {
    result: Stored,
    tree: Option<Tree>,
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
    /// In the cache's queue: it waits for the host.
    queued: Cell<bool>,
}

impl Lookup {
    /// Entry `path` (a blob's of `size` bytes, or a record), if read;
    /// else asked for (`None`).
    fn get(self: &Rc<Self>, path: Vec<u8>, size: u64) -> Option<Option<Rc<Vec<u8>>>> {
        if let Some(e) = self.got.borrow().get(&path) {
            return Some(e.clone());
        }
        let mut want = self.want.borrow_mut();
        if !want.iter().any(|(p, _)| *p == path) {
            want.push((path, size));
        }
        if !self.queued.replace(true) {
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

/// Connects to the cache directory. Panics if QEMU doesn't share it (the
/// kernel wasn't started by xtask). `_rec` puts the record in the kernel.
pub fn open(_rec: &'static HostCache) -> &'static Cache {
    let mut client = Client::connect(TAG).expect("the action cache isn't shared (run the kernel with xtask)");
    let mut identity = purebin_machine::kernel_args::from_host(b"opt/purebin/identity").expect("cache: no kernel identity from xtask");
    identity.retain(|b| b.is_ascii_hexdigit());
    for dir in [&b"cas"[..], b"ac"] {
        client.mkdir(b"", dir).expect("cache: can't make its directories");
    }
    let c: &'static Cache = Box::leak(Box::new(Cache {
        client: RefCell::new(client),
        identity,
        temp: Cell::new(0),
        writes: RefCell::default(),
        lookups: RefCell::default(),
        keys: RefCell::default(),
        shapes: RefCell::default(),
        shape_sets: RefCell::default(),
        results: RefCell::default(),
    }));
    purebin_machine::register_subsystem(c);
    c
}

impl Cache {
    /// Decides every run from now on ([`purebin_posix::run`]): the
    /// harness picks the cache as the engine once, at setup.
    pub fn use_for_runs(&'static self) {
        purebin_posix::run::use_engine(self);
    }

    /// A new lookup, for [`blob`](Self::blob), [`named_blob`](Self::named_blob)
    /// and [`named_tree`](Self::named_tree): computed again with it until
    /// it's ready, while the cache reads what it asked for.
    #[doc(hidden)]
    pub fn lookup(&'static self) -> Rc<Lookup> {
        Rc::new(Lookup { cache: self, got: RefCell::default(), want: RefCell::default(), queued: Cell::new(false) })
    }

    /// The key of `run` (its tool's position, unless labelled, arguments and environment), and
    /// the kernel image (the cache's identity) and the kernel arguments
    /// given at boot ([`keyed`](purebin_machine::kernel_args::keyed)): everything
    /// that says what the run does but its inputs, whose reads a record
    /// must also match ([`Key::decide`]).
    fn key(&'static self, run: &RunKey) -> Key {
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
        let per = *self.keys.borrow_mut().entry(l1.clone()).or_insert_with(|| Box::leak(Box::new(PerKey { flight: Flight { runner: Cell::new(None) }, session: Session { lookup: RefCell::new(None) } })));
        Key { cache: self, l1, per }
    }

    /// A stored result of level-1 key `l1` that holds now: for each shape
    /// the key has (those in memory first, then any the host has that
    /// aren't), what the inputs show in its ways (`observe`), and the
    /// result stored under that; with its tree (one whose tree can't be
    /// read is skipped) and the read sets it holds for. Pending while
    /// `l` waits for entries.
    fn find(&self, l: &Rc<Lookup>, l1: &[u8], observe: &dyn Fn(&[Vec<u8>]) -> Option<Vec<Vec<u8>>>) -> Poll<Option<(Stored, Tree, Vec<Vec<u8>>)>> {
        let mut pending = false;
        for pass in 0..2 {
            let shapes = if pass == 0 {
                self.shapes.borrow().get(l1).cloned().unwrap_or_default()
            } else {
                // The host's list, once in this lookup: shapes this kernel
                // hasn't seen (earlier boots', other kernels').
                let Some(listed) = l.record(l1) else { return Poll::Pending };
                let mut fresh = Vec::new();
                let mut shapes = self.shapes.borrow_mut();
                let known = shapes.entry(l1.to_vec()).or_default();
                for h in listed.as_deref().map_or(&[][..], |v| &v[..]).split(|&b| b == b'\n').filter(|h| Ref::parse(h).is_some()) {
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
                let Some(values) = observe(&sets) else { continue };
                match self.result(l, &level2(l1, &shape, &values)) {
                    Poll::Pending => pending = true,
                    Poll::Ready(None) => {}
                    Poll::Ready(Some((result, tree))) => return Poll::Ready(Some((result, tree, values))),
                }
            }
        }
        if pending { Poll::Pending } else { Poll::Ready(None) }
    }

    /// The shape `shape` refers to ([`Ref`]): one read set's shape per input.
    fn shape_sets(&self, l: &Rc<Lookup>, shape: &[u8]) -> Poll<Option<Vec<Vec<u8>>>> {
        if let Some(sets) = self.shape_sets.borrow().get(shape) {
            return Poll::Ready(Some(sets.clone()));
        }
        let Some(r) = Ref::parse(shape) else { return Poll::Ready(None) };
        let Some(blob) = l.blob(&r) else { return Poll::Pending };
        let Some(sets) = blob.and_then(|b| parse_sets(&b)) else { return Poll::Ready(None) };
        self.shape_sets.borrow_mut().insert(shape.to_vec(), sets.clone());
        Poll::Ready(Some(sets))
    }

    /// The result stored under level-2 key `l2`, with its tree.
    fn result(&self, l: &Rc<Lookup>, l2: &[u8]) -> Poll<Option<(Stored, Tree)>> {
        if !self.results.borrow().contains_key(l2) {
            let Some(bytes) = l.record(l2) else { return Poll::Pending };
            let Some(result) = bytes.and_then(|b| Stored::parse(&b)) else { return Poll::Ready(None) };
            self.results.borrow_mut().insert(l2.to_vec(), Known { result, tree: None });
        }
        let (result, tree) = {
            let results = self.results.borrow();
            let k = &results[l2];
            (k.result.clone(), k.tree.clone())
        };
        if let Some(tree) = tree {
            return Poll::Ready(Some((result, tree)));
        }
        match self.tree(l, &result.tree) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Ready(Some(tree)) => {
                if let Some(k) = self.results.borrow_mut().get_mut(l2) {
                    k.tree = Some(tree.clone());
                }
                Poll::Ready(Some((result, tree)))
            }
        }
    }

    /// The blob with SHA-256 `hash` (hex) and `size` bytes, if it's there
    /// (checked).
    #[doc(hidden)]
    pub fn blob(&self, l: &Rc<Lookup>, hash: &[u8], size: u64) -> Poll<Option<Vec<u8>>> {
        match l.take(&Ref { hash: hash.to_vec(), size }) {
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
            Poll::Ready(Some(r)) => self.tree(l, &r.text()),
            other => other.map(|_| None),
        }
    }

    /// Stores the tree in `fs`, under `key` in `ac`.
    #[doc(hidden)]
    pub fn put_named_tree(&self, key: &[u8], fs: &dyn FileSystem) -> Result<(), purebin_machine::Errno> {
        let tree = self.put_tree(fs)?;
        self.put(b"ac", key, [&b"tree "[..], &tree.text(), b"\n"].concat());
        Ok(())
    }

    /// The blob record `ac/<key>` refers to, of the kind `kind` names.
    fn named(&self, l: &Rc<Lookup>, key: &[u8], kind: &str) -> Poll<Option<Ref>> {
        let Some(record) = l.record(key) else { return Poll::Pending };
        Poll::Ready(record.and_then(|r| Ref::parse(r.strip_prefix(kind.as_bytes())?.trim_ascii())))
    }

    /// Stores an execution of level-1 key `l1` (its output, read sets
    /// per input, status and terminal output): its shape in `cas`, the
    /// result under its level-2 key, and the shape in the key's list if
    /// it's new there. In memory at once (with its tree); on the host
    /// once the writes are done.
    fn store_result(&self, l1: &[u8], output: &Tree, reads: &[Vec<u8>], status: u32, terminal: &[u8]) -> Result<(), purebin_machine::Errno> {
        let sets: Vec<Vec<u8>> = reads.iter().map(|r| Reads::shape(r).ok_or(purebin_machine::Errno::EINVAL)).collect::<Result<_, _>>()?;
        let shape = self.put_blob(sets_bytes(&sets)).text();
        self.shape_sets.borrow_mut().insert(shape.clone(), sets);
        let tree = self.put_tree(&output.view())?.text();
        let result = Stored { tree, status, terminal: terminal.to_vec() };
        let l2 = level2(l1, &shape, reads);
        self.put(b"ac", &l2, result.bytes());
        self.results.borrow_mut().insert(l2, Known { result, tree: Some(output.clone()) });
        if !self.shapes.borrow().get(l1).is_some_and(|k| k.contains(&shape)) {
            // The host's list may have shapes this kernel hasn't seen:
            // read, add, replace (another kernel's addition at the same
            // moment may be lost: a later miss, not a wrong answer).
            self.writes.borrow_mut().push(Write::Add([&b"ac/"[..], l1].concat(), shape.clone()));
            self.shapes.borrow_mut().entry(l1.to_vec()).or_default().push(shape);
        }
        Ok(())
    }

    /// Writes `data` as `dir/name` (once the writes before it are done):
    /// a blob unless it's there, a record replacing what's there.
    #[doc(hidden)]
    pub fn put(&self, dir: &[u8], name: &[u8], data: Vec<u8>) {
        self.writes.borrow_mut().push(Write::Put([dir, b"/", name].concat(), Data::Vec(data)));
    }

    /// Stores `data` as a blob in `cas`.
    fn put_blob(&self, data: Vec<u8>) -> Ref {
        let r = Ref::of(&data);
        self.put(b"cas", &r.hash, data);
        r
    }

    /// Stores the tree in `fs` (its files and its manifest as blobs); the
    /// manifest's reference.
    fn put_tree(&self, fs: &dyn FileSystem) -> Result<Ref, purebin_machine::Errno> {
        let mut lines: Vec<Vec<u8>> = Vec::new();
        for (path, node) in purebin_posix::fs::walk(fs) {
            let st = fs.stat(node);
            lines.push(match st.file_type() {
                S_IFDIR => [&b"d\t"[..], &path].concat(),
                S_IFLNK => [&b"l\t"[..], &fs.readlink(node).unwrap_or_else(|| Rc::from(&b""[..])), b"\t", &path].concat(),
                _ => {
                    // Trees and outputs have their files' bytes in memory:
                    // shared with the write, not copied.
                    let data = fs.contents(node).ok_or(purebin_machine::Errno::EIO)?;
                    let blob = Ref::of(data.as_slice());
                    self.writes.borrow_mut().push(Write::Put(blob.path(), Data::Bytes(data)));
                    [format!("f\t{:o}\t", st.mode & 0o7777).as_bytes(), &blob.text(), b"\t", &path].concat()
                }
            });
        }
        lines.sort();
        let mut manifest = Vec::new();
        for l in lines {
            manifest.extend_from_slice(&l);
            manifest.push(b'\n');
        }
        Ok(self.put_blob(manifest))
    }

    /// The tree whose manifest `manifest` refers to ([`Ref`]): its
    /// manifest, then every file's blob at once.
    fn tree(&self, l: &Rc<Lookup>, manifest: &[u8]) -> Poll<Option<Tree>> {
        let Some(r) = Ref::parse(manifest) else { return Poll::Ready(None) };
        let Some(manifest) = l.blob(&r) else { return Poll::Pending };
        let Some(manifest) = manifest else { return Poll::Ready(None) };
        let mut tree = TreeBuilder::new();
        let path = |p: &[u8]| alloc::string::String::from_utf8_lossy(&[b"/", p].concat()).into_owned();
        // The files' contents, packed into one block of frames (each ELF
        // file on a page of its own: mappable), each file holding its part.
        let mut files = Vec::new();
        let mut pending = false;
        for line in manifest.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let f: Vec<&[u8]> = line.splitn(4, |&b| b == b'\t').collect();
            match f[..] {
                [b"d", p] => tree.dir(&path(p)),
                [b"l", target, p] => tree.symlink(&path(p), target),
                [b"f", mode, blob, p] => {
                    let exec = core::str::from_utf8(mode).ok().and_then(|m| u32::from_str_radix(m, 8).ok()).is_some_and(|m| m & 0o111 != 0);
                    let Some(blob) = Ref::parse(blob) else { return Poll::Ready(None) };
                    match l.blob(&blob) {
                        None => pending = true,
                        Some(None) => return Poll::Ready(None),
                        Some(Some(data)) => files.push((path(p), exec, data)),
                    }
                }
                _ => return Poll::Ready(None),
            }
        }
        if pending {
            return Poll::Pending;
        }
        let Some(packed) = purebin_machine::Bytes::pack(&files.iter().map(|(_, _, data)| &data[..]).collect::<Vec<_>>()) else { return Poll::Ready(None) };
        for ((p, exec, _), bytes) in files.iter().zip(packed) {
            tree.file_bytes(p, bytes, *exec);
        }
        Poll::Ready(Some(tree.finish()))
    }

    /// Does the writes queued, then reads what lookups asked for, over
    /// 9P. True if there was anything to do.
    fn serve(&self) -> bool {
        let writes = core::mem::take(&mut *self.writes.borrow_mut());
        let lookups = core::mem::take(&mut *self.lookups.borrow_mut());
        if writes.is_empty() && lookups.is_empty() {
            return false;
        }
        for w in writes {
            let (path, done) = match w {
                Write::Put(path, data) => {
                    let done = self.write(&path, data.as_slice(), path.starts_with(b"ac/"));
                    (path, done)
                }
                Write::Add(path, line) => {
                    let mut listed = self.client.borrow_mut().read_file(&path).unwrap_or_default();
                    if listed.split(|&b| b == b'\n').any(|h| h == &line[..]) {
                        continue;
                    }
                    listed.extend_from_slice(&line);
                    listed.push(b'\n');
                    let done = self.write(&path, &listed, true);
                    (path, done)
                }
            };
            if let Err(e) = done {
                purebin_machine::klog!("cache: writing {} failed: errno {}", String::from_utf8_lossy(&path), e.0); // only costs time later
            }
        }
        for l in lookups {
            let want = core::mem::take(&mut *l.want.borrow_mut());
            for (path, size) in want {
                let mut data = self.client.borrow_mut().read_file(&path).ok();
                if let (Some(d), Some(hash)) = (&data, path.strip_prefix(b"cas/")) {
                    if d.len() as u64 != size || hex(&sha256(d)).as_bytes() != hash {
                        purebin_machine::klog!("cache: {} is damaged, ignored", String::from_utf8_lossy(&path));
                        data = None;
                    }
                }
                l.got.borrow_mut().insert(path, data.map(Rc::new));
            }
            l.queued.set(false);
        }
        true
    }

    /// Writes entry `path` (`dir/name`) with `data`: a temporary name,
    /// then a rename. Unless `replace`, not if it's there already.
    fn write(&self, path: &[u8], data: &[u8], replace: bool) -> Result<(), purebin_machine::Errno> {
        let mut c = self.client.borrow_mut();
        if !replace && c.exists(path) {
            return Ok(());
        }
        let at = path.iter().position(|&b| b == b'/').ok_or(purebin_machine::Errno::EINVAL)?;
        let (dir, name) = (&path[..at], &path[at + 1..]);
        self.temp.set(self.temp.get() + 1);
        let tmp = format!(".tmp-{}-{}-{}", hex(&name[..name.len().min(8)]), purebin_machine::clock::uptime_ns(), self.temp.get());
        c.write_new(dir, tmp.as_bytes(), data)?;
        c.rename(dir, tmp.as_bytes(), name)
    }
}

/// The cache does its reads and writes whenever devices are polled (also
/// while programs run), and keeps the kernel up until they're done: what
/// a run stored is on the host before the kernel exits.
impl purebin_machine::Subsystem for Cache {
    fn poll(&self) -> bool {
        self.serve()
    }
    fn idle(&self) -> bool {
        self.serve()
    }
    fn keeps_alive(&self) -> bool {
        !self.writes.borrow().is_empty() || !self.lookups.borrow().is_empty()
    }
}

/// The cache as the engine of runs ([`purebin_posix::run`]): a run is
/// answered from a stored execution whose reads hold, or waits for one
/// with its key in flight.
impl Engine for Cache {
    fn decide(&'static self, key: &RunKey, observe: &dyn Fn(&[Vec<u8>]) -> Option<Vec<Vec<u8>>>, start: Option<&mut dyn FnMut() -> &'static dyn Node>) -> Answer {
        self.key(key).decide(observe, start)
    }
    fn store(&'static self, key: &RunKey, ended: Ended, output: &Tree, reads: &[&Reads], terminal: &[u8]) -> Result<(), purebin_machine::Errno> {
        self.key(key).store(ended, output, reads, terminal)
    }
}

/// What a run's executions are looked up and stored under ([`Cache::key`]).
struct Key {
    cache: &'static Cache,
    /// Its level-1 key (hex): `ac/<l1>` lists its shapes.
    l1: Vec<u8>,
    /// Its run in flight and lookup, shared by every key with this
    /// level-1 key.
    per: &'static PerKey,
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

impl Key {
    /// A stored execution whose read sets hold now (`observe`: what the
    /// inputs show in a shape's ways); asking the host while the lookup
    /// needs entries; else, if one with this key is in flight, wait for
    /// it; else `start` starts one: the node that will store it, which
    /// holds the claim (without a `start`: a miss, no claim).
    fn decide(&self, observe: &dyn Fn(&[Vec<u8>]) -> Option<Vec<Vec<u8>>>, start: Option<&mut dyn FnMut() -> &'static dyn Node>) -> Answer {
        let session = &self.per.session;
        let l = session.lookup.borrow_mut().get_or_insert_with(|| self.cache.lookup()).clone();
        if l.asking() {
            return Answer::Asking(session);
        }
        match self.cache.find(&l, &self.l1, observe) {
            Poll::Pending => return Answer::Asking(session),
            Poll::Ready(found) => {
                *session.lookup.borrow_mut() = None;
                if let Some((result, tree, reads)) = found {
                    return Answer::Hit(result.status, tree, result.terminal, reads);
                }
            }
        }
        let flight = &self.per.flight;
        if flight.runner.get().is_some() {
            return Answer::Wait(flight);
        }
        let Some(start) = start else { return Answer::Miss };
        flight.runner.set(Some(start()));
        Answer::Execute
    }

    /// Stores a run that `ended`: an exit, whatever its status, is a
    /// result (the tree in `output`, its reads, its terminal output); an
    /// abort isn't, and stores nothing. Either way the key's claim
    /// ([`decide`](Self::decide)) ends.
    fn store(&self, ended: Ended, output: &Tree, reads: &[&Reads], terminal: &[u8]) -> Result<(), purebin_machine::Errno> {
        self.per.flight.runner.set(None);
        let Ended::Exited(status) = ended else { return Ok(()) };
        let exported: Vec<Vec<u8>> = reads.iter().map(|r| r.export()).collect();
        self.cache.store_result(&self.l1, output, &exported, status, terminal)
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
        Ref { hash: hex(&sha256(data)).into_bytes(), size: data.len() as u64 }
    }

    fn parse(text: &[u8]) -> Option<Ref> {
        let at = text.iter().position(|&b| b == b' ')?;
        let (hash, size) = (&text[..at], &text[at + 1..]);
        if hash.len() != 64 || !hash.iter().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        Some(Ref { hash: hash.to_vec(), size: core::str::from_utf8(size).ok()?.parse().ok()? })
    }

    fn text(&self) -> Vec<u8> {
        [&self.hash[..], format!(" {}", self.size).as_bytes()].concat()
    }

    /// Where it is: `cas/<hash>`.
    fn path(&self) -> Vec<u8> {
        [&b"cas/"[..], &self.hash].concat()
    }
}

/// The level-2 key (hex) of a result of level-1 key `l1` with shape
/// `shape` (its reference) whose read sets are `reads`.
fn level2(l1: &[u8], shape: &[u8], reads: &[Vec<u8>]) -> Vec<u8> {
    hex(&sha256(&[&b"result\0"[..], l1, b"\0", shape, b"\0", &sets_bytes(reads)].concat())).into_bytes()
}

/// Read sets (or their shapes), one per input: `set <i> <len>` and `len`
/// bytes each.
fn sets_bytes(sets: &[Vec<u8>]) -> Vec<u8> {
    let mut r = Vec::new();
    for (i, e) in sets.iter().enumerate() {
        r.extend_from_slice(format!("set {i} {}\n", e.len()).as_bytes());
        r.extend_from_slice(e);
    }
    r
}

/// Reads [`sets_bytes`]'s text back.
fn parse_sets(r: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut sets = Vec::new();
    let mut at = 0;
    while at < r.len() {
        let end = at + r[at..].iter().position(|&b| b == b'\n')?;
        let len: usize = core::str::from_utf8(&r[at..end]).ok()?.strip_prefix("set ")?.split(' ').nth(1)?.parse().ok()?;
        at = end + 1;
        sets.push(r.get(at..at + len)?.to_vec());
        at += len;
    }
    Some(sets)
}

/// A stored execution's result: its output tree (its manifest's
/// reference), exit status and terminal output.
#[derive(Clone)]
struct Stored {
    tree: Vec<u8>,
    status: u32,
    terminal: Vec<u8>,
}

impl Stored {
    /// `tree <sha256> <size>`, `status <n>`, `terminal <len>` and `len` bytes.
    fn bytes(&self) -> Vec<u8> {
        let mut r = format!("tree {}\nstatus {}\nterminal {}\n", String::from_utf8_lossy(&self.tree), self.status, self.terminal.len()).into_bytes();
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
        let tree = line(&mut at)?.strip_prefix("tree ")?.as_bytes().to_vec();
        let status = line(&mut at)?.strip_prefix("status ")?.parse().ok()?;
        let len: usize = line(&mut at)?.strip_prefix("terminal ")?.parse().ok()?;
        let terminal = r.get(at..at + len)?.to_vec();
        Some(Stored { tree, status, terminal })
    }
}
