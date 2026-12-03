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
//! writable over 9P, and writes the kernel's identity there (under
//! `xtask test`, new at each boot: no earlier record is filed under it):
//! a hash of the kernel image, which contains
//! everything that isn't tracked as a read (the syscall tables, purebin
//! itself; embedded binaries and argv are in the key too, the
//! harness's trees and files are read).
//!
//! The directory: what a network cache would hold (bazel-remote's
//! `/cas` and `/ac`):
//! - `cas/<sha256>`: content-addressed blobs: file contents, trees'
//!   manifests (`d`, `f` with mode and blob, `l` with target, one line
//!   per path, sorted; no times), and runs' shapes (below);
//! - `ac/<sha256>`: records under keys made from what they're about:
//!   - a run's key (its tool, arguments and environment, and the
//!     kernel's identity, or a tool's label instead: `Tool::identity`)
//!     gives a level-1 key, whose record lists the hashes of its
//!     executions' shapes, one per line. A shape is which ways each
//!     path was read, per input ([`Reads::shape`]), without what was
//!     found;
//!   - a level-1 key, a shape and what was found in those ways (the read
//!     sets: [`Reads`], paths, kinds, sizes, content hashes, misses; one
//!     per input) give a level-2 key, whose record is the result: its
//!     output tree, exit status and terminal output;
//!   - something fetched, by a key its fetcher makes
//!     ([`Cache::named_blob`], [`Cache::named_tree`]): `blob <sha256>` (a
//!     downloaded (`purebin_fetch::download`) file pinned by a hash
//!     other than SHA-256; a SHA-256 file is the blob itself) or `tree
//!     <sha256>` (a git commit's checkout, `purebin_git`).
//!
//! Nothing is overwritten in place but a level-1 key's list: read,
//! extended, replaced (another kernel's addition at the same moment may
//! be lost: a later miss, never a wrong result). Blobs are checked when
//! read: one whose content doesn't hash to its name counts as missing.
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
//! results' trees once a hit needs them: a lookup that finds a result
//! it has already seen doesn't go to the host (a map asks for every run
//! whenever its input changes); one that doesn't reads the key's list
//! of shapes again, for those of earlier boots or other kernels.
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

use purebin_machine::Ended;
use purebin_graph::Node;
use crate::p9::Client;
use purebin_posix::run::{Answer, Engine, RunKey};
use purebin_posix::fd::{S_IFDIR, S_IFLNK};
use purebin_posix::fs::{FileSystem, Reads, Tree, TreeBuilder};
use purebin_machine::hash::{hex, sha256};

/// The kernel uses the cache, declared by [`host_cache!`](crate::host_cache):
/// the record xtask finds in the kernel image. The key (from the
/// declaring source file) names the file in which xtask writes the
/// kernel's identity.
#[repr(C)]
pub struct HostCache {
    key: [u8; 32],
}

impl HostCache {
    /// The record for a harness in source file `file`.
    pub const fn new(file: &str) -> HostCache {
        HostCache { key: purebin_machine::record::hashed_name(b"k", &[file.as_bytes()]) }
    }

    fn key(&self) -> &[u8] {
        purebin_machine::record::unpadded(&self.key).as_bytes()
    }
}

/// Declares that the kernel uses the action cache: `host_cache!()`, for
/// [`purebin_host::cache::open`](crate::cache::open). xtask shares the cache
/// directory with QEMU.
#[macro_export]
macro_rules! host_cache {
    () => {{
        ::purebin_machine::record!(".purebin_host_cache", $crate::cache::HostCache, $crate::cache::HostCache::new(file!()))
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
    /// Each key's run in flight (by its level-1 key).
    flights: RefCell<BTreeMap<Vec<u8>, &'static Flight>>,
    /// The shapes seen for each level-1 key (their hashes, hex).
    shapes: RefCell<BTreeMap<Vec<u8>, Vec<Vec<u8>>>>,
    /// Shapes read or stored, by hash (hex): one read set's shape per input.
    shape_sets: RefCell<BTreeMap<Vec<u8>, Vec<Vec<u8>>>>,
    /// Results read or stored, by level-2 key, with their trees once a
    /// hit read them.
    results: RefCell<BTreeMap<Vec<u8>, Known>>,
}

/// A result in memory, with its tree once a hit read it.
struct Known {
    result: Stored,
    tree: Option<Tree>,
}

/// Connects to the cache directory. Panics if QEMU doesn't share it (the
/// kernel wasn't started by xtask).
pub fn open(rec: &'static HostCache) -> &'static Cache {
    let mut client = Client::connect(TAG).expect("the action cache isn't shared (run the kernel with xtask)");
    let mut identity = client.read_file(&[b"kernels/", rec.key()].concat()).expect("cache: no kernel identity from xtask");
    identity.retain(|b| b.is_ascii_hexdigit());
    for dir in [&b"cas"[..], b"ac"] {
        client.mkdir(b"", dir).expect("cache: can't make its directories");
    }
    Box::leak(Box::new(Cache { client: RefCell::new(client), identity, temp: Cell::new(0), flights: RefCell::default(), shapes: RefCell::default(), shape_sets: RefCell::default(), results: RefCell::default() }))
}

impl Cache {
    /// Decides every run from now on ([`purebin_posix::run`]): the
    /// harness picks the cache as the engine once, at setup.
    pub fn use_for_runs(&'static self) {
        purebin_posix::run::use_engine(self);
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
        let flight = *self.flights.borrow_mut().entry(l1.clone()).or_insert_with(|| Box::leak(Box::new(Flight { runner: Cell::new(None) })));
        Key { cache: self, l1, flight }
    }

    /// A stored result of level-1 key `l1` that holds now: for each shape
    /// the key has (those in memory first, then any the host has that
    /// aren't), what the inputs show in its ways (`observe`), and the
    /// result stored under that; with its tree (one whose tree can't be
    /// read is skipped) and the read sets it holds for.
    fn find(&self, l1: &[u8], observe: &dyn Fn(&[Vec<u8>]) -> Option<Vec<Vec<u8>>>) -> Option<(Stored, Tree, Vec<Vec<u8>>)> {
        let mut fresh = Vec::new();
        for pass in 0..2 {
            if pass == 1 {
                let listed = self.client.borrow_mut().read_file(&[&b"ac/"[..], l1].concat()).unwrap_or_default();
                let mut shapes = self.shapes.borrow_mut();
                let known = shapes.entry(l1.to_vec()).or_default();
                for h in listed.split(|&b| b == b'\n').filter(|h| h.len() == 64) {
                    if !known.iter().any(|k| k == h) {
                        known.push(h.to_vec());
                        fresh.push(h.to_vec());
                    }
                }
            }
            let shapes = if pass == 0 { self.shapes.borrow().get(l1).cloned().unwrap_or_default() } else { core::mem::take(&mut fresh) };
            for shape in shapes {
                let Some(sets) = self.shape_sets(&shape) else { continue };
                let Some(values) = observe(&sets) else { continue };
                if let Some((result, tree)) = self.result(&level2(l1, &shape, &values)) {
                    return Some((result, tree, values));
                }
            }
        }
        None
    }

    /// The shape with hash `hash` (hex): one read set's shape per input.
    fn shape_sets(&self, hash: &[u8]) -> Option<Vec<Vec<u8>>> {
        if let Some(sets) = self.shape_sets.borrow().get(hash) {
            return Some(sets.clone());
        }
        let sets = parse_sets(&self.get_blob(hash)?)?;
        self.shape_sets.borrow_mut().insert(hash.to_vec(), sets.clone());
        Some(sets)
    }

    /// The result stored under level-2 key `l2`, with its tree.
    fn result(&self, l2: &[u8]) -> Option<(Stored, Tree)> {
        if !self.results.borrow().contains_key(l2) {
            let bytes = self.client.borrow_mut().read_file(&[&b"ac/"[..], l2].concat()).ok()?;
            let result = Stored::parse(&bytes)?;
            self.results.borrow_mut().insert(l2.to_vec(), Known { result, tree: None });
        }
        let mut results = self.results.borrow_mut();
        let k = results.get_mut(l2)?;
        if k.tree.is_none() {
            k.tree = self.get_tree(&k.result.tree);
        }
        Some((k.result.clone(), k.tree.clone()?))
    }

    /// The file stored under `key` ([`put_named_blob`](Self::put_named_blob)).
    #[doc(hidden)]
    pub fn named_blob(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.get_blob(&self.named(key, "blob ")?)
    }

    /// Stores `data` as a blob, under `key` in `ac`.
    #[doc(hidden)]
    pub fn put_named_blob(&self, key: &[u8], data: &[u8]) -> Result<(), purebin_machine::Errno> {
        let blob = self.put_blob(data)?;
        self.put(b"ac", key, format!("blob {}\n", hex(&blob)).as_bytes())
    }

    /// The tree stored under `key` ([`put_named_tree`](Self::put_named_tree)).
    #[doc(hidden)]
    pub fn named_tree(&self, key: &[u8]) -> Option<Tree> {
        self.get_tree(&self.named(key, "tree ")?)
    }

    /// Stores the tree in `fs`, under `key` in `ac`.
    #[doc(hidden)]
    pub fn put_named_tree(&self, key: &[u8], fs: &dyn FileSystem) -> Result<(), purebin_machine::Errno> {
        let tree = self.put_tree(fs)?;
        self.put(b"ac", key, format!("tree {}\n", hex(&tree)).as_bytes())
    }

    /// The hash in record `ac/<key>`, of the kind `kind` names.
    fn named(&self, key: &[u8], kind: &str) -> Option<Vec<u8>> {
        let record = self.client.borrow_mut().read_file(&[b"ac/", key].concat()).ok()?;
        Some(record.strip_prefix(kind.as_bytes())?.trim_ascii().to_vec())
    }

    /// Stores a run in run directory `dir`: the tree in `output`, the
    /// exported read sets, the exit status and terminal output.
    /// Stores an execution of level-1 key `l1` (its output, read sets
    /// per input, status and terminal output): its shape in `cas`, the
    /// result under its level-2 key, and the shape in the key's list if
    /// it's new there.
    fn store_result(&self, l1: &[u8], output: &Tree, reads: &[Vec<u8>], status: u32, terminal: &[u8]) -> Result<(), purebin_machine::Errno> {
        let sets: Vec<Vec<u8>> = reads.iter().map(|r| Reads::shape(r).ok_or(purebin_machine::Errno::EINVAL)).collect::<Result<_, _>>()?;
        let shape = hex(&self.put_blob(&sets_bytes(&sets))?).into_bytes();
        self.shape_sets.borrow_mut().insert(shape.clone(), sets);
        let tree = hex(&self.put_tree(&output.view())?).into_bytes();
        let result = Stored { tree, status, terminal: terminal.to_vec() };
        let l2 = level2(l1, &shape, reads);
        self.put(b"ac", &l2, &result.bytes())?;
        self.results.borrow_mut().insert(l2, Known { result, tree: None });
        if !self.shapes.borrow().get(l1).is_some_and(|k| k.contains(&shape)) {
            // The host's list may have shapes this kernel hasn't seen:
            // read, add, replace (another kernel's addition at the same
            // moment may be lost: a later miss, not a wrong answer).
            let mut listed = self.client.borrow_mut().read_file(&[&b"ac/"[..], l1].concat()).unwrap_or_default();
            if !listed.split(|&b| b == b'\n').any(|h| h == &shape[..]) {
                listed.extend_from_slice(&shape);
                listed.push(b'\n');
                self.replace(b"ac", l1, &listed)?;
            }
            self.shapes.borrow_mut().entry(l1.to_vec()).or_default().push(shape);
        }
        Ok(())
    }

    /// Writes `data` as `dir/name` unless it's there: a temporary name,
    /// then a rename.
    #[doc(hidden)]
    pub fn put(&self, dir: &[u8], name: &[u8], data: &[u8]) -> Result<(), purebin_machine::Errno> {
        let mut c = self.client.borrow_mut();
        if c.exists(&[dir, b"/", name].concat()) {
            return Ok(()); // content-addressed: the same bytes
        }
        self.temp.set(self.temp.get() + 1);
        let tmp = format!(".tmp-{}-{}-{}", hex(&name[..name.len().min(8)]), purebin_machine::clock::uptime_ns(), self.temp.get());
        c.write_new(dir, tmp.as_bytes(), data)?;
        c.rename(dir, tmp.as_bytes(), name)
    }

    /// Writes `data` as `dir/name`, replacing what's there: a temporary
    /// name, then a rename.
    fn replace(&self, dir: &[u8], name: &[u8], data: &[u8]) -> Result<(), purebin_machine::Errno> {
        let mut c = self.client.borrow_mut();
        self.temp.set(self.temp.get() + 1);
        let tmp = format!(".tmp-{}-{}-{}", hex(&name[..name.len().min(8)]), purebin_machine::clock::uptime_ns(), self.temp.get());
        c.write_new(dir, tmp.as_bytes(), data)?;
        c.rename(dir, tmp.as_bytes(), name)
    }

    /// Stores `data` as a blob in `cas`; its hash.
    #[doc(hidden)]
    pub fn put_blob(&self, data: &[u8]) -> Result<[u8; 32], purebin_machine::Errno> {
        let hash = sha256(data);
        self.put(b"cas", hex(&hash).as_bytes(), data)?;
        Ok(hash)
    }

    /// The blob `hash` (hex) in `cas`, if it's there and its content
    /// hashes to its name.
    #[doc(hidden)]
    pub fn get_blob(&self, hash: &[u8]) -> Option<Vec<u8>> {
        let data = self.client.borrow_mut().read_file(&[&b"cas/"[..], hash].concat()).ok()?;
        if hex(&sha256(&data)).as_bytes() != hash {
            purebin_machine::klog!("cache: cas/{} is damaged, ignored", String::from_utf8_lossy(hash));
            return None;
        }
        Some(data)
    }

    /// Stores the tree in `fs` (its files and its manifest as blobs); the
    /// manifest's hash.
    fn put_tree(&self, fs: &dyn FileSystem) -> Result<[u8; 32], purebin_machine::Errno> {
        let mut lines: Vec<Vec<u8>> = Vec::new();
        for (path, node) in purebin_posix::fs::walk(fs) {
            let st = fs.stat(node);
            lines.push(match st.file_type() {
                S_IFDIR => [&b"d\t"[..], &path].concat(),
                S_IFLNK => [&b"l\t"[..], &fs.readlink(node).unwrap_or_else(|| Rc::from(&b""[..])), b"\t", &path].concat(),
                _ => {
                    // Trees and outputs have their files' bytes in memory.
                    let blob = self.put_blob(&fs.contents(node).ok_or(purebin_machine::Errno::EIO)?)?;
                    format!("f\t{:o}\t{}\t", st.mode & 0o7777, hex(&blob)).into_bytes().into_iter().chain(path).collect()
                }
            });
        }
        lines.sort();
        let mut manifest = Vec::new();
        for l in lines {
            manifest.extend_from_slice(&l);
            manifest.push(b'\n');
        }
        self.put_blob(&manifest)
    }

    /// The tree with manifest hash `hash` (hex).
    fn get_tree(&self, hash: &[u8]) -> Option<Tree> {
        let manifest = self.get_blob(hash)?;
        let mut tree = TreeBuilder::new();
        let path = |p: &[u8]| alloc::string::String::from_utf8_lossy(&[b"/", p].concat()).into_owned();
        // The files' contents, packed into one block of frames (each ELF
        // file on a page of its own: mappable), each file holding its part.
        let mut files = Vec::new();
        for line in manifest.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let f: Vec<&[u8]> = line.splitn(4, |&b| b == b'\t').collect();
            match f[..] {
                [b"d", p] => tree.dir(&path(p)),
                [b"l", target, p] => tree.symlink(&path(p), target),
                [b"f", mode, blob, p] => {
                    let exec = core::str::from_utf8(mode).ok().and_then(|m| u32::from_str_radix(m, 8).ok()).is_some_and(|m| m & 0o111 != 0);
                    files.push((path(p), exec, self.get_blob(blob)?));
                }
                _ => return None,
            }
        }
        let packed = purebin_machine::Bytes::pack(&files.iter().map(|(_, _, data)| &data[..]).collect::<Vec<_>>())?;
        for ((p, exec, _), bytes) in files.iter().zip(packed) {
            tree.file_bytes(p, bytes, *exec);
        }
        Some(tree.finish())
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
    /// Its run in flight, shared by every key with this level-1 key.
    flight: &'static Flight,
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

impl Key {
    /// A stored execution whose read sets hold now (`observe`: what the
    /// inputs show in a shape's ways); else, if one with this key is in
    /// flight, wait for it; else `start` starts one: the node that will
    /// store it, which holds the claim (without a `start`: a miss, no
    /// claim).
    fn decide(&self, observe: &dyn Fn(&[Vec<u8>]) -> Option<Vec<Vec<u8>>>, start: Option<&mut dyn FnMut() -> &'static dyn Node>) -> Answer {
        if let Some((result, tree, reads)) = self.cache.find(&self.l1, observe) {
            return Answer::Hit(result.status, tree, result.terminal, reads);
        }
        if self.flight.runner.get().is_some() {
            return Answer::Wait(self.flight);
        }
        let Some(start) = start else { return Answer::Miss };
        self.flight.runner.set(Some(start()));
        Answer::Execute
    }

    /// Stores a run that `ended`: an exit, whatever its status, is a
    /// result (the tree in `output`, its reads, its terminal output); an
    /// abort isn't, and stores nothing. Either way the key's claim
    /// ([`decide`](Self::decide)) ends.
    fn store(&self, ended: Ended, output: &Tree, reads: &[&Reads], terminal: &[u8]) -> Result<(), purebin_machine::Errno> {
        self.flight.runner.set(None);
        let Ended::Exited(status) = ended else { return Ok(()) };
        let exported: Vec<Vec<u8>> = reads.iter().map(|r| r.export()).collect();
        self.cache.store_result(&self.l1, output, &exported, status, terminal)
    }
}

/// The level-2 key (hex) of a result of level-1 key `l1` with shape
/// `shape` (hash, hex) whose read sets are `reads`.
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

/// A stored execution's result: its output tree (hash, hex), exit
/// status and terminal output.
#[derive(Clone)]
struct Stored {
    tree: Vec<u8>,
    status: u32,
    terminal: Vec<u8>,
}

impl Stored {
    /// `tree <hex>`, `status <n>`, `terminal <len>` and `len` bytes.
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
