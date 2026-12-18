//! [`Tree`]: an immutable tree of files, directories and links, as a
//! value. Nothing changes a tree: an update returns a new one that shares
//! every directory and file it didn't touch, so a clone is O(1) and an
//! update O(depth).
//!
//! ```ignore
//! let t1 = purebin_posix::fs::Tree::empty().file("/src/a.txt", b"alpha\n");
//! let t2 = t1.file("/src/b.txt", b"beta\n");   // t1 is as it was
//! assert!(t1.hash() != t2.hash());
//! files.mount("/data", t2);                     // an input of a program
//! ```
//!
//! A tree's [`hash`](Tree::hash) is a SHA-256 over its contents. It's a
//! Merkle tree: each directory's hash is over its sorted entries. Hashes
//! are computed when first asked for and kept in each node. Equal
//! contents give an equal hash, however they were built.
//!
//! A tree is a directory, a file or a symbolic link, by what its root
//! holds. [`at`](Tree::at) gives the tree at a path of another, whatever
//! is there; where nothing is, it's an empty directory, and the kernel's
//! log says so. [`Tree::empty`] and the updates make directories.
//!
//! Every tree knows its [`identity`](Tree::identity) from the start,
//! which says what it holds: its hash, or for a *named* tree
//! ([`Tree::named`]) its name, and the name and the path for the tree at
//! a path of it. An [`overlay`](Tree::overlay)'s is made of its layers'
//! identities, and that of the tree at a path of one of the overlay's and
//! the path. The kind of tree alone decides which it is, not whether its
//! contents are here, so it's the same whether the runs behind it executed
//! or hit. Read tracking records a named tree
//! by its identity alone ([`Reads`](super::Reads)). Several identities for
//! the same contents only cost a cache miss.
//!
//! A whole tree may come later ([`Tree::stored`]), e.g. a run's output the
//! action cache has by its hash: what brings it is a shared future of a
//! tree ([`Fetch`]), asked for on the first look ([`here`](Tree::here)).
//! Once it came, every directory in it is here. A syscall whose path leads
//! into it waits for it ([`FileSystem::lookup`]). What is made of such a
//! tree needs nothing of its own to come later: an overlay awaits its
//! layers, and the tree at a path of one awaits that one. The tree at a
//! path of a stored tree exists once its hash is known, which its store may
//! know without the contents ([`Tree::part`]). A run waits for its inputs
//! to be here before it decides.
//!
//! A file may be here only by its hash and size, its bytes fetched when a
//! program opens it ([`Fetch`]), e.g. in a tree read from the action
//! cache. Its hash is the same as if its bytes were here, and opening it
//! waits for them ([`FileSystem::fetch`]). The file's [`Fetch`], a
//! shared future, keeps the bytes once they came.
//!
//! File contents are [`Bytes`]: embedded, or frames shared with whoever
//! else holds them (the layer a run wrote them in, a program mapping
//! them), freed with the last holder. A tree is looked at through a view
//! ([`Tree::view`], a [`TreeFs`]). A variable makes one per tree it shows
//! and frees it once the next is shown and the kernel is idle.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{OnceCell, RefCell};
use core::task::{Poll, ready};

use futures_util::future::{self, FutureExt, LocalBoxFuture, Shared, TryFutureExt};

use purebin_machine::hash::{Sha256, sha256};
use purebin_machine::syscall::Errno;
use purebin_machine::{Bytes, clock};

use super::{Access, DT_DIR, DT_LNK, DT_REG, FileSystem, Miss, Path, join, put_listing};
use crate::fd::{OpenFile, S_IFDIR, S_IFLNK, S_IFREG, Stat, copy_at};

/// An immutable tree of files, directories and links, as a value.
#[derive(Clone)]
pub struct Tree {
    root: Root,
    id: Id,
}

/// What a tree holds.
#[derive(Clone)]
enum Root {
    Here(Entry),
    /// What the tree it brings holds, once that comes.
    Fetched(Fetch<Tree>),
}

impl Root {
    /// What `entry` gives, asked for when something looks.
    fn later(entry: impl Future<Output = Result<Entry, Lost>> + 'static) -> Root {
        Root::Fetched(entry.map_ok(Tree::holding).boxed_local().shared())
    }

    /// It, if here; asked for if not.
    fn look(&self) -> Poll<Result<Entry, Lost>> {
        match self {
            Root::Here(e) => Poll::Ready(Ok(e.clone())),
            Root::Fetched(f) => match f.peek().cloned().or_else(|| f.clone().now_or_never()) {
                None => Poll::Pending,
                Some(t) => t?.root.look(),
            },
        }
    }

    /// It, if it came. Asks for nothing.
    fn came(&self) -> Option<Entry> {
        match self {
            Root::Here(e) => Some(e.clone()),
            Root::Fetched(f) => f.peek()?.as_ref().ok()?.root.came(),
        }
    }

    /// True if it came or can't be had. Asks for nothing.
    fn settled(&self) -> bool {
        match self {
            Root::Here(_) => true,
            Root::Fetched(f) => match f.peek() {
                None => false,
                Some(t) => t.as_ref().map_or(true, |t| t.root.settled()),
            },
        }
    }

    async fn get(self) -> Result<Entry, Lost> {
        let mut root = self;
        loop {
            match root {
                Root::Here(e) => return Ok(e),
                Root::Fetched(f) => root = f.await?.root,
            }
        }
    }
}

/// What gives the trees at the paths (normalized) of a stored tree, each
/// once its hash is known ([`Tree::stored_in_parts`]).
type Parts = dyn Fn(&[u8]) -> Fetch<Tree>;

struct Stored {
    hash: [u8; 32],
    parts: Option<Box<Parts>>,
}

#[derive(Clone)]
enum Id {
    /// Its hash, over what it holds.
    Merkle,
    /// Its hash, known before what it holds.
    Stored(Rc<Stored>),
    Named(Rc<Named>),
    /// The layers an [`overlay`](Tree::overlay) put together.
    Overlay(Rc<Overlay>),
    /// The tree at a path of an overlay.
    Folder(Rc<Folder>),
}

struct Named {
    name: Rc<[u8]>,
    /// The named tree's [`hash`](Tree::hash), once computed.
    hash: OnceCell<[u8; 32]>,
}

impl Named {
    fn id(name: Rc<[u8]>) -> Id {
        Id::Named(Rc::new(Named {
            name,
            hash: OnceCell::new(),
        }))
    }

    fn hash(&self) -> [u8; 32] {
        *self.hash.get_or_init(|| {
            let mut h = Sha256::new();
            h.update(b"named\0");
            h.update(&self.name);
            h.finish()
        })
    }
}

struct Overlay {
    /// Bottom first; none is an overlay itself.
    layers: Rc<[Tree]>,
    identity: OnceCell<[u8; 32]>,
}

struct Folder {
    overlay: Tree,
    /// Normalized, not empty.
    path: Rc<[u8]>,
    identity: OnceCell<[u8; 32]>,
}

#[derive(Default)]
struct Dir {
    /// Its names and what each is.
    entries: BTreeMap<Rc<[u8]>, Entry>,
    hash: OnceCell<[u8; 32]>,
}

struct File {
    contents: Contents,
    size: usize,
    /// Its bytes' SHA-256: known from the start for a fetched file, else
    /// once computed.
    sha: OnceCell<[u8; 32]>,
    hash: OnceCell<[u8; 32]>,
}

/// A file's bytes.
enum Contents {
    Here(Bytes),
    /// The future keeps them once they came.
    Fetched(Fetch),
}

impl Contents {
    /// Them, if here; asked for if not. There's no other way to them, so
    /// nothing can take contents that aren't here yet for empty ones.
    fn here(&self) -> Poll<Result<&Bytes, Lost>> {
        let fetch = match self {
            Contents::Here(t) => return Poll::Ready(Ok(t)),
            Contents::Fetched(f) => f,
        };
        if fetch.peek().is_none() {
            let _ = fetch.clone().now_or_never();
        }
        match fetch.peek() {
            None => Poll::Pending,
            Some(t) => Poll::Ready(t.as_ref().map_err(|&l| l)),
        }
    }

    /// What to wait for until they're here ([`FileSystem::fetch`]).
    fn coming(&self) -> Option<Coming> {
        match self {
            Contents::Fetched(f) if !matches!(f.peek(), Some(Ok(_))) => {
                Some(f.clone().map_ok(drop).boxed_local())
            }
            _ => None,
        }
    }
}

/// Where a file's bytes come from when a tree has it only by hash and
/// size ([`TreeBuilder::file_fetched`]), as the action cache's trees do:
/// a future of them, made once per file and shared: an `async` block, or
/// a `poll_fn` over a source many files share (a blob of several), as
/// `bytes.boxed_local().shared()` (`futures_util::FutureExt`). Every
/// program that opens the file awaits a clone, the bytes are asked for
/// once (on the first poll), and once they came every clone has them.
/// Whole trees ([`Tree::stored`]) come the same way.
pub type Fetch<T = Bytes> = Shared<LocalBoxFuture<'static, Result<T, Lost>>>;

/// Ready once a file's bytes or a whole tree is here
/// ([`FileSystem::fetch`]).
pub type Coming = LocalBoxFuture<'static, Result<(), Lost>>;

/// Fetched contents can't be had, for whatever reason (gone from
/// the store, or a read that failed), nor made again. A run's output says
/// it only once its run has executed again and made something else, or
/// can't execute. The run that needed them stops without a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lost;

impl Dir {
    fn of(entries: BTreeMap<Rc<[u8]>, Entry>) -> Dir {
        Dir {
            entries,
            hash: OnceCell::new(),
        }
    }
}

impl File {
    fn of(bytes: Bytes) -> File {
        File {
            size: bytes.len(),
            contents: Contents::Here(bytes),
            sha: OnceCell::new(),
            hash: OnceCell::new(),
        }
    }

    fn fetched(size: usize, sha: [u8; 32], fetch: Fetch) -> File {
        File {
            size,
            contents: Contents::Fetched(fetch),
            sha: OnceCell::from(sha),
            hash: OnceCell::new(),
        }
    }

    /// Its bytes, if here ([`Contents::here`]).
    fn here(&self) -> Option<Bytes> {
        match self.contents.here() {
            Poll::Ready(Ok(b)) => Some(b.clone()),
            _ => None,
        }
    }

    fn sha(&self) -> [u8; 32] {
        *self.sha.get_or_init(|| match &self.contents {
            Contents::Here(b) => sha256(b),
            Contents::Fetched(_) => unreachable!("a fetched file has its SHA-256"),
        })
    }
}

/// An entry of a tree as a run's reads see it ([`Tree::found`]).
pub(super) struct Found(Entry);

impl Found {
    /// Mode and size, as a view's `stat` gives them.
    pub(super) fn mode_size(&self) -> (u32, i64) {
        let (mode, size) = match &self.0 {
            Entry::Dir(_) => (S_IFDIR | 0o755, 4096),
            Entry::File(f) => (S_IFREG | 0o755, f.size),
            Entry::Link(target) => (S_IFLNK | 0o777, target.len()),
        };
        (mode, size as i64)
    }

    /// A file's SHA-256, or a directory's names (`reads::listing_hash`).
    pub(super) fn contents(&self) -> Option<[u8; 32]> {
        match &self.0 {
            Entry::File(f) => Some(f.sha()),
            Entry::Dir(d) => Some(super::reads::listing_hash(
                d.entries.keys().map(|n| &n[..]),
            )),
            Entry::Link(_) => None,
        }
    }

    pub(super) fn link(&self) -> Option<Rc<[u8]>> {
        match &self.0 {
            Entry::Link(t) => Some(t.clone()),
            _ => None,
        }
    }
}

#[derive(Clone)]
enum Entry {
    Dir(Rc<Dir>),
    File(Rc<File>),
    Link(Rc<[u8]>),
}

/// What is at a path of a [`Tree`] ([`Tree::get`], [`Tree::items`]).
pub enum Item {
    Dir,
    /// A file; `None` if its bytes aren't here yet ([`Fetch`]: a tree from
    /// the action cache) or can't be had. They're asked for, but unlike a
    /// program's open, a look at a tree can't wait for them
    /// ([`Tree::whole`]).
    File { bytes: Option<Bytes> },
    Link(Rc<[u8]>),
}

impl Entry {
    /// [`Tree::whole`] of what is here.
    fn whole(&self) -> Poll<Result<(), Lost>> {
        let dir = match self {
            Entry::Dir(d) => &d.entries,
            Entry::File(f) => return f.contents.here().map_ok(drop),
            Entry::Link(_) => return Poll::Ready(Ok(())),
        };
        // Each is asked, so that all are under way at once.
        let mut all = Poll::Ready(Ok(()));
        for e in dir.values() {
            match e.whole() {
                Poll::Ready(Ok(())) => {}
                Poll::Ready(Err(Lost)) => return Poll::Ready(Err(Lost)),
                Poll::Pending => all = Poll::Pending,
            }
        }
        all
    }

    /// What it is, its bytes if a file's are here.
    fn item(&self) -> Item {
        match self {
            Entry::Dir(_) => Item::Dir,
            Entry::File(f) => Item::File { bytes: f.here() },
            Entry::Link(t) => Item::Link(t.clone()),
        }
    }

    fn hash(&self) -> [u8; 32] {
        match self {
            Entry::Dir(d) => d.hash(),
            Entry::File(f) => *f.hash.get_or_init(|| {
                let mut h = Sha256::new();
                h.update(b"f\0");
                h.update(&f.sha());
                h.finish()
            }),
            Entry::Link(t) => {
                let mut h = Sha256::new();
                h.update(b"l\0");
                h.update(t);
                h.finish()
            }
        }
    }

    /// Its hash if known without reading or hashing anything: a
    /// directory's once computed or listed, a fetched file's, a link's.
    fn known_hash(&self) -> Option<[u8; 32]> {
        match self {
            Entry::Dir(d) => d.hash.get().copied(),
            Entry::File(f) if f.sha.get().is_none() => None,
            _ => Some(self.hash()),
        }
    }

    /// True if it is `other`, or holds the same by known hashes.
    fn identical(&self, other: &Entry) -> bool {
        self.same(other)
            || self
                .known_hash()
                .is_some_and(|h| other.known_hash() == Some(h))
    }

    fn same(&self, other: &Entry) -> bool {
        match (self, other) {
            (Entry::Dir(a), Entry::Dir(b)) => Rc::ptr_eq(a, b),
            (Entry::File(a), Entry::File(b)) => Rc::ptr_eq(a, b),
            (Entry::Link(a), Entry::Link(b)) => Rc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Dir {
    fn get(&self, name: &Rc<[u8]>) -> Option<Entry> {
        self.entries.get(name).cloned()
    }

    fn hash(&self) -> [u8; 32] {
        *self.hash.get_or_init(|| {
            let mut h = Sha256::new();
            h.update(b"d\0");
            for (name, e) in &self.entries {
                h.update(name);
                h.update(b"\0");
                h.update(&e.hash());
            }
            h.finish()
        })
    }
}

/// `entries` (bottom first, at least one) overlaid: the topmost file or
/// link wins, and hides what's below it; the directories above it are
/// overlaid name by name. An entry only one of them has is shared. Goes
/// as deep as the directories, however many entries there are.
fn merge(mut entries: Vec<Entry>) -> Entry {
    let start = entries
        .iter()
        .rposition(|e| !matches!(e, Entry::Dir(_)))
        .map_or(0, |i| i + 1);
    if entries.len() - start <= 1 {
        return entries.pop().expect("something to overlay");
    }
    let mut by_name: BTreeMap<Rc<[u8]>, Vec<Entry>> = BTreeMap::new();
    for d in &entries[start..] {
        let Entry::Dir(d) = d else { unreachable!() };
        for (name, e) in &d.entries {
            by_name.entry(name.clone()).or_default().push(e.clone());
        }
    }
    let mut merged = BTreeMap::new();
    for (name, mut es) in by_name {
        let e = match es.len() {
            1 => es.remove(0),
            _ => merge(es),
        };
        merged.insert(name, e);
    }
    Entry::Dir(Rc::new(Dir::of(merged)))
}

/// What is at `path` (normalized) of what `root` holds; where nothing is,
/// an empty directory, and the log says so. `name`: the tree's, if it has
/// one.
fn cut(root: Entry, path: &[u8], name: Option<&[u8]>) -> Entry {
    let mut cur = Some(root.clone());
    for name in components(path) {
        cur = match cur {
            Some(Entry::Dir(d)) => d.get(&name),
            _ => None,
        };
    }
    if let Some(e) = cur {
        return e;
    }
    // An empty tree says nothing about the path: it's a variable's that
    // isn't ready, or of a run that wrote nothing.
    let empty = match &root {
        Entry::Dir(d) => d.entries.is_empty(),
        _ => false,
    };
    if !empty {
        purebin_machine::klog!(
            "tree: nothing at /{} of {}: an empty directory instead",
            String::from_utf8_lossy(path),
            String::from_utf8_lossy(name.unwrap_or(b"a tree"))
        );
    }
    Entry::Dir(Rc::new(Dir::default()))
}

/// `path`'s components, normalized. Panics on a bad path: it's a
/// harness's.
fn components(path: &[u8]) -> Vec<Rc<[u8]>> {
    let p = Path::parse(path).unwrap_or_else(|_| panic!("tree: path too long"));
    p.as_bytes()
        .split(|&b| b == b'/')
        .filter(|c| !c.is_empty())
        .map(Rc::from)
        .collect()
}

/// `dir` with `entry` at `path`, or without it for `None`. Directories
/// are made as needed; those along the path are new, everything else is
/// shared.
fn put(dir: &Dir, path: &[Rc<[u8]>], entry: Option<Entry>) -> Dir {
    let mut entries = dir.entries.clone();
    match path {
        [] => unreachable!("tree: the root itself"),
        [name] => match entry {
            Some(e) => drop(entries.insert(name.clone(), e)),
            None => drop(entries.remove(name)),
        },
        [name, rest @ ..] => {
            let empty = Dir::default();
            let sub = match entries.get(name) {
                Some(Entry::Dir(d)) => put(d, rest, entry),
                _ if entry.is_none() => return Dir::of(entries), // nothing to remove
                _ => put(&empty, rest, entry),
            };
            entries.insert(name.clone(), Entry::Dir(Rc::new(sub)));
        }
    }
    Dir::of(entries)
}

impl Tree {
    /// An empty directory.
    pub fn empty() -> Tree {
        Tree::of(Rc::new(Dir::default()))
    }

    fn of(root: Rc<Dir>) -> Tree {
        Tree::holding(Entry::Dir(root))
    }

    fn holding(root: Entry) -> Tree {
        Tree {
            root: Root::Here(root),
            id: Id::Merkle,
        }
    }

    /// The tree whose hash is `hash`, what it holds brought by `contents`
    /// when something looks ([`here`](Self::here)). E.g. a run's output the
    /// action cache has stored.
    pub fn stored(hash: [u8; 32], contents: Fetch<Tree>) -> Tree {
        Tree {
            root: Root::Fetched(contents),
            id: Id::Stored(Rc::new(Stored { hash, parts: None })),
        }
    }

    /// [`stored`](Self::stored), in a store that may know the tree at a path
    /// of it without its contents: `part` gives that one once its hash is
    /// known, what it holds still to come ([`part`](Self::part)).
    pub fn stored_in_parts(
        hash: [u8; 32],
        contents: Fetch<Tree>,
        part: impl Fn(&[u8]) -> Fetch<Tree> + 'static,
    ) -> Tree {
        let parts: Option<Box<Parts>> = Some(Box::new(part));
        Tree {
            root: Root::Fetched(contents),
            id: Id::Stored(Rc::new(Stored { hash, parts })),
        }
    }

    /// The tree named `name` ([`named`](Self::named)), what it holds brought
    /// by `contents` when something looks. E.g. a store path, once it's
    /// fetched.
    pub fn to_come(
        name: impl AsRef<[u8]>,
        contents: impl Future<Output = Result<Tree, Lost>> + 'static,
    ) -> Tree {
        Tree {
            root: Root::Fetched(contents.boxed_local().shared()),
            id: Named::id(Rc::from(name.as_ref())),
        }
    }

    /// Ready once its contents are here (or [`Lost`]), asked for if they
    /// aren't. Until then it has none to look at.
    pub fn here(&self) -> Poll<Result<(), Lost>> {
        self.root().map_ok(drop)
    }

    /// True if its contents came. Asks for nothing;
    /// [`here`](Self::here) asks.
    pub fn is_here(&self) -> bool {
        self.root.came().is_some()
    }

    /// True if its contents came or can't be had: nothing to wait for. Asks
    /// for nothing.
    #[doc(hidden)]
    pub fn settled(&self) -> bool {
        self.root.settled()
    }

    /// What it holds, asked for if it isn't here.
    fn root(&self) -> Poll<Result<Entry, Lost>> {
        self.root.look()
    }

    /// What it holds, as 32 bytes, known from the start, without its
    /// contents: to compare it or look it up by. By the kind of tree alone,
    /// whether its contents are here or not:
    ///
    /// - A named tree's is a SHA-256 over its name.
    /// - An overlay's is one over its layers' identities in order, the same
    ///   however they were grouped.
    /// - That of the tree at a path of an overlay is one over the overlay's
    ///   identity and the path. It's another one when the overlay changed
    ///   elsewhere.
    /// - Any other tree's is its [`hash`](Self::hash).
    ///
    /// Each kind hashes a prefix of its own first, so trees of two kinds
    /// never have the same.
    pub fn identity(&self) -> [u8; 32] {
        match &self.id {
            Id::Merkle | Id::Stored(_) | Id::Named(_) => self.hash(),
            Id::Overlay(o) => *o.identity.get_or_init(|| {
                let mut h = Sha256::new();
                h.update(b"o\0");
                for l in o.layers.iter() {
                    h.update(&l.identity());
                }
                h.finish()
            }),
            Id::Folder(f) => *f.identity.get_or_init(|| {
                let mut h = Sha256::new();
                h.update(b"at\0");
                h.update(&f.overlay.identity());
                h.update(&f.path);
                h.finish()
            }),
        }
    }

    /// Its root directory; an empty one if it's a file or a link, which is
    /// where an update starts. Panics, naming `what` was asked, if its
    /// contents aren't here yet: an update or a listing of them would
    /// silently start from an empty tree (a harness bug:
    /// [`here`](Self::here) first).
    fn root_dir(&self, what: core::fmt::Arguments<'_>) -> Rc<Dir> {
        match self.root() {
            Poll::Ready(Ok(Entry::Dir(d))) => d,
            Poll::Ready(Ok(_)) => Rc::new(Dir::default()),
            _ => panic!("tree: {what} on a tree whose contents aren't here yet"),
        }
    }

    /// This tree, named `name`. It's identified by the name
    /// ([`identity`](Self::identity)), and the tree at a path of it
    /// ([`at`](Self::at)) by the name and the path, not by their contents,
    /// which needn't be here yet. For contents a name already says: a
    /// store path's (`/nix/store/<hash>-<name>`). An update makes an
    /// unnamed tree.
    pub fn named(self, name: impl AsRef<[u8]>) -> Tree {
        Tree {
            root: self.root,
            id: Named::id(Rc::from(name.as_ref())),
        }
    }

    /// Its name, if it's [`named`](Self::named).
    pub fn name(&self) -> Option<&Rc<[u8]>> {
        match &self.id {
            Id::Named(n) => Some(&n.name),
            _ => None,
        }
    }

    /// The tree at `path` of it, whatever is there; where nothing is, an
    /// empty directory. The kernel's log says so, as the path may be a
    /// mistake, unless the whole tree is empty. `path` is relative to its
    /// root or absolute; `""` is itself. The result is shared, not copied,
    /// and links aren't followed.
    ///
    /// Of a named tree, it's named by the name and the path
    /// (`<name>/<path>`), and of an overlay, it's identified by the overlay
    /// and the path: both whether its contents are here or not. Of any
    /// other, it's identified by its hash. Panics if the contents, which
    /// say it, aren't here yet: [`part`](Self::part) asks.
    pub fn at(&self, path: impl AsRef<[u8]>) -> Tree {
        let path = path.as_ref();
        self.known_at(path).unwrap_or_else(|| {
            let path = String::from_utf8_lossy(path);
            panic!("tree: {path} of a tree whose contents aren't here yet")
        })
    }

    /// [`at`](Self::at), if the identity of what is there is known: for a
    /// tree identified by its hash, once it's here. Doesn't ask for it.
    pub(super) fn known_at(&self, path: &[u8]) -> Option<Tree> {
        let path = Path::parse(path).unwrap_or_else(|_| panic!("tree: path too long"));
        let p = path.as_bytes();
        if p.is_empty() {
            return Some(self.clone());
        }
        let came = self.root.came();
        let id = match &self.id {
            Id::Folder(f) => return f.overlay.known_at(&join(&f.path, p)),
            Id::Merkle | Id::Stored(_) if came.is_none() => return None,
            Id::Merkle | Id::Stored(_) => Id::Merkle,
            Id::Named(n) => Named::id(Rc::from([&n.name[..], b"/", p].concat())),
            Id::Overlay(_) => Id::Folder(Rc::new(Folder {
                overlay: self.clone(),
                path: Rc::from(p),
                identity: OnceCell::new(),
            })),
        };
        let root = match came {
            Some(root) => Root::Here(cut(root, p, self.name().map(|n| &**n))),
            None => Root::later(self.cut(p)),
        };
        Some(Tree { root, id })
    }

    /// What is at `path` (normalized) of it, waited for ([`cut`]).
    fn cut(&self, path: &[u8]) -> impl Future<Output = Result<Entry, Lost>> + use<> {
        let (root, path, name) = (self.root.clone(), path.to_vec(), self.name().cloned());
        async move { Ok(cut(root.get().await?, &path, name.as_deref())) }
    }

    /// [`at`](Self::at) of any tree, once the identity of what is there is
    /// known. Only a tree identified by its hash may have to wait for that,
    /// for its contents or for its store, which may know the part's hash
    /// without them ([`stored_in_parts`](Self::stored_in_parts)). What the
    /// part holds may still be to come.
    pub fn part(&self, path: impl AsRef<[u8]>) -> Fetch<Tree> {
        let parsed = Path::parse(path.as_ref()).unwrap_or_else(|_| panic!("tree: path too long"));
        let p = parsed.as_bytes();
        if let Some(t) = self.known_at(p) {
            return future::ready(Ok(t)).boxed_local().shared();
        }
        match &self.id {
            Id::Stored(s) if let Some(part) = &s.parts && !self.is_here() => part(p),
            _ => self.cut(p).map_ok(Tree::holding).boxed_local().shared(),
        }
    }

    fn with(&self, path: &[u8], entry: Option<Entry>) -> Tree {
        let parts = components(path);
        let path = String::from_utf8_lossy(path);
        assert!(!parts.is_empty(), "tree: {path} is the root");
        Tree::of(Rc::new(put(
            &self.root_dir(format_args!("an update of {path}")),
            &parts,
            entry,
        )))
    }

    /// This tree with a file at `path` holding `bytes`. Directories on the
    /// way are made. An update of a file or a link starts from an
    /// empty directory. Every update (`file`, `dir`, `symlink`, `remove`)
    /// panics on a tree whose contents aren't here yet ([`here`](Self::here)).
    pub fn file(&self, path: impl AsRef<[u8]>, bytes: &'static [u8]) -> Tree {
        self.file_bytes(path, Bytes::from_static(bytes))
    }

    /// This tree with a file at `path` holding `bytes` (shared).
    pub fn file_bytes(&self, path: impl AsRef<[u8]>, bytes: Bytes) -> Tree {
        self.with(path.as_ref(), Some(Entry::File(Rc::new(File::of(bytes)))))
    }

    /// This tree with an empty directory at `path`, replacing what was
    /// there.
    pub fn dir(&self, path: impl AsRef<[u8]>) -> Tree {
        self.with(path.as_ref(), Some(Entry::Dir(Rc::new(Dir::default()))))
    }

    /// This tree with a symbolic link at `path` to `target`.
    pub fn symlink(&self, path: impl AsRef<[u8]>, target: impl AsRef<[u8]>) -> Tree {
        self.with(path.as_ref(), Some(Entry::Link(Rc::from(target.as_ref()))))
    }

    /// This tree without what is at `path`; a directory goes with
    /// everything in it.
    pub fn remove(&self, path: impl AsRef<[u8]>) -> Tree {
        self.with(path.as_ref(), None)
    }

    fn entry(&self, path: &[u8]) -> Option<Entry> {
        let Poll::Ready(Ok(mut cur)) = self.root() else { return None };
        for name in components(path) {
            let Entry::Dir(d) = cur else { return None };
            cur = d.get(&name)?;
        }
        Some(cur)
    }

    /// What a run's reads see at `path` (`reads::observe`), as a view of
    /// it would: links aren't followed, and a component that isn't a
    /// directory is `ENOTDIR`. `None` if the tree isn't here.
    pub(super) fn found(&self, path: &[u8]) -> Option<Result<Found, Errno>> {
        let Poll::Ready(Ok(mut cur)) = self.root() else { return None };
        for name in path.split(|&b| b == b'/').filter(|c| !c.is_empty()) {
            let Entry::Dir(d) = cur else {
                return Some(Err(Errno::ENOTDIR));
            };
            match d.entries.get(name) {
                Some(e) => cur = e.clone(),
                None => return Some(Err(Errno::ENOENT)),
            }
        }
        Some(Ok(Found(cur)))
    }

    /// What is at `path`; links aren't followed.
    pub fn get(&self, path: impl AsRef<[u8]>) -> Option<Item> {
        self.entry(path.as_ref()).map(|e| e.item())
    }

    /// The contents of the file at `path`, if there is one. Links aren't
    /// followed. Panics if they aren't here yet ([`whole`](Self::whole)):
    /// the file would silently be missing. If they can't be had it is, and
    /// the log says so.
    pub fn read(&self, path: impl AsRef<[u8]>) -> Option<Bytes> {
        let path = path.as_ref();
        let bytes = match self.root() {
            Poll::Ready(Ok(_)) => match self.entry(path)? {
                Entry::File(f) => f.contents.here().map_ok(Bytes::clone),
                _ => return None,
            },
            root => root.map_ok(|_| Bytes::EMPTY),
        };
        match bytes {
            Poll::Ready(Ok(b)) => Some(b),
            Poll::Ready(Err(Lost)) => {
                let path = String::from_utf8_lossy(path);
                purebin_machine::klog!("tree: {path} can't be had: read as missing");
                None
            }
            Poll::Pending => {
                let path = String::from_utf8_lossy(path);
                panic!("tree: a read of {path}, whose bytes aren't here yet")
            }
        }
    }

    /// Asks for all of it, its contents and every file's bytes: ready once
    /// they're here, so that code that can't wait can read it, or once
    /// something of it can't be had. A harness gets a tree that is
    /// (`purebin_run::tree`).
    pub fn whole(&self) -> Poll<Result<(), Lost>> {
        ready!(self.root())?.whole()
    }

    /// True if both have the same [`identity`](Self::identity), so they
    /// hold the same. The contents of one may be lost and the other's here:
    /// what is kept of a tree compares [`MadeOf`](super::MadeOf).
    pub fn is(&self, other: &Tree) -> bool {
        self.identity() == other.identity()
    }

    /// True if both trees hold the same node at `path`: shared, not a copy
    /// (an update shares what it didn't touch). False if one's contents
    /// aren't here.
    pub fn same_node(&self, other: &Tree, path: impl AsRef<[u8]>) -> bool {
        match (self.entry(path.as_ref()), other.entry(path.as_ref())) {
            (Some(a), Some(b)) => a.same(&b),
            _ => false,
        }
    }

    /// The length of the shortest leading part of relative `path`, in
    /// whole components (0 is the root), at which this tree and `other`
    /// hold the same thing, so everything at and under it is the same in
    /// both. The same is shared, equal by known hashes, or nothing in
    /// either; only the directories along the path are read. `None` if
    /// there's no such part, for trees named differently, or while one's
    /// contents aren't here.
    pub(super) fn same_from(&self, other: &Tree, path: &[u8]) -> Option<usize> {
        if self.name() != other.name() {
            return None;
        }
        let (mut a, mut b) = (self.root.came()?, other.root.came()?);
        let mut end = 0;
        loop {
            if a.identical(&b) {
                return Some(end);
            }
            let (Entry::Dir(da), Entry::Dir(db)) = (&a, &b) else {
                return None;
            };
            let start = end + path[end..].iter().take_while(|&&c| c == b'/').count();
            if start == path.len() {
                return None;
            }
            end = path[start..]
                .iter()
                .position(|&c| c == b'/')
                .map_or(path.len(), |i| start + i);
            let name: Rc<[u8]> = Rc::from(&path[start..end]);
            (a, b) = match (da.get(&name), db.get(&name)) {
                (Some(a), Some(b)) => (a, b),
                (None, None) => return Some(end), // missing in both
                _ => return None,
            };
        }
    }

    /// A SHA-256 over its contents. A named tree's is over its name, so
    /// it's the same before its contents are here and after. A stored
    /// tree's is known before ([`stored`](Self::stored)). Panics for an
    /// overlay, or the tree at a path of one, whose contents are to come:
    /// to compare trees, use the [`identity`](Self::identity).
    pub fn hash(&self) -> [u8; 32] {
        match &self.id {
            Id::Named(n) => return n.hash(),
            Id::Stored(s) => return s.hash,
            _ => {}
        }
        match self.root() {
            Poll::Ready(Ok(e)) => e.hash(),
            _ => panic!("tree: its contents aren't here yet: no hash"),
        }
    }

    /// Each absolute path in it and what is there, parents first. Each
    /// file is fetched ([`Fetch`]); one that can't be yet has no bytes
    /// ([`Item::File`]). Paths
    /// alone: [`files`](Self::files). A file or a link has no path but its
    /// root, so it gives nothing. A path is bytes, as a name is: a caller
    /// that needs text decides what to do with one that isn't. Panics if
    /// its contents aren't here yet ([`here`](Self::here)).
    pub fn items(&self) -> Vec<(Vec<u8>, Item)> {
        let mut out = Vec::new();
        self.each(format_args!("items"), &mut |path, e| out.push((path.to_vec(), e.item())));
        out
    }

    /// `f` of each absolute path in it and its entry, parents first, names
    /// in order: what [`items`](Self::items) and [`files`](Self::files) list.
    fn each(&self, what: core::fmt::Arguments<'_>, f: &mut dyn FnMut(&[u8], &Entry)) {
        fn go(d: &Dir, at: &[u8], f: &mut dyn FnMut(&[u8], &Entry)) {
            for (name, e) in &d.entries {
                let path = [at, b"/", name].concat();
                f(&path, e);
                if let Entry::Dir(sub) = e {
                    go(sub, &path, f);
                }
            }
        }
        go(&self.root_dir(what), b"", f);
    }

    /// True if something is at `path`. Nothing is fetched.
    pub fn contains(&self, path: impl AsRef<[u8]>) -> bool {
        self.entry(path.as_ref()).is_some()
    }

    /// `layers` overlaid, each over the ones before it, path by path, with
    /// nothing fetched. Of a path, the topmost layer with a file or a link
    /// there or above it wins, and hides the layers below; the directories
    /// above it there are overlaid. The rest is shared. A layer that is an
    /// overlay counts as its layers, so overlays never nest. Its identity
    /// is made of its layers' ([`identity`](Self::identity)). A layer known
    /// by its hash to be an empty directory adds nothing, whatever is below
    /// it, and goes; of one layer left it's that layer itself, of none an
    /// empty directory.
    pub fn overlay(layers: &[Tree]) -> Tree {
        let empty = Tree::empty().hash();
        let layers: Vec<&Tree> = layers
            .iter()
            .filter(|t| !matches!(t.id, Id::Merkle | Id::Stored(_)) || t.hash() != empty)
            .collect();
        match layers[..] {
            [] => return Tree::empty(),
            [one] => return one.clone(),
            _ => {}
        }
        let mut flat = Vec::with_capacity(layers.len());
        for t in &layers {
            match &t.id {
                Id::Overlay(o) => flat.extend(o.layers.iter().cloned()),
                _ => flat.push((*t).clone()),
            }
        }
        let flat: Rc<[Tree]> = flat.into();
        // Of the given trees, an overlay's already merged, if they're here:
        // folding one layer at a time merges only what's new.
        let root = match layers.iter().map(|t| t.root.came()).collect() {
            Some(entries) => Root::Here(merge(entries)),
            None => {
                let layers = flat.clone();
                Root::later(async move {
                    // All asked for at once, not one after another: a map
                    // may have thousands of layers, each a round trip.
                    let roots = layers.iter().map(|l| l.root.clone().get());
                    Ok(merge(future::try_join_all(roots).await?))
                })
            }
        };
        Tree {
            root,
            id: Id::Overlay(Rc::new(Overlay {
                layers: flat,
                identity: OnceCell::new(),
            })),
        }
    }

    /// The paths of its regular files (absolute, sorted), as bytes, as
    /// [`items`](Self::items) gives them. Unlike `items`, it fetches no
    /// file's bytes.
    /// Panics if its contents aren't here yet.
    pub fn files(&self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        self.each(format_args!("files"), &mut |path, e| {
            if let Entry::File(_) = e {
                out.push(path.to_vec());
            }
        });
        out
    }

    /// The bytes that are here of its files with one of the SHA-256s `shas`,
    /// by those.
    #[doc(hidden)]
    pub fn bytes_by_hash(&self, shas: &BTreeSet<[u8; 32]>) -> BTreeMap<[u8; 32], Bytes> {
        let mut found = BTreeMap::new();
        self.each(format_args!("files by hash"), &mut |_, e| {
            if let Entry::File(f) = e
                && let Some(bytes) = f.here()
                && shas.contains(&f.sha())
            {
                found.insert(f.sha(), bytes);
            }
        });
        found
    }

    /// This tree as a file system of its own, to look at it (`lookup`,
    /// `contents`, [`entries`](super::entries)). It's freed when dropped, but
    /// files opened from it stay readable after it goes. Its root is node
    /// 0, whatever its kind. While its contents aren't here, a lookup says
    /// so ([`Miss::Contents`] of node 0).
    pub fn view(&self) -> TreeFs {
        TreeFs(Rc::new(View {
            dev: super::next_dev(),
            root: self.root.clone(),
            nodes: RefCell::default(),
            index: RefCell::default(),
        }))
    }
}

/// Builds a tree with many entries at once, such as a store path or a
/// run's output. Directories are mutable while it builds, so adding an
/// entry doesn't copy its directory; [`finish`](Self::finish) freezes them.
#[derive(Default)]
pub struct TreeBuilder {
    root: BuildDir,
}

#[derive(Default)]
struct BuildDir {
    entries: BTreeMap<Rc<[u8]>, Build>,
}

enum Build {
    Dir(BuildDir),
    Done(Entry),
}

impl BuildDir {
    /// The directory `name` in it, made if missing. A frozen one, of a
    /// tree put there ([`TreeBuilder::tree`]), is opened up, its entries
    /// shared.
    fn sub(&mut self, name: &Rc<[u8]>) -> &mut BuildDir {
        let slot = self
            .entries
            .entry(name.clone())
            .or_insert_with(|| Build::Dir(BuildDir::default()));
        if let Build::Done(e) = slot {
            let opened = match e {
                Entry::Dir(d) => BuildDir {
                    entries: d
                        .entries
                        .iter()
                        .map(|(n, e)| (n.clone(), Build::Done(e.clone())))
                        .collect(),
                },
                _ => BuildDir::default(), // a file in the way: replaced
            };
            *slot = Build::Dir(opened);
        }
        match slot {
            Build::Dir(d) => d,
            Build::Done(_) => unreachable!(),
        }
    }

    fn freeze(self) -> Rc<Dir> {
        let entries = self
            .entries
            .into_iter()
            .map(|(n, b)| {
                let e = match b {
                    Build::Dir(d) => Entry::Dir(d.freeze()),
                    Build::Done(e) => e,
                };
                (n, e)
            })
            .collect();
        Rc::new(Dir::of(entries))
    }
}

impl TreeBuilder {
    pub fn new() -> TreeBuilder {
        TreeBuilder::default()
    }

    /// Puts `b` at `path`, its parents made; `None` makes a directory,
    /// kept if there.
    fn put(&mut self, path: impl AsRef<[u8]>, b: Option<Build>) {
        let parts = components(path.as_ref());
        let Some((last, dirs)) = parts.split_last() else {
            return;
        };
        let mut d = &mut self.root;
        for name in dirs {
            d = d.sub(name);
        }
        match b {
            Some(b) => drop(d.entries.insert(last.clone(), b)),
            None => drop(d.sub(last)), // a directory: kept if there
        }
    }

    /// A file at `path` holding `bytes`, shared.
    pub fn file_bytes(&mut self, path: impl AsRef<[u8]>, bytes: Bytes) {
        self.put(
            path,
            Some(Build::Done(Entry::File(Rc::new(File::of(bytes))))),
        );
    }

    /// A file at `path` of `size` bytes whose SHA-256 is `sha`, its bytes
    /// from `fetch` when a program opens it. The tree and its hash are the
    /// same as with the bytes here.
    pub fn file_fetched(
        &mut self,
        path: impl AsRef<[u8]>,
        size: usize,
        sha: [u8; 32],
        fetch: Fetch,
    ) {
        let f = File::fetched(size, sha, fetch);
        self.put(path, Some(Build::Done(Entry::File(Rc::new(f)))));
    }

    /// A directory at `path`. One already there is kept, with what's in
    /// it.
    pub fn dir(&mut self, path: impl AsRef<[u8]>) {
        self.put(path, None);
    }

    /// `tree` at `path`, whatever its kind, shared, not copied. Panics if
    /// its contents aren't here yet ([`Tree::here`]).
    pub fn tree(&mut self, path: impl AsRef<[u8]>, tree: Tree) {
        let Poll::Ready(Ok(root)) = tree.root() else {
            panic!("tree: added to another before its contents are here");
        };
        self.put(path, Some(Build::Done(root)));
    }

    /// What is at `at` in `from`, shared, at `path`. A file not fetched
    /// yet stays so. False if nothing is there.
    pub(crate) fn entry_of(&mut self, path: &[u8], from: &Tree, at: &[u8]) -> bool {
        let Some(e) = from.entry(at) else {
            return false;
        };
        self.put(path, Some(Build::Done(e)));
        true
    }

    /// A symbolic link at `path` to `target`.
    pub fn symlink(&mut self, path: impl AsRef<[u8]>, target: &[u8]) {
        self.put(path, Some(Build::Done(Entry::Link(Rc::from(target)))));
    }

    pub fn finish(self) -> Tree {
        Tree::of(self.root.freeze())
    }
}

/// A tree as a file system ([`Tree::view`]). A node is an entry reached
/// from a parent by a name, numbered as first looked up. Its open files
/// share its state, so they outlive it.
pub struct TreeFs(Rc<View>);

impl TreeFs {
    /// Opens `node` for reading. The file holds the view, not `self`: it
    /// outlives a view that is replaced.
    pub(super) fn open_file(&self, node: usize) -> Result<Rc<dyn OpenFile>, Errno> {
        // A file whose bytes are here needs nothing else of the tree.
        if let Entry::File(f) = self.0.entry(node)
            && let Some(bytes) = f.here()
        {
            return Ok(Rc::new(HereFile {
                bytes,
                stat: self.0.stat_node(node),
            }));
        }
        Ok(Rc::new(TreeFile {
            view: self.0.clone(),
            node,
        }))
    }
}

struct View {
    dev: u64,
    root: Root,
    /// Each node's entry and its parent's node. Node 0 is the root, there
    /// once a lookup found it here.
    nodes: RefCell<Vec<(Entry, usize)>>,
    index: RefCell<BTreeMap<(usize, Rc<[u8]>), usize>>,
}

impl View {
    /// True if node 0 is there: what the tree holds is here.
    fn begun(&self) -> bool {
        let mut nodes = self.nodes.borrow_mut();
        if nodes.is_empty()
            && let Poll::Ready(Ok(root)) = self.root.look()
        {
            nodes.push((root, 0));
        }
        !nodes.is_empty()
    }

    /// The node of `name`, holding `entry`, in directory `parent`.
    fn node(&self, parent: usize, name: &Rc<[u8]>, entry: &Entry) -> usize {
        if let Some(&n) = self.index.borrow().get(&(parent, name.clone())) {
            return n;
        }
        let mut nodes = self.nodes.borrow_mut();
        nodes.push((entry.clone(), parent));
        let n = nodes.len() - 1;
        self.index.borrow_mut().insert((parent, name.clone()), n);
        n
    }

    fn entry(&self, node: usize) -> Entry {
        self.nodes.borrow()[node].0.clone()
    }

    fn stat_node(&self, node: usize) -> Stat {
        let (mode, size, nlink) = match self.entry(node) {
            // The modes a `Ram` reports, though writes fail with `EROFS`.
            Entry::Dir(_) => (S_IFDIR | 0o755, 4096, 2),
            Entry::File(f) => (S_IFREG | 0o755, f.size, 1),
            Entry::Link(target) => (S_IFLNK | 0o777, target.len(), 1),
        };
        Stat::node(
            self.dev,
            node,
            mode,
            nlink,
            size,
            clock::boot_unix_ns() / 1_000_000_000,
        )
    }
}

impl FileSystem for TreeFs {
    fn lookup(&self, path: &[u8]) -> Result<usize, Miss> {
        if !self.0.begun() {
            return Err(Miss::Contents(0));
        }
        let mut cur = 0;
        for name in path.split(|&b| b == b'/').filter(|c| !c.is_empty()) {
            let Entry::Dir(d) = self.0.entry(cur) else {
                return Err(Errno::ENOTDIR.into());
            };
            // The directory's own name for it: nothing to allocate.
            let (name, child) = d.entries.get_key_value(name).ok_or(Errno::ENOENT)?;
            cur = self.0.node(cur, name, child);
        }
        Ok(cur)
    }
    fn stat(&self, node: usize) -> Stat {
        self.0.stat_node(node)
    }
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        if access.write {
            return Err(Errno::EROFS);
        }
        self.open_file(node)
    }
    fn contents(&self, node: usize) -> Option<Bytes> {
        match self.0.entry(node) {
            Entry::File(f) => f.here(),
            _ => None,
        }
    }
    fn fetch(&self, node: usize) -> Option<Coming> {
        if !self.0.begun() {
            return Some(self.0.root.clone().get().map_ok(drop).boxed_local());
        }
        match self.0.entry(node) {
            Entry::File(f) => f.contents.coming(),
            Entry::Dir(_) | Entry::Link(_) => None,
        }
    }
    fn content_hash(&self, node: usize) -> Option<[u8; 32]> {
        match self.0.entry(node) {
            Entry::File(f) => Some(f.sha()),
            _ => None,
        }
    }
    fn read_only(&self) -> bool {
        true
    }
    fn readlink(&self, node: usize) -> Option<Rc<[u8]>> {
        match self.0.entry(node) {
            Entry::Link(t) => Some(t),
            _ => None,
        }
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        let Entry::Dir(d) = self.0.entry(node) else {
            return Vec::new();
        };
        let child = |(name, e): (&Rc<[u8]>, _)| (name.to_vec(), self.0.node(node, name, e));
        d.entries.iter().map(child).collect()
    }
}

struct TreeFile {
    view: Rc<View>,
    node: usize,
}

/// An open file of a tree whose bytes were here when it was opened: just
/// them, which any core may hold ([`Bytes`]), so local handlers read it
/// ([`OpenFile::local`]).
struct HereFile {
    bytes: Bytes,
    stat: Stat,
}

impl OpenFile for HereFile {
    fn read(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        Ok(copy_at(self.bytes.as_slice(), off, buf))
    }
    fn seekable(&self) -> bool {
        true
    }
    fn stat(&self) -> Stat {
        self.stat
    }
    fn contents(&self) -> Option<Bytes> {
        Some(self.bytes.clone())
    }
    fn local(&self) -> bool {
        true
    }
}

impl OpenFile for TreeFile {
    fn read(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        match self.view.entry(self.node) {
            // Opened before its bytes came, and not waited for
            // (`Files::wait_for`), or lost.
            Entry::File(f) => match f.here() {
                Some(bytes) => Ok(copy_at(bytes.as_slice(), off, buf)),
                None => Err(Errno::EIO),
            },
            _ => Err(Errno::EISDIR),
        }
    }
    fn seekable(&self) -> bool {
        true
    }
    fn stat(&self) -> Stat {
        self.view.stat_node(self.node)
    }
    /// Positions: 0 is `.`, 1 is `..`, then the entries by name.
    fn getdents(&self, out: &mut [u8], pos: usize) -> Result<(usize, usize), Errno> {
        let Entry::Dir(d) = self.view.entry(self.node) else {
            return Err(Errno::ENOTDIR);
        };
        let parent = self.view.nodes.borrow()[self.node].1;
        let children: Vec<(Rc<[u8]>, usize, u8)> = d
            .entries
            .iter()
            .map(|(name, e)| {
                let dtype = match e {
                    Entry::Dir(_) => DT_DIR,
                    Entry::File(_) => DT_REG,
                    Entry::Link(_) => DT_LNK,
                };
                (name.clone(), self.view.node(self.node, name, e), dtype)
            })
            .collect();
        put_listing(out, pos, self.node as u64 + 10, parent as u64 + 10, |i| {
            children
                .get(i)
                .map(|(name, n, dtype)| (*n as u64 + 10, *dtype, &name[..]))
        })
    }
    fn contents(&self) -> Option<Bytes> {
        match self.view.entry(self.node) {
            Entry::File(f) => f.here(),
            _ => None,
        }
    }
}
