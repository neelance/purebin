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
//! A named tree's paths are recorded by their identity instead, whatever
//! was observed of them: `tree.at(path).identity()`, the name and the
//! path ([`Tree::identity`](super::Tree::identity)). So are an overlay's
//! paths where the tree supplying the path is named. Checking them again
//! needs no contents, so a store path's reads are checked before it's
//! fetched. A named tree is an input as a whole: its root's identity is
//! recorded at each run's start, read or not (nothing of the world is
//! read).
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
//! hold them). Anything else (a root, a read-only file system) is re-read
//! at each check.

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

use super::{Access, FileSystem, Tree, under};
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
    /// Its identity, as the tree gave it. Then nothing else is recorded.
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
    /// What shows the variable to the run: the tree whose paths are
    /// identified by name if it's named ([`Tree::at`]).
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
    /// The version of [`export`](Self::export)'s text. A store of it
    /// keys by it, so text written in another version is a miss, never
    /// misread.
    #[doc(hidden)]
    pub const FORMAT: &'static str = "escaped";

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
            && let Some(was) = self.base.borrow().as_ref().and_then(|b| b.0.seen.get(path))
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
            var.used(&tree, b"");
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

    /// True if the tree the run sees identifies `path` itself. Then its
    /// identity is recorded, and nothing else of it.
    fn identified(&self, path: &[u8]) -> bool {
        let Some(tree) = self.shows.map(|s| s.tree()).filter(|t| !t.by_contents()) else {
            return false;
        };
        let Some(id) = tree.named_at(path) else {
            return false;
        };
        self.note(path, id, |s| &mut s.id);
        true
    }

    /// A lookup of `path` and what it found.
    pub(super) fn looked_up(&self, path: &[u8], result: Result<usize, Errno>) {
        self.reading();
        if self.as_one() || self.identified(path) {
            return;
        }
        if let Some(kind) = kind_of(self.fs, result) {
            self.note(path, kind, |s| &mut s.kind);
        }
    }

    /// A `stat` of `path`.
    pub(super) fn stated(&self, path: &[u8], st: &Stat) {
        self.reading();
        if self.as_one() || self.identified(path) {
            return;
        }
        self.note(path, (st.mode, st.size), |s| &mut s.meta);
    }

    /// `path` opened as `file`, node `node`.
    pub(super) fn opened(&self, path: &[u8], node: usize, file: &Rc<dyn OpenFile>) {
        self.reading();
        if self.as_one() || self.identified(path) {
            return;
        }
        let dir = file.stat().file_type() == S_IFDIR;
        let hash = if dir {
            listing_hash(self.fs, node)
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
        if self.as_one() || self.identified(path) {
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
                observe(self.latest, Some(self.latest), tree.as_ref(), path, was) != *was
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
        self.identified(b""); // a named tree: its name, read or not
    }

    /// Takes on what `set` observed, as if this run had: a run continuing
    /// a snapshot depends on what was read before it.
    #[doc(hidden)]
    pub fn import(&self, set: &ReadSet) {
        if !set.0.seen.is_empty() {
            self.reading(); // its reads are this run's
        }
        // What the run observed itself stays over it (a named tree's
        // identity, noted at the start).
        if self.base.borrow().is_none() {
            *self.base.borrow_mut() = Some(set.clone());
            return;
        }
        let merged = self.merged();
        let mut mine = self.seen.borrow_mut();
        *mine = merged;
        *self.base.borrow_mut() = None;
        for (path, was) in &set.0.seen {
            mine.entry(path.clone()).or_insert_with(|| was.clone());
        }
    }

    /// Everything observed: `base` with this run's own entries over it.
    fn merged(&self) -> BTreeMap<Vec<u8>, Seen> {
        let seen = self.seen.borrow();
        let Some(base) = &*self.base.borrow() else {
            return seen.clone();
        };
        let mut all = base.0.seen.clone();
        for (path, s) in seen.iter() {
            all.insert(path.clone(), s.clone());
        }
        all
    }

    /// One line per path seen, sorted: the path as the program saw it,
    /// then what was seen: `missing`, `file`/`dir`/`link`,
    /// `mode 100755 size 12`, `sha256 0123abcd` (the first 4 bytes),
    /// `-> target`, `is <identity>`, `whole 0123abcd`.
    pub fn lines(&self) -> Vec<String> {
        lines(&self.at, &self.merged())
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
                        .filter(|p| !base.0.seen.contains_key(*p))
                        .count()
            }
        }
    }

    /// How many [`lines_of`](Self::lines_of) `exported` has, without
    /// making them: one per path.
    #[doc(hidden)]
    pub fn count_of(exported: &[u8]) -> usize {
        exported.iter().filter(|&&b| b == b'\n').count()
    }

    /// As [`lines`](Self::lines), for what a stored result read:
    /// `exported`, one read set from [`export`](Self::export), of a file
    /// system mounted at `at`.
    #[doc(hidden)]
    pub fn lines_of(at: &str, exported: &[u8]) -> Vec<String> {
        parse(exported).map_or_else(Vec::new, |seen| {
            lines(at.trim_matches('/').as_bytes(), &seen)
        })
    }

    /// The observations as text for the cache, one line per path, sorted.
    /// Each line holds, separated by tabs, the path within the file
    /// system, kind, mode and size, content hash, link target, identity
    /// and whole hash; `-` for what wasn't observed. Values are escaped
    /// (`field`): a backslash, tab or newline, and a value `-`.
    /// [`hold_in`](Self::hold_in) checks it against an input again.
    #[doc(hidden)]
    pub fn export(&self) -> Vec<u8> {
        let seen = self.seen.borrow();
        let Some(base) = &*self.base.borrow() else {
            return export(&seen);
        };
        // The base's lines as text already (one export for every run
        // continuing it), this run's own merged in by path.
        let text = base.text();
        let mut out = Vec::with_capacity(text.len());
        let mut own = seen.iter().peekable();
        for line in text.split_inclusive(|&b| b == b'\n') {
            let path = path_of(line).unwrap_or_default();
            while let Some((p, s)) = own.next_if(|(p, _)| **p < path) {
                export_one(&mut out, p, s);
            }
            match own.next_if(|(p, _)| **p == path) {
                Some((p, s)) => export_one(&mut out, p, s),
                None => out.extend_from_slice(line),
            }
        }
        for (p, s) in own {
            export_one(&mut out, p, s);
        }
        out
    }

    /// The observations so far, as a set to take on or check later.
    #[doc(hidden)]
    pub fn read_set(&self) -> ReadSet {
        ReadSet::new(self.merged())
    }

    /// The shape of `exported`, one read set: which ways each path was
    /// observed, without what was found. It is [`export`](Self::export)'s
    /// text with every observed field `+`. Read sets of one shape differ
    /// only in what was found ([`values_in`](Self::values_in)).
    #[doc(hidden)]
    pub fn shape(exported: &[u8]) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        for line in exported.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let mut fields = line.split(|&b| b == b'\t');
            out.extend_from_slice(fields.next()?);
            for f in fields {
                out.extend_from_slice(if f == b"-" { b"\t-" } else { b"\t+" });
            }
            out.push(b'\n');
        }
        Some(out)
    }

    /// What `var`'s tree, as it is now, shows in the ways `shape` says, as
    /// a read set. It equals a recorded one of that shape exactly when
    /// that one holds ([`hold_in`](Self::hold_in)). What the tree
    /// identifies by name is observed by its identity alone.
    #[doc(hidden)]
    pub fn values_in(var: &dyn super::Var, shape: &[u8]) -> Option<Vec<u8>> {
        let tree = var.tree();
        let view = tree.view();
        let mut now = BTreeMap::new();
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
            let seen = observe(&view, None, Some(&tree), &path, &way);
            now.insert(path, seen);
        }
        Some(export(&now))
    }

    /// True if `var`'s tree, as it is now, looks as `exported`, one read
    /// set, says: a recorded run's reads checked against an input without
    /// mounting it. What the tree identifies by name is checked by its
    /// identity alone, so a store path's reads hold before it's fetched.
    #[doc(hidden)]
    pub fn hold_in(var: &dyn super::Var, exported: &[u8]) -> bool {
        ReadSet::parse(exported).is_some_and(|set| set.holds_in(var))
    }
}

/// One read set, kept for the runs that take it on ([`Reads::import`]) or
/// check it ([`holds_in`](Self::holds_in)): a snapshot's. From
/// [`Reads::read_set`], or [`Reads::export`]'s text read back. Clones
/// share it.
#[doc(hidden)]
#[derive(Clone)]
pub struct ReadSet(Rc<Set>);

struct Set {
    seen: BTreeMap<Vec<u8>, Seen>,
    /// [`export`]'s text of it, made the first time it's asked for.
    text: OnceCell<Vec<u8>>,
}

impl ReadSet {
    fn new(seen: BTreeMap<Vec<u8>, Seen>) -> ReadSet {
        ReadSet(Rc::new(Set {
            seen,
            text: OnceCell::new(),
        }))
    }

    /// `exported` read back; `None` if it's malformed.
    pub fn parse(exported: &[u8]) -> Option<ReadSet> {
        parse(exported).map(ReadSet::new)
    }

    fn text(&self) -> &[u8] {
        self.0.text.get_or_init(|| export(&self.0.seen))
    }

    /// As [`Reads::hold_in`].
    pub fn holds_in(&self, var: &dyn super::Var) -> bool {
        let tree = var.tree();
        let view = tree.view();
        self.0
            .seen
            .iter()
            .all(|(path, was)| observe(&view, None, Some(&tree), path, was) == *was)
    }
}

/// A digest of `tree`'s [identity](Tree::identity), known without its
/// contents once [`identified`](Tree::identified).
fn identity_digest(tree: &Tree) -> [u8; 32] {
    sha256(tree.identity().as_bytes())
}

/// `path` as `fs`, a view of `tree` if there is one, has it now, in the
/// ways `was` observed it; by the tree's identity if it was observed so.
/// `lasting` is `fs` itself if it lives for the run: then its files
/// without [`contents`](FileSystem::contents) can be opened to hash them.
fn observe(
    fs: &dyn FileSystem,
    lasting: Option<&'static dyn FileSystem>,
    tree: Option<&Tree>,
    path: &[u8],
    was: &Seen,
) -> Seen {
    let mut now = Seen::default();
    // A variable cached as one: its identity's digest. Also for a named
    // tree's root (a Nix store), which has its name too.
    if was.whole.is_some() {
        now.whole = Some(tree.map_or([0; 32], |t| identity_digest(&t.at_bytes(path))));
    }
    if was.id.is_some() {
        now.id = tree
            .filter(|t| !t.by_contents())
            .and_then(|t| t.named_at(path));
        return now;
    }
    let node = fs.lookup(path);
    if was.kind.is_some() {
        now.kind = kind_of(fs, node);
    }
    let Ok(node) = node else { return now };
    let st = fs.stat(node);
    if was.meta.is_some() {
        now.meta = Some((st.mode, st.size));
    }
    if was.contents.is_some() {
        now.contents = if st.file_type() == S_IFDIR {
            Some(listing_hash(fs, node))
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
    now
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

/// The hash of a directory's names, sorted (each followed by a NUL).
fn listing_hash(fs: &dyn FileSystem, node: usize) -> [u8; 32] {
    let mut names: Vec<Vec<u8>> = fs
        .children(node)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    names.sort();
    let mut all = Vec::new();
    for n in names {
        all.extend_from_slice(&n);
        all.push(0);
    }
    sha256(&all)
}

/// Observations `seen` as [`Reads::export`]'s text.
fn export(seen: &BTreeMap<Vec<u8>, Seen>) -> Vec<u8> {
    let mut out = Vec::new();
    for (path, s) in seen.iter() {
        export_one(&mut out, path, s);
    }
    out
}

/// The line of [`export`]'s text for `path`, seen as `s`: its fields, each
/// written by [`field`].
fn export_one(out: &mut Vec<u8>, path: &[u8], s: &Seen) {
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

/// One field of [`export`]'s text: `-` if `value` wasn't observed, else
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

/// The path of one line of [`export`]'s text, read back.
fn path_of(line: &[u8]) -> Option<Vec<u8>> {
    let end = line.iter().position(|&b| b == b'\t').unwrap_or(line.len());
    unfield(&line[..end])?
}

/// Reads [`Reads::export`]'s text back; `None` if it's malformed.
fn parse(text: &[u8]) -> Option<BTreeMap<Vec<u8>, Seen>> {
    let mut seen = BTreeMap::new();
    for line in text.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let mut f = Vec::with_capacity(7);
        for text in line.split(|&b| b == b'\t') {
            f.push(unfield(text)?);
        }
        let Ok([path, kind, meta, contents, link, id, whole]) = <[_; 7]>::try_from(f) else {
            return None;
        };
        let num = |s: &[u8], radix| {
            str::from_utf8(s)
                .ok()
                .and_then(|s| i64::from_str_radix(s, radix).ok())
        };
        let hash = |hex: &[u8]| -> Option<[u8; 32]> {
            let mut h = [0u8; 32];
            if hex.len() != 64 {
                return None;
            }
            for (i, b) in h.iter_mut().enumerate() {
                *b = u8::from_str_radix(str::from_utf8(&hex[2 * i..2 * i + 2]).ok()?, 16).ok()?;
            }
            Some(h)
        };
        let s = Seen {
            kind: match kind {
                Some(k) => Some(num(&k, 8)? as u32),
                None => None,
            },
            meta: match meta {
                Some(m) => {
                    let comma = m.iter().position(|&b| b == b',')?;
                    Some((num(&m[..comma], 8)? as u32, num(&m[comma + 1..], 10)?))
                }
                None => None,
            },
            contents: match contents {
                Some(h) => Some(hash(&h)?),
                None => None,
            },
            link,
            id: match id {
                Some(id) => Some(String::from_utf8(id).ok()?),
                None => None,
            },
            whole: match whole {
                Some(h) => Some(hash(&h)?),
                None => None,
            },
        };
        seen.insert(path?, s);
    }
    Some(seen)
}

/// The lines of [`Reads::lines`] for observations `seen` at mount point
/// `at` (no leading `/`).
fn lines(at: &[u8], seen: &BTreeMap<Vec<u8>, Seen>) -> Vec<String> {
    use alloc::format;
    seen.iter()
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
