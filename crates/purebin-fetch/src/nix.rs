//! Nix store paths from a binary cache (cache.nixos.org): a program and
//! its closure, pinned by one store path in the harness, every file
//! checked, cached.
//!
//! ```ignore
//! let downloads = purebin_fetch::download::Downloads::new(k, cache, net, purebin_posix::host_entropy!());
//! downloads.allow(purebin_net::outbound!("cache.nixos.org", 443));
//! let nix = purebin_fetch::nix::Nix::new(downloads);
//! let hello = nix.closure("/nix/store/hwrycgha80xa6n743pfqa3s1wn4bakx7-hello-2.12.3");
//! let p = k.program_at(hello.file("bin/hello"), &["hello"]); // a file of the top store path
//! files.mount("/nix/store", hello.store());   // its closure, read-only: its loader and libraries;
//!                                             // p starts once it's all here
//! ```
//!
//! **The pin** is the store path: its name holds a hash of how it was
//! built. Which store path to use is found outside the kernel (`nix eval`,
//! Hydra) and written in the harness.
//!
//! **Fetching**: for each store path, its narinfo
//! (`https://cache.nixos.org/<hash>.narinfo`), checked by its signature
//! (cache.nixos.org's public key, [`TRUSTED`]; the signed fingerprint
//! names the store path, the NAR's hash and size and the references),
//! then its NAR, compressed (`URL`, `Compression`), as a download pinned
//! by the narinfo's `FileHash` ([`purebin_fetch::download`](crate::download)).
//! The NAR is decompressed (zstd, or none), checked against `NarHash` and
//! `NarSize`, and unpacked into the store, at `/<hash>-<name>`. The
//! narinfo's references are fetched the same way, until the closure is
//! complete.
//!
//! **Caching**: narinfos (checked again when read back) are kept in the
//! cache like other downloads, and each NAR decompressed, as a blob named
//! by its SHA-256: the narinfo's `NarHash`, which the cache checks when
//! it reads the blob. A boot with both there needs no network and no
//! decompression (the slow part: 10 s for git's 58 MB, emulated).
//!
//! A store path that can't be had (no narinfo, a bad signature or hash,
//! another compression) is logged; programs that wait for a closure with
//! it don't start.
//!
//! Shortcuts: the compressed NAR stays in the cache too (the download
//! layer keeps what it fetched); xz-compressed NARs (older paths) aren't
//! supported; the store is in RAM; file contents point into the
//! decompressed NAR (kept whole).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::hash::sha256;
use purebin::kernel::{Node, Subsystem};
use purebin_host::cache::hex;
use crate::download::{Downloads, Fetch, Hash};
use purebin::leak_str;
use purebin_posix::fs::{FileSystem, Ram, Swap};

/// A store path a kernel needs in its cache before it boots (the
/// fetcher's own closure, which it can't fetch): a record in
/// `.purebin_nix_prefetch` that xtask reads; it puts the closure's
/// narinfos and compressed NARs into the cache (unchecked: the kernel
/// checks them as it does what it fetched itself).
#[repr(C)]
pub struct NixPrefetch {
    path: [u8; 128],
}

impl NixPrefetch {
    /// The record for store path `path` (`/nix/store/<hash>-<name>`).
    pub const fn new(path: &str) -> NixPrefetch {
        assert!(path.len() < 128, "nix: store path too long for a prefetch record");
        NixPrefetch { path: purebin::record::padded(path) }
    }

    /// The store path.
    pub fn path(&self) -> &str {
        purebin::record::unpadded(&self.path)
    }
}

/// The binary cache.
const CACHE_URL: &str = "https://cache.nixos.org";

/// Keys whose signatures are trusted: name and public key (base64), as
/// in Nix's `trusted-public-keys`.
pub const TRUSTED: &[(&str, &str)] = &[("cache.nixos.org-1", "6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=")];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    /// Its narinfo is asked for.
    Info,
    /// Its NAR is asked for.
    Nar,
    Done,
    Failed,
}

/// One store path being fetched.
struct StorePath {
    /// `<hash>-<name>`.
    base: String,
    /// Only from the cache, never fetched (the fetcher's own closure).
    cache_only: bool,
    phase: Cell<Phase>,
    fetch: RefCell<Option<Rc<Fetch>>>,
    info: RefCell<Option<NarInfo>>,
}

/// A closure asked for ([`Nix::closure`]): a store path and everything it
/// references.
pub struct Closure {
    nix: &'static Nix,
    top: String,
    /// Its store paths were asked for ([`fetch`](Closure::fetch)).
    asked: Cell<bool>,
    /// Only from the cache ([`Nix::closure_from_cache`]).
    cache_only: bool,
    state: Cell<Phase>,
}

/// Store paths from the binary cache (see the [module docs](self)).
pub struct Nix {
    downloads: &'static Downloads,
    store: &'static Swap<Ram>,
    paths: RefCell<Vec<Rc<StorePath>>>,
    closures: RefCell<Vec<&'static Closure>>,
}

impl Nix {
    /// The store paths of `downloads` (which must allow
    /// `cache.nixos.org`): one store per `Downloads`, shared by everything
    /// that uses it (its own fetcher, curl, is in it too).
    pub fn new(downloads: &'static Downloads) -> &'static Nix {
        downloads.nix()
    }

    /// A new store for `downloads` (see [`Downloads::nix`]).
    pub(crate) fn create(downloads: &'static Downloads) -> &'static Nix {
        let later = Swap::named(Ram::new());
        let nix: &'static Nix = Box::leak(Box::new(Nix { downloads, store: later, paths: RefCell::default(), closures: RefCell::default() }));
        purebin::kernel::register_subsystem(nix);
        nix
    }

    /// The store paths of `closures` (each with everything it references)
    /// as one read-only tree, at `/<hash>-<name>`: mount it at
    /// `/nix/store`, where store paths name each other. A value: it's there
    /// once every closure is, so a program mounting it starts then, and
    /// it holds nothing else (not another program's store paths).
    pub fn store_of(&'static self, closures: &[&'static Closure]) -> &'static dyn FileSystem {
        assert!(!closures.is_empty(), "nix: store_of needs a closure");
        let mut tops: Vec<&str> = closures.iter().map(|c| &*c.top).collect();
        tops.sort();
        let identity = leak_str(tops.join("+").as_bytes());
        Box::leak(Box::new(ClosureStore { store: self.store, closures: closures.to_vec(), identity, members: RefCell::new(None) }))
    }

    /// The closure of `path` (`/nix/store/<hash>-<name>`), fetched when
    /// it's needed (a node the scheduler advances: a program that will
    /// run waits for it or mounts its tree) or [`fetch`](Closure::fetch)ed:
    /// not if nothing needs it. Lives for the rest of the run.
    pub fn closure(&'static self, path: &str) -> &'static Closure {
        self.new_closure(path, false)
    }

    /// The closure of `path`, from the cache only, once something calls
    /// [`Closure::fetch`]: the fetcher's own (`purebin_fetch::download`, when a
    /// download needs it). xtask puts it there before boot
    /// ([`NixPrefetch`]); what's missing fails at once.
    pub(crate) fn closure_from_cache(&'static self, path: &str) -> &'static Closure {
        self.new_closure(path, true)
    }

    fn new_closure(&'static self, path: &str, cache_only: bool) -> &'static Closure {
        let base = path.strip_prefix("/nix/store/").unwrap_or(path);
        assert!(base.len() > 33 && base.as_bytes()[32] == b'-', "nix: not a store path: {path}");
        let c: &'static Closure = Box::leak(Box::new(Closure { nix: self, top: base.into(), asked: Cell::new(false), cache_only, state: Cell::new(Phase::Info) }));
        self.closures.borrow_mut().push(c);
        c
    }

    /// The cache its downloads use.
    #[doc(hidden)]
    pub fn cache(&self) -> &'static purebin_host::cache::Cache {
        self.downloads.cache()
    }

    /// Asks for store path `base` (`<hash>-<name>`), if not asked yet.
    fn want(&self, base: &str, cache_only: bool) {
        if self.paths.borrow().iter().any(|p| p.base == base) {
            return;
        }
        let url = format!("{CACHE_URL}/{}.narinfo", &base[..32]);
        let key = sha256(url.as_bytes());
        let fetch = self.file(&url, Hash::Checked { key, check: |d| NarInfo::parse(d).is_some_and(|i| i.signed()), what: "trusted signature" }, cache_only);
        self.paths.borrow_mut().push(Rc::new(StorePath { base: base.into(), cache_only, phase: Cell::new(Phase::Info), fetch: RefCell::new(Some(fetch)), info: RefCell::new(None) }));
    }

    /// A file from the downloads, or only from their cache.
    fn file(&self, url: &str, hash: Hash, cache_only: bool) -> Rc<Fetch> {
        if cache_only { self.downloads.file_cached(url, hash) } else { self.downloads.file(url, hash) }
    }

    fn path(&self, base: &str) -> Option<Rc<StorePath>> {
        self.paths.borrow().iter().find(|p| p.base == base).cloned()
    }

    /// Moves store path `p` on; true if it did something.
    fn step(&self, p: &StorePath) -> bool {
        let fetch = p.fetch.borrow().clone();
        let Some(fetch) = fetch.filter(|f| f.done()) else { return false };
        *p.fetch.borrow_mut() = None;
        match p.phase.get() {
            Phase::Info => {
                let info = fetch.take().and_then(|d| NarInfo::parse(&d));
                let Some(info) = info.filter(|i| i.store_path.strip_prefix("/nix/store/") == Some(&p.base)) else {
                    return self.fail(p, "no narinfo with a trusted signature for it");
                };
                let hash = match info.file_hash() {
                    Some(h) => h,
                    None => return self.fail(p, "its narinfo has no SHA-256 FileHash"),
                };
                if !matches!(info.compression.as_str(), "zstd" | "none") {
                    return self.fail(p, &format!("its NAR is compressed with {} (zstd and none are supported)", info.compression));
                }
                for r in &info.references {
                    self.want(r, p.cache_only);
                }
                // Unpacked before: the NAR itself, named by its SHA-256
                // (the narinfo's NarHash; the cache checks it on reading).
                let cached = info.nar_hash().and_then(|h| self.downloads.cache().get_blob(b"blobs", hex(&h).as_bytes()));
                let cached = cached.filter(|n| n.len() == info.nar_size);
                *p.info.borrow_mut() = Some(info); // its references: the closure check follows them
                if let Some(nar) = cached {
                    return self.unpack_nar(p, nar);
                }
                let info = p.info.borrow();
                let info = info.as_ref().expect("nix: a narinfo");
                let url = format!("{CACHE_URL}/{}", info.url);
                *p.fetch.borrow_mut() = Some(self.file(&url, Hash::Sha256(hash), p.cache_only));
                p.phase.set(Phase::Nar);
            }
            Phase::Nar => {
                let Some(file) = fetch.take() else { return self.fail(p, "its NAR couldn't be had") };
                let info = p.info.borrow();
                let info = info.as_ref().expect("nix: a narinfo");
                let nar = match info.compression.as_str() {
                    "none" => file,
                    _ => {
                        let mut out = alloc::vec![0u8; info.nar_size];
                        let mut d = Box::new(ruzstd::decoding::FrameDecoder::new());
                        match d.decode_all(&file, &mut out) {
                            Ok(n) if n == info.nar_size => out,
                            _ => return self.fail(p, "its NAR doesn't decompress to NarSize bytes"),
                        }
                    }
                };
                if nar.len() != info.nar_size || Some(sha256(&nar)) != info.nar_hash() {
                    return self.fail(p, "its NAR doesn't match NarHash");
                }
                // Kept decompressed: the next boot skips the decompression.
                let hash = info.nar_hash().expect("checked above");
                if let Err(e) = self.downloads.cache().put(b"blobs", hex(&hash).as_bytes(), &nar) {
                    purebin::klog!("nix: storing {} in the cache failed: errno {}", p.base, e.0); // only costs time next boot
                }
                return self.unpack_nar(p, nar);
            }
            Phase::Done | Phase::Failed => return false,
        }
        true
    }

    /// Unpacks store path `p`'s NAR (checked) into the store.
    fn unpack_nar(&self, p: &StorePath, nar: Vec<u8>) -> bool {
        let size = nar.len();
        if let Err(why) = unpack(nar, &format!("/{}", p.base), self.store.get()) {
            return self.fail(p, &format!("its NAR is malformed: {why}"));
        }
        purebin::klog!("nix: {} ({} KB)", p.base, size >> 10);
        p.phase.set(Phase::Done);
        true
    }

    fn fail(&self, p: &StorePath, why: &str) -> bool {
        purebin::klog!("nix: {}: {why}", p.base);
        p.phase.set(Phase::Failed);
        true
    }

    /// The store paths closure `top` reaches (the ones known so far).
    fn members(&self, top: &str, out: &mut Vec<String>) {
        let mut todo = alloc::vec![String::from(top)];
        while let Some(base) = todo.pop() {
            if out.contains(&base) {
                continue;
            }
            if let Some(info) = self.path(&base).and_then(|p| p.info.borrow().as_ref().map(|i| i.references.clone())) {
                todo.extend(info);
            }
            out.push(base);
        }
    }

    /// The closure's state: `Done` once every store path it reaches is
    /// here, `Failed` if one can't be had.
    fn closure_state(&self, top: &str) -> Phase {
        let mut todo = alloc::vec![String::from(top)];
        let mut seen: Vec<String> = Vec::new();
        let mut state = Phase::Done;
        while let Some(base) = todo.pop() {
            if seen.contains(&base) {
                continue;
            }
            let Some(p) = self.path(&base) else { return Phase::Info };
            match p.phase.get() {
                Phase::Failed => return Phase::Failed,
                Phase::Done => {}
                other => state = other,
            }
            if let Some(info) = p.info.borrow().as_ref() {
                todo.extend(info.references.iter().cloned());
            }
            seen.push(base);
        }
        state
    }
}

impl Closure {
    /// Asks for its store paths (once; demanding it does too).
    pub fn fetch(&self) {
        if !self.asked.replace(true) {
            self.nix.want(&self.top, self.cache_only);
        }
    }

    /// True if a store path of it can't be had (logged).
    pub fn failed(&self) -> bool {
        self.state.get() == Phase::Failed
    }

    /// Its store paths as a tree to mount at `/nix/store`
    /// ([`Nix::store_of`] for several closures).
    pub fn store(&'static self) -> &'static dyn FileSystem {
        self.nix.store_of(&[self])
    }

    /// The file `path` of the top store path (`bin/hello`), by its full
    /// path: a program's binary ([`Kernel::program_at`](purebin::Kernel::program_at),
    /// with its [`store`](Self::store) mounted at `/nix/store`).
    pub fn file(&self, path: &str) -> &'static str {
        purebin::leak_str(format!("/nix/store/{}/{}", self.top, path.trim_start_matches('/')).as_bytes())
    }

    /// The directory `path` of the top store path (`lib/node_modules/npm`)
    /// as a read-only file system of its own (empty until it's here): to
    /// mount where a program expects it.
    pub fn tree(&'static self, path: &str) -> &'static dyn FileSystem {
        Box::leak(Box::new(StoreDir { store: self.nix.store, closure: self, prefix: purebin::leak_str(format!("{}/{}", self.top, path.trim_matches('/')).as_bytes()) }))
    }

    /// The top store path, `/nix/store/<hash>-<name>`.
    pub fn path(&self) -> String {
        format!("/nix/store/{}", self.top)
    }
}

/// Here once every store path it reaches is; a program mounting its
/// [`store`](Closure::store) or a [`tree`](Closure::tree) of it needs it.
impl Node for Closure {
    fn current(&self) -> bool {
        self.state.get() == Phase::Done
    }
    /// Needed: fetch it (the store does the work, `Nix`'s idle).
    fn advance(&self) -> bool {
        self.fetch();
        false
    }
    fn waits_outside(&self) -> bool {
        !self.current() && !self.failed()
    }
}

impl Subsystem for Nix {
    fn idle(&self) -> bool {
        let paths: Vec<Rc<StorePath>> = self.paths.borrow().clone();
        let mut did = false;
        for p in &paths {
            did |= self.step(p);
        }
        for c in self.closures.borrow().iter() {
            if matches!(c.state.get(), Phase::Done | Phase::Failed) || !c.asked.get() {
                continue;
            }
            match self.closure_state(&c.top) {
                Phase::Done => {
                    c.state.set(Phase::Done);
                    did = true;
                }
                Phase::Failed => {
                    purebin::klog!("nix: the closure of {} can't be had: what needs it doesn't start", c.top);
                    c.state.set(Phase::Failed);
                    did = true;
                }
                _ => {}
            }
        }
        did
    }
}

/// A directory in the store as a file system ([`Closure::tree`]): paths
/// are looked up under its prefix; nodes are the store's own.
struct StoreDir {
    store: &'static Swap<Ram>,
    /// Whose tree it is: it's there once the closure is.
    closure: &'static Closure,
    /// `<hash>-<name>/<dir>`: also its identity, as its paths don't name
    /// the store path.
    prefix: &'static str,
}

impl FileSystem for StoreDir {
    fn lookup(&self, path: &[u8]) -> Result<usize, purebin::syscall::Errno> {
        if path.is_empty() { self.store.lookup(self.prefix.as_bytes()) } else { self.store.lookup(&[self.prefix.as_bytes(), b"/", path].concat()) }
    }
    fn stat(&self, node: usize) -> purebin_posix::fd::Stat {
        self.store.stat(node)
    }
    fn open(&'static self, node: usize, access: purebin_posix::fs::Access) -> Result<Rc<dyn purebin_posix::fd::OpenFile>, purebin::syscall::Errno> {
        self.store.open(node, access)
    }
    fn contents(&self, node: usize) -> Option<&'static [u8]> {
        self.store.contents(node)
    }
    fn read_only(&self) -> bool {
        true
    }
    fn kind(&self) -> purebin_posix::fs::Kind {
        purebin_posix::fs::Kind::Named(self.prefix)
    }
    fn ready_signal(&'static self) -> Option<&'static dyn Node> {
        Some(self.closure)
    }
    fn version(&self) -> Option<u64> {
        self.store.version()
    }
    fn readlink(&self, node: usize) -> Option<&'static [u8]> {
        self.store.readlink(node)
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        self.store.children(node)
    }
}

/// Closures' store paths as one tree ([`Nix::store_of`]): the store,
/// showing only them. Nodes are the store's own.
struct ClosureStore {
    store: &'static Swap<Ram>,
    closures: Vec<&'static Closure>,
    /// The closures' top store paths, sorted, joined by `+`: what reads
    /// of it are relative to (its kind, `Named`).
    identity: &'static str,
    /// Its store path basenames, once every closure is here.
    members: RefCell<Option<Vec<String>>>,
}

impl ClosureStore {
    /// True if `name` (`<hash>-<name>`) is one of its store paths: none
    /// until all its closures are here.
    fn has(&self, name: &[u8]) -> bool {
        if self.members.borrow().is_none() {
            if !self.current() {
                return false;
            }
            let mut all = Vec::new();
            for c in &self.closures {
                c.nix.members(&c.top, &mut all);
            }
            *self.members.borrow_mut() = Some(all);
        }
        self.members.borrow().as_ref().is_some_and(|m| m.iter().any(|b| b.as_bytes() == name))
    }
}

impl Node for ClosureStore {
    fn current(&self) -> bool {
        self.closures.iter().all(|c| c.current())
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for c in &self.closures {
            each(*c);
        }
    }
}

impl FileSystem for ClosureStore {
    fn lookup(&self, path: &[u8]) -> Result<usize, purebin::syscall::Errno> {
        let first = path.split(|&b| b == b'/').next().unwrap_or(b"");
        if !path.is_empty() && !self.has(first) {
            return Err(purebin::syscall::Errno::ENOENT);
        }
        self.store.lookup(path)
    }
    fn stat(&self, node: usize) -> purebin_posix::fd::Stat {
        self.store.stat(node)
    }
    fn open(&'static self, node: usize, access: purebin_posix::fs::Access) -> Result<Rc<dyn purebin_posix::fd::OpenFile>, purebin::syscall::Errno> {
        self.store.open(node, access)
    }
    fn contents(&self, node: usize) -> Option<&'static [u8]> {
        self.store.contents(node)
    }
    fn read_only(&self) -> bool {
        true
    }
    fn kind(&self) -> purebin_posix::fs::Kind {
        purebin_posix::fs::Kind::Named(self.identity)
    }
    fn ready_signal(&'static self) -> Option<&'static dyn Node> {
        Some(self)
    }
    /// It changes once: when it's all here.
    fn version(&self) -> Option<u64> {
        Some(self.current() as u64)
    }
    fn readlink(&self, node: usize) -> Option<&'static [u8]> {
        self.store.readlink(node)
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        let all = self.store.children(node);
        if self.store.lookup(b"") == Ok(node) { all.into_iter().filter(|(name, _)| self.has(name)).collect() } else { all }
    }
}

/// A narinfo's fields (see the [module docs](self)).
struct NarInfo {
    store_path: String,
    url: String,
    compression: String,
    file_hash: String,
    nar_hash: String,
    nar_size: usize,
    /// Store path basenames.
    references: Vec<String>,
    sigs: Vec<String>,
}

impl NarInfo {
    fn parse(data: &[u8]) -> Option<NarInfo> {
        let text = core::str::from_utf8(data).ok()?;
        let mut f: BTreeMap<&str, &str> = BTreeMap::new();
        let mut sigs = Vec::new();
        for line in text.lines() {
            let (k, v) = line.split_once(": ")?;
            if k == "Sig" {
                sigs.push(String::from(v));
            } else {
                f.insert(k, v);
            }
        }
        Some(NarInfo {
            store_path: (*f.get("StorePath")?).into(),
            url: (*f.get("URL")?).into(),
            compression: f.get("Compression").copied().unwrap_or("bzip2").into(),
            file_hash: f.get("FileHash").copied().unwrap_or("").into(),
            nar_hash: (*f.get("NarHash")?).into(),
            nar_size: f.get("NarSize")?.parse().ok()?,
            references: f.get("References").copied().unwrap_or("").split(' ').filter(|r| !r.is_empty()).map(String::from).collect(),
            sigs,
        })
    }

    /// True if a trusted key signed its fingerprint.
    fn signed(&self) -> bool {
        let refs: Vec<String> = self.references.iter().map(|r| format!("/nix/store/{r}")).collect();
        let fingerprint = format!("1;{};{};{};{}", self.store_path, self.nar_hash, self.nar_size, refs.join(","));
        self.sigs.iter().any(|sig| {
            let Some((name, sig)) = sig.split_once(':') else { return false };
            let Some(&(_, key)) = TRUSTED.iter().find(|(n, _)| *n == name) else { return false };
            let (Some(key), Some(sig)) = (base64(key), base64(sig)) else { return false };
            let (Ok(key), Ok(sig)) = (ed25519_compact::PublicKey::from_slice(&key), ed25519_compact::Signature::from_slice(&sig)) else { return false };
            key.verify(fingerprint.as_bytes(), &sig).is_ok()
        })
    }

    fn file_hash(&self) -> Option<[u8; 32]> {
        nix_base32(self.file_hash.strip_prefix("sha256:")?)
    }

    fn nar_hash(&self) -> Option<[u8; 32]> {
        nix_base32(self.nar_hash.strip_prefix("sha256:")?)
    }
}

/// A SHA-256 in Nix's base32 (52 characters, its own alphabet and order).
fn nix_base32(s: &str) -> Option<[u8; 32]> {
    const ALPHABET: &[u8] = b"0123456789abcdfghijklmnpqrsvwxyz";
    if s.len() != 52 {
        return None;
    }
    let mut out = [0u8; 32];
    for (idx, c) in s.bytes().enumerate() {
        let d = ALPHABET.iter().position(|&a| a == c)? as u16;
        let n = s.len() - idx - 1;
        let (i, j) = (n * 5 / 8, n * 5 % 8);
        out[i] |= (d << j) as u8;
        if i + 1 < out.len() {
            out[i + 1] |= (d >> (8 - j)) as u8;
        } else if d >> (8 - j) != 0 {
            return None; // bits past the end
        }
    }
    Some(out)
}

/// Standard base64 (with padding).
fn base64(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().filter(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// Unpacks a NAR (Nix's archive format) into `ram` at `at`: its root is
/// the store path itself (a directory, a file or a link).
///
/// File contents are copied once into memory of their own, laid out so
/// that every ELF file (binary, shared library) starts on a page: the ELF
/// loader and `mmap` then map its pages in place, one copy shared by every
/// program (as Linux's page cache does). Other files are packed. The NAR
/// is freed (its RAM goes back to the heap, for the next one).
fn unpack(nar: Vec<u8>, at: &str, ram: &'static Ram) -> Result<(), &'static str> {
    let mut entries = Vec::new();
    {
        let mut r = NarReader { nar: &nar, pos: 0, entries: &mut entries };
        r.expect(b"nix-archive-1")?;
        r.node(at)?;
    }
    // The layout: an offset per file.
    let page = purebin::mmu::PAGE_SIZE;
    let mut size: usize = 0;
    let mut offsets = Vec::with_capacity(entries.len());
    for e in &entries {
        if let Entry::File { data, .. } = e {
            let data = &nar[data.clone()];
            size = if data.starts_with(b"\x7fELF") { size.next_multiple_of(page) } else { size.next_multiple_of(8) };
            offsets.push(size);
            size += data.len();
        }
    }
    let contents: &'static mut [u8] = if size == 0 {
        &mut []
    } else {
        // Whole pages: the heap gives those page-aligned.
        let layout = core::alloc::Layout::from_size_align(size.next_multiple_of(page), page).map_err(|_| "too large")?;
        let ptr = unsafe { alloc::alloc::alloc(layout) };
        if ptr.is_null() {
            alloc::alloc::handle_alloc_error(layout);
        }
        unsafe { core::slice::from_raw_parts_mut(ptr, size) }
    };
    let mut offsets = offsets.into_iter();
    let mut files = Vec::with_capacity(entries.len());
    for e in &entries {
        if let Entry::File { data, .. } = e {
            let at = offsets.next().expect("an offset per file");
            contents[at..at + data.len()].copy_from_slice(&nar[data.clone()]);
            files.push(at..at + data.len());
        }
    }
    drop(nar);
    let contents: &'static [u8] = contents;
    let mut files = files.into_iter();
    for e in entries {
        match e {
            Entry::Dir(at) => {
                ram.dir(at);
            }
            Entry::File { at, exec, .. } => {
                let data = &contents[files.next().expect("a range per file")];
                if exec { ram.executable(at, data) } else { ram.file(at, data) };
            }
            Entry::Symlink(at, target) => {
                ram.symlink(at, target);
            }
        }
    }
    Ok(())
}

/// A NAR entry, in order (a directory before what's in it).
enum Entry {
    Dir(&'static str),
    /// `data`: where its contents are in the NAR.
    File { at: &'static str, exec: bool, data: core::ops::Range<usize> },
    Symlink(&'static str, &'static str),
}

struct NarReader<'a> {
    nar: &'a [u8],
    pos: usize,
    entries: &'a mut Vec<Entry>,
}

impl<'a> NarReader<'a> {
    /// A string: its length (u64, little-endian), the bytes, padding to 8.
    fn string(&mut self) -> Result<&'a [u8], &'static str> {
        Ok(&self.nar[self.range()?])
    }

    /// Where the next string's bytes are (and skips it).
    fn range(&mut self) -> Result<core::ops::Range<usize>, &'static str> {
        let len = self.nar.get(self.pos..self.pos + 8).ok_or("truncated")?;
        let len = u64::from_le_bytes(len.try_into().unwrap()) as usize;
        let start = self.pos + 8;
        let end = start.checked_add(len).ok_or("bad length")?;
        if end > self.nar.len() {
            return Err("truncated");
        }
        self.pos = start + len.div_ceil(8) * 8;
        Ok(start..end)
    }

    fn expect(&mut self, want: &[u8]) -> Result<(), &'static str> {
        if self.string()? == want { Ok(()) } else { Err("unexpected token") }
    }

    /// `( type ... )` at path `at`.
    fn node(&mut self, at: &str) -> Result<(), &'static str> {
        self.expect(b"(")?;
        self.expect(b"type")?;
        match self.string()? {
            b"regular" => {
                let mut tok = self.string()?;
                let exec = tok == b"executable";
                if exec {
                    self.expect(b"")?;
                    tok = self.string()?;
                }
                if tok != b"contents" {
                    return Err("a file without contents");
                }
                let data = self.range()?;
                self.entries.push(Entry::File { at: leak_str(at.as_bytes()), exec, data });
            }
            b"symlink" => {
                self.expect(b"target")?;
                let target = self.string()?;
                self.entries.push(Entry::Symlink(leak_str(at.as_bytes()), leak_str(target)));
            }
            b"directory" => {
                self.entries.push(Entry::Dir(leak_str(at.as_bytes())));
                loop {
                    match self.string()? {
                        b")" => break,
                        b"entry" => {
                            self.expect(b"(")?;
                            self.expect(b"name")?;
                            let name = self.string()?;
                            if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/') {
                                return Err("a bad entry name");
                            }
                            self.expect(b"node")?;
                            self.node(&format!("{at}/{}", core::str::from_utf8(name).map_err(|_| "a name that isn't UTF-8")?))?;
                            self.expect(b")")?;
                        }
                        _ => return Err("unexpected token in a directory"),
                    }
                }
                return Ok(());
            }
            _ => return Err("an unknown node type"),
        }
        self.expect(b")")
    }
}
