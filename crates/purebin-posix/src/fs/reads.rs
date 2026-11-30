//! [`Reads`]: what a program observed of a file system, so a harness can
//! tell when that changed (and re-run the program).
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
//! - whether it exists, and as what (file, directory, link): every
//!   component of every path resolved, misses included (a program that
//!   looked for `config.local.js` and didn't find it depends on its
//!   absence);
//! - mode and size, if the program asked (`stat`, `statx`);
//! - a SHA-256 of a file's contents as opened (`openat`), or of a
//!   directory's names as opened (for listings);
//! - a link's target, if it was followed or read.
//!
//! For a content-addressed file system ([`Kind::Named`]: the Nix store)
//! only names are recorded (what exists, as what), with its identity: a
//! file's name already says its contents.
//!
//! [`Reads::changed`] asks the file system again for each and names the
//! first path that differs. If two observations of the same path in one
//! run already differ (it changed while the program ran), that path
//! counts as changed.
//!
//! Track file systems the program only reads (what's under its layer):
//! its own writes would count as changes. For a variable ([`Var`](super::Var):
//! a source, an output, a host directory's snapshots), [`changed`](Reads::changed)
//! re-reads what was observed only when it holds another tree than the
//! one in which it last found everything as observed: an unchanged tree
//! can't differ. Anything else (a root, a read-only file system; what a
//! [`Snapshot`](super::Snapshot) took of its file system) is re-read at
//! each check.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use super::{Access, FileSystem, Kind};
use purebin::hash::{Sha256, sha256};
use crate::fd::{OpenFile, S_IFDIR, S_IFLNK, Stat};
use purebin::syscall::Errno;

/// What was seen of one path (`None`: not observed that way).
#[derive(Clone, Default, PartialEq)]
struct Seen {
    /// File type bits (`S_IFMT` of the mode); 0: missing.
    kind: Option<u32>,
    /// Mode and size.
    meta: Option<(u32, i64)>,
    /// SHA-256 of a file's contents or a directory's names.
    contents: Option<[u8; 32]>,
    link: Option<Vec<u8>>,
}

/// The reads of one program from one file system (see the
/// module docs, `fs/reads.rs`).
pub struct Reads {
    fs: &'static dyn FileSystem,
    /// Where changes are looked for: what `fs` is a per-run view of, or `fs`.
    latest: &'static dyn FileSystem,
    /// Where the file system is mounted (normalized), for reports.
    at: Vec<u8>,
    seen: RefCell<BTreeMap<Vec<u8>, Seen>>,
    /// A path observed differently twice in this run.
    inconsistent: RefCell<Option<Vec<u8>>>,
    /// For a [`Kind::Named`] file system: its identity (recorded as the
    /// entry [`NAMED`]); only names are recorded.
    named: Option<&'static str>,
    /// How often [`changed`](Reads::changed) compared every path with
    /// the file system (for tests and the summary).
    rechecks: core::cell::Cell<u32>,
    /// The variable it reads, if it's one ([`Var`](super::Var)): its
    /// tree when everything was last found as observed.
    var: Option<&'static dyn super::Var>,
    verified: RefCell<Option<super::Tree>>,
}

/// The entry holding a [`Kind::Named`] file system's identity (no path
/// has a NUL).
const NAMED: &[u8] = b"\0named";

impl Reads {
    #[doc(hidden)]
    pub fn new(fs: &'static dyn FileSystem, latest: &'static dyn FileSystem, var: Option<&'static dyn super::Var>, at: &[u8]) -> &'static Reads {
        let named = match fs.kind() {
            Kind::Named(id) => Some(id),
            _ => None,
        };
        let reads: &'static Reads = Box::leak(Box::new(Reads { fs, latest, at: at.to_vec(), seen: RefCell::default(), inconsistent: RefCell::default(), named, rechecks: core::cell::Cell::new(0), var, verified: RefCell::new(None) }));
        reads.clear();
        reads
    }

    /// `path` (within the file system) as the program sees it: absolute,
    /// with the mount point.
    fn full(&self, path: &[u8]) -> Vec<u8> {
        full(&self.at, path)
    }

    /// True if these are the reads from `fs` (as mounted).
    pub(super) fn is_for(&self, fs: &dyn FileSystem) -> bool {
        core::ptr::addr_eq(self.fs as *const dyn FileSystem, fs as *const dyn FileSystem)
    }

    /// Records one observation of `path` in the field `field` selects, or
    /// notes an inconsistency if that was seen differently before.
    fn note<T: PartialEq>(&self, path: &[u8], value: T, field: impl Fn(&mut Seen) -> &mut Option<T>) {
        let mut seen = self.seen.borrow_mut();
        let entry = seen.entry(path.to_vec()).or_default();
        let slot = field(entry);
        match slot {
            Some(old) if *old != value => {
                self.inconsistent.borrow_mut().get_or_insert_with(|| path.to_vec());
            }
            Some(_) => {}
            None => *slot = Some(value),
        }
    }

    /// A lookup of `path` and what it found.
    pub(super) fn looked_up(&self, path: &[u8], result: Result<usize, Errno>) {
        if let Some(kind) = kind_of(self.fs, result) {
            self.note(path, kind, |s| &mut s.kind);
        }
    }

    /// A `stat` of `path`.
    pub(super) fn stated(&self, path: &[u8], st: &Stat) {
        if self.named.is_some() && st.file_type() != S_IFDIR {
            return; // its name says it
        }
        self.note(path, (st.mode, st.size), |s| &mut s.meta);
    }

    /// `path` opened as `file` (node `node`).
    pub(super) fn opened(&self, path: &[u8], node: usize, file: &Rc<dyn OpenFile>) {
        let dir = file.stat().file_type() == S_IFDIR;
        if self.named.is_some() && !dir {
            return; // its name says it
        }
        let hash = if dir { listing_hash(self.fs, node) } else { contents_hash(&**file) };
        self.note(path, hash, |s| &mut s.contents);
    }

    /// The target of link `path`.
    pub(super) fn read_link(&self, path: &[u8], target: &[u8]) {
        self.note(path, target.to_vec(), |s| &mut s.link);
    }

    /// The first path the program would see differently now (absolute, as
    /// the program saw it); `None` if everything is as it was.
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
        let seen = self.seen.borrow().clone();
        let changed = seen.into_iter().find(|(path, was)| observe(self.latest, Some(self.latest), self.latest.kind(), path, was) != *was).map(|(path, _)| self.full(&path));
        if changed.is_none() {
            *self.verified.borrow_mut() = tree;
        }
        changed
    }

    /// How often every path read was compared with the file system again
    /// ([`changed`](Self::changed) re-reading).
    #[doc(hidden)]
    pub fn rechecks(&self) -> u32 {
        self.rechecks.get()
    }

    /// How many paths were seen.
    pub fn len(&self) -> usize {
        self.seen.borrow().len() - usize::from(self.named.is_some())
    }

    /// Forgets everything (for a new run of the program).
    pub fn clear(&self) {
        let mut seen = self.seen.borrow_mut();
        seen.clear();
        if let Some(id) = self.named {
            seen.insert(NAMED.to_vec(), Seen { link: Some(id.as_bytes().to_vec()), ..Seen::default() });
        }
        *self.inconsistent.borrow_mut() = None;
        *self.verified.borrow_mut() = None;
    }

    /// One line per path seen, sorted: the path (as the program saw it), then
    /// what was seen: `missing`, `file`/`dir`/`link`, `mode 100644 size 12`,
    /// `sha256 0123abcd` (first 4 bytes), `-> target`.
    pub fn lines(&self) -> Vec<alloc::string::String> {
        lines(&self.at, &self.seen.borrow())
    }

    /// As [`lines`](Self::lines), for `exported` (one read set, from
    /// [`export`](Self::export)) of a file system mounted at `at`: what a
    /// stored result read.
    #[doc(hidden)]
    pub fn lines_of(at: &str, exported: &[u8]) -> Vec<alloc::string::String> {
        parse(exported).map_or_else(Vec::new, |seen| lines(at.trim_matches('/').as_bytes(), &seen))
    }

    /// The observations as text, one line per path, sorted: the path
    /// (within the file system), then kind, mode and size, content hash,
    /// link target, separated by tabs (`-`: not observed). For the cache:
    /// [`hold_in`](Self::hold_in) and [`hold_on`](Self::hold_on) check it
    /// against an input again.
    #[doc(hidden)]
    pub fn export(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for (path, s) in self.seen.borrow().iter() {
            out.extend_from_slice(path);
            out.push(b'\t');
            match s.kind {
                Some(k) => out.extend_from_slice(alloc::format!("{k:o}").as_bytes()),
                None => out.push(b'-'),
            }
            out.push(b'\t');
            match s.meta {
                Some((mode, size)) => out.extend_from_slice(alloc::format!("{mode:o},{size}").as_bytes()),
                None => out.push(b'-'),
            }
            out.push(b'\t');
            match s.contents {
                Some(h) => out.extend_from_slice(purebin::hash::hex(&h).as_bytes()),
                None => out.push(b'-'),
            }
            out.push(b'\t');
            match &s.link {
                Some(t) => out.extend_from_slice(t),
                None => out.push(b'-'),
            }
            out.push(b'\n');
        }
        out
    }

    /// True if `var`'s tree, as it is now, looks as `exported` (one read
    /// set) says: a recorded run's reads checked against an input without
    /// mounting it.
    #[doc(hidden)]
    pub fn hold_in(var: &dyn super::Var, exported: &[u8]) -> bool {
        holds(&var.tree().view(), None, var.kind(), exported)
    }

    /// True if `exported` (one read set of a content-addressed input,
    /// [`Kind::Named`]) was recorded relative to `identity`: then every
    /// path it read is as it was, since the identity names the contents.
    /// Needs no tree: answered before the input is fetched.
    #[doc(hidden)]
    pub fn hold_named(identity: &str, exported: &[u8]) -> bool {
        parse(exported).is_some_and(|seen| seen.get(NAMED).and_then(|s| s.link.as_deref()) == Some(identity.as_bytes()))
    }

    /// True if `fs`, as it is now, looks as `exported` says (a file system
    /// that isn't a variable's tree: a tool's scratch root).
    #[doc(hidden)]
    pub fn hold_on(fs: &'static dyn FileSystem, exported: &[u8]) -> bool {
        holds(fs, Some(fs), fs.kind(), exported)
    }

}

/// True if `fs` (of kind `kind`) looks as `exported` says, in every way
/// it was observed. `lasting`: `fs` itself, if it lives for the run (its
/// files can be opened, for one without [`contents`](FileSystem::contents)).
fn holds(fs: &dyn FileSystem, lasting: Option<&'static dyn FileSystem>, kind: Kind, exported: &[u8]) -> bool {
    parse(exported).is_some_and(|seen| seen.iter().all(|(path, was)| observe(fs, lasting, kind, path, was) == *was))
}

/// `path` as `fs` (of kind `kind`) has it now, in the ways `was` observed
/// it (`lasting`: as for [`holds`]).
fn observe(fs: &dyn FileSystem, lasting: Option<&'static dyn FileSystem>, kind: Kind, path: &[u8], was: &Seen) -> Seen {
    if path == NAMED {
        let id = match kind {
            Kind::Named(id) => Some(id.as_bytes().to_vec()),
            _ => None,
        };
        return Seen { link: id, ..Seen::default() };
    }
    let node = fs.lookup(path);
    let mut now = Seen::default();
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
        } else {
            match fs.contents(node) {
                Some(bytes) => Some(purebin::hash::sha256(&bytes)),
                None => lasting.and_then(|fs| fs.open(node, Access::READ).ok()).map(|f| contents_hash(&*f)),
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
    let mut names: Vec<Vec<u8>> = fs.children(node).into_iter().map(|(name, _)| name).collect();
    names.sort();
    let mut all = Vec::new();
    for n in names {
        all.extend_from_slice(&n);
        all.push(0);
    }
    sha256(&all)
}

/// Reads [`Reads::export`]'s text back; `None` if it's malformed.
fn parse(text: &[u8]) -> Option<BTreeMap<Vec<u8>, Seen>> {
    let mut seen = BTreeMap::new();
    for line in text.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let f: Vec<&[u8]> = line.split(|&b| b == b'\t').collect();
        let [path, kind, meta, contents, link] = f[..] else { return None };
        let num = |s: &[u8], radix| core::str::from_utf8(s).ok().and_then(|s| i64::from_str_radix(s, radix).ok());
        let mut s = Seen::default();
        if kind != b"-" {
            s.kind = Some(num(kind, 8)? as u32);
        }
        if meta != b"-" {
            let comma = meta.iter().position(|&b| b == b',')?;
            s.meta = Some((num(&meta[..comma], 8)? as u32, num(&meta[comma + 1..], 10)?));
        }
        if contents != b"-" {
            let mut h = [0u8; 32];
            if contents.len() != 64 {
                return None;
            }
            for (i, b) in h.iter_mut().enumerate() {
                *b = u8::from_str_radix(core::str::from_utf8(&contents[2 * i..2 * i + 2]).ok()?, 16).ok()?;
            }
            s.contents = Some(h);
        }
        if link != b"-" {
            s.link = Some(link.to_vec());
        }
        seen.insert(path.to_vec(), s);
    }
    Some(seen)
}

/// The lines of [`Reads::lines`] for observations `seen` at mount point
/// `at` (no leading `/`).
fn lines(at: &[u8], seen: &BTreeMap<Vec<u8>, Seen>) -> Vec<alloc::string::String> {
    use alloc::format;
    use alloc::string::String;
    seen
        .iter()
        .filter(|(path, _)| path.as_slice() != NAMED)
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
                line.push_str(&format!(" sha256 {:02x}{:02x}{:02x}{:02x}", h[0], h[1], h[2], h[3]));
            }
            if let Some(t) = &s.link {
                line.push_str(" -> ");
                line.push_str(core::str::from_utf8(t).unwrap_or("?"));
            }
            line
        })
        .collect()
}

/// `path` (within a file system mounted at `at`) as the program sees it:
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
