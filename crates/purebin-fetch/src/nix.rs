//! Nix store paths from a binary cache (cache.nixos.org): a program and
//! its closure, pinned by one store path in the harness, every file
//! checked, cached.
//!
//! ```ignore
//! let downloads = purebin_fetch::download::Downloads::new(k, cache, net);
//! let nix = downloads.nix();
//! let hello = nix.closure("/nix/store/hwrycgha80xa6n743pfqa3s1wn4bakx7-hello-2.12.3");
//! let tool = Tool::new(k, hello.file("bin/hello"), &["/nix/store"], setup); // a file of the top store path
//! let run = tool.run(&[], &[hello.store().into()]); // its closure, read-only: its loader and
//!                                             // libraries; it executes once it's all here
//! ```
//!
//! **The pin** is the store path: its name holds a hash of how it was
//! built, for one system. Which store path to use is found outside the
//! kernel (`nix eval`, Hydra) and written in the harness, one per system
//! the kernel is built for ([`pin!`](crate::pin)).
//!
//! **Fetching.** For each store path, its narinfo
//! (`https://cache.nixos.org/<hash>.narinfo`) is checked by its signature
//! (cache.nixos.org's public key, [`TRUSTED`]). The signed fingerprint
//! names the store path, the NAR's hash and size, and the references.
//! Then its compressed NAR (`URL`, `Compression`) is fetched as a download
//! pinned by the narinfo's `FileHash`
//! ([`purebin_fetch::download`](crate::download)). The NAR is decompressed
//! (zstd, or none), checked against `NarHash` and `NarSize`, and unpacked
//! into a [`Tree`] of its own, at `/<hash>-<name>`. The narinfo's
//! references are fetched the same way, until the closure is complete.
//!
//! A closure's store ([`Closure::store`], [`Nix::store_of`]) is one tree
//! holding its store paths' trees, shared: a variable a program mounts at
//! `/nix/store`, whose reads are recorded by name.
//!
//! **Caching.** Narinfos are kept in the cache like other downloads
//! (checked again when read back), and each NAR decompressed, as a blob
//! named by its SHA-256: the narinfo's `NarHash`, which the cache checks
//! when it reads the blob. A boot with both there needs no network and no
//! decompression, the slow part (10 s for git's 58 MB, emulated).
//!
//! A store path that can't be had (no narinfo, a bad signature or hash,
//! another compression) is logged, and programs that wait for a closure
//! with it don't start.
//!
//! Shortcuts: the compressed NAR stays in the cache too, since the
//! download layer keeps what it fetched. xz-compressed NARs (older paths)
//! aren't supported. The store is in RAM.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::ops::Range;
use core::task::Poll;
use core::{fmt, str};

use purebin_cache::{Cache, Lookup};
use purebin_graph::{Node, Step};
use purebin_machine::hash::{hex, sha256};
use purebin_machine::{Bytes, Subsystem, record, subsystem};
use purebin_posix::fs::{Tree, TreeBuilder, Var};

use crate::download::{Downloads, Fetch, Hash};

/// A store path for the kernel's architecture, a `&'static str` usable in a
/// `const`: `pin!(aarch64: "/nix/store/...-hello-2.12.3", x86_64:
/// "/nix/store/...-hello-2.12.3")` is the first for `aarch64-linux`, the
/// second for `x86_64-linux`. A kernel built for an architecture it names
/// no path for doesn't compile, the error naming the system.
#[macro_export]
macro_rules! pin {
    ($($arch:ident: $path:literal),+ $(,)?) => {{
        #[cfg(target_arch = "aarch64")]
        const PIN: &str = $crate::__pin_find!(aarch64; "aarch64-linux"; $($arch: $path),+);
        #[cfg(target_arch = "x86_64")]
        const PIN: &str = $crate::__pin_find!(x86_64; "x86_64-linux"; $($arch: $path),+);
        PIN
    }};
}

/// [`pin!`](crate::pin)'s search: the path for `$want`, else an error.
#[doc(hidden)]
#[macro_export]
macro_rules! __pin_find {
    ($want:ident; $system:literal;) => {
        compile_error!(concat!("no store path for ", $system, " is pinned here (purebin_fetch::pin!)"))
    };
    (aarch64; $system:literal; aarch64: $path:literal $(, $($rest:tt)*)?) => { $path };
    (x86_64; $system:literal; x86_64: $path:literal $(, $($rest:tt)*)?) => { $path };
    ($want:ident; $system:literal; $other:ident: $path:literal $(, $($rest:tt)*)?) => {
        $crate::__pin_find!($want; $system; $($($rest)*)?)
    };
}

/// A store path a kernel needs in its cache before it boots (the
/// fetcher's own closure, which it can't fetch): a record in
/// `.purebin_nix_prefetch`, the store path NUL-padded to 128 bytes. xtask
/// puts the closure's narinfos and compressed NARs into the cache
/// unchecked; the kernel checks them as it does what it fetched itself.
#[repr(C)]
pub struct NixPrefetch {
    path: [u8; 128],
}

impl NixPrefetch {
    /// The record for store path `path` (`/nix/store/<hash>-<name>`).
    pub const fn new(path: &str) -> NixPrefetch {
        assert!(
            path.len() < 128,
            "nix: store path too long for a prefetch record"
        );
        NixPrefetch {
            path: record::padded(path),
        }
    }

    pub fn path(&self) -> &str {
        record::unpadded(&self.path)
    }
}

/// The binary cache.
const CACHE_URL: &str = "https://cache.nixos.org";

/// Keys whose signatures are trusted: name and public key in base64, as
/// in Nix's `trusted-public-keys`.
pub const TRUSTED: &[(&str, &str)] = &[(
    "cache.nixos.org-1",
    "6NCHdD59X431o0gWypbMrAURkbJ16ZPMQFGspcDShjY=",
)];

#[derive(Clone, Copy, PartialEq, Debug)]
enum Phase {
    /// Its narinfo is asked for.
    Info,
    /// Its NAR, unpacked before, is looked up in the cache.
    Cached,
    /// Its NAR is asked for.
    Nar,
    Done,
    Failed,
}

/// One store path being fetched.
struct StorePath {
    /// `<hash>-<name>`.
    base: String,
    /// Only from the cache, never fetched: the fetcher's own closure.
    cache_only: bool,
    phase: Cell<Phase>,
    fetch: RefCell<Option<Rc<Fetch>>>,
    /// The lookup of its decompressed NAR in the cache, in `Cached`.
    lookup: RefCell<Option<Rc<Lookup>>>,
    info: RefCell<Option<NarInfo>>,
    /// Its files once unpacked: a tree whose root holds `base`.
    tree: RefCell<Option<Tree>>,
}

/// A closure asked for ([`Nix::closure`]): a store path and everything it
/// references.
pub struct Closure {
    nix: &'static Nix,
    top: String,
    /// True once its store paths were asked for.
    asked: Cell<bool>,
    /// Only from the cache: [`Nix::closure_from_cache`].
    cache_only: bool,
    state: Cell<Phase>,
}

/// Store paths from the binary cache.
pub struct Nix {
    downloads: &'static Downloads,
    paths: RefCell<Vec<Rc<StorePath>>>,
    closures: RefCell<Vec<&'static Closure>>,
}

impl Nix {
    /// A new store for `downloads`.
    pub(crate) fn create(downloads: &'static Downloads) -> &'static Nix {
        let nix: &'static Nix = Box::leak(Box::new(Nix {
            downloads,
            paths: RefCell::default(),
            closures: RefCell::default(),
        }));
        subsystem::register_subsystem(nix);
        nix
    }

    /// The store paths of `closures`, each with everything it references,
    /// as one read-only tree, at `/<hash>-<name>`, to mount at `/nix/store`
    /// where store paths name each other. It's a value: there once every
    /// closure is, so a program mounting it starts then, and holding
    /// nothing else (not another program's store paths). Cached as one:
    /// a run records its name, not each path it read.
    pub fn store_of(&'static self, closures: &[&'static Closure]) -> &'static dyn Var {
        assert!(!closures.is_empty(), "nix: store_of needs a closure");
        let mut tops: Vec<&str> = closures.iter().map(|c| &*c.top).collect();
        tops.sort();
        let identity: Rc<str> = Rc::from(tops.join("+"));
        Box::leak(Box::new(ClosureStore {
            closures: closures.to_vec(),
            named: Tree::empty().named(identity.clone()),
            identity,
            tree: OnceCell::new(),
        }))
    }

    /// The closure of `path` (`/nix/store/<hash>-<name>`), fetched when
    /// [`fetch`](Closure::fetch)ed or needed (a node the scheduler
    /// advances: a program that will run waits for it or mounts its tree),
    /// not if nothing needs it. Lives for the rest of the run.
    pub fn closure(&'static self, path: &str) -> &'static Closure {
        self.new_closure(path, false)
    }

    /// The closure of `path`, from the cache only, once something calls
    /// [`Closure::fetch`]: the fetcher's own, when a download needs it.
    /// xtask puts it there before boot ([`NixPrefetch`]); what's missing
    /// fails at once.
    pub(crate) fn closure_from_cache(&'static self, path: &str) -> &'static Closure {
        self.new_closure(path, true)
    }

    fn new_closure(&'static self, path: &str, cache_only: bool) -> &'static Closure {
        let base = path.strip_prefix("/nix/store/").unwrap_or(path);
        assert!(
            base.len() > 33 && base.as_bytes()[32] == b'-',
            "nix: not a store path: {path}"
        );
        let c: &'static Closure = Box::leak(Box::new(Closure {
            nix: self,
            top: base.into(),
            asked: Cell::new(false),
            cache_only,
            state: Cell::new(Phase::Info),
        }));
        self.closures.borrow_mut().push(c);
        c
    }

    /// The cache its downloads use.
    #[doc(hidden)]
    pub fn cache(&self) -> &'static Cache {
        self.downloads.cache()
    }

    /// Asks for store path `base` (`<hash>-<name>`), if not asked yet.
    fn want(&self, base: &str, cache_only: bool) {
        if self.paths.borrow().iter().any(|p| p.base == base) {
            return;
        }
        let url = format!("{CACHE_URL}/{}.narinfo", &base[..32]);
        let key = sha256(url.as_bytes());
        let fetch = self.file(
            &url,
            Hash::Checked {
                key,
                check: |d| NarInfo::parse(d).is_some_and(|i| i.signed()),
                what: "trusted signature",
            },
            cache_only,
        );
        self.paths.borrow_mut().push(Rc::new(StorePath {
            base: base.into(),
            cache_only,
            phase: Cell::new(Phase::Info),
            fetch: RefCell::new(Some(fetch)),
            lookup: RefCell::new(None),
            info: RefCell::new(None),
            tree: RefCell::new(None),
        }));
    }

    /// A file from the downloads, or only from their cache.
    fn file(&self, url: &str, hash: Hash, cache_only: bool) -> Rc<Fetch> {
        if cache_only {
            self.downloads.file_cached(url, hash)
        } else {
            self.downloads.file(url, hash)
        }
    }

    fn path(&self, base: &str) -> Option<Rc<StorePath>> {
        self.paths.borrow().iter().find(|p| p.base == base).cloned()
    }

    /// Moves store path `p` on. True if it did something.
    fn step(&self, p: &StorePath) -> bool {
        if p.phase.get() == Phase::Cached {
            return self.step_cached(p);
        }
        let fetch = p.fetch.borrow().clone();
        let Some(fetch) = fetch.filter(|f| f.done()) else {
            return false;
        };
        *p.fetch.borrow_mut() = None;
        match p.phase.get() {
            Phase::Info => {
                let info = fetch.take().and_then(|d| NarInfo::parse(&d));
                let Some(info) =
                    info.filter(|i| i.store_path.strip_prefix("/nix/store/") == Some(&p.base))
                else {
                    return self.fail(p, "no narinfo with a trusted signature for it");
                };
                let hash = match info.file_hash() {
                    Some(h) => h,
                    None => return self.fail(p, "its narinfo has no SHA-256 FileHash"),
                };
                if !matches!(info.compression.as_str(), "zstd" | "none") {
                    return self.fail(
                        p,
                        &format!(
                            "its NAR is compressed with {} (zstd and none are supported)",
                            info.compression
                        ),
                    );
                }
                for r in &info.references {
                    self.want(r, p.cache_only);
                }
                // Unpacked before, the NAR itself is in the cache, named by
                // its SHA-256 (the narinfo's NarHash, checked on reading).
                let cached = info.nar_hash().is_some();
                *p.info.borrow_mut() = Some(info); // its references: the closure check follows them
                if cached {
                    *p.lookup.borrow_mut() = Some(self.downloads.cache().lookup());
                    p.phase.set(Phase::Cached);
                    self.step_cached(p);
                    return true;
                }
                self.fetch_nar(p, hash);
            }
            Phase::Nar => {
                let Some(file) = fetch.take() else {
                    return self.fail(p, "its NAR couldn't be had");
                };
                let info = p.info.borrow();
                let info = info.as_ref().expect("nix: a narinfo");
                let nar = match info.compression.as_str() {
                    "none" => file,
                    _ => {
                        let mut out = alloc::vec![0u8; info.nar_size];
                        let mut d = Box::new(ruzstd::decoding::FrameDecoder::new());
                        match d.decode_all(&file, &mut out) {
                            Ok(n) if n == info.nar_size => out,
                            _ => {
                                return self.fail(p, "its NAR doesn't decompress to NarSize bytes");
                            }
                        }
                    }
                };
                if nar.len() != info.nar_size || Some(sha256(&nar)) != info.nar_hash() {
                    return self.fail(p, "its NAR doesn't match NarHash");
                }
                // Kept decompressed: the next boot skips the decompression.
                let hash = info.nar_hash().expect("checked above");
                let unpacked = self.unpack_nar(p, &nar);
                self.downloads
                    .cache()
                    .put(b"cas", hex(&hash).as_bytes(), nar);
                return unpacked;
            }
            Phase::Cached | Phase::Done | Phase::Failed => return false,
        }
        true
    }

    /// Once the host answered, unpacks store path `p`'s NAR from the cache,
    /// or fetches it if it isn't there. True if something happened.
    fn step_cached(&self, p: &StorePath) -> bool {
        let lookup = p.lookup.borrow().clone().expect("nix: a lookup");
        let info = p.info.borrow();
        let info = info.as_ref().expect("nix: a narinfo");
        let (Some(nar_hash), Some(file_hash)) = (info.nar_hash(), info.file_hash()) else {
            unreachable!("checked before")
        };
        let Poll::Ready(cached) =
            self.downloads
                .cache()
                .blob(&lookup, hex(&nar_hash).as_bytes(), info.nar_size as u64)
        else {
            return false;
        };
        *p.lookup.borrow_mut() = None;
        match cached.filter(|n| n.len() == info.nar_size) {
            Some(nar) => self.unpack_nar(p, &nar),
            None => {
                self.fetch_nar(p, file_hash);
                true
            }
        }
    }

    /// Asks for store path `p`'s NAR, its file's SHA-256 being `hash`.
    fn fetch_nar(&self, p: &StorePath, hash: [u8; 32]) {
        let info = p.info.borrow();
        let info = info.as_ref().expect("nix: a narinfo");
        let url = format!("{CACHE_URL}/{}", info.url);
        *p.fetch.borrow_mut() = Some(self.file(&url, Hash::Sha256(hash), p.cache_only));
        p.phase.set(Phase::Nar);
    }

    /// Unpacks store path `p`'s checked NAR into the store.
    fn unpack_nar(&self, p: &StorePath, nar: &[u8]) -> bool {
        let size = nar.len();
        match unpack(nar, &format!("/{}", p.base)) {
            Ok(tree) => *p.tree.borrow_mut() = Some(tree),
            Err(why) => return self.fail(p, &format!("its NAR is malformed: {why}")),
        }
        purebin_machine::klog!("nix: {} ({} KB)", p.base, size >> 10);
        p.phase.set(Phase::Done);
        true
    }

    fn fail(&self, p: &StorePath, why: &str) -> bool {
        purebin_machine::klog!("nix: {}: {why}", p.base);
        p.phase.set(Phase::Failed);
        true
    }

    /// The store paths closure `top` reaches, as far as they're known.
    fn members(&self, top: &str, out: &mut Vec<String>) {
        let mut todo = alloc::vec![String::from(top)];
        while let Some(base) = todo.pop() {
            if out.contains(&base) {
                continue;
            }
            if let Some(info) = self
                .path(&base)
                .and_then(|p| p.info.borrow().as_ref().map(|i| i.references.clone()))
            {
                todo.extend(info);
            }
            out.push(base);
        }
    }

    /// The closure's state: `Done` once every store path it reaches is
    /// here, `Failed` if one can't be had.
    fn closure_state(&self, top: &str) -> Phase {
        let mut members = Vec::new();
        self.members(top, &mut members);
        let mut state = Phase::Done;
        for base in &members {
            match self.path(base).map(|p| p.phase.get()) {
                None => return Phase::Info,
                Some(Phase::Failed) => return Phase::Failed,
                Some(Phase::Done) => {}
                Some(other) => state = other,
            }
        }
        state
    }
}

impl Closure {
    /// Asks for its store paths, once. Demanding it does too.
    pub fn fetch(&self) {
        if !self.asked.replace(true) {
            self.nix.want(&self.top, self.cache_only);
        }
    }

    /// True if one of its store paths can't be had (logged).
    pub fn failed(&self) -> bool {
        self.state.get() == Phase::Failed
    }

    /// Its store paths as a tree to mount at `/nix/store`. For several
    /// closures, [`Nix::store_of`].
    pub fn store(&'static self) -> &'static dyn Var {
        self.nix.store_of(&[self])
    }

    /// The full path of file `path` (`bin/hello`) of the top store path,
    /// for a tool's binary (`purebin_run::Tool::new`, with its
    /// [`store`](Self::store) mounted at `/nix/store`).
    pub fn file(&self, path: &str) -> &'static str {
        purebin_machine::leak_str(
            format!("/nix/store/{}/{}", self.top, path.trim_start_matches('/')).as_bytes(),
        )
    }

    /// The directory `path` (`lib/node_modules/npm`) of the top store path
    /// as a tree of its own, to mount where a program expects it: named by
    /// the store path and `path`, empty until the closure is here.
    pub fn tree(&'static self, path: &str) -> &'static dyn Var {
        let prefix: Rc<str> = Rc::from(format!("{}/{}", self.top, path.trim_matches('/')));
        Box::leak(Box::new(StoreDir {
            closure: self,
            named: Tree::empty().named(prefix.clone()),
            prefix,
            tree: OnceCell::new(),
        }))
    }
}

/// Ready once every store path it reaches is here. A program mounting its
/// [`store`](Closure::store) or a [`tree`](Closure::tree) of it needs it.
impl Node for Closure {
    fn ready(&self) -> bool {
        self.state.get() == Phase::Done
    }
    /// A store path can't be had: a failure starts here.
    fn failed(&self) -> bool {
        Closure::failed(self)
    }
    fn why_failed(&self, report: &mut dyn FnMut(fmt::Arguments<'_>)) {
        if Closure::failed(self) {
            report(format_args!(
                "nix: a store path of {} couldn't be had",
                self.top
            ));
        }
    }
    /// Fetches it. The store does the work in `Nix`'s idle while the
    /// closure waits for the downloads.
    fn advance(&self) -> Step {
        self.fetch();
        if self.failed() {
            Step::Waits
        } else {
            Step::WaitsOutside
        }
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
                    purebin_machine::klog!(
                        "nix: the closure of {} can't be had: what needs it doesn't start",
                        c.top
                    );
                    c.state.set(Phase::Failed);
                    did = true;
                }
                _ => {}
            }
        }
        did
    }
}

/// A directory of a closure's top store path as a tree
/// ([`Closure::tree`]), once the closure is here.
struct StoreDir {
    closure: &'static Closure,
    /// `<hash>-<name>/<dir>`. It's also its trees' name, as its paths
    /// don't name the store path.
    prefix: Rc<str>,
    /// Its tree until the closure is here: empty, named.
    named: Tree,
    tree: OnceCell<Tree>,
}

impl Node for StoreDir {
    fn ready(&self) -> bool {
        self.closure.ready()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.closure);
    }
}

impl Var for StoreDir {
    fn tree(&self) -> Tree {
        if !self.ready() {
            return self.named.clone();
        }
        self.tree
            .get_or_init(|| {
                let top = self
                    .closure
                    .nix
                    .path(&self.closure.top)
                    .and_then(|p| p.tree.borrow().clone());
                top.filter(|t| t.contains(&self.prefix))
                    .map_or_else(Tree::empty, |t| t.at(&self.prefix))
                    .named(self.prefix.clone())
            })
            .clone()
    }
    /// Cached as one, by its name ([`ClosureStore::as_one`]).
    fn as_one(&self) -> bool {
        true
    }
}

/// Closures' store paths as one tree ([`Nix::store_of`]) of each store
/// path's tree, shared. Made once they're all here.
struct ClosureStore {
    closures: Vec<&'static Closure>,
    /// Its trees' name: the closures' top store paths, sorted, joined by
    /// `+`.
    identity: Rc<str>,
    /// Its tree until the closures are here: empty, named.
    named: Tree,
    tree: OnceCell<Tree>,
}

impl Node for ClosureStore {
    fn ready(&self) -> bool {
        self.closures.iter().all(|c| c.ready())
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for c in &self.closures {
            each(*c);
        }
    }
}

impl Var for ClosureStore {
    fn tree(&self) -> Tree {
        if !self.ready() {
            return self.named.clone();
        }
        self.tree
            .get_or_init(|| {
                let mut members = Vec::new();
                for c in &self.closures {
                    c.nix.members(&c.top, &mut members);
                }
                let mut b = TreeBuilder::new();
                for base in &members {
                    if let Some(t) = self.closures[0]
                        .nix
                        .path(base)
                        .and_then(|p| p.tree.borrow().clone())
                    {
                        b.merge(&t);
                    }
                }
                b.finish().named(self.identity.clone())
            })
            .clone()
    }
    /// Cached as one (`purebin_posix::fs::cache_as_one`): a run that
    /// reads any of it records its name, one line, instead of each path
    /// it read (hundreds for Node: its loader and libraries). Nothing is
    /// lost, as a store never changes under its name: what as one costs
    /// elsewhere, a miss on any change, read or not, can't happen.
    fn as_one(&self) -> bool {
        true
    }
}

/// A narinfo's fields.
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
        let text = str::from_utf8(data).ok()?;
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
            references: f
                .get("References")
                .copied()
                .unwrap_or("")
                .split(' ')
                .filter(|r| !r.is_empty())
                .map(String::from)
                .collect(),
            sigs,
        })
    }

    /// True if a trusted key signed its fingerprint.
    fn signed(&self) -> bool {
        let refs: Vec<String> = self
            .references
            .iter()
            .map(|r| format!("/nix/store/{r}"))
            .collect();
        let fingerprint = format!(
            "1;{};{};{};{}",
            self.store_path,
            self.nar_hash,
            self.nar_size,
            refs.join(",")
        );
        self.sigs.iter().any(|sig| {
            let Some((name, sig)) = sig.split_once(':') else {
                return false;
            };
            let Some(&(_, key)) = TRUSTED.iter().find(|(n, _)| *n == name) else {
                return false;
            };
            let (Some(key), Some(sig)) = (base64(key), base64(sig)) else {
                return false;
            };
            let (Ok(key), Ok(sig)) = (
                ed25519_compact::PublicKey::from_slice(&key),
                ed25519_compact::Signature::from_slice(&sig),
            ) else {
                return false;
            };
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

/// Unpacks a NAR (Nix's archive format) into a tree, at `at`. Its root is
/// the store path itself: a directory, a file or a link.
///
/// File contents are copied once into one block of frames ([`Bytes`]),
/// laid out so that every ELF file (binary, shared library) starts on a
/// page: the ELF loader and `mmap` map its pages in place, one copy shared
/// by every program, as Linux's page cache does. Other files are packed.
/// Each file holds its part of the block; the block goes with the last
/// tree holding one. The NAR isn't kept: its RAM goes back to the heap for
/// the next one.
fn unpack(nar: &[u8], at: &str) -> Result<Tree, &'static str> {
    let mut entries = Vec::new();
    {
        let mut r = NarReader {
            nar,
            pos: 0,
            entries: &mut entries,
        };
        r.expect(b"nix-archive-1")?;
        r.node(at)?;
    }
    let parts: Vec<&[u8]> = entries
        .iter()
        .filter_map(|e| {
            if let Entry::File { data, .. } = e {
                Some(&nar[data.clone()])
            } else {
                None
            }
        })
        .collect();
    let mut files = Bytes::pack(&parts)
        .ok_or("out of memory for its contents")?
        .into_iter();
    drop(parts);
    let mut tree = TreeBuilder::new();
    for e in entries {
        match e {
            Entry::Dir(at) => tree.dir(&at),
            Entry::File { at, .. } => tree.file_bytes(&at, files.next().expect("a part per file")),
            Entry::Symlink(at, target) => tree.symlink(&at, &target),
        }
    }
    Ok(tree.finish())
}

/// A NAR entry, in order: a directory before what's in it.
enum Entry {
    Dir(String),
    /// `data` is where its contents are in the NAR.
    File {
        at: String,
        data: Range<usize>,
    },
    Symlink(String, Vec<u8>),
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
    fn range(&mut self) -> Result<Range<usize>, &'static str> {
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
        if self.string()? == want {
            Ok(())
        } else {
            Err("unexpected token")
        }
    }

    /// `( type ... )` at path `at`.
    fn node(&mut self, at: &str) -> Result<(), &'static str> {
        self.expect(b"(")?;
        self.expect(b"type")?;
        match self.string()? {
            b"regular" => {
                let mut tok = self.string()?;
                if tok == b"executable" {
                    // Not kept: files have no `x` bit.
                    self.expect(b"")?;
                    tok = self.string()?;
                }
                if tok != b"contents" {
                    return Err("a file without contents");
                }
                let data = self.range()?;
                self.entries.push(Entry::File {
                    at: String::from(at),
                    data,
                });
            }
            b"symlink" => {
                self.expect(b"target")?;
                let target = self.string()?;
                self.entries
                    .push(Entry::Symlink(String::from(at), target.to_vec()));
            }
            b"directory" => {
                self.entries.push(Entry::Dir(String::from(at)));
                loop {
                    match self.string()? {
                        b")" => break,
                        b"entry" => {
                            self.expect(b"(")?;
                            self.expect(b"name")?;
                            let name = self.string()?;
                            if name.is_empty()
                                || name == b"."
                                || name == b".."
                                || name.contains(&b'/')
                            {
                                return Err("a bad entry name");
                            }
                            self.expect(b"node")?;
                            self.node(&format!(
                                "{at}/{}",
                                str::from_utf8(name).map_err(|_| "a name that isn't UTF-8")?
                            ))?;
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
