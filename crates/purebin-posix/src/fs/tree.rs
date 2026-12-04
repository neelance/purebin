//! [`Tree`]: an immutable tree of files, directories and links, as a
//! value. Nothing changes a tree: an update returns a
//! new one that shares every directory and file it didn't touch, so a
//! clone is O(1) and an update O(depth).
//!
//! ```ignore
//! let t1 = purebin_posix::fs::Tree::empty().file("/src/a.txt", b"alpha\n");
//! let t2 = t1.file("/src/b.txt", b"beta\n");   // t1 is as it was
//! assert!(t1.hash() != t2.hash());
//! files.mount("/data", t2);                     // an input of a program
//! ```
//!
//! A tree's [`hash`](Tree::hash) is a SHA-256 over its contents (a
//! Merkle tree: each directory's over its sorted entries), computed when
//! first asked and kept in each node: equal contents, equal hash, however
//! they were built.
//!
//! A tree may be *named* ([`Tree::named`]): what is in it is then
//! identified by the name and its path ([`Tree::identity`]), not by its
//! contents, so its identities are known before its contents are here (a
//! store path's tree, before it's fetched), and an empty tree can stand
//! for a value (the world, what a server serves). Read tracking records
//! these identities ([`Reads`](super::Reads)); several identities for
//! the same contents only cost a cache miss.
//!
//! A snapshot of a file system that changes ([`Snapshot`](super::Snapshot):
//! a host directory) is a tree too, filled on demand: what is at a path,
//! a directory's names, a file's contents are taken from the file system
//! on the first look and kept, so the same look gives the same answer.
//! It has no Merkle hash (that would read everything): its
//! [`hash`](Tree::hash) names the snapshot instead.
//!
//! A file may be here only by its hash and size, its bytes fetched when
//! a program opens it ([`Fetch`]: a tree read from the action cache):
//! its hash is the same as if its bytes were here, and opening it waits
//! for them ([`FileSystem::fetch`]).
//!
//! File contents are [`Bytes`]: embedded, or frames shared with whoever
//! else holds them (the layer a run wrote them in, a program mapping
//! them), freed with the last. A tree is looked at through a view
//! ([`Tree::view`], a [`TreeFs`]): a variable makes one per tree it shows
//! and frees it once the next is shown and the kernel is idle.

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{OnceCell, RefCell};

use super::{Access, FileSystem, Path, put_listing, DT_DIR, DT_LNK, DT_REG};
use crate::fd::{OpenFile, S_IFDIR, S_IFLNK, S_IFREG, Stat, copy_at};
use purebin_machine::Bytes;
use purebin_machine::hash::{Sha256, sha256};
use purebin_machine::syscall::Errno;

/// An immutable tree of files, directories and links: an update returns
/// a new tree sharing everything it didn't touch; cloning shares it.
#[derive(Clone)]
pub struct Tree {
    root: Rc<Dir>,
    /// What identifies its contents, if a name does ([`Tree::named`]).
    name: Option<Rc<str>>,
}

#[derive(Default)]
struct Dir {
    entries: BTreeMap<Rc<[u8]>, Entry>,
    /// A snapshot's directory: its entries come from there, on demand.
    lazy: Option<Lazy>,
    hash: OnceCell<[u8; 32]>,
}

struct File {
    bytes: OnceCell<Bytes>,
    size: usize,
    exec: bool,
    /// A snapshot's file: its bytes are read from there on first need.
    lazy: Option<(Rc<Origin>, Vec<u8>)>,
    /// A fetched file's: where its bytes come from, and their SHA-256.
    fetch: Option<(Rc<dyn Fetch>, [u8; 32])>,
    hash: OnceCell<[u8; 32]>,
}

/// Where a file's bytes come from when a tree has it only by hash and
/// size ([`TreeBuilder::file_fetched`]; the action cache's trees): asked
/// when a program opens the file.
pub trait Fetch {
    /// The bytes, once here; else asks for them: `Err(Some(key))`, what
    /// [`thread::wake`](purebin_machine::thread::wake) is called with when
    /// they come, or `Err(None)` if they can't be had.
    fn get(&self) -> Result<Bytes, Option<u64>>;
}

/// What a snapshot's tree is taken from: a file system, and the record
/// of what was taken (checked against it again: [`Snapshot`](super::Snapshot)).
pub(super) struct Origin {
    pub(super) fs: &'static dyn FileSystem,
    pub(super) reads: &'static super::Reads,
    /// Which snapshot (its tree's [`hash`](Tree::hash)).
    pub(super) id: u64,
}

/// A snapshot's directory at `path` (in its file system): the names
/// looked up, with what was there, and all its names once listed.
struct Lazy {
    origin: Rc<Origin>,
    path: Vec<u8>,
    seen: RefCell<BTreeMap<Rc<[u8]>, Option<Entry>>>,
    names: OnceCell<Vec<Rc<[u8]>>>,
}

impl Lazy {
    fn child(&self, name: &[u8]) -> Vec<u8> {
        if self.path.is_empty() { name.to_vec() } else { [&self.path[..], b"/", name].concat() }
    }

    /// What is at `name`, taken on the first look.
    fn get(&self, name: &Rc<[u8]>) -> Option<Entry> {
        if let Some(e) = self.seen.borrow().get(name) {
            return e.clone();
        }
        let (fs, reads) = (self.origin.fs, self.origin.reads);
        let path = self.child(name);
        let node = fs.lookup(&path);
        reads.looked_up(&path, node);
        let entry = node.ok().map(|node| {
            let st = fs.stat(node);
            reads.stated(&path, &st);
            match st.file_type() {
                S_IFDIR => Entry::Dir(Rc::new(Dir { lazy: Some(Lazy { origin: self.origin.clone(), path, seen: RefCell::default(), names: OnceCell::new() }), ..Dir::default() })),
                S_IFLNK => {
                    let target = fs.readlink(node).unwrap_or_else(|| Rc::from(&b""[..]));
                    reads.read_link(&path, &target);
                    Entry::Link(target)
                }
                _ => Entry::File(Rc::new(File { bytes: OnceCell::new(), size: st.size as usize, exec: st.mode & 0o111 != 0, lazy: Some((self.origin.clone(), path)), fetch: None, hash: OnceCell::new() })),
            }
        });
        self.seen.borrow_mut().insert(name.clone(), entry.clone());
        entry
    }

    /// Everything in it: its names listed (once), each looked at.
    fn all(&self) -> BTreeMap<Rc<[u8]>, Entry> {
        let names = self.names.get_or_init(|| {
            let (fs, reads) = (self.origin.fs, self.origin.reads);
            let Ok(node) = fs.lookup(&self.path) else { return Vec::new() };
            if let Ok(listing) = fs.open(node, Access::READ) {
                reads.opened(&self.path, node, &listing);
            }
            fs.children(node).into_iter().map(|(name, _)| Rc::from(name)).collect()
        });
        names.iter().filter_map(|n| Some((n.clone(), self.get(n)?))).collect()
    }
}

impl File {
    fn of(bytes: Bytes, exec: bool) -> File {
        File { size: bytes.len(), bytes: OnceCell::from(bytes), exec, lazy: None, fetch: None, hash: OnceCell::new() }
    }

    /// Its contents; empty for a fetched file's not here yet (see
    /// [`here`](Self::here)).
    fn bytes(&self) -> Bytes {
        self.here().unwrap_or(Bytes::EMPTY)
    }

    /// Asks for a fetched file's bytes unless they're here: what
    /// [`Fetch::get`] says.
    fn fetch(&self) -> Result<(), Option<u64>> {
        match &self.fetch {
            Some((f, _)) if self.bytes.get().is_none() => {
                let b = f.get()?;
                let _ = self.bytes.set(b);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    /// Its contents, if here (a snapshot's: read on the first look; a
    /// fetched file's once fetched).
    fn here(&self) -> Option<Bytes> {
        if self.fetch.is_some() {
            return self.fetch().ok().and_then(|()| self.bytes.get().cloned());
        }
        Some(self.bytes
            .get_or_init(|| {
                let Some((origin, path)) = &self.lazy else { return Bytes::EMPTY };
                let Ok(node) = origin.fs.lookup(path) else { return Bytes::EMPTY };
                let Ok(file) = origin.fs.open(node, Access::READ) else { return Bytes::EMPTY };
                origin.reads.opened(path, node, &file);
                let data = origin.fs.contents(node).map(|b| b.to_vec()).or_else(|| super::read_all(origin.fs, node).ok()).unwrap_or_default();
                Bytes::copy_of(&data).unwrap_or(Bytes::EMPTY)
            })
            .clone())
    }

    /// Its bytes' SHA-256 (a fetched file's known without them).
    fn sha(&self) -> [u8; 32] {
        match &self.fetch {
            Some((_, sha)) => *sha,
            None => sha256(self.bytes().as_slice()),
        }
    }
}

#[derive(Clone)]
enum Entry {
    Dir(Rc<Dir>),
    File(Rc<File>),
    Link(Rc<[u8]>),
}

/// What is at a path of a [`Tree`] ([`Tree::get`]).
pub enum Item {
    Dir,
    File { bytes: Bytes, exec: bool },
    Link(Rc<[u8]>),
}

impl Entry {
    fn hash(&self) -> [u8; 32] {
        match self {
            Entry::Dir(d) => d.hash(),
            Entry::File(f) => *f.hash.get_or_init(|| {
                let mut h = Sha256::new();
                h.update(if f.exec { b"fx\0" } else { b"f-\0" });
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
    /// What is at `name` in it.
    fn get(&self, name: &Rc<[u8]>) -> Option<Entry> {
        match &self.lazy {
            None => self.entries.get(name).cloned(),
            Some(l) => l.get(name),
        }
    }

    /// Everything in it (a snapshot's directory: listed and looked at).
    fn entries(&self) -> Cow<'_, BTreeMap<Rc<[u8]>, Entry>> {
        match &self.lazy {
            None => Cow::Borrowed(&self.entries),
            Some(l) => Cow::Owned(l.all()),
        }
    }

    fn hash(&self) -> [u8; 32] {
        *self.hash.get_or_init(|| {
            let mut h = Sha256::new();
            if let Some(l) = &self.lazy {
                // Which snapshot and where: reading everything to hash it
                // would defeat taking only what's looked at.
                h.update(b"snapshot\0");
                h.update(&l.origin.id.to_le_bytes());
                h.update(&l.path);
                return h.finish();
            }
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

/// `path`'s components, normalized; panics on a bad path (a harness's).
fn components(path: &[u8]) -> Vec<Rc<[u8]>> {
    let p = Path::parse(path).unwrap_or_else(|_| panic!("tree: path too long"));
    p.as_bytes().split(|&b| b == b'/').filter(|c| !c.is_empty()).map(Rc::from).collect()
}

/// `dir` with `entry` at `path` (`None`: removed), directories made as
/// needed: the directories along the path are new, everything else shared.
fn put(dir: &Dir, path: &[Rc<[u8]>], entry: Option<Entry>) -> Dir {
    let mut entries = dir.entries().into_owned();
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
                _ if entry.is_none() => return Dir { entries, ..Dir::default() }, // nothing to remove
                _ => put(&empty, rest, entry),
            };
            entries.insert(name.clone(), Entry::Dir(Rc::new(sub)));
        }
    }
    Dir { entries, ..Dir::default() }
}

impl Tree {
    /// A tree with nothing in it.
    pub fn empty() -> Tree {
        Tree::of(Rc::new(Dir::default()))
    }

    fn of(root: Rc<Dir>) -> Tree {
        Tree { root, name: None }
    }

    /// This tree, named `name`: what is at a path of it is identified by
    /// the name and the path ([`identity`](Self::identity)), not by its
    /// contents, which needn't be here yet. For contents a name already
    /// says: a store path's (`/nix/store/<hash>-<name>`), or a value an
    /// empty tree stands for (the world: [`world`](crate::run::world)).
    /// An update makes an unnamed tree.
    pub fn named(self, name: impl Into<Rc<str>>) -> Tree {
        Tree { root: self.root, name: Some(name.into()) }
    }

    /// Its name, if it's named ([`named`](Self::named)).
    pub fn name(&self) -> Option<&Rc<str>> {
        self.name.as_ref()
    }

    /// What identifies what is at `path` (normalized, relative to its
    /// root), if the tree says: a named tree's name and the path. `None`:
    /// identified by what is there (its kind, contents, target).
    pub fn identity(&self, path: &[u8]) -> Option<String> {
        let name = self.name.as_deref()?;
        let path = String::from_utf8_lossy(path);
        Some(if path.is_empty() { String::from(name) } else { alloc::format!("{name}/{path}") })
    }

    /// A snapshot of `origin`'s file system: nothing taken yet.
    pub(super) fn snapshot(origin: Origin) -> Tree {
        Tree::of(Rc::new(Dir { lazy: Some(Lazy { origin: Rc::new(origin), path: Vec::new(), seen: RefCell::default(), names: OnceCell::new() }), ..Dir::default() }))
    }

    fn with(&self, path: &str, entry: Option<Entry>) -> Tree {
        let parts = components(path.as_bytes());
        assert!(!parts.is_empty(), "tree: {path} is the root");
        Tree::of(Rc::new(put(&self.root, &parts, entry)))
    }

    /// This tree with a file at `path` holding `bytes` (mode 0644);
    /// directories on the way are made.
    pub fn file(&self, path: &str, bytes: &'static [u8]) -> Tree {
        self.file_bytes(path, Bytes::from_static(bytes), false)
    }

    /// This tree with a file at `path` holding `bytes` (shared), mode 0755
    /// if `exec`.
    pub fn file_bytes(&self, path: &str, bytes: Bytes, exec: bool) -> Tree {
        self.with(path, Some(Entry::File(Rc::new(File::of(bytes, exec)))))
    }

    /// As [`file`](Self::file), mode 0755 (a script, a binary: programs
    /// check the bit before they run it).
    pub fn executable(&self, path: &str, bytes: &'static [u8]) -> Tree {
        self.file_bytes(path, Bytes::from_static(bytes), true)
    }

    /// This tree with an empty directory at `path` (what was there goes).
    pub fn dir(&self, path: &str) -> Tree {
        self.with(path, Some(Entry::Dir(Rc::new(Dir::default()))))
    }

    /// This tree with a symbolic link at `path` to `target`.
    pub fn symlink(&self, path: &str, target: impl AsRef<[u8]>) -> Tree {
        self.with(path, Some(Entry::Link(Rc::from(target.as_ref()))))
    }

    /// This tree without what is at `path` (a directory with everything
    /// in it).
    pub fn remove(&self, path: &str) -> Tree {
        self.with(path, None)
    }

    fn entry(&self, path: &[u8]) -> Option<Entry> {
        let mut cur = Entry::Dir(self.root.clone());
        for name in components(path) {
            let Entry::Dir(d) = cur else { return None };
            cur = d.get(&name)?;
        }
        Some(cur)
    }

    /// What is at `path` (links aren't followed); `None` for a file
    /// whose bytes aren't here yet ([`Fetch`]: they're asked for; a
    /// program's open waits for them, this can't).
    pub fn get(&self, path: &str) -> Option<Item> {
        Some(match self.entry(path.as_bytes())? {
            Entry::Dir(_) => Item::Dir,
            Entry::File(f) => {
                let Some(bytes) = f.here() else {
                    purebin_machine::klog!("tree: {path}'s bytes aren't here yet (a large tree from the action cache): read as missing");
                    return None;
                };
                Item::File { bytes, exec: f.exec }
            }
            Entry::Link(t) => Item::Link(t.clone()),
        })
    }

    /// The contents of the file at `path`, if there is one (links aren't
    /// followed).
    pub fn read(&self, path: &str) -> Option<Bytes> {
        match self.get(path)? {
            Item::File { bytes, .. } => Some(bytes),
            _ => None,
        }
    }

    /// True if it is `other` (the same root and name, not equal contents).
    pub fn is(&self, other: &Tree) -> bool {
        Rc::ptr_eq(&self.root, &other.root) && self.name == other.name
    }

    /// True if both trees hold the same node at `path`: shared, not a copy
    /// (an update shares what it didn't touch).
    pub fn same_node(&self, other: &Tree, path: &str) -> bool {
        match (self.entry(path.as_bytes()), other.entry(path.as_bytes())) {
            (Some(a), Some(b)) => a.same(&b),
            _ => false,
        }
    }

    /// A SHA-256 over its contents (each directory's over its sorted
    /// entries; kept in each node once computed): equal contents, equal
    /// hash, however the trees were built. A named tree's is over its
    /// name: the same before its contents are here and after.
    pub fn hash(&self) -> [u8; 32] {
        match &self.name {
            Some(name) => {
                let mut h = Sha256::new();
                h.update(b"named\0");
                h.update(name.as_bytes());
                h.finish()
            }
            None => self.root.hash(),
        }
    }

    /// Everything in `fs` as a tree: files (executable if any `x` bit is
    /// set), directories, links; the files' bytes shared, not copied. A
    /// name that isn't UTF-8 has its bad bytes replaced (U+FFFD).
    pub fn from_fs(fs: &'static dyn FileSystem) -> Tree {
        let mut b = TreeBuilder::new();
        for (path, node) in super::walk(fs) {
            let path = String::from_utf8_lossy(&path);
            let path = &*path;
            let st = fs.stat(node);
            match st.file_type() {
                S_IFDIR => b.dir(path),
                S_IFLNK => b.symlink(path, &fs.readlink(node).unwrap_or_else(|| Rc::from(&b""[..]))),
                _ => {
                    let bytes = fs.contents(node).or_else(|| super::read_all(fs, node).ok().and_then(|d| Bytes::copy_of(&d))).unwrap_or(Bytes::EMPTY);
                    b.file_bytes(path, bytes, st.mode & 0o111 != 0)
                }
            }
        }
        b.finish()
    }

    /// Everything in it, parents before what's in them: each path
    /// (absolute) and what is there (a file whose bytes aren't here yet
    /// ([`Fetch`]) as empty).
    pub fn walk(&self) -> Vec<(String, Item)> {
        fn go(d: &Dir, at: &str, out: &mut Vec<(String, Item)>) {
            for (name, e) in d.entries().iter() {
                let path = alloc::format!("{at}/{}", core::str::from_utf8(name).unwrap_or("?"));
                match e {
                    Entry::Dir(sub) => {
                        out.push((path.clone(), Item::Dir));
                        go(sub, &path, out);
                    }
                    Entry::File(f) => out.push((path, Item::File { bytes: f.bytes(), exec: f.exec })),
                    Entry::Link(t) => out.push((path, Item::Link(t.clone()))),
                }
            }
        }
        let mut out = Vec::new();
        go(&self.root, "", &mut out);
        out
    }

    /// The directory at `path` as a tree of its own, if there is one
    /// (shared, not copied); of a named tree, named by its identity there.
    pub fn subtree(&self, path: &str) -> Option<Tree> {
        match self.entry(path.as_bytes())? {
            Entry::Dir(d) => {
                let id = self.identity(Path::parse(path.as_bytes()).ok()?.as_bytes());
                Some(Tree { root: d, name: id.map(Rc::from) })
            }
            _ => None,
        }
    }

    /// This tree as a file system of its own, freed when dropped (to look
    /// at it: `lookup`, `contents`, [`walk`](super::walk)). Files opened
    /// from it stay readable after it goes.
    pub fn view(&self) -> TreeFs {
        TreeFs(Rc::new(View { dev: super::next_dev(), nodes: RefCell::new(alloc::vec![(Entry::Dir(self.root.clone()), 0)]), index: RefCell::default() }))
    }
}

/// Builds a tree with many entries at once (a store path, a run's
/// output): directories are mutable while it builds, so adding an entry
/// doesn't copy its directory, and [`finish`](Self::finish) freezes them.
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
    /// The directory `name` in it, made if missing (a frozen one, from a
    /// [`merge`](TreeBuilder::merge), is opened up: its entries shared).
    fn sub(&mut self, name: &Rc<[u8]>) -> &mut BuildDir {
        let slot = self.entries.entry(name.clone()).or_insert_with(|| Build::Dir(BuildDir::default()));
        if let Build::Done(e) = slot {
            let opened = match e {
                Entry::Dir(d) => BuildDir { entries: d.entries().iter().map(|(n, e)| (n.clone(), Build::Done(e.clone()))).collect() },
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
        Rc::new(Dir { entries, ..Dir::default() })
    }
}

impl TreeBuilder {
    pub fn new() -> TreeBuilder {
        TreeBuilder::default()
    }

    /// Where `path`'s last component goes, its parents made.
    fn put(&mut self, path: &str, b: Option<Build>) {
        let parts = components(path.as_bytes());
        let Some((last, dirs)) = parts.split_last() else { return };
        let mut d = &mut self.root;
        for name in dirs {
            d = d.sub(name);
        }
        match b {
            Some(b) => drop(d.entries.insert(last.clone(), b)),
            None => drop(d.sub(last)), // a directory: kept if there
        }
    }

    /// A file at `path` holding `bytes` (shared), mode 0755 if `exec`.
    pub fn file_bytes(&mut self, path: &str, bytes: Bytes, exec: bool) {
        self.put(path, Some(Build::Done(Entry::File(Rc::new(File::of(bytes, exec))))));
    }

    /// A file at `path` of `size` bytes whose SHA-256 is `sha`, its bytes
    /// from `fetch` when a program opens it (the same tree, and hash, as
    /// with them here).
    pub fn file_fetched(&mut self, path: &str, size: usize, exec: bool, sha: [u8; 32], fetch: Rc<dyn Fetch>) {
        let f = File { bytes: OnceCell::new(), size, exec, lazy: None, fetch: Some((fetch, sha)), hash: OnceCell::new() };
        self.put(path, Some(Build::Done(Entry::File(Rc::new(f)))));
    }

    /// A directory at `path` (kept, with what's in it, if there is one).
    pub fn dir(&mut self, path: &str) {
        self.put(path, None);
    }

    /// `tree` at `path` (a directory: shared, not copied).
    pub fn tree(&mut self, path: &str, tree: Tree) {
        self.put(path, Some(Build::Done(Entry::Dir(tree.root))));
    }

    /// A symbolic link at `path` to `target`.
    pub fn symlink(&mut self, path: &str, target: &[u8]) {
        self.put(path, Some(Build::Done(Entry::Link(Rc::from(target)))));
    }

    /// Everything at the top of `tree` at the top of this one, shared
    /// (directories of the same name are merged).
    pub fn merge(&mut self, tree: &Tree) {
        for (name, e) in tree.root.entries().iter() {
            match (e, self.root.entries.get(name)) {
                (Entry::Dir(_), Some(_)) => {
                    let sub = self.root.sub(name);
                    if let Entry::Dir(d) = e {
                        for (n, e) in d.entries().iter() {
                            sub.entries.insert(n.clone(), Build::Done(e.clone()));
                        }
                    }
                }
                _ => drop(self.root.entries.insert(name.clone(), Build::Done(e.clone()))),
            }
        }
    }

    pub fn finish(self) -> Tree {
        Tree::of(self.root.freeze())
    }
}

/// A tree as a file system ([`Tree::view`]): a node is an entry reached
/// from a parent by a name, numbered as first looked up. Its open files
/// share its state, so they outlive it.
pub struct TreeFs(Rc<View>);

struct View {
    dev: u64,
    /// Each node's entry and its parent's node; node 0 is the root.
    nodes: RefCell<Vec<(Entry, usize)>>,
    index: RefCell<BTreeMap<(usize, Rc<[u8]>), usize>>,
}

impl View {
    /// The node of `name` in directory `parent` (`entry`).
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
            // As a `Ram` says (writes fail with `EROFS` all the same).
            Entry::Dir(_) => (S_IFDIR | 0o755, 4096, 2),
            Entry::File(f) => (S_IFREG | if f.exec { 0o755 } else { 0o644 }, f.size, 1),
            Entry::Link(target) => (S_IFLNK | 0o777, target.len(), 1),
        };
        Stat::node(self.dev, node, mode, nlink, size, purebin_machine::clock::BOOT_EPOCH)
    }
}

impl FileSystem for TreeFs {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        let mut cur = 0;
        for name in path.split(|&b| b == b'/').filter(|c| !c.is_empty()) {
            let Entry::Dir(d) = self.0.entry(cur) else { return Err(Errno::ENOTDIR) };
            let name: Rc<[u8]> = Rc::from(name);
            let child = d.get(&name).ok_or(Errno::ENOENT)?;
            cur = self.0.node(cur, &name, &child);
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
        Ok(Rc::new(TreeFile { view: self.0.clone(), node }))
    }
    fn contents(&self, node: usize) -> Option<Bytes> {
        match self.0.entry(node) {
            Entry::File(f) => f.here(),
            _ => None,
        }
    }
    fn fetch(&self, node: usize) -> Result<(), Option<u64>> {
        match self.0.entry(node) {
            Entry::File(f) => f.fetch(),
            _ => Ok(()),
        }
    }
    fn content_hash(&self, node: usize) -> Option<[u8; 32]> {
        match self.0.entry(node) {
            Entry::File(f) => f.fetch.as_ref().map(|(_, sha)| *sha),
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
        let Entry::Dir(d) = self.0.entry(node) else { return Vec::new() };
        d.entries().iter().map(|(name, e)| (name.to_vec(), self.0.node(node, name, e))).collect()
    }
}

/// An open file or directory of a [`TreeFs`].
struct TreeFile {
    view: Rc<View>,
    node: usize,
}

impl OpenFile for TreeFile {
    fn read(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        match self.view.entry(self.node) {
            Entry::File(f) => Ok(copy_at(f.bytes().as_slice(), off, buf)),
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
        let Entry::Dir(d) = self.view.entry(self.node) else { return Err(Errno::ENOTDIR) };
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
        put_listing(out, pos, self.node as u64 + 10, parent as u64 + 10, |i| children.get(i).map(|(name, n, dtype)| (*n as u64 + 10, *dtype, &name[..])))
    }
    fn contents(&self) -> Option<Bytes> {
        match self.view.entry(self.node) {
            Entry::File(f) => Some(f.bytes()),
            _ => None,
        }
    }
}
