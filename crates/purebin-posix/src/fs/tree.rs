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
//! A directory may be here only by its hash, its entries fetched on the
//! first look inside, as a file's bytes are when it's opened ([`Fetch`]).
//! A syscall whose path leads through it waits for them
//! ([`FileSystem::lookup`]). A host directory's tree is one: the host
//! hashes and lists it ([`Listing`], [`Tree::listed`]). Its hash is the
//! same as if its entries were here, and is checked against them when they
//! come.
//!
//! A whole tree may come later ([`Tree::stored`]), e.g. a run's output
//! the action cache has by its hash: what brings it is a shared future of
//! a tree ([`Fetch`]), asked for on the first look ([`here`](Tree::here)).
//! What is made of such a tree needs nothing of its own to come later: an
//! overlay awaits its layers and the tree at a path of one awaits the
//! directories on the way. The tree at a path of a stored tree exists once
//! its hash is known, which its store may know without the contents
//! ([`Tree::part`]). A run waits for its inputs to be here before it
//! decides.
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
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{OnceCell, RefCell};
use core::task::Poll;
use core::str;

use futures_util::future::{self, FutureExt, LocalBoxFuture, Shared, TryFutureExt};

use purebin_machine::hash::{Sha256, sha256};
use purebin_machine::syscall::Errno;
use purebin_machine::{Bytes, KernelLocked, clock, hash};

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

    /// What `entry` gives, asked for now: here, if it's there at once.
    fn now(entry: impl Future<Output = Result<Entry, Lost>> + 'static) -> Root {
        let root = Root::later(entry);
        match root.look() {
            Poll::Ready(Ok(e)) => Root::Here(e),
            _ => root,
        }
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
    name: Rc<str>,
    /// The named tree's [`hash`](Tree::hash), once computed.
    hash: OnceCell<[u8; 32]>,
}

impl Named {
    fn id(name: Rc<str>) -> Id {
        Id::Named(Rc::new(Named {
            name,
            hash: OnceCell::new(),
        }))
    }

    fn hash(&self) -> [u8; 32] {
        *self.hash.get_or_init(|| {
            let mut h = Sha256::new();
            h.update(b"named\0");
            h.update(self.name.as_bytes());
            h.finish()
        })
    }
}

struct Overlay {
    /// Bottom first; none is an overlay itself.
    layers: Rc<[Tree]>,
    digest: OnceCell<[u8; 32]>,
}

struct Folder {
    overlay: Tree,
    /// Normalized, not empty.
    path: Rc<[u8]>,
    digest: OnceCell<[u8; 32]>,
}

#[derive(Default)]
struct Dir {
    entries: Contents<Entries>,
    hash: OnceCell<[u8; 32]>,
}

/// A directory's names and what each is.
type Entries = Rc<BTreeMap<Rc<[u8]>, Entry>>;

struct File {
    contents: Contents<Bytes>,
    size: usize,
    /// Its bytes' SHA-256: known from the start for a fetched file, else
    /// once computed.
    sha: OnceCell<[u8; 32]>,
    hash: OnceCell<[u8; 32]>,
}

/// What a file or a directory holds.
enum Contents<T: Clone + 'static> {
    Here(T),
    /// The future keeps them once they came.
    Fetched(Fetch<T>),
}

impl Default for Contents<Entries> {
    fn default() -> Self {
        Contents::Here(Entries::default())
    }
}

impl<T: Clone + 'static> Contents<T> {
    /// Them, if here; asked for if not. There's no other way to them, so
    /// nothing can take contents that aren't here yet for empty ones.
    fn here(&self) -> Poll<Result<&T, Lost>> {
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

    async fn get(&self) -> Result<T, Lost> {
        match self {
            Contents::Here(t) => Ok(t.clone()),
            Contents::Fetched(f) => f.clone().await,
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
/// A directory's entries ([`TreeBuilder::dir_fetched`]) and whole trees
/// ([`Tree::stored`]) come the same way.
pub type Fetch<T = Bytes> = Shared<LocalBoxFuture<'static, Result<T, Lost>>>;

/// Ready once a file's bytes or a directory's entries are here
/// ([`FileSystem::fetch`]).
pub type Coming = LocalBoxFuture<'static, Result<(), Lost>>;

/// Fetched contents can't be had, for whatever reason (gone from
/// the store, or a read that failed). The run that needed them stops
/// without a result, and the run that made the tree is made again
/// ([`Files::lost`](super::Files::lost)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Lost;

/// Where a directory's entries come from when a tree has it only by its
/// hash ([`Tree::listed`]): asked on the first look inside it.
pub trait Listing {
    /// The entries of the directory at `path` (relative to the tree's
    /// root) whose hash is `hash`.
    fn list(&self, path: &[u8], hash: &[u8; 32]) -> Vec<(Rc<[u8]>, Listed)>;
}

/// An entry of a directory a [`Listing`] lists.
pub enum Listed {
    /// A file by its size and bytes' SHA-256, fetched when opened.
    File {
        size: usize,
        sha: [u8; 32],
        fetch: Fetch,
    },
    /// A directory by its hash, listed in turn.
    Dir([u8; 32]),
    Link(Rc<[u8]>),
}

impl Dir {
    fn of(entries: BTreeMap<Rc<[u8]>, Entry>) -> Dir {
        Dir {
            entries: Contents::Here(Rc::new(entries)),
            hash: OnceCell::new(),
        }
    }

    fn fetched(
        hash: [u8; 32],
        entries: impl Future<Output = Result<Entries, Lost>> + 'static,
    ) -> Dir {
        Dir {
            entries: Contents::Fetched(entries.boxed_local().shared()),
            hash: OnceCell::from(hash),
        }
    }

    /// The directory at `path` whose hash is `hash`, as `listing` lists it.
    fn listed(listing: Rc<dyn Listing>, path: Vec<u8>, hash: [u8; 32]) -> Dir {
        Dir::fetched(hash, async move {
            let mut entries = BTreeMap::new();
            for (name, l) in listing.list(&path, &hash) {
                let e = match l {
                    Listed::File { size, sha, fetch } => {
                        Entry::File(Rc::new(File::fetched(size, sha, fetch)))
                    }
                    Listed::Dir(h) => {
                        let path = join(&path, &name);
                        Entry::Dir(Rc::new(Dir::listed(listing.clone(), path, h)))
                    }
                    Listed::Link(t) => Entry::Link(t),
                };
                entries.insert(name, e);
            }
            if hash_entries(&entries) != hash {
                purebin_machine::klog!(
                    "tree: the listing of /{} doesn't match its hash",
                    str::from_utf8(&path).unwrap_or("?")
                );
            }
            Ok(Rc::new(entries))
        })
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

#[derive(Clone)]
enum Entry {
    Dir(Rc<Dir>),
    File(Rc<File>),
    Link(Rc<[u8]>),
}

/// What is at a path of a [`Tree`] ([`Tree::get`], [`Tree::walk`]).
pub enum Item {
    Dir,
    /// A file; `None` if its bytes aren't here yet ([`Fetch`]: a large
    /// tree from the action cache) or can't be had. They're asked for,
    /// but unlike a program's open, a look at a tree can't wait for them.
    File { bytes: Option<Bytes> },
    Link(Rc<[u8]>),
}

impl Entry {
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
        self.entries().get(name).cloned()
    }

    /// Everything in it, for code that can't wait: harness code looking at
    /// a tree, and what is made of trees. Panics if its entries aren't here
    /// yet: they'd silently be missing. If they can't be had, it looks
    /// empty, and the log says so.
    fn entries(&self) -> &BTreeMap<Rc<[u8]>, Entry> {
        static NONE: KernelLocked<OnceCell<Entries>> = KernelLocked::new(OnceCell::new());
        match self.entries.here() {
            Poll::Ready(Ok(e)) => e,
            Poll::Pending => panic!("tree: a look into a directory whose entries aren't here yet"),
            Poll::Ready(Err(Lost)) => {
                purebin_machine::klog!("tree: a directory's entries can't be had: it looks empty");
                NONE.get_or_init(Entries::default)
            }
        }
    }

    fn hash(&self) -> [u8; 32] {
        *self.hash.get_or_init(|| match &self.entries {
            Contents::Here(e) => hash_entries(e),
            Contents::Fetched(_) => unreachable!("a fetched directory has its hash"),
        })
    }
}

/// A directory's hash, over its entries sorted by name.
fn hash_entries(entries: &BTreeMap<Rc<[u8]>, Entry>) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(b"d\0");
    for (name, e) in entries {
        h.update(name);
        h.update(b"\0");
        h.update(&e.hash());
    }
    h.finish()
}

/// `entries` (bottom first, at least one) overlaid: the topmost file or
/// link wins, and hides what's below it; the directories above it are
/// overlaid name by name. An entry only one of them has is shared. Goes
/// as deep as the directories, however many entries there are. Waits for
/// those of the directories it overlays.
async fn merge(mut entries: Vec<Entry>) -> Result<Entry, Lost> {
    let start = entries
        .iter()
        .rposition(|e| !matches!(e, Entry::Dir(_)))
        .map_or(0, |i| i + 1);
    if entries.len() - start <= 1 {
        return Ok(entries.pop().expect("something to overlay"));
    }
    let mut by_name: BTreeMap<Rc<[u8]>, Vec<Entry>> = BTreeMap::new();
    for d in &entries[start..] {
        let Entry::Dir(d) = d else { unreachable!() };
        for (name, e) in d.entries.get().await?.iter() {
            by_name.entry(name.clone()).or_default().push(e.clone());
        }
    }
    let mut merged = BTreeMap::new();
    for (name, mut es) in by_name {
        let e = match es.len() {
            1 => es.remove(0),
            _ => merge(es).boxed_local().await?,
        };
        merged.insert(name, e);
    }
    Ok(Entry::Dir(Rc::new(Dir::of(merged))))
}

/// What is at `path` (normalized) of what `root` holds, waiting for the
/// directories on the way; where nothing is, an empty directory, and the
/// log says so. `name`: the tree's, if it has one.
async fn cut(root: Entry, path: Rc<[u8]>, name: Option<Rc<str>>) -> Result<Entry, Lost> {
    let mut cur = Some(root.clone());
    for name in components(&path) {
        cur = match cur {
            Some(Entry::Dir(d)) => d.entries.get().await?.get(&name).cloned(),
            _ => None,
        };
    }
    if let Some(e) = cur {
        return Ok(e);
    }
    // An empty tree says nothing about the path: it's a variable's that
    // isn't ready, or of a run that wrote nothing.
    let empty = match &root {
        Entry::Dir(d) => d.entries.get().await?.is_empty(),
        _ => false,
    };
    if !empty {
        purebin_machine::klog!(
            "tree: nothing at /{} of {}: an empty directory instead",
            String::from_utf8_lossy(&path),
            name.as_deref().unwrap_or("a tree")
        );
    }
    Ok(Entry::Dir(Rc::new(Dir::default())))
}

/// Which of `layers` (bottom first) hold what their overlay holds at
/// `path`, looked at from the top: a layer with nothing there is skipped;
/// one with a file or a link supplies it unless a directory above does,
/// and hides the layers below, as one with a file or a link above the path
/// does. None where nothing is. `None` if one whose contents aren't here, or
/// a directory's on the way, is reached first.
pub(super) fn supplying_layers(layers: &[Tree], path: &[u8]) -> Option<Vec<usize>> {
    let names = components(path);
    let mut found = Vec::new();
    'layers: for (i, t) in layers.iter().enumerate().rev() {
        let mut cur = Some(t.root.came()?);
        for name in &names {
            cur = match cur {
                Some(Entry::Dir(d)) => match d.entries.here() {
                    Poll::Ready(Ok(e)) => e.get(name).cloned(),
                    _ => return None,
                },
                Some(_) => break 'layers, // hidden by a file or link above
                None => continue 'layers,
            };
        }
        match cur {
            None => {}
            Some(Entry::Dir(_)) => found.push(i),
            Some(_) => {
                if found.is_empty() {
                    found.push(i);
                }
                break;
            }
        }
    }
    found.reverse();
    Some(found)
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
    let mut entries = dir.entries().clone();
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
        name: impl Into<Rc<str>>,
        contents: impl Future<Output = Result<Tree, Lost>> + 'static,
    ) -> Tree {
        Tree {
            root: Root::Fetched(contents.boxed_local().shared()),
            id: Named::id(name.into()),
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

    /// Its [`identity`](Self::identity) as 32 bytes, to compare it or look
    /// it up by.
    #[doc(hidden)]
    pub fn digest(&self) -> [u8; 32] {
        match &self.id {
            Id::Merkle | Id::Stored(_) | Id::Named(_) => self.hash(),
            Id::Overlay(o) => *o.digest.get_or_init(|| {
                let mut h = Sha256::new();
                h.update(b"o\0");
                for (i, l) in o.layers.iter().enumerate() {
                    if i > 0 {
                        h.update(b"\0");
                    }
                    h.update(l.identity().as_bytes());
                }
                h.finish()
            }),
            Id::Folder(f) => *f.digest.get_or_init(|| {
                let mut h = Sha256::new();
                h.update(b"at\0");
                h.update(&f.overlay.digest());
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
    pub fn named(self, name: impl Into<Rc<str>>) -> Tree {
        Tree {
            root: self.root,
            id: Named::id(name.into()),
        }
    }

    /// Its name, if it's [`named`](Self::named).
    pub fn name(&self) -> Option<&Rc<str>> {
        match &self.id {
            Id::Named(n) => Some(&n.name),
            _ => None,
        }
    }

    /// What it holds, as a value, known from the start, without its
    /// contents. By the kind of tree alone, whether its contents are here
    /// or not:
    ///
    /// - A named tree's is `name:<name>`.
    /// - An overlay's is `overlay:<hex>`, a SHA-256 over its layers'
    ///   identities in order, the same however they were grouped.
    /// - That of the tree at a path of an overlay is `at:<hex>`, a SHA-256
    ///   over the overlay's identity and the path. It's another one when
    ///   the overlay changed elsewhere.
    /// - Any other tree's is `sha256:<hex>`, its [`hash`](Self::hash).
    pub fn identity(&self) -> String {
        let kind = match &self.id {
            Id::Named(n) => return alloc::format!("name:{}", n.name),
            Id::Merkle | Id::Stored(_) => "sha256",
            Id::Overlay(_) => "overlay",
            Id::Folder(_) => "at",
        };
        alloc::format!("{kind}:{}", hash::hex(&self.digest()))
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
    pub fn at(&self, path: &str) -> Tree {
        self.at_bytes(path.as_bytes())
    }

    /// [`at`](Self::at), for a path of bytes.
    pub(super) fn at_bytes(&self, path: &[u8]) -> Tree {
        self.known_at(path).unwrap_or_else(|| {
            let path = String::from_utf8_lossy(path);
            panic!("tree: {path} of a tree whose contents aren't here yet")
        })
    }

    /// [`at`](Self::at), if the identity of what is there is known: for a
    /// tree identified by its hash, once it and the directories on the way
    /// are here. Doesn't ask for the tree.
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
            Id::Named(n) => {
                let path = String::from_utf8_lossy(p);
                Named::id(Rc::from(alloc::format!("{}/{path}", n.name)))
            }
            Id::Overlay(_) => Id::Folder(Rc::new(Folder {
                overlay: self.clone(),
                path: Rc::from(p),
                digest: OnceCell::new(),
            })),
        };
        let root = match came {
            Some(root) => Root::now(cut(root, Rc::from(p), self.name().cloned())),
            None => Root::later(self.cut(p)),
        };
        match (&id, &root) {
            (Id::Merkle, Root::Fetched(_)) => None, // its hash says what it is
            _ => Some(Tree { root, id }),
        }
    }

    /// What is at `path` (normalized) of it, waited for ([`cut`]).
    fn cut(&self, path: &[u8]) -> impl Future<Output = Result<Entry, Lost>> + use<> {
        let (root, path, name) = (self.root.clone(), Rc::from(path), self.name().cloned());
        async move { cut(root.get().await?, path, name).await }
    }

    /// [`at`](Self::at) of any tree, once the identity of what is there is
    /// known. Only a tree identified by its hash may have to wait for that,
    /// for its contents or for its store, which may know the part's hash
    /// without them ([`stored_in_parts`](Self::stored_in_parts)). What the
    /// part holds may still be to come.
    pub fn part(&self, path: &str) -> Fetch<Tree> {
        let parsed = Path::parse(path.as_bytes()).unwrap_or_else(|_| panic!("tree: path too long"));
        let p = parsed.as_bytes();
        if let Some(t) = self.known_at(p) {
            return future::ready(Ok(t)).boxed_local().shared();
        }
        match &self.id {
            Id::Stored(s) if let Some(part) = &s.parts && !self.is_here() => part(p),
            _ => self.cut(p).map_ok(Tree::holding).boxed_local().shared(),
        }
    }

    /// The tree whose hash is `hash`, its directories listed by
    /// `listing` on the first look inside each.
    pub fn listed(hash: [u8; 32], listing: Rc<dyn Listing>) -> Tree {
        Tree::of(Rc::new(Dir::listed(listing, Vec::new(), hash)))
    }

    fn with(&self, path: &str, entry: Option<Entry>) -> Tree {
        let parts = components(path.as_bytes());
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
    pub fn file(&self, path: &str, bytes: &'static [u8]) -> Tree {
        self.file_bytes(path, Bytes::from_static(bytes))
    }

    /// This tree with a file at `path` holding `bytes` (shared).
    pub fn file_bytes(&self, path: &str, bytes: Bytes) -> Tree {
        self.with(path, Some(Entry::File(Rc::new(File::of(bytes)))))
    }

    /// This tree with an empty directory at `path`, replacing what was
    /// there.
    pub fn dir(&self, path: &str) -> Tree {
        self.with(path, Some(Entry::Dir(Rc::new(Dir::default()))))
    }

    /// This tree with a symbolic link at `path` to `target`.
    pub fn symlink(&self, path: &str, target: impl AsRef<[u8]>) -> Tree {
        self.with(path, Some(Entry::Link(Rc::from(target.as_ref()))))
    }

    /// This tree without what is at `path`; a directory goes with
    /// everything in it.
    pub fn remove(&self, path: &str) -> Tree {
        self.with(path, None)
    }

    fn entry(&self, path: &[u8]) -> Option<Entry> {
        let Poll::Ready(Ok(mut cur)) = self.root() else { return None };
        for name in components(path) {
            let Entry::Dir(d) = cur else { return None };
            cur = d.get(&name)?;
        }
        Some(cur)
    }

    /// What is at `path`; links aren't followed.
    pub fn get(&self, path: &str) -> Option<Item> {
        self.entry(path.as_bytes()).map(|e| e.item())
    }

    /// The contents of the file at `path`, if there is one and its bytes
    /// are here ([`Item::File`]). Links aren't followed.
    pub fn read(&self, path: &str) -> Option<Bytes> {
        match self.get(path)? {
            Item::File { bytes: None } => {
                purebin_machine::klog!(
                    "tree: {path}'s bytes aren't here yet (a large tree from the action \
                     cache): read as missing"
                );
                None
            }
            Item::File { bytes } => bytes,
            _ => None,
        }
    }

    /// True if both have the same [`identity`](Self::identity), so they
    /// hold the same. The contents of one may be lost and the other's here:
    /// what is kept of a tree compares [`MadeOf`](super::MadeOf).
    pub fn is(&self, other: &Tree) -> bool {
        self.digest() == other.digest()
    }

    /// True if both trees hold the same node at `path`: shared, not a copy
    /// (an update shares what it didn't touch). False if one's contents
    /// aren't here.
    pub fn same_node(&self, other: &Tree, path: &str) -> bool {
        match (self.entry(path.as_bytes()), other.entry(path.as_bytes())) {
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
            let (Poll::Ready(Ok(ea)), Poll::Ready(Ok(eb))) = (da.entries.here(), db.entries.here())
            else {
                return None;
            };
            (a, b) = match (ea.get(&name), eb.get(&name)) {
                (Some(a), Some(b)) => (a.clone(), b.clone()),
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
    pub fn walk(&self) -> Vec<(Vec<u8>, Item)> {
        let mut out = Vec::new();
        self.each(format_args!("walk"), &mut |path, e| out.push((path.to_vec(), e.item())));
        out
    }

    /// `f` of each absolute path in it and its entry, parents first, names
    /// in order: what [`walk`](Self::walk) and [`files`](Self::files) list.
    fn each(&self, what: core::fmt::Arguments<'_>, f: &mut dyn FnMut(&[u8], &Entry)) {
        fn go(d: &Dir, at: &[u8], f: &mut dyn FnMut(&[u8], &Entry)) {
            for (name, e) in d.entries() {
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
    pub fn contains(&self, path: &str) -> bool {
        self.entry(path.as_bytes()).is_some()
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
            Some(entries) => Root::now(merge(entries)),
            None => {
                let layers = flat.clone();
                Root::later(async move {
                    let mut entries = Vec::with_capacity(layers.len());
                    for l in layers.iter() {
                        entries.push(l.root.clone().get().await?);
                    }
                    merge(entries).await
                })
            }
        };
        Tree {
            root,
            id: Id::Overlay(Rc::new(Overlay {
                layers: flat,
                digest: OnceCell::new(),
            })),
        }
    }

    /// The paths of its regular files (absolute, sorted), as bytes (as
    /// [`walk`](Self::walk)'s). Unlike `walk`, it fetches no file's bytes;
    /// a directory known by its hash is listed. Panics if its contents
    /// aren't here yet.
    pub fn files(&self) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        self.each(format_args!("files"), &mut |path, e| {
            if let Entry::File(_) = e {
                out.push(path.to_vec());
            }
        });
        out
    }

    /// This tree as a file system of its own, to look at it (`lookup`,
    /// `contents`, [`walk`](super::walk)). It's freed when dropped, but
    /// files opened from it stay readable after it goes. Its root is node
    /// 0, whatever its kind. While its contents aren't here, a lookup waits
    /// for them as for a directory's ([`Miss::Contents`] of node 0).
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
    /// The directory `name` in it, made if missing. A frozen one, from a
    /// [`merge`](TreeBuilder::merge), is opened up, its entries shared.
    fn sub(&mut self, name: &Rc<[u8]>) -> &mut BuildDir {
        let slot = self
            .entries
            .entry(name.clone())
            .or_insert_with(|| Build::Dir(BuildDir::default()));
        if let Build::Done(e) = slot {
            let opened = match e {
                Entry::Dir(d) => BuildDir {
                    entries: d
                        .entries()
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
    fn put(&mut self, path: &str, b: Option<Build>) {
        let parts = components(path.as_bytes());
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
    pub fn file_bytes(&mut self, path: &str, bytes: Bytes) {
        self.put(
            path,
            Some(Build::Done(Entry::File(Rc::new(File::of(bytes))))),
        );
    }

    /// A file at `path` of `size` bytes whose SHA-256 is `sha`, its bytes
    /// from `fetch` when a program opens it. The tree and its hash are the
    /// same as with the bytes here.
    pub fn file_fetched(&mut self, path: &str, size: usize, sha: [u8; 32], fetch: Fetch) {
        let f = File::fetched(size, sha, fetch);
        self.put(path, Some(Build::Done(Entry::File(Rc::new(f)))));
    }

    /// A directory at `path` whose hash is `hash`, its entries those of the
    /// tree `fetch` brings (its root) when a program's path leads into it.
    /// The tree and its hash are the same as with them here. If they don't
    /// match the hash, they can't be had ([`Lost`]).
    pub fn dir_fetched(&mut self, path: &str, hash: [u8; 32], fetch: Fetch<Tree>) {
        let d = Dir::fetched(hash, async move {
            let Entry::Dir(d) = fetch.await?.root.get().await? else {
                return Err(Lost);
            };
            if d.hash() != hash {
                purebin_machine::klog!("tree: a directory's entries don't match its hash");
                return Err(Lost);
            }
            d.entries.get().await
        });
        self.put(path, Some(Build::Done(Entry::Dir(Rc::new(d)))));
    }

    /// A directory at `path`. One already there is kept, with what's in
    /// it.
    pub fn dir(&mut self, path: &str) {
        self.put(path, None);
    }

    /// `tree` at `path`, whatever its kind, shared, not copied. Panics if
    /// its contents aren't here yet ([`Tree::here`]).
    pub fn tree(&mut self, path: &str, tree: Tree) {
        let Poll::Ready(Ok(root)) = tree.root() else {
            panic!("tree: added to another before its contents are here");
        };
        self.put(path, Some(Build::Done(root)));
    }

    /// What is at `at` in `from`, shared, at `path`. A file not fetched
    /// yet stays so. False if nothing is there.
    pub(crate) fn entry_of(&mut self, path: &str, from: &Tree, at: &[u8]) -> bool {
        let Some(e) = from.entry(at) else {
            return false;
        };
        self.put(path, Some(Build::Done(e)));
        true
    }

    /// A symbolic link at `path` to `target`.
    pub fn symlink(&mut self, path: &str, target: &[u8]) {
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
            let Poll::Ready(Ok(entries)) = d.entries.here() else {
                return Err(Miss::Contents(cur));
            };
            // The directory's own name for it: nothing to allocate.
            let (name, child) = entries.get_key_value(name).ok_or(Errno::ENOENT)?;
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
            Entry::Dir(d) => d.entries.coming(),
            Entry::Link(_) => None,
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
    fn children(&self, node: usize) -> Option<Vec<(Vec<u8>, usize)>> {
        let Entry::Dir(d) = self.0.entry(node) else {
            return Some(Vec::new());
        };
        let Poll::Ready(Ok(entries)) = d.entries.here() else {
            return None;
        };
        let child = |(name, e): (&Rc<[u8]>, _)| (name.to_vec(), self.0.node(node, name, e));
        Some(entries.iter().map(child).collect())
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
        // Waited for when it was opened (`Files::wait_for`).
        let Poll::Ready(Ok(entries)) = d.entries.here() else {
            return Err(Errno::EIO);
        };
        let parent = self.view.nodes.borrow()[self.node].1;
        let children: Vec<(Rc<[u8]>, usize, u8)> = entries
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
