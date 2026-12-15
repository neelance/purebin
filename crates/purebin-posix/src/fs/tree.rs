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
//! A tree is a directory, a file, a symbolic link or nothing, by what its
//! root holds. [`at`](Tree::at) gives the tree at a path of another,
//! whatever is there. [`Tree::empty`] and the updates make directories.
//!
//! Every tree has an [`identity`](Tree::identity), which says what it
//! holds: its hash, or for a *named* tree ([`Tree::named`]) its name, and
//! the name and the path for the tree at a path of it. An
//! [`overlay`](Tree::overlay)'s is made of its layers' identities, so
//! it's the same whether the runs behind them executed or hit. A named
//! tree's identities are known before its contents are here (a store
//! path's tree, before it's fetched), and an empty named tree can stand
//! for a value (the world, what a server serves). Read tracking records
//! named trees' identities ([`Reads`](super::Reads)). Several identities
//! for the same contents only cost a cache miss.
//!
//! A directory may be here only by its hash, its entries listed on the
//! first look inside ([`Listing`], [`Tree::listed`]). A host directory's
//! tree is one: the host hashes it. Its hash is the same as if its
//! entries were here, and is checked against them when they come.
//!
//! A whole tree may come later ([`Tree::stored`]), e.g. a run's output
//! the action cache has by its hash. Until [`here`](Tree::here) says it's
//! here, it has no contents to look at, and the tree at a path of it, or
//! an overlay over or under it, comes later too: the tree at a path of
//! it comes from its store on its own ([`Load::load_at`]). A run waits
//! for its inputs to be here before it decides.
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

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{OnceCell, RefCell};
use core::task::{Poll, ready};
use core::{ptr, str};

use futures_util::future::{FutureExt, LocalBoxFuture, Shared};

use purebin_machine::hash::{Sha256, sha256};
use purebin_machine::syscall::Errno;
use purebin_machine::{Bytes, clock, hash};

use super::{Access, DT_DIR, DT_LNK, DT_REG, FileSystem, Path, join, put_listing};
use crate::fd::{OpenFile, S_IFDIR, S_IFLNK, S_IFREG, Stat, copy_at};

/// An immutable tree of files, directories and links, as a value.
#[derive(Clone)]
pub struct Tree {
    /// `None` is nothing, unless the contents come later.
    root: Option<Entry>,
    id: Id,
    later: Option<Rc<Later>>,
}

/// Where a tree's contents come from when they come later
/// ([`Tree::stored`]).
pub trait Load {
    /// The tree, once here (or [`Lost`]); else asks for it and is
    /// pending: whoever needs it asks again once what it comes from moved
    /// (the graph, after the cache's step).
    fn load(&self) -> Poll<Result<Tree, Lost>>;

    /// The hash of the tree at `path` (normalized) of the tree it loads,
    /// answering as [`load`](Self::load) does. By default it's computed
    /// from the tree loaded; a store may know it without the contents.
    /// Once it has answered, it answers at once when asked again.
    fn hash_at(&self, path: &[u8]) -> Poll<Result<[u8; 32], Lost>> {
        self.load().map_ok(|t| t.at_bytes(path).hash())
    }

    /// The tree at `path` (normalized) of the tree it loads, answering as
    /// [`load`](Self::load) does: what a program reading only that part
    /// needs. By default it's cut from the tree loaded; a store may have
    /// the part on its own.
    fn load_at(&self, path: &[u8]) -> Poll<Result<Tree, Lost>> {
        self.load().map_ok(|t| t.at_bytes(path))
    }
}

/// Contents to come ([`Tree::here`]), what they are once here, and their
/// hash once known ([`Tree::identified`]).
struct Later {
    how: How,
    got: OnceCell<Option<Entry>>,
    hash: OnceCell<[u8; 32]>,
    version: OnceCell<[u8; 32]>,
}

enum How {
    /// A tree whose hash is known, brought by a [`Load`].
    Stored([u8; 32], Rc<dyn Load>),
    /// The tree at a path of one that comes later.
    At(Tree, Rc<[u8]>),
    /// An overlay ([`Tree::overlay`]) one of whose layers comes later: its
    /// layers are its id's.
    Overlay,
}

impl Later {
    fn new(how: How) -> Option<Rc<Later>> {
        Some(Rc::new(Later {
            how,
            got: OnceCell::new(),
            hash: OnceCell::new(),
            version: OnceCell::new(),
        }))
    }

    /// True if it's `other` or comes the same way from the same trees.
    fn same(&self, other: &Later) -> bool {
        ptr::eq(self, other)
            || match (&self.how, &other.how) {
                (How::Stored(a, _), How::Stored(b, _)) => a == b,
                (How::At(a, p), How::At(b, q)) => p == q && a.is(b),
                _ => false,
            }
    }
}

#[derive(Clone)]
enum Id {
    /// Its hash.
    Merkle,
    Named(Rc<Named>),
    /// The layers an [`overlay`](Tree::overlay) put together.
    Overlay(Rc<Overlay>),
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
}

struct Overlay {
    /// Bottom first; none is an overlay itself.
    layers: Rc<[Tree]>,
    id: OnceCell<String>,
    /// Of many layers, once none is still to come: the directories looked
    /// up so far, each with its layers' entries ([`Index`]).
    index: RefCell<Index>,
}

/// An overlay's directories, by path, as lookups need them: each one's
/// entries in every layer that has a directory there, by name, the
/// layers in order. Finding which layers supply a path ([`supplying`])
/// then looks at the layers that have something on the way to it, not at
/// every layer: an overlay of a map's outputs has thousands, and read
/// tracking asks at every lookup (`Tree::named_at`).
#[derive(Default)]
struct Index {
    /// The layers whose root is a file or a link.
    root_hiders: Vec<usize>,
    dirs: BTreeMap<Vec<u8>, Rc<Names>>,
}

/// A directory of an overlay: each name there, with the layers that have
/// it (in order) and what each has.
type Names = BTreeMap<Rc<[u8]>, Vec<(usize, Entry)>>;

/// Most layers an overlay looks through one by one: more get an
/// [`Index`].
const INDEXED_FROM: usize = 16;

impl Overlay {
    /// [`pick`] of `path` in it, which the caller knows has no layer still
    /// to come.
    fn pick_settled(&self, path: &[u8]) -> Option<Pick> {
        if self.layers.len() < INDEXED_FROM {
            return pick(&self.layers, path);
        }
        let supply = self.supplying_indexed(&components(path));
        debug_assert!(
            supplying(&self.layers, path).is_some_and(|s| s.shape() == supply.shape()),
            "an overlay's index disagrees with its layers at {:?}",
            String::from_utf8_lossy(path)
        );
        Some(pick_from(&self.layers, supply))
    }

    /// [`supplying`], through the index: the same choice, from the layers
    /// that hold a file or a link on the way to the path, or anything at
    /// it.
    fn supplying_indexed(&self, names: &[Rc<[u8]>]) -> Supply {
        enum Seen {
            Above,
            At(Entry),
        }
        let mut seen: Vec<(usize, Seen)> = Vec::new();
        let mut node = self.names_at(b"", None);
        if !names.is_empty() {
            let hiders = &self.index.borrow().root_hiders;
            seen.extend(hiders.iter().map(|&i| (i, Seen::Above)));
        }
        let mut prefix = Vec::new();
        for (k, name) in names.iter().enumerate() {
            let Some(list) = node.get(name) else { break };
            if k + 1 == names.len() {
                seen.extend(list.iter().map(|(i, e)| (*i, Seen::At(e.clone()))));
                break;
            }
            let dirs = list.iter().filter(|(_, e)| matches!(e, Entry::Dir(_))).count();
            seen.extend(
                list.iter()
                    .filter(|(_, e)| !matches!(e, Entry::Dir(_)))
                    .map(|(i, _)| (*i, Seen::Above)),
            );
            if dirs == 0 {
                break;
            }
            prefix.extend_from_slice(b"/");
            prefix.extend_from_slice(name);
            node = self.names_at(&prefix, Some(list));
        }
        // From the top, as `supplying` goes.
        seen.sort_by_key(|a| core::cmp::Reverse(a.0));
        let mut found: Vec<(usize, Entry)> = Vec::new();
        let mut hidden = false;
        for (i, s) in seen {
            match s {
                Seen::Above => {
                    hidden = true;
                    break;
                }
                Seen::At(e @ Entry::Dir(_)) => found.push((i, e)),
                Seen::At(e) => {
                    if found.is_empty() {
                        found.push((i, e));
                    }
                    break;
                }
            }
        }
        found.reverse();
        Supply::of(found, hidden)
    }

    /// The directory of it at `prefix` (`b""`, or `/`-separated names
    /// each after a `/`), made from `list` (what the layers have there,
    /// from the directory above) if it isn't made yet.
    fn names_at(&self, prefix: &[u8], list: Option<&[(usize, Entry)]>) -> Rc<Names> {
        if let Some(n) = self.index.borrow().dirs.get(prefix) {
            return n.clone();
        }
        let mut names = Names::new();
        let mut add = |i: usize, d: &Dir| {
            for (name, e) in d.entries() {
                names.entry(name.clone()).or_default().push((i, e.clone()));
            }
        };
        let mut hiders = Vec::new();
        match list {
            Some(list) => {
                for (i, e) in list {
                    if let Entry::Dir(d) = e {
                        add(*i, d);
                    }
                }
            }
            None => {
                for (i, t) in self.layers.iter().enumerate() {
                    match t.root() {
                        Some(Entry::Dir(d)) => add(i, &d),
                        Some(_) => hiders.push(i),
                        None => {}
                    }
                }
            }
        }
        let names = Rc::new(names);
        let mut index = self.index.borrow_mut();
        if list.is_none() {
            index.root_hiders = hiders;
        }
        index.dirs.insert(prefix.to_vec(), names.clone());
        names
    }
}

#[derive(Default)]
struct Dir {
    entries: BTreeMap<Rc<[u8]>, Entry>,
    /// Only a listed directory has it: its entries, listed on the first
    /// look.
    listed: Option<Unlisted>,
    hash: OnceCell<[u8; 32]>,
}

struct File {
    contents: Contents,
    size: usize,
    hash: OnceCell<[u8; 32]>,
}

enum Contents {
    /// Bytes here, and their SHA-256 once computed.
    Here(Bytes, OnceCell<[u8; 32]>),
    /// A fetched file: the future of its bytes, which keeps them once they
    /// came, and their SHA-256.
    Fetched(Fetch, [u8; 32]),
}

/// Where a file's bytes come from when a tree has it only by hash and
/// size ([`TreeBuilder::file_fetched`]), as the action cache's trees do:
/// a future of them, made once per file and shared: an `async` block, or
/// a `poll_fn` over a source many files share (a blob of several), as
/// `bytes.boxed_local().shared()` (`futures_util::FutureExt`). Every
/// program that opens the file awaits a clone, the bytes are asked for
/// once (on the first poll), and once they came every clone has them.
pub type Fetch = Shared<LocalBoxFuture<'static, Result<Bytes, Lost>>>;

/// A fetched file's bytes can't be had, for whatever reason (gone from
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

/// A directory known by its hash, and its entries once listed.
struct Unlisted {
    listing: Rc<dyn Listing>,
    path: Vec<u8>,
    entries: OnceCell<BTreeMap<Rc<[u8]>, Entry>>,
}

impl Dir {
    fn listed(listing: Rc<dyn Listing>, path: Vec<u8>, hash: [u8; 32]) -> Dir {
        Dir {
            listed: Some(Unlisted {
                listing,
                path,
                entries: OnceCell::new(),
            }),
            hash: OnceCell::from(hash),
            ..Dir::default()
        }
    }
}

impl Unlisted {
    fn entries(&self, hash: &[u8; 32]) -> &BTreeMap<Rc<[u8]>, Entry> {
        self.entries.get_or_init(|| {
            let mut entries = BTreeMap::new();
            for (name, l) in self.listing.list(&self.path, hash) {
                let e = match l {
                    Listed::File { size, sha, fetch } => Entry::File(Rc::new(File {
                        contents: Contents::Fetched(fetch, sha),
                        size,
                        hash: OnceCell::new(),
                    })),
                    Listed::Dir(h) => {
                        let path = join(&self.path, &name);
                        Entry::Dir(Rc::new(Dir::listed(self.listing.clone(), path, h)))
                    }
                    Listed::Link(t) => Entry::Link(t),
                };
                entries.insert(name, e);
            }
            if hash_entries(&entries) != *hash {
                purebin_machine::klog!(
                    "tree: the listing of /{} doesn't match its hash",
                    str::from_utf8(&self.path).unwrap_or("?")
                );
            }
            entries
        })
    }
}

impl File {
    fn of(bytes: Bytes) -> File {
        File {
            size: bytes.len(),
            contents: Contents::Here(bytes, OnceCell::new()),
            hash: OnceCell::new(),
        }
    }

    /// Its contents, if here (a fetched file's are asked for if not):
    /// there's no other way to its bytes, so no caller can take bytes that
    /// aren't here yet for an empty file.
    fn here(&self) -> Option<Bytes> {
        match &self.contents {
            Contents::Here(b, _) => Some(b.clone()),
            Contents::Fetched(f, _) => f.clone().now_or_never()?.ok(),
        }
    }

    /// Its bytes' SHA-256, known without them for a fetched file, and
    /// computed once for bytes here.
    fn sha(&self) -> [u8; 32] {
        match &self.contents {
            Contents::Fetched(_, sha) => *sha,
            Contents::Here(b, sha) => *sha.get_or_init(|| sha256(b)),
        }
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
            Entry::File(f)
                if f.hash.get().is_none() && matches!(f.contents, Contents::Here(..)) =>
            {
                None
            }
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

    /// Everything in it. A listed directory is listed now, unless it was.
    fn entries(&self) -> &BTreeMap<Rc<[u8]>, Entry> {
        match &self.listed {
            None => &self.entries,
            Some(l) => l.entries(self.hash.get().expect("a listed directory has its hash")),
        }
    }

    fn hash(&self) -> [u8; 32] {
        *self.hash.get_or_init(|| hash_entries(&self.entries))
    }
}

/// The hash of nothing (a path where nothing is), which differs from an
/// empty directory's.
fn nothing_hash() -> [u8; 32] {
    sha256(b"n\0")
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

/// The root of `layers` (bottom first, all here) overlaid ([`merge`]).
fn merged_root(layers: &[Tree]) -> Option<Entry> {
    let roots: Vec<Entry> = layers.iter().filter_map(Tree::root).collect();
    (!roots.is_empty()).then(|| merge(&roots))
}

/// `entries` (bottom first, at least one) overlaid: the topmost file or
/// link wins, and hides what's below it; the directories above it are
/// overlaid name by name. An entry only one of them has is shared. Goes
/// as deep as the directories, however many entries there are.
fn merge(entries: &[Entry]) -> Entry {
    let start = entries
        .iter()
        .rposition(|e| !matches!(e, Entry::Dir(_)))
        .map_or(0, |i| i + 1);
    let dirs = &entries[start..];
    match dirs {
        [] => entries[entries.len() - 1].clone(),
        [one] => one.clone(),
        _ => {
            let mut by_name: BTreeMap<Rc<[u8]>, Vec<Entry>> = BTreeMap::new();
            for d in dirs {
                let Entry::Dir(d) = d else { unreachable!() };
                for (name, e) in d.entries() {
                    by_name.entry(name.clone()).or_default().push(e.clone());
                }
            }
            let entries = by_name
                .into_iter()
                .map(|(name, es)| {
                    let e = match &es[..] {
                        [one] => one.clone(),
                        _ => merge(&es),
                    };
                    (name, e)
                })
                .collect();
            Entry::Dir(Rc::new(Dir {
                entries,
                ..Dir::default()
            }))
        }
    }
}

/// Which layers of an overlay supply a path ([`supplying`]).
enum Supply {
    /// A layer has a file or a link above it, before any has something
    /// at it.
    Hidden,
    /// No layer has anything there.
    Nothing,
    /// These layers (bottom first) and what each has there: one with a
    /// file or a link, or those with directories.
    Layers(Vec<(usize, Entry)>),
}

/// Which of `layers` (bottom first) supply `path`, looked at from the top:
/// a layer with nothing there is skipped; one with a file or a link
/// supplies it unless a directory above does, and hides the layers below,
/// as one with a file or a link above the path does. `None` if a layer
/// whose contents are still to come is reached first.
fn supplying(layers: &[Tree], path: &[u8]) -> Option<Supply> {
    let names = components(path);
    let mut found: Vec<(usize, Entry)> = Vec::new();
    let mut hidden = false;
    'layers: for (i, t) in layers.iter().enumerate().rev() {
        if t.pending() {
            return None;
        }
        let mut cur = t.root();
        for name in &names {
            cur = match cur {
                Some(Entry::Dir(d)) => d.get(name),
                Some(_) => {
                    hidden = true; // by a file or link above
                    break 'layers;
                }
                None => continue 'layers,
            };
        }
        match cur {
            None => {}
            Some(e @ Entry::Dir(_)) => found.push((i, e)),
            Some(e) => {
                if found.is_empty() {
                    found.push((i, e));
                }
                break;
            }
        }
    }
    found.reverse();
    Some(Supply::of(found, hidden))
}

impl Supply {
    /// Of the layers found (bottom first), and whether a file or a link
    /// above the path was reached.
    fn of(found: Vec<(usize, Entry)>, hidden: bool) -> Supply {
        if !found.is_empty() {
            Supply::Layers(found)
        } else if hidden {
            Supply::Hidden
        } else {
            Supply::Nothing
        }
    }

    /// Which it is and which layers: to compare two.
    fn shape(&self) -> (u8, Vec<usize>) {
        match self {
            Supply::Hidden => (0, Vec::new()),
            Supply::Nothing => (1, Vec::new()),
            Supply::Layers(found) => (2, found.iter().map(|(i, _)| *i).collect()),
        }
    }
}

/// What the tree at a path of an overlay is, by its layers: the one
/// decision both that tree ([`Tree::at`]) and its identity
/// ([`Tree::named_at`]) are made from, so they can't name different
/// contents.
enum Pick {
    /// Nothing: a layer has a file or a link above the path.
    Hidden,
    /// Layer `i`'s own tree at the path, identity and all.
    Layer(usize),
    /// The overlay of these layers' trees at the path (bottom first,
    /// at least two, none that [`kept`] drops).
    Layers(Vec<usize>),
}

/// The tree at `path` of the overlay of `layers`, as [`Pick`]; `None` if a
/// layer whose contents are still to come is reached first. Of the
/// layers that [`supplying`] finds, those [`kept`] drops go.
fn pick(layers: &[Tree], path: &[u8]) -> Option<Pick> {
    Some(pick_from(layers, supplying(layers, path)?))
}

/// [`pick`], from what [`supplying`] found.
fn pick_from(layers: &[Tree], supply: Supply) -> Pick {
    match supply {
        Supply::Hidden => Pick::Hidden,
        Supply::Nothing => Pick::Layer(0),
        Supply::Layers(found) => {
            // None is pending (`supplying`), so each one's tree at the
            // path is unnamed exactly if the layer is, and holds `e`.
            let keep = kept(
                &found
                    .iter()
                    .map(|(i, e)| (matches!(layers[*i].id, Id::Merkle), Has::of(Some(e))))
                    .collect::<Vec<_>>(),
            );
            match keep[..] {
                [k] => Pick::Layer(found[k].0),
                _ => Pick::Layers(keep.iter().map(|&k| found[k].0).collect()),
            }
        }
    }
}

/// Which of `layers` (bottom first) hold what the tree at `path` of their
/// overlay holds, by [`pick`]: none where nothing is or it's hidden.
/// `None` if a layer whose contents are still to come is reached first.
pub(super) fn supplying_layers(layers: &[Tree], path: &[u8]) -> Option<Vec<usize>> {
    if let Supply::Hidden | Supply::Nothing = supplying(layers, path)? {
        return Some(Vec::new());
    }
    Some(match pick(layers, path)? {
        Pick::Hidden => Vec::new(),
        Pick::Layer(i) => alloc::vec![i],
        Pick::Layers(keep) => keep,
    })
}

/// What a layer holds, as far as [`kept`] looks.
#[derive(Clone, Copy, PartialEq)]
enum Has {
    Nothing,
    EmptyDir,
    /// A directory with something in it, or contents still to come.
    Dir,
    /// A file or a link.
    Other,
}

impl Has {
    fn of(root: Option<&Entry>) -> Has {
        match root {
            None => Has::Nothing,
            Some(e @ Entry::Dir(_)) if e.hash() == Tree::empty().hash() => Has::EmptyDir,
            Some(Entry::Dir(_)) => Has::Dir,
            Some(_) => Has::Other,
        }
    }

    /// Of a tree: one whose contents are to come counts as a directory.
    fn of_tree(t: &Tree) -> Has {
        if t.pending() {
            Has::Dir
        } else {
            Has::of(t.root().as_ref())
        }
    }
}

/// Which of an overlay's layers (bottom first; each unnamed and here,
/// and what it holds) it keeps, bottom first: the rule of
/// [`Tree::overlay`]. An unnamed layer that is nothing goes, and an
/// unnamed empty directory under a kept layer, or right over a directory.
/// The bottom one of layers that hold something is kept.
fn kept(layers: &[(bool, Has)]) -> Vec<usize> {
    let mut kept: Vec<usize> = Vec::new(); // top first
    for (i, &(unnamed, has)) in layers.iter().enumerate().rev() {
        if unnamed {
            match has {
                Has::Nothing => continue,
                Has::EmptyDir => {
                    let below = layers[..i].iter().rev().find(|(_, h)| *h != Has::Nothing);
                    let dir = |h: Has| matches!(h, Has::EmptyDir | Has::Dir);
                    if !kept.is_empty() || below.is_some_and(|(_, h)| dir(*h)) {
                        continue;
                    }
                }
                Has::Dir | Has::Other => {}
            }
        }
        kept.push(i);
    }
    kept.reverse();
    kept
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
                _ if entry.is_none() => {
                    return Dir {
                        entries,
                        ..Dir::default()
                    };
                } // nothing to remove
                _ => put(&empty, rest, entry),
            };
            entries.insert(name.clone(), Entry::Dir(Rc::new(sub)));
        }
    }
    Dir {
        entries,
        ..Dir::default()
    }
}

impl Tree {
    /// An empty directory.
    pub fn empty() -> Tree {
        Tree::of(Rc::new(Dir::default()))
    }

    /// Nothing: what [`at`](Self::at) gives where nothing is.
    pub fn nothing() -> Tree {
        Tree {
            root: None,
            id: Id::Merkle,
            later: None,
        }
    }

    fn of(root: Rc<Dir>) -> Tree {
        Tree {
            root: Some(Entry::Dir(root)),
            id: Id::Merkle,
            later: None,
        }
    }

    /// The tree whose hash is `hash`, its contents brought by `load` when
    /// something asks ([`here`](Self::here)). Until then it has none to
    /// look at. E.g. a run's output the action cache has stored.
    pub fn stored(hash: [u8; 32], load: Rc<dyn Load>) -> Tree {
        Tree {
            root: None,
            id: Id::Merkle,
            later: Later::new(How::Stored(hash, load)),
        }
    }

    /// Ready once its contents are here (or [`Lost`]). If they come later
    /// and aren't here yet, asks for them and is pending. Until then it
    /// looks like nothing.
    pub fn here(&self) -> Poll<Result<(), Lost>> {
        self.come(true)
    }

    /// [`here`](Self::here), and its contents kept once they are. `ask`:
    /// asks its store for what isn't here; else only looks (pending then).
    fn come(&self, ask: bool) -> Poll<Result<(), Lost>> {
        let Some(l) = &self.later else { return Poll::Ready(Ok(())) };
        if l.got.get().is_some() {
            return Poll::Ready(Ok(()));
        }
        let root = match &l.how {
            How::Stored(_, load) if ask => ready!(load.load())?.root(),
            How::Stored(..) => return Poll::Pending,
            // Only the part, from its store, unless the whole is here.
            How::At(t, p) => match t.later.as_ref().map(|l| &l.how) {
                Some(How::Stored(_, load)) if ask && !t.settle() => {
                    ready!(load.load_at(p))?.root()
                }
                _ => {
                    ready!(t.come(ask))?;
                    t.entry(p)
                }
            },
            How::Overlay => {
                for l in self.layers() {
                    ready!(l.come(ask))?;
                }
                merged_root(self.layers())
            }
        };
        let _ = l.got.set(root);
        Poll::Ready(Ok(()))
    }

    /// Ready once its [`identity`](Self::identity) is known, else asks
    /// for it, answering as [`here`](Self::here) does. The tree at a path
    /// of a stored one is identified by its store's record
    /// ([`Load::hash_at`]), without its contents; an overlay once its
    /// layers are.
    pub fn identified(&self) -> Poll<Result<(), Lost>> {
        if let Id::Overlay(o) = &self.id {
            for l in o.layers.iter() {
                ready!(l.identified())?;
            }
            return Poll::Ready(Ok(()));
        }
        let Some(l) = &self.later else { return Poll::Ready(Ok(())) };
        if l.hash.get().is_some() || self.settle() {
            return Poll::Ready(Ok(()));
        }
        let hash = match &l.how {
            How::Stored(..) => return Poll::Ready(Ok(())),
            How::At(t, p) => match t.later.as_ref().map(|l| &l.how) {
                Some(How::Stored(_, load)) => ready!(load.hash_at(p))?,
                _ => return self.here(),
            },
            How::Overlay => return self.here(),
        };
        let _ = l.hash.set(hash);
        Poll::Ready(Ok(()))
    }

    /// True if its contents are here, made so if what they come from is.
    /// Asks for nothing; [`here`](Self::here) asks.
    fn settle(&self) -> bool {
        self.come(false) == Poll::Ready(Ok(()))
    }

    /// True if its contents are here. Asks for nothing;
    /// [`here`](Self::here) asks.
    pub fn is_here(&self) -> bool {
        self.settle()
    }

    fn pending(&self) -> bool {
        !self.settle()
    }

    /// Its layers if it's an overlay, bottom first; else none.
    fn layers(&self) -> &[Tree] {
        match &self.id {
            Id::Overlay(o) => &o.layers,
            _ => &[],
        }
    }

    /// What it holds; nothing while its contents are to come.
    fn root(&self) -> Option<Entry> {
        match &self.later {
            None => self.root.clone(),
            Some(l) => {
                self.settle();
                l.got.get().cloned().flatten()
            }
        }
    }

    /// Its [`hash`](Self::hash), or, while its contents are to come and
    /// the hash is unknown, one that stands for what they come from. It's
    /// equal while it's the same tree; the contents' arrival doesn't
    /// change it.
    #[doc(hidden)]
    pub fn version(&self) -> [u8; 32] {
        let Some(l) = self
            .later
            .as_ref()
            .filter(|l| matches!(l.how, How::At(..) | How::Overlay))
        else {
            return self.hash();
        };
        *l.version.get_or_init(|| {
            let mut h = Sha256::new();
            match &l.how {
                How::At(t, p) => {
                    h.update(b"at\0");
                    h.update(&t.version());
                    h.update(p);
                }
                How::Overlay => {
                    h.update(b"overlay\0");
                    for l in self.layers() {
                        h.update(&l.version());
                    }
                }
                How::Stored(..) => unreachable!(),
            }
            h.finish()
        })
    }

    /// Its root directory; an empty one if it's a file, a link or
    /// nothing, which is where an update starts. Panics, naming `what`
    /// was asked, if its contents aren't here yet: they'd look like
    /// nothing, and an update or a listing of them would silently start
    /// from an empty tree (a harness bug: [`here`](Self::here) first).
    fn root_dir(&self, what: core::fmt::Arguments<'_>) -> Rc<Dir> {
        assert!(
            !self.pending(),
            "tree: {what} on a tree whose contents aren't here yet"
        );
        match &self.root() {
            Some(Entry::Dir(d)) => d.clone(),
            _ => Rc::new(Dir::default()),
        }
    }

    /// This tree, named `name`. It's identified by the name
    /// ([`identity`](Self::identity)), and the tree at a path of it
    /// ([`at`](Self::at)) by the name and the path, not by their contents,
    /// which needn't be here yet. For contents a name already says: a
    /// store path's (`/nix/store/<hash>-<name>`), or a value an empty tree
    /// stands for (the world: `purebin_run::world`). An update makes an
    /// unnamed tree.
    pub fn named(self, name: impl Into<Rc<str>>) -> Tree {
        Tree {
            root: self.root,
            id: Named::id(name.into()),
            later: self.later,
        }
    }

    /// True if its paths are told apart by what is there, because its
    /// identity (its hash) says nothing of them without its contents.
    /// False for a named tree or an overlay.
    pub(super) fn by_contents(&self) -> bool {
        matches!(self.id, Id::Merkle)
    }

    /// Its name, if it's [`named`](Self::named).
    pub fn name(&self) -> Option<&Rc<str>> {
        match &self.id {
            Id::Named(n) => Some(&n.name),
            _ => None,
        }
    }

    /// What it holds, as a value. A named tree's is `name:<name>`. An
    /// overlay's is `overlay:<hex>`, a SHA-256 over its layers' identities
    /// in order, the same however they were grouped. Neither needs
    /// contents. Any other tree's is
    /// `sha256:<hex>`, its [`hash`](Self::hash).
    pub fn identity(&self) -> String {
        match &self.id {
            Id::Named(n) => alloc::format!("name:{}", n.name),
            Id::Merkle => alloc::format!("sha256:{}", hash::hex(&self.hash())),
            Id::Overlay(o) => {
                o.id.get_or_init(|| {
                    let mut h = Sha256::new();
                    h.update(b"o\0");
                    for (i, l) in o.layers.iter().enumerate() {
                        if i > 0 {
                            h.update(b"\0");
                        }
                        h.update(l.identity().as_bytes());
                    }
                    alloc::format!("overlay:{}", hash::hex(&h.finish()))
                })
                .clone()
            }
        }
    }

    /// The overlay of `layers` (bottom first, none an overlay), whose root
    /// is `root` if known. Layers that add nothing go ([`kept`]).
    /// Shortcut: a layer whose contents are to come counts as a directory
    /// (they're a run's output, or a stored tree), so which layers go
    /// doesn't change when they come, nor does the identity. Of none left
    /// it's nothing, of one that layer itself.
    fn layered(layers: Vec<Tree>, root: Option<Option<Entry>>) -> Tree {
        let shapes: Vec<(bool, Has)> = layers
            .iter()
            .map(|t| (matches!(t.id, Id::Merkle) && !t.pending(), Has::of_tree(t)))
            .collect();
        let keep = kept(&shapes);
        let mut layers: Vec<Option<Tree>> = layers.into_iter().map(Some).collect();
        let kept: Vec<Tree> = keep.iter().filter_map(|&k| layers[k].take()).collect();
        Tree::overlay_of(kept, root)
    }

    /// The overlay of `layers` as they are (bottom first, none an overlay,
    /// none that [`kept`] drops), whose root is `root` if known. Of none
    /// it's nothing, of one that layer itself.
    fn overlay_of(mut kept: Vec<Tree>, root: Option<Option<Entry>>) -> Tree {
        match kept.len() {
            0 => return Tree::nothing(),
            1 => return kept.pop().expect("one layer"),
            _ => {}
        }
        let layers: Rc<[Tree]> = kept.into();
        let pending = layers.iter().any(Tree::pending);
        let root = if pending {
            None
        } else {
            root.unwrap_or_else(|| merged_root(&layers))
        };
        let later = pending.then(|| Later::new(How::Overlay)).flatten();
        Tree {
            root,
            id: Id::Overlay(Rc::new(Overlay {
                layers,
                id: OnceCell::new(),
                index: RefCell::default(),
            })),
            later,
        }
    }

    /// The tree at `path` of it, whatever is there. `path` is relative to
    /// its root or absolute; `""` is itself. The result is shared, not
    /// copied, and links aren't followed.
    ///
    /// Of a named tree, it's named by the name and the path
    /// (`<name>/<path>`), whether its contents are here or not. Of an
    /// overlay, it's decided by its layers from the top ([`pick`]):
    /// nothing if one has a file or a link above `path` before any has
    /// something at it; the one layer's tree at `path`, identity and all,
    /// if one supplies it (a file, a link, the only directory that adds
    /// something), or the bottom layer's if none has anything there; else
    /// the overlay of the directories there.
    pub fn at(&self, path: &str) -> Tree {
        self.at_bytes(path.as_bytes())
    }

    /// The identity of the tree at `path` (bytes) if that tree is named:
    /// as `self.at_bytes(path)`'s, without making it (both from [`pick`]).
    /// Through an overlay of thousands of layers (a map's outputs) it
    /// makes no tree per layer, as read tracking asks at every lookup.
    pub(super) fn named_at(&self, path: &[u8]) -> Option<String> {
        let path = Path::parse(path).unwrap_or_else(|_| panic!("tree: path too long"));
        let p = path.as_bytes();
        match &self.id {
            Id::Named(n) if p.is_empty() => Some(alloc::format!("name:{}", n.name)),
            _ if p.is_empty() => None,
            // What comes later is unnamed (as `at_bytes`).
            Id::Overlay(o) => match self.pick_in(o, p)? {
                Pick::Layer(i) => o.layers[i].named_at(p),
                Pick::Hidden | Pick::Layers(_) => None,
            },
            _ if self.later.is_some() => None,
            Id::Merkle => None,
            Id::Named(n) => Some(alloc::format!(
                "name:{}/{}",
                n.name,
                String::from_utf8_lossy(p)
            )),
        }
    }

    /// [`pick`] of `p` in `o`, its overlay: through `o`'s index once no
    /// layer is still to come.
    fn pick_in(&self, o: &Overlay, p: &[u8]) -> Option<Pick> {
        if self.pending() {
            pick(&o.layers, p)
        } else {
            o.pick_settled(p)
        }
    }

    /// [`at`](Self::at), for a path of bytes.
    pub(super) fn at_bytes(&self, path: &[u8]) -> Tree {
        let path = Path::parse(path).unwrap_or_else(|_| panic!("tree: path too long"));
        let p = path.as_bytes();
        if p.is_empty() {
            return self.clone();
        }
        match &self.id {
            // An overlay goes by its layers from the top, as far as they're
            // here.
            Id::Overlay(o) => match self.pick_in(o, p) {
                None => self.later_at(p),
                Some(Pick::Hidden) => Tree::nothing(),
                Some(Pick::Layer(i)) => o.layers[i].at_bytes(p),
                Some(Pick::Layers(keep)) => Tree::overlay_of(
                    keep.iter().map(|&i| o.layers[i].at_bytes(p)).collect(),
                    (!self.pending()).then(|| self.entry(p)),
                ),
            },
            _ if self.later.is_some() => self.later_at(p),
            Id::Merkle => Tree {
                root: self.entry(p),
                id: Id::Merkle,
                later: None,
            },
            Id::Named(n) => Tree {
                root: self.entry(p),
                id: Named::id(Rc::from(alloc::format!(
                    "{}/{}",
                    n.name,
                    String::from_utf8_lossy(p)
                ))),
                later: None,
            },
        }
    }

    /// The tree at `p` of it, whose contents come later (or came) since its
    /// own do: an unnamed one (a named tree never comes later).
    fn later_at(&self, p: &[u8]) -> Tree {
        let (from, path) = match self.later.as_ref().map(|l| &l.how) {
            Some(How::At(t, q)) => (t.clone(), Rc::from([&q[..], b"/", p].concat())),
            _ => (self.clone(), Rc::from(p)),
        };
        Tree {
            root: None,
            id: Id::Merkle,
            later: Later::new(How::At(from, path)),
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
    /// way are made. An update of a file, a link or nothing starts from an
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
        let mut cur = self.root()?;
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

    /// True if it is `other`: the same root and name, not merely equal
    /// contents. Trees to come are the same if they come the same way;
    /// overlays if their layers are the same.
    pub fn is(&self, other: &Tree) -> bool {
        if let (Id::Overlay(a), Id::Overlay(b)) = (&self.id, &other.id) {
            return Rc::ptr_eq(a, b)
                || (a.layers.len() == b.layers.len()
                    && a.layers.iter().zip(b.layers.iter()).all(|(a, b)| a.is(b)));
        }
        let same = match (&self.later, &other.later) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => match (&self.root, &other.root) {
                (Some(a), Some(b)) => a.same(b),
                (a, b) => a.is_none() && b.is_none(),
            },
            _ => false,
        };
        same && self.name() == other.name()
    }

    /// True if both trees hold the same node at `path`: shared, not a copy
    /// (an update shares what it didn't touch). Trees to come must be the
    /// same tree ([`is`](Self::is)).
    pub fn same_node(&self, other: &Tree, path: &str) -> bool {
        if self.pending() || other.pending() {
            return self.is(other);
        }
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
    /// there's no such part, or for trees named differently.
    pub(super) fn same_from(&self, other: &Tree, path: &[u8]) -> Option<usize> {
        if self.name() != other.name() {
            return None;
        }
        if self.pending() || other.pending() {
            return self.is(other).then_some(0);
        }
        let (mut a, mut b) = match (&self.root(), &other.root()) {
            (Some(a), Some(b)) => (a.clone(), b.clone()),
            (None, None) => return Some(0),
            _ => return None,
        };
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

    /// A SHA-256 over its contents. Nothing's is a constant of its own. A
    /// named tree's is over its name, so it's the same before its contents
    /// are here and after. A stored tree's is known before
    /// ([`stored`](Self::stored)), and so is the tree at a path of one once
    /// its store has answered ([`identified`](Self::identified)). Panics
    /// for any other tree whose contents are to come.
    pub fn hash(&self) -> [u8; 32] {
        if let Some(l) = &self.later {
            if let How::Stored(hash, _) = &l.how {
                return *hash;
            }
            if let Some(hash) = l.hash.get() {
                return *hash;
            }
            // The tree at a path of a stored one: its store knows, once
            // asked (`identified`).
            if let How::At(t, p) = &l.how
                && let Some(How::Stored(_, load)) = t.later.as_ref().map(|l| &l.how)
                && !self.settle()
                && let Poll::Ready(Ok(hash)) = load.hash_at(p)
            {
                let _ = l.hash.set(hash);
                return hash;
            }
        }
        assert!(
            !self.pending(),
            "tree: its contents aren't here yet: no hash"
        );
        match (&self.id, &self.root()) {
            (Id::Named(n), _) => *n.hash.get_or_init(|| {
                let mut h = Sha256::new();
                h.update(b"named\0");
                h.update(n.name.as_bytes());
                h.finish()
            }),
            (_, Some(e)) => e.hash(),
            (_, None) => nothing_hash(),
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
    /// is made of its layers' ([`identity`](Self::identity)); a layer that
    /// adds nothing (an unnamed empty directory over a directory, or
    /// nothing) goes, and of one layer left it's that layer itself.
    pub fn overlay(layers: &[Tree]) -> Tree {
        let mut flat = Vec::with_capacity(layers.len());
        for t in layers {
            match &t.id {
                Id::Overlay(o) => flat.extend(o.layers.iter().cloned()),
                _ => flat.push(t.clone()),
            }
        }
        // The given trees' roots, an overlay's already merged: folding one
        // layer at a time merges only what's new.
        let root = (!layers.iter().any(Tree::pending)).then(|| merged_root(layers));
        Tree::layered(flat, root)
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
    /// 0, whatever its kind. If the tree is nothing, or its contents
    /// aren't here yet, every lookup is `ENOENT`.
    pub fn view(&self) -> TreeFs {
        let root = self.root();
        let nothing = root.is_none();
        let root = root.unwrap_or_else(|| Entry::Dir(Rc::new(Dir::default())));
        TreeFs(Rc::new(View {
            dev: super::next_dev(),
            nothing,
            nodes: RefCell::new(alloc::vec![(root, 0)]),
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
        Rc::new(Dir {
            entries,
            ..Dir::default()
        })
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
        let f = File {
            contents: Contents::Fetched(fetch, sha),
            size,
            hash: OnceCell::new(),
        };
        self.put(path, Some(Build::Done(Entry::File(Rc::new(f)))));
    }

    /// A directory at `path`. One already there is kept, with what's in
    /// it.
    pub fn dir(&mut self, path: &str) {
        self.put(path, None);
    }

    /// `tree` at `path`, whatever its kind, shared, not copied. Nothing
    /// adds nothing.
    pub fn tree(&mut self, path: &str, tree: Tree) {
        if let Some(e) = tree.root() {
            self.put(path, Some(Build::Done(e)));
        }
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
    /// The tree is nothing, so there's no node 0.
    nothing: bool,
    /// Each node's entry and its parent's node; node 0 is the root.
    nodes: RefCell<Vec<(Entry, usize)>>,
    index: RefCell<BTreeMap<(usize, Rc<[u8]>), usize>>,
}

impl View {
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
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        if self.0.nothing {
            return Err(Errno::ENOENT);
        }
        let mut cur = 0;
        for name in path.split(|&b| b == b'/').filter(|c| !c.is_empty()) {
            let Entry::Dir(d) = self.0.entry(cur) else {
                return Err(Errno::ENOTDIR);
            };
            // The directory's own name for it: nothing to allocate.
            let (name, child) = d.entries().get_key_value(name).ok_or(Errno::ENOENT)?;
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
    fn fetch(&self, node: usize) -> Option<Fetch> {
        match self.0.entry(node) {
            Entry::File(f) => match &f.contents {
                Contents::Fetched(from, _) => Some(from.clone()),
                Contents::Here(..) => None,
            },
            _ => None,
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
        d.entries()
            .iter()
            .map(|(name, e)| (name.to_vec(), self.0.node(node, name, e)))
            .collect()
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
            .entries()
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
