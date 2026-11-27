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
//! [`host_cache!`](purebin::host_cache) says the kernel uses the cache;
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
//!   [downloaded](purebin_fetch::download) file pinned by a hash other
//!   than SHA-256; a SHA-256 file is the blob itself) or `tree <sha256>`
//!   (a git commit's checkout, `purebin_git`).
//!
//! Blobs and trees are checked when read: one whose content doesn't hash
//! to its name counts as missing. `blobs`, `trees` and `downloads` don't
//! depend on the kernel, so `xtask test` fills each test's fresh cache
//! with them from `target/purebin-cache` (hard links) and takes new ones
//! back; `actions` stays fresh per test.
//!
//! A cached action ([`Cache::action`]) holds its program at boot. Whenever
//! it has to decide (at boot, and whenever what the program read changed),
//! once the program's other start signals are ready (its inputs are there:
//! [`Program::ready_but`]), it looks for a record whose read set still holds: a hit publishes the
//! recorded tree into the output and the program doesn't run (its read set
//! becomes the record's, so later changes are still noticed, and its last
//! run is the record's: [`Runs::restored`]); a miss runs
//! the program, and once it exits, its output tree, reads, exit status and
//! terminal output are stored, whatever the status (a failing test is a
//! result). A hit publishes the recorded tree when the output's rule says
//! so for the recorded status ([`Output::publishes_on`]). A run the kernel
//! aborted ([`Program::abort`]: an input it couldn't give) isn't a result:
//! it isn't stored, and it is tried again after a backoff. Every write goes to a temporary name first
//! and is renamed into place, so readers never see half a file.
//!
//! Shortcuts: the kernel image hash changes with every rebuild of the
//! kernel, so a harness change misses for every action; nothing is ever
//! removed from the cache; a cached tree is copied into RAM.

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::kernel::{Ended, Program, StartSignal, Subsystem};
use crate::p9::Client;
use purebin_posix::rerun::Rule;
use purebin_posix::run::{Run, Runs};
use purebin_posix::fd::{S_IFDIR, S_IFLNK};
use purebin_posix::fs::{FileSystem, Files, Output, Ram, Reads};
use purebin::hash::sha256;

/// The kernel uses the cache, declared by [`host_cache!`](purebin::host_cache):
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
    Box::leak(Box::new(Cache { client: RefCell::new(client), identity, temp: Cell::new(0) }))
}

#[doc(hidden)]
pub fn hex(h: &[u8]) -> String {
    h.iter().map(|b| format!("{b:02x}")).collect()
}

impl Cache {
    /// Runs `program` as a cached action named `name` (see the
    /// [module docs](self)): its key is what it read of its inputs (the
    /// tracked mounts of `files`, its `Files`: mount them first), `output`
    /// what it publishes. Replaces a [`rerun::when_changed`](purebin_posix::rerun::when_changed)
    /// rule for the program: it also runs it again when its reads change.
    /// Panics if a mount's files are made at each open (`Generated`): no
    /// key could hold them.
    pub fn action(&'static self, name: &'static str, program: &'static Program, files: &Files, output: &'static Output) -> &'static Cached {
        assert!(!files.has_made_at_open(), "cache.action({name}): a mount's files are made at each open (Generated); no cache key can hold them");
        let reads = files.inputs();
        let action: &'static Cached = Box::leak(Box::new(Cached {
            cache: self,
            name,
            program,
            reads,
            output,
            key: RefCell::new(None),
            demanded: Cell::new(false),
            phase: Cell::new(Phase::Decide),
            runs: Cell::new(0),
            hits: Cell::new(0),
            last: Runs::new(program),
        }));
        // Runs only when its output is demanded (`docs/DEMAND.md`).
        program.start_after(action).on_demand();
        output.produced_by(action);
        purebin::kernel::register_subsystem(action);
        action
    }

    /// The key of a run of the action `name` with `argv` and environment
    /// `env`, and the kernel image (the cache's identity) and the kernel
    /// arguments given at boot ([`keyed`](purebin::kernel_args::keyed)):
    /// everything that says what the action does but its inputs, whose
    /// reads a record must also match ([`Key::lookup`]). For code that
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
        Key { cache: self, dir: self.action_dir(&id) }
    }

    /// The directory of the action named `name` (`actions/<hash>`, made
    /// if it isn't there): its records.
    fn action_dir(&self, name: &[u8]) -> Vec<u8> {
        let dir = format!("actions/{}", hex(&sha256(&[&self.identity[..], b"\0", name].concat())));
        self.client.borrow_mut().mkdir(b"actions", &dir.as_bytes()[8..]).expect("cache: can't make an action directory");
        dir.into_bytes()
    }

    /// A record in action directory `dir` whose read sets hold now (one
    /// per `reads`), with its output tree (one whose tree can't be read
    /// is skipped).
    fn find_record(&self, dir: &[u8], reads: &[&Reads]) -> Option<(Record, &'static Ram)> {
        let names = self.client.borrow_mut().list(dir).ok()?;
        for name in names.iter().filter(|n| !n.starts_with(b".")) {
            let Ok(bytes) = self.client.borrow_mut().read_file(&[dir, b"/", name].concat()) else { continue };
            let Some(record) = Record::parse(&bytes) else { continue };
            if record.reads.len() == reads.len() && reads.iter().zip(&record.reads).all(|(r, e)| r.matches(e))
                && let Some(tree) = self.get_tree(&record.tree)
            {
                return Some((record, tree));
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
    pub fn named_tree(&self, key: &[u8]) -> Option<&'static Ram> {
        self.get_tree(&self.named(key, "tree ")?)
    }

    /// Stores the tree in `fs`, under `key` in `downloads`.
    #[doc(hidden)]
    pub fn put_named_tree(&self, key: &[u8], fs: &'static dyn FileSystem) -> Result<(), purebin::Errno> {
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
        let bytes = Record { tree, reads: reads.to_vec(), status, terminal: terminal.to_vec() }.bytes();
        self.put(dir, hex(&sha256(&bytes)).as_bytes(), &bytes)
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
    #[doc(hidden)]
    pub fn put_tree(&self, fs: &'static dyn FileSystem) -> Result<[u8; 32], purebin::Errno> {
        let mut lines: Vec<Vec<u8>> = Vec::new();
        for (path, node) in purebin_posix::fs::walk(fs, b"") {
            let st = fs.stat(node);
            lines.push(match st.mode & 0o170000 {
                S_IFDIR => [&b"d\t"[..], &path].concat(),
                S_IFLNK => [&b"l\t"[..], fs.readlink(node).unwrap_or(b""), b"\t", &path].concat(),
                _ => {
                    let blob = self.put_blob(b"blobs", &purebin_posix::fs::read_all(fs, node)?)?;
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
    fn get_tree(&self, hash: &[u8]) -> Option<&'static Ram> {
        let manifest = self.get_blob(b"trees", hash)?;
        let ram = Ram::new();
        let leak = purebin::leak_str;
        for line in manifest.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let f: Vec<&[u8]> = line.splitn(4, |&b| b == b'\t').collect();
            match f[..] {
                [b"d", path] => {
                    ram.dir(leak(&[b"/", path].concat()));
                }
                [b"l", target, path] => {
                    ram.symlink(leak(&[b"/", path].concat()), leak(target));
                }
                [b"f", _mode, blob, path] => {
                    let data = self.get_blob(b"blobs", blob)?;
                    ram.file(leak(&[b"/", path].concat()), Box::leak(data.into_boxed_slice()));
                }
                _ => return None,
            }
        }
        Some(ram)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    /// Look in the cache: run the program, or publish a recorded tree.
    Decide,
    /// The program runs.
    Running,
    /// Up to date, or its run was aborted; watching the reads (and the
    /// retry of an aborted run).
    Done,
}

/// A cached action (see [`Cache::action`]).
pub struct Cached {
    cache: &'static Cache,
    name: &'static str,
    program: &'static Program,
    reads: Vec<&'static Reads>,
    output: &'static Output,
    /// The key of its current run (made when it decides: argv may change).
    key: RefCell<Option<Key>>,
    /// Its output is needed ([`demand`](StartSignal::demand)): before, it
    /// doesn't decide.
    demanded: Cell<bool>,
    phase: Cell<Phase>,
    runs: Cell<u32>,
    hits: Cell<u32>,
    /// Its last run: one that happened, or one restored from a record.
    last: &'static Runs,
}

impl Cached {
    /// How often the program ran (cache misses).
    pub fn runs(&self) -> u32 {
        self.runs.get()
    }

    /// How often a recorded tree was published instead of running.
    pub fn hits(&self) -> u32 {
        self.hits.get()
    }

}

/// What runs of an action are looked up and stored under ([`Cache::key`]).
pub struct Key {
    cache: &'static Cache,
    /// `actions/<hash>`: its records.
    dir: Vec<u8>,
}

impl Key {
    /// A stored run whose read sets (one per `reads`, in the order they
    /// were stored) all hold now, with its output tree.
    pub fn lookup(&self, reads: &[&Reads]) -> Option<(Record, &'static Ram)> {
        self.cache.find_record(&self.dir, reads)
    }

    /// Stores a run that `ended`: an exit, whatever its status, is a
    /// result (the tree in `output`, its reads, its terminal output); an
    /// abort isn't, and stores nothing.
    pub fn store(&self, ended: Ended, output: &'static dyn FileSystem, reads: &[&Reads], terminal: &[u8]) -> Result<(), purebin::Errno> {
        let Ended::Exited(status) = ended else { return Ok(()) };
        let exported: Vec<Vec<u8>> = reads.iter().map(|r| r.export()).collect();
        self.cache.store_record(&self.dir, output, &exported, status, terminal)
    }
}

/// A stored run: its output tree (hash, hex), read sets, exit status and
/// terminal output.
#[doc(hidden)]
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

impl StartSignal for Cached {
    /// Only once it decided to run the program (a miss): a hit publishes
    /// the recorded tree instead.
    fn ready(&self) -> bool {
        self.phase.get() == Phase::Running
    }

    /// Its output is needed: decide (and run, on a miss), once what its
    /// program needs is there, which it demands in turn.
    fn demand(&self) {
        if !self.demanded.replace(true) {
            self.program.demand();
        }
    }
}

impl Cached {
    /// Demands its output from harness code that reads it outside a
    /// mount (a test's driver).
    pub fn demand(&self) {
        StartSignal::demand(self);
    }
}

impl Subsystem for Cached {
    fn idle(&self) -> bool {
        let p = self.program;
        if !self.demanded.get() {
            return false; // nothing needs its output (yet)
        }
        match self.phase.get() {
            Phase::Done => {
                if !self.last.due(&self.reads) {
                    return false;
                }
                self.phase.set(Phase::Decide);
                self.idle()
            }
            Phase::Decide => {
                // Once the program's other inputs are there (a checkout,
                // another output): before, its reads would see them empty.
                if !p.ready_but(self) {
                    return false;
                }
                let key = self.cache.key(self.name, p.argv(), p.environment());
                let hit = key.lookup(&self.reads);
                *self.key.borrow_mut() = Some(key);
                if let Some((record, tree)) = hit {
                    purebin::klog!("[{}] cache hit for {}: not running it", p.name(), self.name);
                    for (r, e) in self.reads.iter().zip(&record.reads) {
                        r.load(e);
                    }
                    if self.output.publishes_on(record.status) {
                        self.output.publish_tree(tree);
                    }
                    self.last.restored(record.status, record.terminal);
                    self.hits.set(self.hits.get() + 1);
                    self.phase.set(Phase::Done);
                    return true;
                }
                purebin::klog!("[{}] cache miss for {}: running it", p.name(), self.name);
                self.runs.set(self.runs.get() + 1);
                self.phase.set(Phase::Running);
                p.restart();
                true
            }
            Phase::Running => {
                let Some(ended) = p.ended() else { return false };
                let key = self.key.borrow();
                let key = key.as_ref().expect("cache: a key for the run");
                match (ended, key.store(ended, self.output.written(), &self.reads, &self.last.last().terminal)) {
                    (Ended::Aborted(_), _) => {}
                    (Ended::Exited(status), Ok(())) => purebin::klog!("[{}] stored in the cache as {} (exit {status})", p.name(), self.name),
                    (_, Err(e)) => purebin::klog!("[{}] storing in the cache failed: errno {}", p.name(), e.0),
                }
                // An abort isn't a result: retried after a backoff.
                self.phase.set(Phase::Done);
                false
            }
        }
    }

    fn keeps_alive(&self) -> bool {
        // What the program read may change from outside (a host directory,
        // the harness): it then runs again. The kernel watches until
        // stopped, once its output is needed.
        self.demanded.get()
    }

    fn summary(&self) {
        purebin::klog!("  cache {}: {} hits, ran {} times", self.name, self.hits.get(), self.runs.get());
    }
}

impl Rule for Cached {
    fn program(&self) -> &'static Program {
        self.program
    }
    fn restarts(&self) -> u32 {
        self.runs.get().saturating_sub(1)
    }
    fn last_run(&self) -> Run {
        self.last.last()
    }
    fn reads(&self) -> &[&'static Reads] {
        &self.reads
    }
    fn note(&self) -> Option<String> {
        Some(format!("cache: {} hits, ran {} times", self.hits.get(), self.runs.get()))
    }
}
