//! [`Reads`]: what a program observed of a file system, so a harness can
//! tell when that changed and run the program again.
//!
//! ```ignore
//! let app = purebin_host::Host::new(purebin_host::host_dir!("../app"));
//! files.mount("/app", app);           // an input: its reads are recorded
//! let reads = files.inputs()[1];      // what `files`' program sees of `app` ([0]: of its root)
//! // later, e.g. in a handler or when idle:
//! if let Some(path) = reads.changed() { ... }
//! ```
//!
//! [`Files`](super::Files) records, per path within the file system:
//! - whether it exists, and as what (file, directory, link), for every
//!   component of every path resolved, misses included. A program that
//!   looked for `config.local.js` and didn't find it depends on its
//!   absence;
//! - mode and size, if the program asked (`stat`, `statx`);
//! - a SHA-256 of a file's contents, or of a directory's names, as
//!   opened (`openat`);
//! - a link's target, if it was followed or read.
//!
//! A named tree ([`Tree::named`](super::Tree::named)) has one entry
//! instead, its name, whatever was read of it. Checking it again needs no contents, so a store's reads are
//! checked before it's fetched. An overlay has no name, so its paths are
//! recorded by what is there, a named layer's too.
//!
//! A variable cached as one ([`cache_as_one`](super::cache_as_one), the
//! harness's hint) has one entry instead, whatever was read of it: a
//! digest of its tree's identity (as `whole`). Checking it again is one
//! comparison and needs no contents, and any change in it is a change.
//!
//! [`Reads::changed`] asks the file system again for each path and names
//! the first that differs. If two observations of the same path in one
//! run already differ, it changed while the program ran, and counts as
//! changed.
//!
//! Track only file systems the program reads, those under its layer: its
//! own writes would count as changes.
//!
//! For a variable ([`Var`](super::Var): a source, an output, a host
//! directory's trees), [`changed`](Reads::changed) re-reads only when it
//! holds another tree than the one in which everything was last found as
//! observed (at first, the one the run was given): an unchanged tree
//! can't differ. Of another tree, it re-reads only what is under a
//! directory, or is a file, that isn't the same in both. The same means
//! shared by the update that made the new tree, or with the same hash if
//! both are known without hashing (a host directory's, whose listings
//! hold them).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, OnceCell, RefCell};
use core::{ptr, str};

use purebin_machine::hash;
use purebin_machine::hash::{Sha256, sha256};
use purebin_machine::syscall::Errno;

use super::{Access, FileSystem, Miss, Tree, Use, under};
use crate::fd::{OpenFile, S_IFDIR, S_IFLNK, Stat};

/// What was seen of one path. `None`: not observed that way.
#[derive(Clone, Default, PartialEq)]
struct Seen {
    /// File type bits (`S_IFMT` of the mode); 0 if missing.
    kind: Option<u32>,
    /// Mode and size.
    meta: Option<(u32, i64)>,
    /// SHA-256 of a file's contents or a directory's names.
    contents: Option<[u8; 32]>,
    link: Option<Vec<u8>>,
    /// A named tree's identity, its name (of the root only). Then nothing
    /// else is recorded.
    id: Option<String>,
    /// A digest of the tree's identity, for a variable read as one.
    whole: Option<[u8; 32]>,
}

/// The reads of one program from one file system.
pub struct Reads {
    fs: &'static dyn FileSystem,
    /// Where changes are looked for: what `fs` is a per-run view of, or `fs`.
    latest: &'static dyn FileSystem,
    /// Where the file system is mounted (normalized), for reports.
    at: Vec<u8>,
    /// What this run observed itself. A path here holds all that was seen
    /// of it: `base`'s entry is copied in when the run adds to it.
    seen: RefCell<BTreeMap<Vec<u8>, Seen>>,
    /// What a snapshot the run continues observed ([`import`](Reads::import)),
    /// shared with the other runs continuing it, not copied.
    base: RefCell<Option<ReadSet>>,
    /// A path observed differently twice in this run.
    inconsistent: RefCell<Option<Vec<u8>>>,
    /// What shows the variable to the run.
    shows: Option<&'static super::var::Shows>,
    /// How often [`changed`](Reads::changed) compared every path with
    /// the file system, for tests and the summary.
    rechecks: Cell<u32>,
    /// How many paths those checks observed again. The rest were under
    /// what's the same in both trees.
    rereads: Cell<u32>,
    var: Option<&'static dyn super::Var>,
    /// `var`'s tree when everything was last found as observed; at a run's
    /// start, the one the run was given.
    verified: RefCell<Option<Tree>>,
    /// The run read something of it: `var` was told ([`reading`](Self::reading)).
    used: Cell<bool>,
}

impl Reads {
    /// The version of a set's text and shape ([`ReadSet`]). A store of
    /// them keys by it, so those written in another version are a miss,
    /// never misread.
    #[doc(hidden)]
    pub const FORMAT: &'static str = "root names";

    /// The reads from `fs`, a per-run view of `latest` or `latest`
    /// itself, mounted at `at`; of `var` shown by `shows`, if it's a
    /// variable.
    pub(super) fn new(
        fs: &'static dyn FileSystem,
        latest: &'static dyn FileSystem,
        var: Option<(&'static dyn super::Var, &'static super::var::Shows)>,
        at: &[u8],
    ) -> &'static Reads {
        let (var, shows) = (var.map(|v| v.0), var.map(|v| v.1));
        let reads: &'static Reads = Box::leak(Box::new(Reads {
            fs,
            latest,
            at: at.to_vec(),
            seen: RefCell::default(),
            base: RefCell::default(),
            inconsistent: RefCell::default(),
            shows,
            rechecks: Cell::new(0),
            rereads: Cell::new(0),
            var,
            verified: RefCell::new(None),
            used: Cell::new(false),
        }));
        reads.clear();
        reads
    }

    fn full(&self, path: &[u8]) -> Vec<u8> {
        full(&self.at, path)
    }

    /// True if these are the reads from `fs`, as mounted.
    pub(super) fn is_for(&self, fs: &dyn FileSystem) -> bool {
        ptr::addr_eq(
            self.fs as *const dyn FileSystem,
            fs as *const dyn FileSystem,
        )
    }

    /// Records one observation of `path` in the field `field` selects, or
    /// notes an inconsistency if that was seen differently before.
    fn note<T: PartialEq>(
        &self,
        path: &[u8],
        value: T,
        field: impl Fn(&mut Seen) -> &mut Option<T>,
    ) {
        let mut seen = self.seen.borrow_mut();
        if !seen.contains_key(path)
            && let Some(was) = self.base.borrow().as_ref().and_then(|b| b.get(path))
        {
            let mut copy = was.clone();
            let slot = field(&mut copy);
            match slot {
                Some(old) if *old != value => {
                    self.inconsistent
                        .borrow_mut()
                        .get_or_insert_with(|| path.to_vec());
                }
                Some(_) => {}
                None => {
                    *slot = Some(value);
                    seen.insert(path.to_vec(), copy);
                }
            }
            return;
        }
        let entry = seen.entry(path.to_vec()).or_default();
        let slot = field(entry);
        match slot {
            Some(old) if *old != value => {
                self.inconsistent
                    .borrow_mut()
                    .get_or_insert_with(|| path.to_vec());
            }
            Some(_) => {}
            None => *slot = Some(value),
        }
    }

    /// Called at each read: the first of a run tells the variable that
    /// the run used the tree it was given, all of it ([`Var::used`]), so
    /// what made it keeps it. A tree a run is given but doesn't read isn't
    /// kept for it. A live mount's reads tell nothing: no run was given a
    /// tree.
    ///
    /// [`Var::used`]: super::Var::used
    fn reading(&self) {
        if self.used.replace(true) {
            return;
        }
        if let (Some(var), Some(tree)) = (self.var, self.shows.and_then(|s| s.bound_tree())) {
            var.used(&tree, b"", Use::Contents);
        }
    }

    /// True if its variable is cached as one
    /// ([`cache_as_one`](super::cache_as_one)). Then anything read of it
    /// counts as a read of all of it: a digest of its tree's identity,
    /// recorded once, and nothing else.
    fn as_one(&self) -> bool {
        if !self.var.is_some_and(|v| v.as_one()) {
            return false;
        }
        let digest = self.shows.map_or([0; 32], |s| identity_digest(&s.tree()));
        self.note(b"", digest, |s| &mut s.whole);
        true
    }

    /// True if the tree the run sees is named. Then its name is recorded,
    /// and nothing else. Asked at each read: a live mount may show another
    /// tree meanwhile.
    fn named(&self) -> bool {
        let Some(id) = self.shows.and_then(|s| name_identity(&s.tree())) else {
            return false;
        };
        self.note(b"", id, |s| &mut s.id);
        true
    }

    /// True if what is read of it is recorded as a whole, which it then
    /// is: by its name, or as one.
    fn as_a_whole(&self) -> bool {
        self.named() || self.as_one()
    }

    /// A lookup of `path` and what it found.
    pub(super) fn looked_up(&self, path: &[u8], result: Result<usize, Errno>) {
        self.reading();
        if self.as_a_whole() {
            return;
        }
        if let Some(kind) = kind_of(self.fs, result) {
            self.note(path, kind, |s| &mut s.kind);
        }
    }

    /// A `stat` of `path`.
    pub(super) fn stated(&self, path: &[u8], st: &Stat) {
        self.reading();
        if self.as_a_whole() {
            return;
        }
        self.note(path, (st.mode, st.size), |s| &mut s.meta);
    }

    /// `path` opened as `file`, node `node`.
    pub(super) fn opened(&self, path: &[u8], node: usize, file: &Rc<dyn OpenFile>) {
        self.reading();
        if self.as_a_whole() {
            return;
        }
        let dir = file.stat().file_type() == S_IFDIR;
        let hash = if dir {
            listing_hash(self.fs, node).expect("a directory opened has its entries")
        } else {
            self.fs
                .content_hash(node)
                .unwrap_or_else(|| contents_hash(&**file))
        };
        self.note(path, hash, |s| &mut s.contents);
    }

    /// The target of link `path`.
    pub(super) fn read_link(&self, path: &[u8], target: &[u8]) {
        self.reading();
        if self.as_a_whole() {
            return;
        }
        self.note(path, target.to_vec(), |s| &mut s.link);
    }

    /// The first path the program would see differently now, absolute as
    /// the program saw it; `None` if everything is as it was.
    pub fn changed(&self) -> Option<Vec<u8>> {
        if let Some(p) = self.inconsistent.borrow().clone() {
            return Some(self.full(&p));
        }
        // A variable still holding the tree in which everything was last
        // found as observed: nothing can differ.
        let tree = self.var.map(|v| v.tree());
        if let (Some(t), Some(v)) = (&tree, &*self.verified.borrow())
            && t.is(v)
        {
            return None;
        }
        self.rechecks.set(self.rechecks.get() + 1);
        let seen = self.merged();
        let base = self.verified.borrow().clone();
        // What's under a part of a path that is the same in both trees
        // holds. The last such part, for the sorted paths after it.
        let mut same: Option<Vec<u8>> = None;
        let changed = seen
            .into_iter()
            .find(|(path, was)| {
                if same.as_ref().is_some_and(|s| under(path, s)) {
                    return false;
                }
                if let (Some(b), Some(t)) = (&base, &tree)
                    && let Some(n) = b.same_from(t, path)
                {
                    same = Some(path[..n].to_vec());
                    return false;
                }
                self.rereads.set(self.rereads.get() + 1);
                let seen = observe(self.latest, Some(self.latest), tree.as_ref(), path, was);
                seen.as_ref() != Some(was)
            })
            .map(|(path, _)| self.full(&path));
        if changed.is_none() {
            *self.verified.borrow_mut() = tree;
        }
        changed
    }

    /// How often [`changed`](Self::changed) compared every path read with
    /// the file system again.
    #[doc(hidden)]
    pub fn rechecks(&self) -> u32 {
        self.rechecks.get()
    }

    /// How many paths those checks observed again.
    #[doc(hidden)]
    pub fn rereads(&self) -> u32 {
        self.rereads.get()
    }

    /// Forgets everything, for a new run of the program.
    pub fn clear(&self) {
        self.used.set(false);
        self.seen.borrow_mut().clear();
        *self.base.borrow_mut() = None;
        *self.inconsistent.borrow_mut() = None;
        // What it reads holds in the tree the run was given (bound before
        // this).
        *self.verified.borrow_mut() = self.shows.and_then(|s| s.bound_tree());
    }

    /// Takes on what `set` observed, as if this run had: a run continuing
    /// a snapshot depends on what was read before it.
    #[doc(hidden)]
    pub fn import(&self, set: &ReadSet) {
        if !set.0.seen.is_empty() {
            self.reading(); // its reads are this run's
        }
        // What the run observed itself stays over it.
        if self.base.borrow().is_none() {
            *self.base.borrow_mut() = Some(set.clone());
            return;
        }
        let merged = self.merged();
        let mut mine = self.seen.borrow_mut();
        *mine = merged;
        *self.base.borrow_mut() = None;
        for (path, was) in set.0.seen.iter() {
            mine.entry(path.clone()).or_insert_with(|| was.clone());
        }
    }

    /// Everything observed: `base` with this run's own entries over it.
    fn merged(&self) -> BTreeMap<Vec<u8>, Seen> {
        let seen = self.seen.borrow();
        let Some(base) = &*self.base.borrow() else {
            return seen.clone();
        };
        let mut all: BTreeMap<_, _> = base.0.seen.iter().cloned().collect();
        all.extend(seen.iter().map(|(path, s)| (path.clone(), s.clone())));
        all
    }

    /// One line per path seen, sorted: the path as the program saw it,
    /// then what was seen: `missing`, `file`/`dir`/`link`,
    /// `mode 100755 size 12`, `sha256 0123abcd` (the first 4 bytes),
    /// `-> target`, `is <identity>`, `whole 0123abcd`.
    pub fn lines(&self) -> Vec<String> {
        lines(&self.at, self.merged().iter())
    }

    /// How many [`lines`](Self::lines) there are, without making them.
    pub fn count(&self) -> usize {
        let seen = self.seen.borrow();
        match &*self.base.borrow() {
            None => seen.len(),
            Some(base) => {
                base.0.seen.len()
                    + seen
                        .keys()
                        .filter(|p| base.get(p).is_none())
                        .count()
            }
        }
    }

    /// The observations so far, as a set to keep.
    #[doc(hidden)]
    pub fn read_set(&self) -> ReadSet {
        ReadSet::new(self.merged().into_iter().collect())
    }

    /// What `var`'s tree, as it is now, shows in the ways `shape`
    /// ([`ReadSet::shape`]) says. It equals a recorded set of that shape
    /// exactly when that one holds ([`ReadSet::holds_in`]), and is then
    /// what the recorded run observed. A named tree is observed by its
    /// name alone. `None` if a directory on the way isn't here.
    #[doc(hidden)]
    pub fn values_in(var: &dyn super::Var, shape: &[u8]) -> Option<ReadSet> {
        let tree = var.tree();
        let view = tree.view();
        let mut now = Vec::new();
        for line in shape.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let f: Vec<&[u8]> = line.split(|&b| b == b'\t').collect();
            let [path, kind, meta, contents, link, id, whole] = f[..] else {
                return None;
            };
            let on = |f: &[u8]| f == b"+";
            let way = Seen {
                kind: on(kind).then_some(0),
                meta: on(meta).then_some((0, 0)),
                contents: on(contents).then_some([0; 32]),
                link: on(link).then(Vec::new),
                id: on(id).then(String::new),
                whole: on(whole).then_some([0; 32]),
            };
            let path = unfield(path)??;
            let seen = observe(&view, None, Some(&tree), &path, &way)?;
            now.push((path, seen)); // sorted, as the shape is
        }
        Some(ReadSet::new(now))
    }
}

/// One read set: what a run observed of one input ([`Reads::read_set`]),
/// or what an input shows in the same ways ([`Reads::values_in`]). A run
/// keeps its result's, to check them ([`holds_in`](Self::holds_in)) when
/// an input changed; the runs continuing a snapshot take its on
/// ([`Reads::import`]). Clones share it.
#[doc(hidden)]
#[derive(Clone)]
pub struct ReadSet(Rc<Set>);

struct Set {
    /// Sorted by path. A list, since it never changes and runs keep
    /// hundreds of thousands of entries.
    seen: Box<[(Vec<u8>, Seen)]>,
    digest: OnceCell<[u8; 32]>,
}

impl ReadSet {
    /// `seen` is sorted by path.
    fn new(seen: Vec<(Vec<u8>, Seen)>) -> ReadSet {
        ReadSet(Rc::new(Set {
            seen: seen.into_boxed_slice(),
            digest: OnceCell::new(),
        }))
    }

    /// What was seen of `path`.
    fn get(&self, path: &[u8]) -> Option<&Seen> {
        let seen = &self.0.seen;
        let i = seen.binary_search_by(|(p, _)| p[..].cmp(path)).ok()?;
        Some(&seen[i].1)
    }

    /// True if `var`'s tree, as it is now, looks as the set says: a run's
    /// reads checked against an input without mounting it. A named tree is
    /// checked by its name alone, so a store's reads hold before it's
    /// fetched.
    pub fn holds_in(&self, var: &dyn super::Var) -> bool {
        let tree = var.tree();
        let view = tree.view();
        self.0
            .seen
            .iter()
            .all(|(path, was)| observe(&view, None, Some(&tree), path, was).as_ref() == Some(was))
    }

    /// The set as text for the cache, one line per path, sorted. Each line
    /// holds, separated by tabs, the path within the file system, kind,
    /// mode and size, content hash, link target, identity and whole hash;
    /// `-` for what wasn't observed. Values are escaped (`field`): a
    /// backslash, tab or newline, and a value `-`. Only its hash is stored
    /// ([`digest`](Self::digest)) and its [shape](Self::shape), so nothing
    /// reads it back.
    fn text(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (path, s) in self.0.seen.iter() {
            text_line(&mut out, path, s);
        }
        out
    }

    /// The SHA-256 of its text: equal for equal sets.
    pub fn digest(&self) -> [u8; 32] {
        *self.0.digest.get_or_init(|| sha256(&self.text()))
    }

    /// Its shape: which ways each path was observed, without what was
    /// found. It's the set's text with every observed field `+`. Sets of
    /// one shape differ only in what was found ([`Reads::values_in`]).
    pub fn shape(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (path, s) in self.0.seen.iter() {
            field(&mut out, Some(path));
            for observed in [
                s.kind.is_some(),
                s.meta.is_some(),
                s.contents.is_some(),
                s.link.is_some(),
                s.id.is_some(),
                s.whole.is_some(),
            ] {
                out.extend_from_slice(if observed { b"\t+" } else { b"\t-" });
            }
            out.push(b'\n');
        }
        out
    }

    /// As [`Reads::lines`], for a file system mounted at `at`.
    pub fn lines(&self, at: &str) -> Vec<String> {
        lines(at.trim_matches('/').as_bytes(), self.0.seen.iter().map(|(p, s)| (p, s)))
    }

    /// How many [`lines`](Self::lines) there are, without making them.
    pub fn count(&self) -> usize {
        self.0.seen.len()
    }
}

/// `tree`'s [identity](Tree::identity) if it's named.
fn name_identity(tree: &Tree) -> Option<String> {
    tree.name().map(|_| tree.identity())
}

/// A digest of `tree`'s [identity](Tree::identity), known without its
/// contents.
fn identity_digest(tree: &Tree) -> [u8; 32] {
    sha256(tree.identity().as_bytes())
}

/// `path` as `fs`, a view of `tree` if there is one, has it now, in the
/// ways `was` observed it; by the tree's identity alone if it was observed
/// as a whole.
/// `lasting` is `fs` itself if it lives for the run: then its files
/// without [`contents`](FileSystem::contents) can be opened to hash them.
/// `None` if a directory it needs isn't here: what is there isn't known,
/// so it doesn't count as what was observed.
fn observe(
    fs: &dyn FileSystem,
    lasting: Option<&'static dyn FileSystem>,
    tree: Option<&Tree>,
    path: &[u8],
    was: &Seen,
) -> Option<Seen> {
    let mut now = Seen::default();
    if was.whole.is_some() {
        now.whole = Some(tree.map_or([0; 32], identity_digest));
        return Some(now);
    }
    if was.id.is_some() {
        now.id = tree.and_then(name_identity);
        return Some(now);
    }
    let node = match fs.lookup(path) {
        Ok(node) => Ok(node),
        Err(Miss::Errno(e)) => Err(e),
        Err(Miss::Contents(_)) => return None,
    };
    if was.kind.is_some() {
        now.kind = kind_of(fs, node);
    }
    let Ok(node) = node else { return Some(now) };
    let st = fs.stat(node);
    if was.meta.is_some() {
        now.meta = Some((st.mode, st.size));
    }
    if was.contents.is_some() {
        now.contents = if st.file_type() == S_IFDIR {
            Some(listing_hash(fs, node)?)
        } else if let Some(hash) = fs.content_hash(node) {
            Some(hash)
        } else {
            match fs.contents(node) {
                Some(bytes) => Some(sha256(&bytes)),
                None => lasting
                    .and_then(|fs| fs.open(node, Access::READ).ok())
                    .map(|f| contents_hash(&*f)),
            }
        };
    }
    if was.link.is_some() {
        now.link = fs.readlink(node).map(|t| t.to_vec());
    }
    Some(now)
}

/// What a lookup result says about a path's kind; `None` for errors that
/// aren't about the path itself.
fn kind_of(fs: &dyn FileSystem, result: Result<usize, Errno>) -> Option<u32> {
    match result {
        Ok(node) => Some(fs.stat(node).file_type()),
        Err(Errno::ENOENT | Errno::ENOTDIR) => Some(0),
        Err(_) => None,
    }
}

fn contents_hash(file: &dyn OpenFile) -> [u8; 32] {
    let mut h = Sha256::new();
    let mut buf = alloc::vec![0u8; 64 << 10];
    let mut off = 0;
    while let Ok(n @ 1..) = file.read(&mut buf, off) {
        h.update(&buf[..n]);
        off += n;
    }
    h.finish()
}

/// The hash of a directory's names, sorted (each followed by a NUL);
/// `None` if they aren't here.
fn listing_hash(fs: &dyn FileSystem, node: usize) -> Option<[u8; 32]> {
    let mut names: Vec<Vec<u8>> = fs
        .children(node)?
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    names.sort();
    let mut all = Vec::new();
    for n in names {
        all.extend_from_slice(&n);
        all.push(0);
    }
    Some(sha256(&all))
}

/// The line of a set's text ([`ReadSet::text`]) for `path`, seen as `s`:
/// its fields, each written by [`field`].
fn text_line(out: &mut Vec<u8>, path: &[u8], s: &Seen) {
    use alloc::format;
    field(out, Some(path));
    let kind = s.kind.map(|k| format!("{k:o}"));
    let meta = s.meta.map(|(mode, size)| format!("{mode:o},{size}"));
    let contents = s.contents.map(|h| hash::hex(&h));
    let whole = s.whole.map(|h| hash::hex(&h));
    for f in [
        kind.as_deref().map(str::as_bytes),
        meta.as_deref().map(str::as_bytes),
        contents.as_deref().map(str::as_bytes),
        s.link.as_deref(),
        s.id.as_deref().map(str::as_bytes),
        whole.as_deref().map(str::as_bytes),
    ] {
        out.push(b'\t');
        field(out, f);
    }
    out.push(b'\n');
}

/// One field of a set's text or shape: `-` if `value` wasn't observed, else
/// `value` with `\`, tab and newline escaped (`\\`, `\t`, `\n`), and a
/// value that is `-` itself as `\-`. So no value reads as unobserved, and
/// none splits a line or a field. [`unfield`] reads it back.
fn field(out: &mut Vec<u8>, value: Option<&[u8]>) {
    let Some(value) = value else {
        out.push(b'-');
        return;
    };
    if value == b"-" {
        out.extend_from_slice(b"\\-");
        return;
    }
    for &b in value {
        match b {
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\t' => out.extend_from_slice(b"\\t"),
            b'\n' => out.extend_from_slice(b"\\n"),
            _ => out.push(b),
        }
    }
}

/// A [`field`] read back: `Some(None)` for unobserved, `None` if it's
/// malformed.
fn unfield(text: &[u8]) -> Option<Option<Vec<u8>>> {
    if text == b"-" {
        return Some(None);
    }
    let mut value = Vec::with_capacity(text.len());
    let mut bytes = text.iter();
    while let Some(&b) = bytes.next() {
        value.push(match b {
            b'\\' => match bytes.next()? {
                b'\\' => b'\\',
                b't' => b'\t',
                b'n' => b'\n',
                b'-' => b'-',
                _ => return None,
            },
            _ => b,
        });
    }
    Some(Some(value))
}

/// The lines of [`Reads::lines`] for observations `seen` at mount point
/// `at` (no leading `/`).
fn lines<'a>(at: &[u8], seen: impl Iterator<Item = (&'a Vec<u8>, &'a Seen)>) -> Vec<String> {
    use alloc::format;
    seen
        .map(|(path, s)| {
            let mut line = String::from_utf8_lossy(&full(at, path)).into_owned();
            match s.kind {
                Some(0) => line.push_str(" missing"),
                Some(k) => line.push_str(match k {
                    S_IFDIR => " dir",
                    S_IFLNK => " link",
                    _ => " file",
                }),
                None => {}
            }
            if let Some((mode, size)) = s.meta {
                line.push_str(&format!(" mode {mode:o} size {size}"));
            }
            if let Some(h) = s.contents {
                line.push_str(&format!(
                    " sha256 {:02x}{:02x}{:02x}{:02x}",
                    h[0], h[1], h[2], h[3]
                ));
            }
            if let Some(t) = &s.link {
                line.push_str(" -> ");
                line.push_str(str::from_utf8(t).unwrap_or("?"));
            }
            if let Some(id) = &s.id {
                line.push_str(" is ");
                line.push_str(id);
            }
            if let Some(h) = s.whole {
                line.push_str(&format!(
                    " whole {:02x}{:02x}{:02x}{:02x}",
                    h[0], h[1], h[2], h[3]
                ));
            }
            line
        })
        .collect()
}

/// `path`, within a file system mounted at `at`, as the program sees it:
/// absolute, with the mount point.
fn full(at: &[u8], path: &[u8]) -> Vec<u8> {
    let mut p = alloc::vec![b'/'];
    p.extend_from_slice(at);
    if !path.is_empty() {
        if !at.is_empty() {
            p.push(b'/');
        }
        p.extend_from_slice(path);
    }
    p
}
