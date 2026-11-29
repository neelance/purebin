//! An action cache on the host: an action's output is reused, also in a
//! later boot, when everything it read is still the same.
//!
//! ```ignore
//! let cache = purebin_host::cache::open(purebin_host::host_cache!());
//! let deps = sys::fs::Output::new(Publish::Exit);
//! npm_files.output("/app/node_modules", deps);
//! cache.action("npm-ci", npm, npm_files, deps);   // instead of rerun::when_changed
//! ```
//!
//! [`host_cache!`](crate::host_cache) says the kernel uses the cache;
//! xtask then shares its cache directory (`target/purebin-cache`; a fresh
//! empty one for each `xtask test`) writable over 9P, and writes the
//! kernel's identity there: a hash of the kernel image, which contains
//! everything that isn't tracked as a read (binaries, embedded trees,
//! argv, the syscall tables, purebin itself).
//!
//! The directory, content-addressed and never overwritten in place:
//! - `blobs/<sha256>`: file contents;
//! - `trees/<sha256>`: a tree's manifest (`d`, `f` with mode and blob, `l`
//!   with target, one line per path, sorted; no times);
//! - `actions/<sha256 of identity and action name>/<sha256>`: one record
//!   per stored run ([`Record`]): its output tree, its read set ([`Reads`]:
//!   paths, kinds, sizes, content hashes, misses), its exit status and
//!   terminal output;
//! - `downloads/<key>`: something fetched, by a key its fetcher makes
//!   ([`Cache::named_blob`], [`Cache::named_tree`]): `blob <sha256>` (a
//!   downloaded (`purebin_fetch::download`) file pinned by a hash other
//!   than SHA-256; a SHA-256 file is the blob itself) or `tree <sha256>`
//!   (a git commit's checkout, `purebin_git`).
//!
//! Blobs and trees are checked when read: one whose content doesn't hash
//! to its name counts as missing. `blobs`, `trees` and `downloads` don't
//! depend on the kernel, so `xtask test` fills each test's fresh cache
//! with them from `target/purebin-cache` (hard links) and takes new ones
//! back; `actions` stays fresh per test.
//!
//! A cached action ([`Cache::action`]) is a node of the scheduler's graph
//! ([`Node`]): its program isn't a goal and runs only when the
//! action starts it. Whenever it has to decide (when its output is first
//! needed, and whenever what the program read changed), once the
//! program's inputs are current, it looks for a record whose read set still holds: a hit publishes the
//! recorded tree into the output and the program doesn't run (its read set
//! becomes the record's, so later changes are still noticed, and its last
//! run, as the dashboard shows it, is the record's); a miss runs
//! the program, and once it exits, its output tree, reads, exit status and
//! terminal output are stored, whatever the status (a failing test is a
//! result). A hit publishes the recorded tree when the output's rule says
//! so for the recorded status ([`Output::publishes_on`]). While a run is in
//! flight, another asker with the same key (same name, arguments and
//! environment) waits for it to be stored, then looks again: a hit if its
//! reads hold, else a run of its own ([`Key::decide`]); two askers never
//! both miss what one of them is about to store. A run the kernel
//! aborted ([`Program::abort`]: an input it couldn't give) isn't a result:
//! it isn't stored, and it is tried again after a backoff. Every write goes to a temporary name first
//! and is renamed into place, so readers never see half a file.
//!
//! Records are kept in memory once read or stored, with their trees once
//! a hit needs them: a lookup that finds a record it has already seen
//! doesn't go to the host (a map asks for every run whenever its input
//! changes); one that doesn't lists the directory again, for records of
//! earlier boots or other kernels.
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

use purebin::kernel::{Ended, Node, Program};
use crate::p9::Client;
use purebin_posix::rerun::{Action, Decision, Memo};
use purebin_posix::run::{Answer as RunAnswer, Engine, RunKey};
use purebin_posix::fd::{S_IFDIR, S_IFLNK};
use purebin_posix::fs::{FileSystem, Files, Output, Reads, Tree, TreeBuilder};
use purebin::hash::{hex, sha256};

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
        HostCache { key: purebin::record::hashed_name(b"k", &[file.as_bytes()]) }
    }

    fn key(&self) -> &[u8] {
        purebin::record::unpadded(&self.key).as_bytes()
    }
}

/// Declares that the kernel uses the action cache: `host_cache!()`, for
/// [`purebin_host::cache::open`](crate::cache::open). xtask shares the cache
/// directory with QEMU.
#[macro_export]
macro_rules! host_cache {
    () => {{
        ::purebin::record!(".purebin_host_cache", $crate::cache::HostCache, $crate::cache::HostCache::new(file!()))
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
    /// Each key's run in flight (by action directory).
    flights: RefCell<BTreeMap<Vec<u8>, &'static Flight>>,
    /// The records seen in each action directory, by name.
    known: RefCell<BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, Known>>>,
}

/// A record in memory, with its tree once a hit read it.
struct Known {
    record: Record,
    tree: Option<Tree>,
}

/// Connects to the cache directory. Panics if QEMU doesn't share it (the
/// kernel wasn't started by xtask).
pub fn open(rec: &'static HostCache) -> &'static Cache {
    let mut client = Client::connect(TAG).expect("the action cache isn't shared (run the kernel with xtask)");
    let mut identity = client.read_file(&[b"kernels/", rec.key()].concat()).expect("cache: no kernel identity from xtask");
    identity.retain(|b| b.is_ascii_hexdigit());
    for dir in [&b"blobs"[..], b"trees", b"actions", b"downloads"] {
        client.mkdir(b"", dir).expect("cache: can't make its directories");
    }
    Box::leak(Box::new(Cache { client: RefCell::new(client), identity, temp: Cell::new(0), flights: RefCell::default(), known: RefCell::default() }))
}

impl Cache {
    /// Runs `program` as a cached action named `name` (see the
    /// [module docs](self)): its key is what it read of its inputs (the
    /// tracked mounts of `files`, its `Files`: mount them first), `output`
    /// what it publishes. Replaces a [`rerun::when_changed`](purebin_posix::rerun::when_changed)
    /// rule for the program: it also runs it again when its reads change.
    /// Panics if a mount's files are made at each open (`Generated`): no
    /// key could hold them.
    pub fn action(&'static self, name: &'static str, program: &'static Program, files: &Files, output: &'static Output) -> &'static Action {
        assert!(!files.has_made_at_open(), "cache.action({name}): a mount's files are made at each open (Generated); no cache key can hold them");
        let memo: &'static Memoized = Box::leak(Box::new(Memoized { cache: self, name, output, key: RefCell::new(None), action: Cell::new(None) }));
        // Not a goal: it runs when its output is needed.
        let action = Action::new(program, files, Some(memo));
        memo.action.set(Some(action));
        output.produced_by(action);
        action
    }

    /// Decides every run from now on ([`purebin_posix::run`]): the
    /// harness picks the cache as the engine once, at setup.
    pub fn use_for_runs(&'static self) {
        purebin_posix::run::use_engine(self);
    }

    fn run_key(&'static self, key: &RunKey) -> Key {
        let argv: Vec<&str> = key.argv.iter().map(String::as_str).collect();
        self.key(&key.name, &argv, key.env)
    }

    /// The key of a run of the action `name` with `argv` and environment
    /// `env`, and the kernel image (the cache's identity) and the kernel
    /// arguments given at boot ([`keyed`](purebin::kernel_args::keyed)):
    /// everything that says what the action does but its inputs, whose
    /// reads a record must also match ([`Key::decide`]). For code that
    /// caches runs ([`Cache::action`], `purebin_map`).
    pub fn key(&'static self, name: &str, argv: &[&str], env: &[&str]) -> Key {
        let mut id = Vec::new();
        for part in [&[name][..], argv, env] {
            for s in part {
                id.extend_from_slice(s.as_bytes());
                id.push(0);
            }
            id.push(0);
        }
        for arg in purebin::kernel_args::keyed() {
            id.extend_from_slice(arg.as_bytes());
            id.push(0);
        }
        let dir = format!("actions/{}", hex(&sha256(&[&self.identity[..], b"\0", &id].concat()))).into_bytes();
        // The first key for the directory this boot makes it.
        let flight = *self.flights.borrow_mut().entry(dir.clone()).or_insert_with(|| {
            self.client.borrow_mut().mkdir(b"actions", &dir[8..]).expect("cache: can't make an action directory");
            Box::leak(Box::new(Flight { runner: Cell::new(None) }))
        });
        Key { cache: self, dir, flight }
    }

    /// A record in action directory `dir` whose read sets hold now (one
    /// per `reads`), with its output tree (one whose tree can't be read
    /// is skipped).
    fn find_record(&self, dir: &[u8], holds: &dyn Fn(&[Vec<u8>]) -> bool) -> Option<(Record, Tree)> {
        let holds = |r: &Record| holds(&r.reads);
        // The records in memory first; then any the host has that aren't.
        let mut fresh = Vec::new();
        for pass in 0..2 {
            if pass == 1 {
                let names = self.client.borrow_mut().list(dir).ok()?;
                let mut known = self.known.borrow_mut();
                let known = known.entry(dir.to_vec()).or_default();
                let new: Vec<Vec<u8>> = names.into_iter().filter(|n| !n.starts_with(b".") && !known.contains_key(n)).collect();
                for name in new {
                    let Ok(bytes) = self.client.borrow_mut().read_file(&[dir, b"/", &name].concat()) else { continue };
                    let Some(record) = Record::parse(&bytes) else { continue };
                    known.insert(name.clone(), Known { record, tree: None });
                    fresh.push(name);
                }
            }
            let mut known = self.known.borrow_mut();
            let Some(known) = known.get_mut(dir) else { continue };
            for (_, k) in known.iter_mut().filter(|(n, _)| pass == 0 || fresh.contains(*n)) {
                if !holds(&k.record) {
                    continue;
                }
                if k.tree.is_none() {
                    k.tree = self.get_tree(&k.record.tree);
                }
                if let Some(tree) = &k.tree {
                    return Some((k.record.clone(), tree.clone()));
                }
            }
        }
        None
    }

    /// The file stored under `key` ([`put_named_blob`](Self::put_named_blob)).
    #[doc(hidden)]
    pub fn named_blob(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.get_blob(b"blobs", &self.named(key, "blob ")?)
    }

    /// Stores `data` as a blob, under `key` in `downloads`.
    #[doc(hidden)]
    pub fn put_named_blob(&self, key: &[u8], data: &[u8]) -> Result<(), purebin::Errno> {
        let blob = self.put_blob(b"blobs", data)?;
        self.put(b"downloads", key, format!("blob {}\n", hex(&blob)).as_bytes())
    }

    /// The tree stored under `key` ([`put_named_tree`](Self::put_named_tree)).
    #[doc(hidden)]
    pub fn named_tree(&self, key: &[u8]) -> Option<Tree> {
        self.get_tree(&self.named(key, "tree ")?)
    }

    /// Stores the tree in `fs`, under `key` in `downloads`.
    #[doc(hidden)]
    pub fn put_named_tree(&self, key: &[u8], fs: &dyn FileSystem) -> Result<(), purebin::Errno> {
        let tree = self.put_tree(fs)?;
        self.put(b"downloads", key, format!("tree {}\n", hex(&tree)).as_bytes())
    }

    /// The hash in record `downloads/<key>`, of the kind `kind` names.
    fn named(&self, key: &[u8], kind: &str) -> Option<Vec<u8>> {
        let record = self.client.borrow_mut().read_file(&[b"downloads/", key].concat()).ok()?;
        Some(record.strip_prefix(kind.as_bytes())?.trim_ascii().to_vec())
    }

    /// Stores a run in action directory `dir`: the tree in `output`, the
    /// exported read sets, the exit status and terminal output.
    fn store_record(&self, dir: &[u8], output: &'static dyn FileSystem, reads: &[Vec<u8>], status: u32, terminal: &[u8]) -> Result<(), purebin::Errno> {
        let tree = hex(&self.put_tree(output)?).into_bytes();
        let record = Record { tree, reads: reads.to_vec(), status, terminal: terminal.to_vec() };
        let bytes = record.bytes();
        let name = hex(&sha256(&bytes)).into_bytes();
        self.put(dir, &name, &bytes)?;
        self.known.borrow_mut().entry(dir.to_vec()).or_default().insert(name, Known { record, tree: None });
        Ok(())
    }

    /// Writes `data` as `dir/name` unless it's there: a temporary name,
    /// then a rename.
    #[doc(hidden)]
    pub fn put(&self, dir: &[u8], name: &[u8], data: &[u8]) -> Result<(), purebin::Errno> {
        let mut c = self.client.borrow_mut();
        if c.exists(&[dir, b"/", name].concat()) {
            return Ok(()); // content-addressed: the same bytes
        }
        self.temp.set(self.temp.get() + 1);
        let tmp = format!(".tmp-{}-{}-{}", hex(&name[..name.len().min(8)]), purebin::clock::uptime_ns(), self.temp.get());
        c.write_new(dir, tmp.as_bytes(), data)?;
        c.rename(dir, tmp.as_bytes(), name)
    }

    /// Stores `data` as a blob in `dir` (`blobs` or `trees`); its hash.
    #[doc(hidden)]
    pub fn put_blob(&self, dir: &[u8], data: &[u8]) -> Result<[u8; 32], purebin::Errno> {
        let hash = sha256(data);
        self.put(dir, hex(&hash).as_bytes(), data)?;
        Ok(hash)
    }

    /// The blob `hash` (hex) in `dir` (`blobs` or `trees`), if it's there
    /// and its content hashes to its name.
    #[doc(hidden)]
    pub fn get_blob(&self, dir: &[u8], hash: &[u8]) -> Option<Vec<u8>> {
        let data = self.client.borrow_mut().read_file(&[dir, b"/", hash].concat()).ok()?;
        if hex(&sha256(&data)).as_bytes() != hash {
            purebin::klog!("cache: {}/{} is damaged, ignored", String::from_utf8_lossy(dir), String::from_utf8_lossy(hash));
            return None;
        }
        Some(data)
    }

    /// Stores the tree in `fs` (its files as blobs, the manifest in
    /// `trees`); the manifest's hash.
    fn put_tree(&self, fs: &dyn FileSystem) -> Result<[u8; 32], purebin::Errno> {
        let mut lines: Vec<Vec<u8>> = Vec::new();
        for (path, node) in purebin_posix::fs::walk(fs, b"") {
            let st = fs.stat(node);
            lines.push(match st.file_type() {
                S_IFDIR => [&b"d\t"[..], &path].concat(),
                S_IFLNK => [&b"l\t"[..], &fs.readlink(node).unwrap_or_else(|| Rc::from(&b""[..])), b"\t", &path].concat(),
                _ => {
                    // Trees and outputs have their files' bytes in memory.
                    let blob = self.put_blob(b"blobs", &fs.contents(node).ok_or(purebin::Errno::EIO)?)?;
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
        self.put_blob(b"trees", &manifest)
    }

    /// The tree with manifest hash `hash` (hex), copied into a new `Ram`.
    fn get_tree(&self, hash: &[u8]) -> Option<Tree> {
        let manifest = self.get_blob(b"trees", hash)?;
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
                    files.push((path(p), exec, self.get_blob(b"blobs", blob)?));
                }
                _ => return None,
            }
        }
        let packed = purebin::Bytes::pack(&files.iter().map(|(_, _, data)| &data[..]).collect::<Vec<_>>())?;
        for ((p, exec, _), bytes) in files.iter().zip(packed) {
            tree.file_bytes(p, bytes, *exec);
        }
        Some(tree.finish())
    }
}

/// A cached action's memory ([`Cache::action`]): its runs, under the
/// action's key, and its output.
struct Memoized {
    cache: &'static Cache,
    name: &'static str,
    output: &'static Output,
    /// The key of the current run (made when it decides: argv may change).
    key: RefCell<Option<Key>>,
    /// The action it remembers (what runs a run it claims).
    action: Cell<Option<&'static Action>>,
}

impl Memo for Memoized {
    fn name(&self) -> &str {
        self.name
    }

    /// Under the program's argv and environment ([`Key::decide`]); on a
    /// hit, the record's reads are loaded and its tree published (per the
    /// output's rule for its status).
    fn decide(&self, program: &'static Program, reads: &[&'static Reads]) -> Decision {
        let key = self.cache.key(self.name, program.argv(), program.environment());
        let holds = |sets: &[Vec<u8>]| sets.len() == reads.len() && reads.iter().zip(sets).all(|(r, e)| r.matches(e));
        let answer = key.decide(holds, || self.action.get().expect("cache: the memo's action"));
        *self.key.borrow_mut() = Some(key);
        let (record, tree) = match answer {
            Answer::Hit(record, tree) => (record, tree),
            Answer::Wait(run) => return Decision::Wait(run),
            Answer::Run => return Decision::Run,
        };
        for (r, e) in reads.iter().zip(&record.reads) {
            r.load(e);
        }
        if self.output.publishes_on(record.status) {
            self.output.publish_tree(tree);
        }
        Decision::Hit(record.status, record.terminal)
    }

    fn store(&self, program: &'static Program, ended: Ended, reads: &[&'static Reads], terminal: &[u8]) {
        let key = self.key.borrow();
        let key = key.as_ref().expect("cache: a key for the run");
        match (ended, key.store(ended, self.output.written(), reads, terminal)) {
            (Ended::Aborted(_), _) => {}
            (Ended::Exited(status), Ok(())) => purebin::klog!("[{}] stored in the cache as {} (exit {status})", program.name(), self.name),
            (_, Err(e)) => purebin::klog!("[{}] storing in the cache failed: errno {}", program.name(), e.0),
        }
    }
}

/// The cache as the engine of runs ([`purebin_posix::run`]): a run is
/// answered from a stored execution whose reads hold, or waits for one
/// with its key in flight.
impl Engine for Cache {
    fn decide(&'static self, key: &RunKey, holds: &dyn Fn(&[Vec<u8>]) -> bool, start: &mut dyn FnMut() -> &'static dyn Node) -> RunAnswer {
        match self.run_key(key).decide(holds, start) {
            Answer::Hit(record, tree) => RunAnswer::Hit(record.status, tree, record.terminal, record.reads),
            Answer::Wait(flight) => RunAnswer::Wait(flight),
            Answer::Run => RunAnswer::Execute,
        }
    }
    fn store(&'static self, key: &RunKey, ended: Ended, output: &'static dyn FileSystem, reads: &[&Reads], terminal: &[u8]) -> Result<(), purebin::Errno> {
        self.run_key(key).store(ended, output, reads, terminal)
    }
}

/// What runs of an action are looked up and stored under ([`Cache::key`]).
#[derive(Clone)]
pub struct Key {
    cache: &'static Cache,
    /// `actions/<hash>`: its records.
    dir: Vec<u8>,
    /// Its run in flight, shared by every key with this directory.
    flight: &'static Flight,
}

/// A key's run in flight, as a node: current while there is none, so
/// waiting for it is having it as an input. Its input is the node running
/// it (a waiter makes that needed: it will store the run).
struct Flight {
    runner: Cell<Option<&'static dyn Node>>,
}

impl Node for Flight {
    fn current(&self) -> bool {
        self.runner.get().is_none()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        if let Some(n) = self.runner.get() {
            each(n);
        }
    }
}

/// What to do about a run ([`Key::decide`]).
pub enum Answer {
    /// A stored run whose read sets hold now, with its output tree.
    Hit(Record, Tree),
    /// A run with this key is in flight: ask again once this node is
    /// current (that run stored).
    Wait(&'static dyn Node),
    /// The run started (`start`): the key is claimed for it until it's
    /// stored ([`Key::store`]).
    Run,
}

impl Key {
    /// A stored run whose read sets hold now (`holds`: true for a
    /// record's, one per input, in the order they were stored); else, if a
    /// run with this key is in flight, wait for it; else `start` starts
    /// one: the node that will store it, which holds the claim.
    pub fn decide(&self, holds: impl Fn(&[Vec<u8>]) -> bool, start: impl FnOnce() -> &'static dyn Node) -> Answer {
        if let Some((record, tree)) = self.cache.find_record(&self.dir, &holds) {
            return Answer::Hit(record, tree);
        }
        if self.flight.runner.get().is_some() {
            return Answer::Wait(self.flight);
        }
        self.flight.runner.set(Some(start()));
        Answer::Run
    }

    /// Stores a run that `ended`: an exit, whatever its status, is a
    /// result (the tree in `output`, its reads, its terminal output); an
    /// abort isn't, and stores nothing. Either way the key's claim
    /// ([`decide`](Self::decide)) ends.
    pub fn store(&self, ended: Ended, output: &'static dyn FileSystem, reads: &[&Reads], terminal: &[u8]) -> Result<(), purebin::Errno> {
        self.flight.runner.set(None);
        let Ended::Exited(status) = ended else { return Ok(()) };
        let exported: Vec<Vec<u8>> = reads.iter().map(|r| r.export()).collect();
        self.cache.store_record(&self.dir, output, &exported, status, terminal)
    }
}

/// A stored run: its output tree (hash, hex), read sets, exit status and
/// terminal output.
#[doc(hidden)]
#[derive(Clone)]
pub struct Record {
    pub tree: Vec<u8>,
    pub reads: Vec<Vec<u8>>,
    pub status: u32,
    pub terminal: Vec<u8>,
}

impl Record {
    /// `tree <hex>`, `status <n>`, `terminal <len>` and `len` bytes, then
    /// `reads <i> <len>` and `len` bytes each.
    fn bytes(&self) -> Vec<u8> {
        let mut r = format!("tree {}\nstatus {}\nterminal {}\n", String::from_utf8_lossy(&self.tree), self.status, self.terminal.len()).into_bytes();
        r.extend_from_slice(&self.terminal);
        for (i, e) in self.reads.iter().enumerate() {
            r.extend_from_slice(format!("reads {i} {}\n", e.len()).as_bytes());
            r.extend_from_slice(e);
        }
        r
    }

    fn parse(r: &[u8]) -> Option<Record> {
        let mut at = 0;
        // The next line (without its `\n`), as text.
        let line = |at: &mut usize| -> Option<&str> {
            let end = *at + r[*at..].iter().position(|&b| b == b'\n')?;
            let text = core::str::from_utf8(&r[*at..end]).ok()?;
            *at = end + 1;
            Some(text)
        };
        let take = |at: &mut usize, len: usize| -> Option<Vec<u8>> {
            let bytes = r.get(*at..*at + len)?.to_vec();
            *at += len;
            Some(bytes)
        };
        let tree = line(&mut at)?.strip_prefix("tree ")?.as_bytes().to_vec();
        let status = line(&mut at)?.strip_prefix("status ")?.parse().ok()?;
        let len = line(&mut at)?.strip_prefix("terminal ")?.parse().ok()?;
        let terminal = take(&mut at, len)?;
        let mut reads = Vec::new();
        while at < r.len() {
            let len = line(&mut at)?.strip_prefix("reads ")?.split(' ').nth(1)?.parse().ok()?;
            reads.push(take(&mut at, len)?);
        }
        Some(Record { tree, reads, status, terminal })
    }
}

