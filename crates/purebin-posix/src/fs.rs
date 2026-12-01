//! Files by path: a mount table of file systems, and the path syscalls
//! (`openat`, `newfstatat`, `mkdirat`, `unlinkat`, `renameat`, ...).
//!
//! ```ignore
//! let root = sys::fs::Tree::empty()              // a tree: a value
//!     .file("/data/in.txt", include_bytes!("../files/in.txt"))
//!     .dir("/tmp");
//! let fds = sys::fd::Fds::new(p);
//! let files = sys::fs::Files::new(fds, root);     // `root` mounted at `/`
//! files.mount("/src", src);                       // more: trees, variables
//! files.export("/out/report.txt");                // sent to the host at exit
//! p.syscall(nr::OPENAT, files.openat());
//! p.syscall(nr::READ, fds.read());                // reading is a descriptor call
//! ```
//!
//! [`Files`] resolves a path (normalized, `..` included) to the file system
//! mounted at its longest matching prefix, and handles what is the same for
//! every file system: trailing slashes, `EXDEV` across mounts, the system
//! files the program looked for but didn't find (listed in the summary). A
//! file system implements [`FileSystem`]: lookup, stat, open (into an
//! [`OpenFile`] for the descriptor table) and, if writable, create, remove
//! and rename. A program's root and mounts are trees ([`Tree`]), or
//! variables holding them; it writes in its layer over them, a writable
//! file system in RAM (`fs/ram.rs`). [`ReadOnly`] serves embedded files
//! without copying them.
//!
//! Between runs, **trees are values** and **a run writes only into a
//! layer of its own**: what changes over time is a variable holding
//! immutable trees ([`Var`]: a [`Source`], an [`Output`], a map's result),
//! and a run is given the tree it holds when the run starts
//! ([`Files::mount`]); what a run writes goes into its layer over the
//! root and the mounts (`fs/overlay.rs`), never into them, and is
//! dropped at the next run; what should outlive a run is an output at a
//! path ([`Files::output`]). So a run can't write its
//! own input, nothing harness code holds is freed under it, and a
//! program never sees a tree change halfway through a run.
//!
//! Paths are resolved one component at a time, following symbolic links
//! (in any file system, across mounts), as Linux does ([`Files::walk`]).
//!
//! Shortcuts: relative paths resolve against the current directory
//! (`chdir`), paths relative to another directory fd are UNSUPPORTED; a
//! mount point needs no directory in what's above it: the directories on
//! the way are made in the layer (as if there below, at each run's start),
//! and a listing shows what's mounted under it.

/// `FileSystem` for a read-only window on another file system (`$base`,
/// from `$s`): reads go there, writes fail with `EROFS`; `$extra` adds
/// methods.
macro_rules! read_only_through {
    ($t:ty, $s:ident => $base:expr, { $($extra:tt)* }) => {
        impl FileSystem for $t {
            fn lookup(&$s, path: &[u8]) -> Result<usize, Errno> { $base.lookup(path) }
            fn stat(&$s, node: usize) -> Stat { $base.stat(node) }
            fn open(&'static $s, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
                if access.write { return Err(Errno::EROFS) }
                $base.open(node, access)
            }
            fn contents(&$s, node: usize) -> Option<purebin::Bytes> { $base.contents(node) }
            fn read_only(&$s) -> bool { true }
            fn readlink(&$s, node: usize) -> Option<Rc<[u8]>> { $base.readlink(node) }
            fn children(&$s, node: usize) -> Vec<(Vec<u8>, usize)> { $base.children(node) }
            $($extra)*
        }
    };
}

mod dev;
mod generated;
mod output;
mod overlay;
mod ram;
#[doc(hidden)]
pub mod read_only;
mod reads;
mod snapshot;
mod source;
mod tree;
mod var;

#[doc(hidden)]
pub use ram::Ram;
pub use overlay::{OutputEntry, written_except_tmp, written_under};
use overlay::{Resolved, Under};
pub use read_only::ReadOnly;
pub use dev::Dev;
pub use generated::Generated;
pub use reads::Reads;
pub use snapshot::Snapshot;
pub use source::Source;
pub use output::Output;
pub use tree::{Item, Tree, TreeBuilder, TreeFs};
pub use var::{LastReady, Subtree, Var, at, last_ready};

/// What [`Files::mount`] takes: a file system, or a variable holding
/// trees ([`Var`]: a [`Source`], an [`Output`], a map's result, a
/// checkout), of which each run is given the tree it holds then.
#[derive(Clone, Copy)]
pub enum Mounted {
    Fs(&'static dyn FileSystem),
    Var(&'static dyn Var),
}

impl Mounted {
    /// What it shows now, at each look: a variable's current tree (for
    /// code that compares inputs as they are, not a run's).
    pub fn latest(self) -> &'static dyn FileSystem {
        match self {
            Mounted::Fs(fs) => fs,
            Mounted::Var(var) => var::Shows::latest(var),
        }
    }

    /// The variable, if it's one.
    pub fn var(self) -> Option<&'static dyn Var> {
        match self {
            Mounted::Fs(_) => None,
            Mounted::Var(var) => Some(var),
        }
    }
}

impl<T: FileSystem + 'static> From<&'static T> for Mounted {
    fn from(fs: &'static T) -> Mounted {
        Mounted::Fs(fs)
    }
}

impl From<&'static dyn FileSystem> for Mounted {
    fn from(fs: &'static dyn FileSystem) -> Mounted {
        Mounted::Fs(fs)
    }
}

/// A tree that never changes (the harness's: a root, a tool's root):
/// mounted as its [`mount`](Tree::mount).
impl From<Tree> for Mounted {
    fn from(tree: Tree) -> Mounted {
        Mounted::Fs(tree.mount())
    }
}

impl From<&'static dyn Var> for Mounted {
    fn from(var: &'static dyn Var) -> Mounted {
        Mounted::Var(var)
    }
}

impl From<&'static LastReady> for Mounted {
    fn from(v: &'static LastReady) -> Mounted {
        Mounted::Var(v)
    }
}

impl From<&'static Subtree> for Mounted {
    fn from(var: &'static Subtree) -> Mounted {
        Mounted::Var(var)
    }
}

impl From<&'static Snapshot> for Mounted {
    fn from(var: &'static Snapshot) -> Mounted {
        Mounted::Var(var)
    }
}

impl From<&'static Source> for Mounted {
    fn from(var: &'static Source) -> Mounted {
        Mounted::Var(var)
    }
}

impl From<&'static Output> for Mounted {
    fn from(var: &'static Output) -> Mounted {
        Mounted::Var(var)
    }
}

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin::args::{FdNum, UserPtr};
use purebin::Bytes;
use purebin::handler;
use crate::fd::{Fds, O_ACCMODE, O_CLOEXEC, Open, OpenFile, S_IFDIR, S_IFLNK, Stat};
use purebin::kernel::Node;
use purebin::syscall::{Ctx, Errno};

const AT_EMPTY_PATH: u32 = 0x1000;
const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
const AT_REMOVEDIR: u32 = 0x200;
const O_CREAT: u32 = 0o100;
const O_EXCL: u32 = 0o200;
const O_TRUNC: u32 = 0o1000;
const O_DIRECTORY: u32 = 0o40000; // AArch64 value
const PATH_MAX: usize = 4096;

/// How a file is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub read: bool,
    pub write: bool,
}

impl Access {
    pub const READ: Access = Access { read: true, write: false };
}

/// How a file system's contents are fixed, which says what a cache key
/// needs of it ([`FileSystem::kind`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Content-addressed: a path names its contents (the Nix store, at
    /// `/<hash>-<name>`), so which paths were read is enough: reads are
    /// recorded by name only, and with this identity (what the paths are
    /// relative to: a store path, for a tree inside one). A record of such
    /// reads holds when the identity is the same, which is known before
    /// the tree is fetched (`Reads::hold_named`).
    Named(&'static str),
    /// Changes while the kernel runs, or between boots (a [`Source`], an
    /// output's reader, a host directory's snapshots, a git checkout): every read is
    /// recorded with what it saw ([`Files::inputs`]), so a run notices
    /// a change and a cache key holds what was read.
    Tracked,
}

/// A file system that can be mounted in [`Files`]. Paths are normalized and
/// relative to the file system's root (`b""` is the root itself, `b"a/b"`
/// a file in directory `a`). A node is the file system's own number for a
/// file or directory. Methods that change things default to `EROFS`.
pub trait FileSystem {
    /// The node at `path`; `ENOENT` if there is none, `ENOTDIR` if a parent
    /// is a file.
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno>;
    fn stat(&self, node: usize) -> Stat;
    /// Opens `node` for the descriptor table.
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno>;
    /// The bytes of file `node`, as a handle that keeps them as they are
    /// (the ELF loader reads `PT_INTERP` this way; trees and exports too).
    /// `None` for a directory, or a file made at each open.
    fn contents(&self, node: usize) -> Option<Bytes>;
    /// Creates an empty file (the caller checked nothing is there).
    fn create(&self, _path: &[u8]) -> Result<usize, Errno> {
        Err(Errno::EROFS)
    }
    /// For a value produced while the kernel runs (an output, a map's
    /// tree, a checkout, a store path's tree): what says it's there. A
    /// program that mounts it at setup ([`Files::mount`]) starts only once
    /// it is: it's one of the program's [inputs](purebin::Program::inputs).
    fn ready_signal(&'static self) -> Option<&'static dyn Node> {
        None
    }
    /// What a cache key needs of it ([`Kind`]). Tracked unless it says
    /// otherwise: a file system that forgets costs some hashing, never a
    /// wrong cache hit.
    fn kind(&self) -> Kind {
        Kind::Tracked
    }
    /// Its files are made at each open ([`Generated`]): not an input a
    /// cache key can hold.
    fn made_at_open(&self) -> bool {
        false
    }
    /// Creates a directory (`EEXIST` if anything is there).
    fn mkdir(&self, _path: &[u8]) -> Result<usize, Errno> {
        Err(Errno::EROFS)
    }
    /// Removes a file (`EISDIR` for a directory).
    fn unlink(&self, _path: &[u8]) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
    /// Removes an empty directory.
    fn rmdir(&self, _path: &[u8]) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
    /// Renames a file, replacing any file at `to`.
    fn rename(&self, _ctx: &mut Ctx, _from: &[u8], _to: &[u8]) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
    fn truncate(&self, _node: usize, _len: usize) -> Result<(), Errno> {
        Err(Errno::EROFS)
    }
    /// Why the last failed write or truncate failed, if it was a kernel
    /// limit (e.g. out of RAM) rather than the program's doing: the run is
    /// aborted.
    fn take_limit(&self) -> Option<&'static str> {
        None
    }
    /// True if nothing in it can be written (`access(W_OK)` says `EROFS`).
    fn read_only(&self) -> bool {
        false
    }
    /// The target of symbolic link `node`; `None` if it isn't one.
    fn readlink(&self, _node: usize) -> Option<Rc<[u8]>> {
        None
    }
    /// Creates a symbolic link at `path` to `target` (the caller checked
    /// nothing is there and the parent directory exists).
    fn symlink(&self, _path: &[u8], _target: &[u8]) -> Result<usize, Errno> {
        Err(Errno::EROFS)
    }
    /// The entries of directory `node` (names and nodes, without `.` and
    /// `..`), for the kernel's own use (exporting a tree at exit).
    fn children(&self, _node: usize) -> Vec<(Vec<u8>, usize)> {
        Vec::new()
    }
}

/// `d_type` values for [`put_dirent`].
pub const DT_CHR: u8 = 2;
pub const DT_DIR: u8 = 4;
pub const DT_REG: u8 = 8;
pub const DT_LNK: u8 = 10;

/// Writes one `linux_dirent64` record (inode, offset of the next record,
/// type: `DT_*`, name) at `out[at..]`, padded to 8 bytes. Returns where the next
/// record goes, or `None` if this one doesn't fit.
pub fn put_dirent(out: &mut [u8], at: usize, ino: u64, next: u64, dtype: u8, name: &[u8]) -> Option<usize> {
    // ino, off, reclen, type, name, NUL; padded to 8 bytes.
    let reclen = (8 + 8 + 2 + 1 + name.len() + 1).next_multiple_of(8);
    let rec = out.get_mut(at..at + reclen)?;
    rec.fill(0);
    rec[0..8].copy_from_slice(&ino.to_le_bytes());
    rec[8..16].copy_from_slice(&next.to_le_bytes());
    rec[16..18].copy_from_slice(&(reclen as u16).to_le_bytes());
    rec[18] = dtype;
    rec[19..19 + name.len()].copy_from_slice(name);
    Some(at + reclen)
}

/// One `getdents64` call: records for the entries from position `pos` of a
/// listing, as many as fit in `out`. `entry(pos)` is the entry at a
/// position (inode, `DT_*` type, name, next position), `None` past the
/// end. Returns the bytes filled and the position after them; `EINVAL` if
/// not even one record fits.
pub fn put_dirents<'a>(out: &mut [u8], mut pos: usize, entry: impl Fn(usize) -> Option<(u64, u8, &'a [u8], usize)>) -> Result<(usize, usize), Errno> {
    let mut n = 0;
    while let Some((ino, dtype, name, next)) = entry(pos) {
        let Some(end) = put_dirent(out, n, ino, next as u64, dtype, name) else {
            if n == 0 {
                return Err(Errno::EINVAL); // buffer too small for the next record
            }
            break;
        };
        n = end;
        pos = next;
    }
    Ok((n, pos))
}

/// One `getdents64` call over a directory listed as `.` (inode `dot`),
/// `..` (inode `dotdot`), then its children: `child(i)` is the `i`th
/// (inode, `DT_*` type, name), `None` past the end. As [`put_dirents`],
/// at positions 0 and 1 for `.` and `..`, `i + 2` for child `i`.
pub fn put_listing<'a>(out: &mut [u8], pos: usize, dot: u64, dotdot: u64, child: impl Fn(usize) -> Option<(u64, u8, &'a [u8])>) -> Result<(usize, usize), Errno> {
    put_dirents(out, pos, |pos| match pos {
        0 => Some((dot, DT_DIR, &b"."[..], 1)),
        1 => Some((dotdot, DT_DIR, &b".."[..], 2)),
        _ => child(pos - 2).map(|(ino, dtype, name)| (ino, dtype, name, pos + 1)),
    })
}

/// A new `st_dev` for a file system instance.
pub fn next_dev() -> u64 {
    static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

/// Longest name (one component of a path), as on Linux.
pub const MAX_NAME: usize = 255;

/// Longest path, after normalization, without the leading `/` (Linux's
/// `PATH_MAX`, 4096, counts the `/` and the NUL).
pub const MAX_PATH: usize = 4094;

/// A normalized path: no leading `/`, no `.` segments or repeated slashes,
/// `..` resolved. `/data/x.txt` and `data//./x.txt` are both `data/x.txt`.
/// Its bytes are stored once, at their length, and shared by clones (a
/// `Ram` entry and its index, every copy of a `Ram`'s table).
#[derive(Clone)]
pub struct Path(Rc<[u8]>);

impl Path {
    /// `path` normalized; `ENAMETOOLONG` for a name over [`MAX_NAME`]
    /// bytes or a result over [`MAX_PATH`].
    pub fn parse(path: &[u8]) -> Result<Path, Errno> {
        let mut p: Vec<u8> = Vec::with_capacity(path.len());
        for seg in path.split(|&b| b == b'/') {
            match seg {
                b"" | b"." => {}
                b".." => p.truncate(p.iter().rposition(|&b| b == b'/').unwrap_or(0)),
                _ => {
                    if seg.len() > MAX_NAME || p.len() + 1 + seg.len() > MAX_PATH {
                        return Err(Errno::ENAMETOOLONG);
                    }
                    if !p.is_empty() {
                        p.push(b'/');
                    }
                    p.extend_from_slice(seg);
                }
            }
        }
        Ok(Path(Rc::from(p)))
    }

    /// The normalized path without the leading `/` (empty for `/` itself).
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Its bytes, shared.
    pub(crate) fn shared(&self) -> Rc<[u8]> {
        self.0.clone()
    }
}

/// True if `path` ends with `/` (or `/.`), i.e. must name a directory:
/// looking up a file that way fails with `ENOTDIR`, and creating a file that
/// way fails with `EISDIR`, as on Linux.
pub fn names_directory(path: &[u8]) -> bool {
    path.len() > 1 && (path.ends_with(b"/") || path.ends_with(b"/."))
}

/// Every entry under directory `dir` of `fs` (`b""`: its root), sorted:
/// its path relative to `dir`, and its node.
pub fn walk(fs: &dyn FileSystem, dir: &[u8]) -> Vec<(Vec<u8>, usize)> {
    let mut out = Vec::new();
    let mut todo: Vec<Vec<u8>> = alloc::vec![Vec::new()];
    while let Some(rel) = todo.pop() {
        let at = match (dir.is_empty(), rel.is_empty()) {
            (_, true) => dir.to_vec(),
            (true, false) => rel.clone(),
            (false, false) => [dir, b"/", &rel].concat(),
        };
        let Ok(node) = fs.lookup(&at) else { continue };
        for (name, child) in fs.children(node) {
            let path = if rel.is_empty() { name } else { [&rel[..], b"/", &name[..]].concat() };
            if is_dir(&fs.stat(child)) {
                todo.push(path.clone());
            }
            out.push((path, child));
        }
    }
    out.sort();
    out
}

/// Announces `data` as exported file `path` (the host copies it from RAM
/// after the exit): kept for good, the kernel exits after this.
fn export(path: &str, data: Option<Bytes>) {
    purebin::console::export_file(path, data.as_ref().map(Bytes::as_slice));
    core::mem::forget(data);
}

/// The whole contents of file `node` of `fs`: in place if it has them,
/// else read.
pub fn read_all(fs: &'static dyn FileSystem, node: usize) -> Result<Vec<u8>, Errno> {
    if let Some(d) = fs.contents(node) {
        return Ok(d.as_slice().to_vec());
    }
    let f = fs.open(node, Access::READ)?;
    let mut out = Vec::new();
    let mut buf = alloc::vec![0u8; 64 << 10];
    loop {
        match f.read(&mut buf, out.len())? {
            0 => return Ok(out),
            n => out.extend_from_slice(&buf[..n]),
        }
    }
}

fn is_dir(st: &Stat) -> bool {
    st.file_type() == S_IFDIR
}

fn is_link(st: &Stat) -> bool {
    st.file_type() == S_IFLNK
}

/// How many symbolic links one lookup may follow (Linux's limit).
const MAX_LINKS: usize = 40;

/// System locations a Linux program may look in, which exist here only if
/// a file system provides them.
const SYSTEM_DIRS: [&[u8]; 6] = [b"proc/", b"sys/", b"dev/", b"etc/", b"run/", b"var/"];
const MAX_MISSING: usize = 8;

struct Mount {
    at: Path,
    fs: &'static dyn FileSystem,
    under: Under,
    /// Its directory (and those above it) is in the layer, remade at each
    /// run: the mount above it is under the layer.
    point_in_layer: bool,
}

/// The mount table and the path syscalls of a program and of the processes
/// it starts that share them ([`Namespace`]); each process opens files
/// into its own descriptor table (see the [module docs](self)).
pub struct Files {
    /// The descriptor table of each process using it (the program's first;
    /// a process's own replaced at its `execve`).
    fds: RefCell<Vec<&'static Fds>>,
    mounts: RefCell<Vec<Mount>>,
    exports: RefCell<Vec<&'static str>>,
    trees: RefCell<Vec<&'static str>>,
    /// Missing system paths that lookups asked for, for the summary.
    missing: RefCell<Vec<Vec<u8>>>,
    /// The reads of its inputs, one per mount under the layer (the root,
    /// variables, read-only file systems)
    /// ([`inputs`](Files::inputs)).
    tracked: RefCell<Vec<&'static Reads>>,
    /// What its program's runs write ([`output`](Files::output)).
    outputs: RefCell<Vec<(&'static str, &'static Output)>>,
    /// The layer its runs write in, over the root and the mounts it
    /// covers (`fs/overlay.rs`).
    layer: Cell<Option<&'static Ram>>,
    /// What each run is given of the variables it mounted
    /// ([`mount`](Files::mount)).
    bound: RefCell<Vec<&'static var::Shows>>,
    /// The values its program mounted at setup, its inputs in the
    /// kernel's graph ([`FileSystem::ready_signal`]).
    needs: RefCell<Vec<&'static dyn Node>>,
    /// Directories its layer starts each run with ([`fresh_dir`](Files::fresh_dir)).
    fresh: RefCell<Vec<&'static str>>,
}

/// One [`Files`] for a program and the processes it starts
/// ([`sys::spawn`](crate::spawn)): the same mounts, snapshots, reads and
/// outputs, so what a child reads counts as the program's (a tool's run
/// executes again when it changed, the action cache keys it). Each process keeps its own descriptors
/// and working directory.
///
/// ```ignore
/// let ns = sys::fs::Namespace::new(root, |files| {
///     files.mount("/src", src);
/// });
/// // in each setup closure (the program's and its templates'):
/// let files = ns.files(fds);
/// ```
pub struct Namespace {
    root: Mounted,
    mounts: Box<dyn Fn(&'static Files)>,
    files: core::cell::OnceCell<&'static Files>,
}

impl Namespace {
    /// Files over `root`, with what `mounts` mounts. Lives for the rest of
    /// the run.
    pub fn new(root: impl Into<Mounted>, mounts: impl Fn(&'static Files) + 'static) -> &'static Namespace {
        Box::leak(Box::new(Namespace { root: root.into(), mounts: Box::new(mounts), files: Default::default() }))
    }

    /// The files of the process with descriptor table `fds`: made for the
    /// first one (the program, which owns them: its runs reset them), and
    /// shared with every later one.
    pub fn files(&self, fds: &'static Fds) -> &'static Files {
        if let Some(files) = self.files.get() {
            return files.share(fds);
        }
        let files = Files::new(fds, self.root);
        (self.mounts)(files);
        self.files.get_or_init(|| files)
    }

    /// The files, once the program's setup made them (e.g. to look at
    /// what the program read: `ns.get().inputs()`).
    pub fn get(&self) -> &'static Files {
        self.files.get().expect("Namespace::get: no process has its files yet")
    }
}

/// Where a path leads (after following symbolic links): the file system,
/// the node if it exists (`None`: the last component is missing but its
/// directory exists), the path within the file system, and the whole
/// resolved path.
pub struct Walked {
    pub fs: &'static dyn FileSystem,
    pub node: Option<usize>,
    pub rel: Path,
    pub full: Path,
    under: Under,
}

impl Files {
    /// The path syscalls over `root` (a file system, or a variable: each
    /// run is given its tree as with [`mount`](Self::mount)), mounted at
    /// `/`; `openat` puts what it opens into `fds`. Lives for the rest of
    /// the run. Also tells the
    /// kernel where to find a dynamic loader (`PT_INTERP`), and adds the
    /// exports and the missing-system-files line to the exit. The
    /// program writes in a layer over the root and its mounts, empty at
    /// each run's start (`fs/overlay.rs`); [`written`](Self::written) is
    /// what a run wrote there. Processes it starts share
    /// all of it through a [`Namespace`].
    pub fn new(fds: &'static Fds, root: impl Into<Mounted>) -> &'static Files {
        let files = Box::leak(Box::new(Files {
            fds: RefCell::new(alloc::vec![fds]),
            mounts: RefCell::default(),
            exports: RefCell::default(),
            trees: RefCell::default(),
            missing: RefCell::default(),
            tracked: RefCell::default(),
            outputs: RefCell::default(),
            layer: Cell::new(None),
            bound: RefCell::default(),
            needs: RefCell::default(),
            fresh: RefCell::default(),
        }));
        purebin::kernel::register_subsystem_for(fds.program(), files);
        files.mount("/", root);
        files
    }

    /// The process with descriptor table `fds` (one its program started)
    /// uses these files too: its reads count as the program's, it sees the
    /// same snapshots. A [`Namespace`] does it for each process; a tool's
    /// process gives its files to its children with it.
    pub fn share(&'static self, fds: &'static Fds) -> &'static Self {
        // Each image's table, once: a pooled image comes back with it (its
        // process set), and one released has none.
        self.fds.borrow_mut().push(fds);
        let p = fds.program();
        if p.is_spawned() {
            // Its loader looks for `PT_INTERP` among its own subsystems.
            purebin::kernel::register_subsystem_for(p, Box::leak(Box::new(Loader(self))));
        } else {
            // The program after an `execve` (which dropped its own): its
            // runs reset these files.
            purebin::kernel::register_subsystem_for(p, self);
        }
        self
    }

    /// The calling process's descriptor table.
    fn fds(&self, ctx: &Ctx) -> &'static Fds {
        let me = ctx.program();
        let all = self.fds.borrow();
        *all.iter().find(|f| f.is_for(me)).expect("a process of these files (Namespace::files)")
    }

    /// What `newfstatat` and `statx` describe: `path` (relative to `dirfd`,
    /// following links unless `AT_SYMLINK_NOFOLLOW`; a read of it), or
    /// with `AT_EMPTY_PATH` and an empty path the descriptor `dirfd`.
    fn stat_at(&self, ctx: &mut Ctx, dirfd: FdNum, path: UserPtr<u8>, flags: u32) -> Result<Stat, Errno> {
        if flags & AT_EMPTY_PATH != 0 && path.cstr(ctx, PATH_MAX)?.is_empty() {
            return Ok(self.fds(ctx).get(dirfd.raw())?.file.stat());
        }
        let (fs, node, rel) = self.lookup_rel(&path_arg(self, ctx, dirfd, path)?, flags & AT_SYMLINK_NOFOLLOW == 0)?;
        let st = fs.stat(node);
        if let Some(r) = self.reads(fs) {
            r.stated(rel.as_bytes(), &st);
        }
        Ok(st)
    }

    /// Mounts a file system or a variable at `at` (absolute). The
    /// directory is created in the file system above, if it can be, so
    /// listings there show it.
    ///
    /// A variable holding trees ([`Var`]: a [`Source`], an [`Output`], a
    /// map's result, a checkout) is an input whose tree is fixed for each
    /// run: a run is given the tree the variable holds when it starts, and
    /// keeps it while the variable takes new ones. Mounting a variable, or
    /// a file system that isn't there yet ([`ready_signal`](FileSystem::ready_signal):
    /// a closure's store, `/etc/hosts`), is depending on it: at setup, the
    /// program starts once it's there.
    ///
    /// What the program writes there goes into its layer (`fs/overlay.rs`),
    /// never into what's mounted: that's so for a read-only file system or
    /// a variable (and the root). A writable file system mounted
    /// (`/dev`) or one made at each open (`/proc`) is written in place.
    ///
    /// The root, `/`, is mounted first, by [`Files::new`].
    pub fn mount(&self, at: &str, m: impl Into<Mounted>) -> &Self {
        self.mount_with(at, m, false)
    }

    /// Mounts as [`mount`](Self::mount), but nothing can be written there
    /// (`EROFS`), as on Linux for a read-only mount. A content-addressed
    /// file system ([`Kind::Named`]: a Nix store, whose paths name their
    /// contents) is always mounted so: programs see the store they were
    /// built for (Python doesn't write `__pycache__` into it), and nothing
    /// can hold other contents under a store path's name.
    pub fn mount_read_only(&self, at: &str, m: impl Into<Mounted>) -> &Self {
        self.mount_with(at, m, true)
    }

    fn mount_with(&self, at: &str, m: impl Into<Mounted>, read_only: bool) -> &Self {
        let m = m.into();
        let (signal, fs, latest): (Option<&'static dyn Node>, &'static dyn FileSystem, &'static dyn FileSystem) = match m {
            Mounted::Fs(fs) => (fs.ready_signal(), fs, fs),
            Mounted::Var(var) => {
                let bound = var::Shows::bound(var);
                self.bound.borrow_mut().push(bound);
                (Some(var), bound, var::Shows::latest(var))
            }
        };
        if let Some(signal) = signal
            && purebin::kernel::setting_up().is_none()
        {
            self.needs.borrow_mut().push(signal); // an input of its program (at setup: the first)
        }
        let root = self.mounts.borrow().is_empty();
        assert_eq!(root, at == "/", "Files::new mounts the root, first: {at}");
        if root {
            self.layer.set(Some(Ram::new()));
        }
        self.add_mount(at, fs, latest, m.var(), read_only)
    }

    /// Binds every mounted variable again (each run is given the trees
    /// they hold now): for the owner of a pooled image that pointed the
    /// variables it mounted at another run's inputs before a start.
    pub fn bind_inputs(&self) {
        for b in self.bound.borrow().iter() {
            b.bind();
        }
    }

    /// Each run's layer starts with an empty directory at `at` (absolute;
    /// its parent there already): where the program writes its result by
    /// convention (a tool's `/out`). Made by the run: in its output.
    pub fn fresh_dir(&self, at: &'static str) -> &Self {
        assert!(at.starts_with('/') && at.len() > 1, "fresh_dir: an absolute path, not /: {at}");
        self.fresh.borrow_mut().push(at);
        let _ = self.layer().mkdir(&at.as_bytes()[1..]); // this run's
        self
    }

    /// Limits the RAM what a run writes (its layer) may take to `bytes`:
    /// a write past it fails as when RAM runs out (`ENOSPC`, and the run
    /// is aborted). For tests of what happens then.
    pub fn ram_limit(&self, bytes: usize) -> &Self {
        self.layer().ram_limit(bytes);
        self
    }

    /// What the last run wrote (or this one so far) where it's under the
    /// layer, as a tree: what it made or changed, not what it deleted. For
    /// the harness and the kernel's own programs to read a result from
    /// (another program's input is an [`Output`] or a tool's run's).
    pub fn written(&self) -> Tree {
        self.output_tree(&|_, e| e.written)
    }

    /// Puts output `out` at `at`: each run of this program writes a tree
    /// there, in its layer, published when the run ends with exit status
    /// 0 (see [`Output`]). Processes it starts write there too (a
    /// [`Namespace`]); only the program's own exit ends the run.
    pub fn output(&self, at: &'static str, out: &'static Output) -> &Self {
        self.outputs.borrow_mut().push((at, out));
        if out.continued() {
            // The last published tree, an input the run writes over (not
            // one it waits for: it's its own).
            let published = out.published();
            let bound = var::Shows::bound(published);
            self.bound.borrow_mut().push(bound);
            self.add_mount(at, bound, var::Shows::latest(published), Some(published), false)
        } else {
            self.fresh_dir(at)
        }
    }

    /// Mounts a file system or a variable at `at` as it is at each look,
    /// also while it changes: for a program whose job is to show the
    /// current state (the file tree program), not to compute from its
    /// inputs.
    pub fn mount_live(&self, at: &str, m: impl Into<Mounted>) -> &Self {
        let m = m.into();
        let fs = m.latest();
        self.add_mount(at, fs, fs, m.var(), false)
    }

    /// Mounts `fs` (a per-run view of `latest`, or `latest` itself) at
    /// `at`, making the directory in the file system above.
    fn add_mount(&self, at: &str, fs: &'static dyn FileSystem, latest: &'static dyn FileSystem, var: Option<&'static dyn Var>, read_only: bool) -> &Self {
        assert!(at.starts_with('/'), "mount point must be absolute: {at}");
        let at = Path::parse(at.as_bytes()).expect("mount point too long");
        // Its directory, so the directories above show it: in the layer if
        // the mount above is under it, else made there (if it can).
        let mut point_in_layer = false;
        if self.mounts.borrow().is_empty() {
            // The root: nothing above it.
        } else if let Ok((above, rel, under)) = self.mount_at(at.as_bytes()) {
            if under.overlaid {
                self.layer().mount_point(at.as_bytes());
                point_in_layer = true;
            } else {
                let _ = above.mkdir(rel.as_bytes());
            }
        }
        // Under the layer: an input, whose reads are recorded. Written in
        // place (a writable file system, one made at each open): not one.
        let root = self.mounts.borrow().is_empty();
        let overlaid = root || (fs.read_only() && !fs.made_at_open());
        if overlaid {
            self.tracked.borrow_mut().push(Reads::new(fs, latest, var, at.as_bytes()));
        }
        let read_only = read_only || matches!(fs.kind(), Kind::Named(_));
        self.mounts.borrow_mut().push(Mount { at, fs, under: Under { overlaid, read_only }, point_in_layer });
        self
    }

    /// What the program read of its inputs (the root and the mounts
    /// under its layer: not what it wrote), one set per mount, in mount
    /// order (the root's first): which paths exist and as what, what files and listings it
    /// opened (content hashes), which links it followed. See [`Reads`].
    /// A tool's executions take them from here.
    pub fn inputs(&self) -> Vec<&'static Reads> {
        self.tracked.borrow().clone()
    }

    /// The reads to record for `fs`, if it is tracked.
    fn reads(&self, fs: &dyn FileSystem) -> Option<&'static Reads> {
        self.tracked.borrow().iter().copied().find(|r| r.is_for(fs))
    }

    /// Sends the file at `path` (as it is when the kernel exits) to the host.
    /// `cargo xtask run` saves it under `target/purebin-files/<program>/`;
    /// `cargo xtask test` compares it with `programs/<program>/expected_files/<path>`.
    pub fn export(&self, path: &'static str) -> &Self {
        assert!(path.starts_with('/'), "export path must be absolute: {path}");
        self.exports.borrow_mut().push(path);
        self
    }

    /// Sends a whole directory tree (as it is when the kernel exits) to the
    /// host: every regular file under `dir`, as with [`export`](Self::export),
    /// and a listing `<dir>.tree`, one line per entry, sorted bytewise:
    /// `d <path>`, `f <path> <size>`, `l <path> -> <target>` (paths relative
    /// to `dir`). On Linux the same listing is
    /// `find <dir> -mindepth 1 \( -type l -printf 'l %P -> %l\n' \) -o \( -type d -printf 'd %P\n' \) -o \( -type f -printf 'f %P %s\n' \) | LC_ALL=C sort`.
    pub fn export_tree(&self, dir: &'static str) -> &Self {
        assert!(dir.starts_with('/'), "export path must be absolute: {dir}");
        self.trees.borrow_mut().push(dir);
        self
    }

    /// Exports the tree under `dir` (see [`export_tree`](Self::export_tree)).
    fn send_tree(&self, dir: &str) {
        let mut lines: Vec<Vec<u8>> = Vec::new();
        let mut todo: Vec<Vec<u8>> = alloc::vec![Vec::new()]; // relative paths of directories
        while let Some(rel) = todo.pop() {
            let mut abs = dir.as_bytes().to_vec();
            if !rel.is_empty() {
                abs.push(b'/');
                abs.extend_from_slice(&rel);
            }
            let Ok(w) = self.walk(&abs, true) else { continue };
            let Ok(entries) = self.listing(w.full.as_bytes()) else { continue };
            for (name, fs, child) in entries {
                let mut path = rel.clone();
                if !path.is_empty() {
                    path.push(b'/');
                }
                path.extend_from_slice(&name);
                let st = fs.stat(child);
                let mut line = Vec::new();
                if let Some(target) = fs.readlink(child) {
                    line.extend_from_slice(b"l ");
                    line.extend_from_slice(&path);
                    line.extend_from_slice(b" -> ");
                    line.extend_from_slice(&target);
                } else if is_dir(&st) {
                    line.extend_from_slice(b"d ");
                    line.extend_from_slice(&path);
                    todo.push(path.clone());
                } else {
                    line.extend_from_slice(b"f ");
                    line.extend_from_slice(&path);
                    line.extend_from_slice(alloc::format!(" {}", st.size).as_bytes());
                    let mut full = alloc::string::String::from(dir);
                    full.push('/');
                    full.push_str(core::str::from_utf8(&path).unwrap_or("?"));
                    export(&full, fs.contents(child));
                }
                lines.push(line);
            }
        }
        lines.sort();
        let mut listing = Vec::new();
        for l in lines {
            listing.extend_from_slice(&l);
            listing.push(b'\n');
        }
        // Stays in memory until the host has copied it, after the exit marker.
        let listing: &'static [u8] = Box::leak(listing.into_boxed_slice());
        purebin::console::export_file(&alloc::format!("{dir}.tree"), Some(listing));
    }

    /// The file system mounted at the longest prefix of `p` (a resolved,
    /// normalized path without links), the rest of `p` within it, and how
    /// it's under the layer.
    fn mount_at(&self, p: &[u8]) -> Result<(&'static dyn FileSystem, Path, Under), Errno> {
        let mounts = self.mounts.borrow();
        let m = mounts
            .iter()
            .filter(|m| {
                let at = m.at.as_bytes();
                at.is_empty() || p == at || (p.starts_with(at) && p[at.len()] == b'/')
            })
            .max_by_key(|m| m.at.as_bytes().len())
            .expect("the root is always mounted");
        Ok((m.fs, Path::parse(&p[m.at.as_bytes().len()..])?, m.under))
    }

    /// True if a file system is mounted at `p` (normalized).
    fn is_mount_point(&self, p: &[u8]) -> bool {
        self.mounts.borrow().iter().any(|m| m.at.as_bytes() == p)
    }

    /// Resolves `path` (absolute, or relative to `/`) one component at a
    /// time, as Linux does: `..` goes to the parent of what has been
    /// resolved so far, a symbolic link is replaced by its target (an
    /// absolute target starts over at `/`; at most 40 links: `ELOOP`), and
    /// every step can cross into another mount. The last component is
    /// followed if it is a link only with `follow_last` (or if `path` ends
    /// with `/`, which also requires a directory). A missing last component
    /// is not an error (`node: None`); a missing directory on the way is
    /// `ENOENT`, a file on the way `ENOTDIR`.
    pub fn walk(&self, path: &[u8], follow_last: bool) -> Result<Walked, Errno> {
        let dir_hint = names_directory(path);
        let follow_last = follow_last || dir_hint;
        let comps = |p: &[u8]| -> Vec<Vec<u8>> {
            p.split(|&b| b == b'/').filter(|c| !c.is_empty() && *c != b".").rev().map(|c| c.to_vec()).collect()
        };
        let mut todo = comps(path); // a stack: the next component is last
        if !path.starts_with(b"/") {
            // Relative: from the calling process's current directory.
            todo.extend(comps(purebin::kernel::try_current_program().map_or(&[][..], |p| p.cwd())));
        }
        let mut cur: Vec<u8> = Vec::new();
        let mut links = 0;
        loop {
            let Some(c) = todo.pop() else {
                let r = self.resolve(&cur)?;
                let node = r.node?;
                if dir_hint && !is_dir(&r.fs.stat(node)) {
                    return Err(Errno::ENOTDIR);
                }
                return Ok(Walked { fs: r.fs, node: Some(node), rel: r.rel, full: Path::parse(&cur)?, under: r.under });
            };
            if c == b".." {
                cur.truncate(cur.iter().rposition(|&b| b == b'/').unwrap_or(0));
                continue;
            }
            let mut next = cur.clone();
            if !next.is_empty() {
                next.push(b'/');
            }
            next.extend_from_slice(&c);
            if next.len() > MAX_PATH {
                return Err(Errno::ENAMETOOLONG);
            }
            let Resolved { fs, rel, node, under } = self.resolve(&next)?;
            let reads = self.reads(fs);
            let node = match node {
                Ok(node) => node,
                Err(Errno::ENOENT) if todo.is_empty() => {
                    return Ok(Walked { fs, node: None, rel, full: Path::parse(&next)?, under });
                }
                Err(e) => {
                    if e == Errno::ENOENT {
                        self.note_if_system_path(&next);
                    }
                    return Err(e);
                }
            };
            let st = fs.stat(node);
            if is_link(&st) && (!todo.is_empty() || follow_last) {
                links += 1;
                if links > MAX_LINKS {
                    return Err(Errno::ELOOP);
                }
                let target = fs.readlink(node).unwrap_or_else(|| Rc::from(&b""[..]));
                if let Some(r) = reads {
                    r.read_link(rel.as_bytes(), &target);
                }
                if target.is_empty() {
                    return Err(Errno::ENOENT);
                }
                if target.starts_with(b"/") {
                    cur.clear();
                }
                todo.extend(comps(&target));
                continue;
            }
            if !todo.is_empty() && !is_dir(&st) {
                return Err(Errno::ENOTDIR);
            }
            cur = next;
        }
    }

    /// The file system and node at `path`, following symbolic links
    /// (`ENOENT` if it doesn't exist).
    pub fn lookup(&self, path: &[u8]) -> Result<(&'static dyn FileSystem, usize), Errno> {
        self.lookup_with(path, true)
    }

    /// Like [`lookup`](Self::lookup); `follow_last: false` stops at a link
    /// at the end of the path (`lstat`, `readlink`, `unlink`).
    pub fn lookup_with(&self, path: &[u8], follow_last: bool) -> Result<(&'static dyn FileSystem, usize), Errno> {
        self.lookup_rel(path, follow_last).map(|(fs, node, _)| (fs, node))
    }

    /// Like [`lookup_with`](Self::lookup_with), also giving the path within
    /// the file system.
    fn lookup_rel(&self, path: &[u8], follow_last: bool) -> Result<(&'static dyn FileSystem, usize, Path), Errno> {
        let w = self.walk(path, follow_last)?;
        match w.node {
            Some(node) => Ok((w.fs, node, w.rel)),
            None => {
                self.note_if_system_path(w.full.as_bytes());
                Err(Errno::ENOENT)
            }
        }
    }

    /// Remembers a lookup of a missing path under a system directory
    /// (`/proc`, `/etc`, ...): often a sign the program needs a file the
    /// kernel doesn't provide, even when it handles the `ENOENT` itself.
    fn note_if_system_path(&self, p: &[u8]) {
        if !SYSTEM_DIRS.iter().any(|d| p.starts_with(d)) {
            return;
        }
        let mut m = self.missing.borrow_mut();
        let p = &p[..p.len().min(64)];
        if m.len() < MAX_MISSING && !m.iter().any(|x| x == p) {
            m.push(p.to_vec());
        }
    }
}

/// A process's view of the [`Files`] it shares with its program, for the
/// loader ([`Subsystem::file`](purebin::kernel::Subsystem::file)).
struct Loader(&'static Files);

impl purebin::kernel::Subsystem for Loader {
    fn file(&self, path: &[u8]) -> Option<Bytes> {
        purebin::kernel::Subsystem::file(self.0, path)
    }
}

impl purebin::kernel::Subsystem for Files {
    /// Its program needs the values it mounted at setup.
    fn inputs(&self, program: &purebin::Program, each: &mut dyn FnMut(&'static dyn Node)) {
        if self.fds.borrow()[0].is_for(program) {
            for n in self.needs.borrow().iter() {
                each(*n);
            }
        }
    }

    /// Its program starts another run: an empty layer (nothing the last
    /// run wrote is an input of this one). Mounted file systems
    /// stay: they are shared, or outputs (each emptied or continued).
    fn run_starting(&self, _program: &'static purebin::Program) {
        if let Some(layer) = self.layer.get() {
            layer.clear(); // what the last run wrote is gone
            for m in self.mounts.borrow().iter().filter(|m| m.point_in_layer) {
                layer.mount_point(m.at.as_bytes());
            }
            for at in self.fresh.borrow().iter() {
                let _ = layer.mkdir(&at.as_bytes()[1..]);
            }
        }
        for b in self.bound.borrow().iter() {
            b.bind(); // the run is given the trees its variables hold now
        }
        for r in self.tracked.borrow().iter() {
            r.clear(); // a new run records afresh
        }
        for (_, out) in self.outputs.borrow().iter() {
            out.start_run();
        }
    }

    /// Its image is another process's now (a pooled image: the map's
    /// runs): if these are that process's own files (not a namespace's
    /// it shares), start afresh as for a run.
    fn attached(&self, program: &'static purebin::Program) {
        if self.fds.borrow()[0].is_for(program) {
            self.run_starting(program);
        }
    }

    /// Its program's run ended (not a process it started): its outputs
    /// are published (if it exited with 0).
    fn program_exited(&self, program: &'static purebin::Program) {
        if !program.is_spawned() {
            for &(at, out) in self.outputs.borrow().iter() {
                // What is at `at` in its view: what it wrote there, or
                // with `continues` all of it.
                let all = out.continued();
                let keep = move |path: &[u8], e: OutputEntry| (all || e.written) && overlay::within(at.as_bytes(), path) || e.dir && overlay::within(path, at.as_bytes());
                out.end_run(program, || self.output_tree(&keep).subtree(at).unwrap_or_else(Tree::empty));
            }
        }
    }

    fn file(&self, path: &[u8]) -> Option<Bytes> {
        let (fs, node) = self.lookup(path).ok()?;
        fs.contents(node)
    }

    fn summary(&self) {
        let m = self.missing.borrow();
        if m.is_empty() {
            return;
        }
        let mut line = purebin::trap::Line::new();
        for p in m.iter() {
            let _ = core::fmt::Write::write_fmt(&mut line, format_args!(" /{}", core::str::from_utf8(p).unwrap_or("?")));
        }
        purebin::klog!("  system files looked up but not provided (add them to a file system if needed):{}", line.as_str());
    }

    fn at_exit(&self) {
        for path in self.exports.borrow().iter() {
            export(path, self.lookup(path.as_bytes()).ok().and_then(|(fs, node)| fs.contents(node)));
        }
        for dir in self.trees.borrow().iter() {
            self.send_tree(dir);
        }
    }
}

/// Turns a file system error into the handler's error. One that came
/// from a kernel limit (out of RAM) isn't the program's: its run is
/// aborted ([`Program::abort`](purebin::Program::abort)).
fn limit_error(ctx: &mut Ctx, fs: &dyn FileSystem, e: Errno) -> Errno {
    if let Some(why) = fs.take_limit() {
        ctx.program().abort(why);
    }
    e
}


/// Reads the path argument: absolute, relative to the current directory
/// (`AT_FDCWD`), or relative to directory `dirfd` (joined to the path it
/// was opened at).
fn path_arg(files: &Files, ctx: &mut Ctx, dirfd: FdNum, path: UserPtr<u8>) -> Result<Cow<'static, [u8]>, Errno> {
    let p = path.cstr(ctx, PATH_MAX)?;
    if p.is_empty() {
        return Err(Errno::ENOENT);
    }
    if p.starts_with(b"/") || dirfd == FdNum::AT_FDCWD {
        return Ok(Cow::Borrowed(p));
    }
    let dir = files.fds(ctx).get(dirfd.raw())?;
    if !is_dir(&dir.file.stat()) {
        return Err(Errno::ENOTDIR);
    }
    let Some(at) = dir.opened_at() else {
        return Err(ctx.unsupported(Errno::ENOTDIR, format_args!("a path relative to a directory fd not opened by path")));
    };
    let mut full = at.to_vec();
    if !full.ends_with(b"/") {
        full.push(b'/');
    }
    full.extend_from_slice(p);
    Ok(Cow::Owned(full))
}

handler! {
    /// `getcwd(buf, size)`: the current directory is always `/`. Returns the
    /// length including the NUL, like the raw Linux syscall. Needs no files.
    pub fn getcwd(ctx, buf: UserPtr<[u8; 2]>, size: usize) -> SysResult {
        if size < 2 {
            return Err(Errno::ERANGE);
        }
        buf.write(ctx, *b"/\0")?;
        Ok(2)
    }
}

/// The handlers behind [`Files`]' methods.
pub mod handlers {
    use super::*;

    handler! {
        /// `linkat(olddirfd, oldpath, newdirfd, newpath, flags)`: hard links
        /// aren't supported: `EPERM`, as a Linux file system without them
        /// (FAT) says, after `ENOENT` (no source) and `EEXIST` (the target
        /// exists). Programs fall back to copying or renaming (git).
        pub fn linkat(this: &Files, ctx, olddirfd: FdNum, oldpath: UserPtr<u8>, newdirfd: FdNum, newpath: UserPtr<u8>) -> SysResult {
            this.lookup_with(&path_arg(this, ctx, olddirfd, oldpath)?, false)?;
            if this.walk(&path_arg(this, ctx, newdirfd, newpath)?, false)?.node.is_some() {
                return Err(Errno::EEXIST);
            }
            Err(Errno::EPERM)
        }
    }

    handler! {
        /// `chdir(path)`: relative paths start at `path` from now on (until
        /// the program restarts); its children and an `execve` start there.
        pub fn chdir(this: &Files, ctx, path: UserPtr<u8>) -> SysResult {
            let w = this.walk(&path_arg(this, ctx, FdNum::AT_FDCWD, path)?, true)?;
            let node = w.node.ok_or(Errno::ENOENT)?;
            if w.fs.stat(node).file_type() != crate::fd::S_IFDIR {
                return Err(Errno::ENOTDIR);
            }
            ctx.program().set_cwd(w.full.as_bytes());
            Ok(0)
        }
    }

    handler! {
        /// `getcwd(buf, size)`: the current directory (see `chdir`). Returns
        /// the length including the NUL, like the raw Linux syscall.
        pub fn getcwd(this: &Files, ctx, buf: UserPtr<u8>, size: usize) -> SysResult {
            let cwd = [&b"/"[..], ctx.program().cwd(), b"\0"].concat();
            if size < cwd.len() {
                return Err(Errno::ERANGE);
            }
            buf.bytes_mut(ctx, cwd.len())?.copy_from_slice(&cwd);
            Ok(cwd.len() as u64)
        }
    }

    const O_NOFOLLOW: u32 = 0o100000; // AArch64 value

    handler! {
        /// `openat(dirfd, path, flags, mode)`: opens or creates a file, or
        /// opens a directory (read-only; list it with `getdents64`),
        /// following symbolic links (`O_NOFOLLOW`: a link at the end is
        /// `ELOOP`). Supports `O_RDONLY`/`O_WRONLY`/`O_RDWR`, `O_CREAT`,
        /// `O_EXCL`, `O_TRUNC`, `O_APPEND`, `O_DIRECTORY`, `O_CLOEXEC`;
        /// other flags are accepted and ignored. `mode` is ignored.
        pub fn openat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, flags: u32) -> SysResult {
            let p = &*path_arg(this, ctx, dirfd, path)?;
            let access = match flags & O_ACCMODE {
                0 => Access::READ,
                1 => Access { read: false, write: true },
                2 => Access { read: true, write: true },
                _ => return Err(Errno::EINVAL),
            };
            let excl = flags & (O_CREAT | O_EXCL) == O_CREAT | O_EXCL;
            // Like Linux, O_CREAT|O_EXCL doesn't follow a link at the end.
            let w = this.walk(p, flags & O_NOFOLLOW == 0 && !excl)?;
            let (fs, node) = match w.node {
                Some(_) if excl => return Err(Errno::EEXIST),
                Some(node) => (w.fs, node),
                None if flags & O_CREAT != 0 => {
                    if names_directory(p) {
                        return Err(Errno::EISDIR);
                    }
                    let (fs, rel) = this.writable(&w)?;
                    let node = fs.create(rel.as_bytes()).map_err(|e| limit_error(ctx, fs, e))?;
                    (fs, node)
                }
                None => {
                    this.note_if_system_path(w.full.as_bytes());
                    return Err(Errno::ENOENT);
                }
            };
            let st = fs.stat(node);
            if is_link(&st) {
                return Err(Errno::ELOOP); // O_NOFOLLOW on a link
            }
            let is_dir = is_dir(&st);
            if flags & O_DIRECTORY != 0 && !is_dir {
                return Err(Errno::ENOTDIR);
            }
            if is_dir && (access.write || flags & O_CREAT != 0) {
                return Err(Errno::EISDIR);
            }
            let truncates = flags & O_TRUNC != 0 && access.write;
            let (fs, node) = if access.write {
                // What it read of the file below, unless it starts empty.
                if !truncates && let Some(r) = this.reads(fs) {
                    r.opened(w.rel.as_bytes(), node, &fs.open(node, Access::READ)?);
                }
                this.for_write(&w, node)?
            } else {
                (fs, node)
            };
            if truncates {
                fs.truncate(node, 0).map_err(|e| limit_error(ctx, fs, e))?;
            }
            let file = match is_dir.then(|| this.open_dir(&w, node)).transpose()?.flatten() {
                Some(listing) => listing,
                None => fs.open(node, access)?,
            };
            if !access.write && let Some(r) = this.reads(fs) {
                r.opened(w.rel.as_bytes(), node, &file);
            }
            let open = Open::new(file, flags);
            open.set_opened_at(w.full.as_bytes());
            this.fds(ctx).install(open, flags & O_CLOEXEC != 0)
        }
    }

    handler! {
        /// `newfstatat(dirfd, path, statbuf, flags)`: `stat`, or `lstat`
        /// with `AT_SYMLINK_NOFOLLOW` (a link itself), or with
        /// `AT_EMPTY_PATH` the descriptor `dirfd` itself.
        pub fn newfstatat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, buf: UserPtr<Stat>, flags: u32) -> SysResult {
            let st = this.stat_at(ctx, dirfd, path, flags)?;
            buf.write(ctx, st)?;
            Ok(0)
        }
    }

    handler! {
        /// `statx(dirfd, path, flags, mask, statxbuf)`: what `newfstatat`
        /// reports, in `struct statx` (the basic fields; no birth time):
        /// follows links unless `AT_SYMLINK_NOFOLLOW`, and with
        /// `AT_EMPTY_PATH` and an empty path describes `dirfd` itself. The
        /// requested `mask` is ignored: all basic fields are filled in.
        pub fn statx(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, flags: u32, _mask: u32, buf: UserPtr<[u8; 256]>) -> SysResult {
            const STATX_BASIC_STATS: u32 = 0x7ff;
            let st = this.stat_at(ctx, dirfd, path, flags)?;
            let mut b = [0u8; 256];
            let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
            put(0, &STATX_BASIC_STATS.to_le_bytes());
            put(4, &(st.blksize as u32).to_le_bytes());
            put(16, &st.nlink.to_le_bytes());
            put(20, &st.uid.to_le_bytes());
            put(24, &st.gid.to_le_bytes());
            put(28, &(st.mode as u16).to_le_bytes());
            put(32, &st.ino.to_le_bytes());
            put(40, &(st.size as u64).to_le_bytes());
            put(48, &(st.blocks as u64).to_le_bytes());
            for (at, sec, nsec) in [(64, st.atime, st.atime_nsec), (96, st.ctime, st.ctime_nsec), (112, st.mtime, st.mtime_nsec)] {
                put(at, &sec.to_le_bytes());
                put(at + 8, &(nsec as u32).to_le_bytes());
            }
            put(128, &((st.rdev >> 8) as u32).to_le_bytes());
            put(132, &((st.rdev & 0xff) as u32).to_le_bytes());
            put(136, &((st.dev >> 8) as u32).to_le_bytes());
            put(140, &((st.dev & 0xff) as u32).to_le_bytes());
            buf.write(ctx, b)?;
            Ok(0)
        }
    }

    handler! {
        /// `faccessat(dirfd, path, mode)` and `faccessat2(dirfd, path, mode,
        /// flags)`: existing files are readable and writable (the program
        /// runs as root), except on a read-only file system (`W_OK`:
        /// `EROFS`); `X_OK` is fine for directories and files with an
        /// execute bit (a tree's [`executable`](Tree::executable) files), else `EACCES`; missing
        /// files are `ENOENT`.
        pub fn faccessat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, mode: u32) -> SysResult {
            const X_OK: u32 = 1;
            const W_OK: u32 = 2;
            let w = this.walk(&path_arg(this, ctx, dirfd, path)?, true)?;
            let (fs, node) = (w.fs, w.node.ok_or(Errno::ENOENT)?);
            let read_only = w.under.read_only || !w.under.overlaid && fs.read_only();
            if mode & X_OK != 0 && !is_dir(&fs.stat(node)) && fs.stat(node).mode & 0o111 == 0 {
                Err(Errno::EACCES)
            } else if mode & W_OK != 0 && read_only {
                Err(Errno::EROFS)
            } else {
                Ok(0)
            }
        }
    }

    handler! {
        /// `truncate(path, length)`
        pub fn truncate(this: &Files, ctx, path: UserPtr<u8>, length: i64) -> SysResult {
            if length < 0 {
                return Err(Errno::EINVAL);
            }
            let w = this.walk(&path_arg(this, ctx, FdNum::AT_FDCWD, path)?, true)?;
            let node = w.node.ok_or(Errno::ENOENT)?;
            if is_dir(&w.fs.stat(node)) {
                return Err(Errno::EISDIR);
            }
            let (fs, node) = this.for_write(&w, node)?;
            fs.truncate(node, length as usize).map_err(|e| limit_error(ctx, fs, e))?;
            Ok(0)
        }
    }

    handler! {
        /// `unlinkat(dirfd, path, flags)`: removes a file or symbolic link
        /// (not what it points to; open descriptors keep working until
        /// closed), or with `AT_REMOVEDIR` an empty directory. A mount point
        /// (or `/`) is `EBUSY`.
        pub fn unlinkat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, flags: u32) -> SysResult {
            let p = &*path_arg(this, ctx, dirfd, path)?;
            let w = this.walk(p, false)?;
            let Some(node) = w.node else { return Err(Errno::ENOENT) };
            let dir = is_dir(&w.fs.stat(node));
            if flags & AT_REMOVEDIR != 0 {
                if !dir {
                    return Err(Errno::ENOTDIR);
                }
                if w.rel.as_bytes().is_empty() || this.is_mount_point(w.full.as_bytes()) {
                    return Err(Errno::EBUSY);
                }
                this.remove(&w, true)?;
            } else {
                if dir {
                    return Err(Errno::EISDIR);
                }
                this.remove(&w, false)?;
            }
            Ok(0)
        }
    }

    handler! {
        /// `mkdirat(dirfd, path, mode)`: creates a directory. `EEXIST` if
        /// anything (a link too) is at `path`, `ENOENT` if its parent is
        /// missing. `mode` is ignored.
        pub fn mkdirat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>) -> SysResult {
            let w = this.walk(&path_arg(this, ctx, dirfd, path)?, false)?;
            if w.node.is_some() {
                return Err(Errno::EEXIST);
            }
            this.mkdir_at(&w)?;
            Ok(0)
        }
    }

    handler! {
        /// `renameat(olddirfd, oldpath, newdirfd, newpath)` and
        /// `renameat2(..., flags)`: renames a file or link (not what it
        /// points to), replacing any file at the new path.
        /// `RENAME_NOREPLACE` is honored; across mounts is `EXDEV`, a
        /// mount's root `EBUSY`;
        /// `RENAME_EXCHANGE` (and renaming a directory) are
        /// UNSUPPORTED.
        pub fn renameat(this: &Files, ctx, olddirfd: FdNum, oldpath: UserPtr<u8>, newdirfd: FdNum, newpath: UserPtr<u8>, flags: u32) -> SysResult {
            const RENAME_NOREPLACE: u32 = 1;
            // Plain renameat has only four arguments; whatever is in x4 isn't flags.
            let flags = if ctx.nr == purebin::nr::RENAMEAT2 { flags } else { 0 };
            if flags & !RENAME_NOREPLACE != 0 {
                return Err(ctx.unsupported(Errno::EINVAL, format_args!("rename flags {flags:#x}")));
            }
            let from = &*path_arg(this, ctx, olddirfd, oldpath)?;
            let to = &*path_arg(this, ctx, newdirfd, newpath)?;
            let wf = this.walk(from, false)?;
            let Some(node) = wf.node else { return Err(Errno::ENOENT) };
            let wt = this.walk(to, false)?;
            // A mount's root (also `/`) can't move or be replaced.
            if [&wf, &wt].iter().any(|w| w.full.as_bytes().is_empty() || this.is_mount_point(w.full.as_bytes())) {
                return Err(Errno::EBUSY);
            }
            if flags & RENAME_NOREPLACE != 0 && wt.node.is_some() {
                return Err(Errno::EEXIST);
            }
            if names_directory(to) && !is_dir(&wf.fs.stat(node)) {
                return Err(Errno::ENOTDIR);
            }
            this.rename(ctx, &wf, &wt)?;
            Ok(0)
        }
    }

    handler! {
        /// `symlinkat(target, newdirfd, linkpath)`: a symbolic link at
        /// `linkpath` holding `target` (not checked: a link may dangle).
        /// `EEXIST` if anything is at `linkpath`.
        pub fn symlinkat(this: &Files, ctx, target: UserPtr<u8>, newdirfd: FdNum, linkpath: UserPtr<u8>) -> SysResult {
            let t = target.cstr(ctx, PATH_MAX)?;
            if t.is_empty() {
                return Err(Errno::ENOENT);
            }
            let w = this.walk(&path_arg(this, ctx, newdirfd, linkpath)?, false)?;
            if w.node.is_some() {
                return Err(Errno::EEXIST);
            }
            let (fs, rel) = this.writable(&w)?;
            fs.symlink(rel.as_bytes(), t)?;
            Ok(0)
        }
    }

    handler! {
        /// `readlinkat(dirfd, path, buf, size)`: the target of a symbolic
        /// link, truncated to `size` bytes, without a NUL. `EINVAL` if
        /// `path` isn't a link.
        pub fn readlinkat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, buf: UserPtr<u8>, size: usize) -> SysResult {
            if (size as isize) <= 0 {
                return Err(Errno::EINVAL);
            }
            let (fs, node, rel) = this.lookup_rel(&path_arg(this, ctx, dirfd, path)?, false)?;
            let target = fs.readlink(node).ok_or(Errno::EINVAL)?;
            if let Some(r) = this.reads(fs) {
                r.read_link(rel.as_bytes(), &target);
            }
            let n = target.len().min(size);
            buf.bytes_mut(ctx, n)?.copy_from_slice(&target[..n]);
            Ok(n as u64)
        }
    }

    handler! {
        /// `fchownat(dirfd, path, ...)` and `fchmodat(dirfd, path, ...)`:
        /// checks that the file exists and does nothing. Shortcut: every file
        /// is owned by root with mode 0644.
        pub fn fchownat_fchmodat_ignore(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>) -> SysResult {
            this.lookup(&path_arg(this, ctx, dirfd, path)?)?;
            Ok(0)
        }
    }
}
