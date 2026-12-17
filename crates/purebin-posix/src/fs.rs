//! Files by path: a mount table of file systems, and the path syscalls
//! (`openat`, `newfstatat`, `mkdirat`, `unlinkat`, `renameat`, ...).
//!
//! ```ignore
//! let root = purebin_posix::fs::Tree::empty()              // a tree: a value
//!     .file("/data/in.txt", include_bytes!("../files/in.txt"))
//!     .dir("/tmp");
//! let fds = purebin_posix::fd::Fds::new(p);
//! let files = purebin_posix::fs::Files::new(fds, root);     // `root` mounted at `/`
//! files.mount("/src", src);                       // more: trees, variables
//! files.export("/report.txt");                    // sent to the host at exit
//! p.syscall(nr::OPENAT, files.openat());
//! p.syscall(nr::READ, fds.read());                // reading is a descriptor call
//! ```
//!
//! [`Files`] resolves a normalized path (`..` included) to the file system
//! mounted at its longest matching prefix. It handles what is the same for
//! every file system: trailing slashes, `EXDEV` across mounts, and the
//! system files the program looked for but didn't find, which the summary
//! lists. A file system implements [`FileSystem`]: lookup, stat, open (into
//! an [`OpenFile`] for the descriptor table) and, if writable, create,
//! remove and rename. A program's inputs, its root and what's mounted, are
//! variables holding trees ([`Var`]; a [`Tree`] is one that always holds
//! it). The program writes in its layer over them, a writable file system
//! in RAM (`fs/ram.rs`). Other file systems mounted aren't inputs: their
//! files are devices or made at each open (`/dev`, `/proc`).
//!
//! **Trees are values** and **a run writes only into a layer of its own**.
//! What changes over time is a variable holding immutable trees (a
//! [`Source`], a run's output, a map's result), and a run is given the tree
//! it holds when the run starts ([`Files::mount`]). What a run writes goes
//! into its layer over the root and the mounts (`fs/overlay.rs`), never
//! into them, and is dropped at the next run. What should outlive a run is
//! a tool's run's output (`purebin_run`: what its layer holds at exit 0,
//! filtered). So a run can't write its own input, nothing harness code
//! holds is freed under it, and a program never sees a tree change halfway
//! through a run.
//!
//! Paths are resolved one component at a time, following symbolic links in
//! any file system and across mounts, as Linux does ([`Files::walk`]).
//!
//! Shortcuts: relative paths resolve against the current directory
//! (`chdir`), and paths relative to a directory fd against the path it was
//! opened at; a directory fd not opened by path is UNSUPPORTED. A
//! mount point needs no directory in what's above it: the directories on
//! the way are made in the layer at each run's start, and a listing shows
//! what's mounted under it.

mod dev;
mod generated;
mod overlay;
mod ram;
mod reads;
mod source;
mod tree;
mod var;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::sync::atomic::{AtomicU64, Ordering};
use core::task::{Poll, ready};
use core::{fmt, mem, str};

pub use dev::Dev;
use futures_util::FutureExt;
pub use generated::Generated;
use overlay::{Resolved, Under, Written};
use purebin_graph::Node;
use purebin_machine::args::{FdNum, UserPtr};
use purebin_machine::domain::Domain;
use purebin_machine::line::Line;
use purebin_machine::process::{Label, dynamic_loader};
use purebin_machine::subsystem::Subsystem;
use purebin_machine::syscall::{Ctx, Errno};
use purebin_machine::{Bytes, KernelLocked, Process, Program, console, handler, nr, subsystem};
use ram::Ram;
pub use reads::{ReadSet, Reads};
pub use source::Source;
pub use tree::{
    Coming, Fetch, Item, Lost, Tree, TreeBuilder, TreeFs,
};
pub use var::{
    AsOne, Held, Hold, LastReady, MadeOf, Overlaid, Subtree, Use, Var, at, cache_as_one, last_ready,
    overlay, replaced_lost, used_in_layers,
};

use crate::fd::{
    Fds, O_ACCMODE, O_CLOEXEC, O_DIRECTORY, O_NOFOLLOW, Open, OpenFile, S_IFDIR, S_IFLNK, Stat,
};
use crate::{fd, process, thread};

/// What [`Files::mount`] takes. A variable holding trees (a [`Tree`], a
/// [`Source`], a run's output, a map's result, a checkout) is an input:
/// each run is given the tree it holds then. A file system of devices or of
/// files made at each open (`/dev`, `/proc`) isn't an input.
#[derive(Clone, Copy)]
pub enum Mounted {
    Fs(&'static dyn FileSystem),
    Var(&'static dyn Var),
}

impl Mounted {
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

/// A tree, as a variable that always holds it.
impl From<Tree> for Mounted {
    fn from(tree: Tree) -> Mounted {
        Mounted::Var(tree.var())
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

impl From<&'static Source> for Mounted {
    fn from(var: &'static Source) -> Mounted {
        Mounted::Var(var)
    }
}

const AT_EMPTY_PATH: u32 = 0x1000;
const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
const AT_REMOVEDIR: u32 = 0x200;
const O_CREAT: u32 = 0o100;
const O_EXCL: u32 = 0o200;
const O_TRUNC: u32 = 0o1000;
const PATH_MAX: usize = 4096;

/// How a file is opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub read: bool,
    pub write: bool,
}

impl Access {
    pub const READ: Access = Access {
        read: true,
        write: false,
    };
}

/// A file system that can be mounted in [`Files`]. Paths are normalized and
/// relative to the file system's root (`b""` is the root itself, `b"a/b"`
/// a file in directory `a`). A node is the file system's own number for a
/// file or directory. Methods that change things default to `EROFS`.
pub trait FileSystem {
    /// The node at `path`; `ENOENT` if there is none, `ENOTDIR` if a parent
    /// is a file, [`Miss::Contents`] if it can't say yet.
    fn lookup(&self, path: &[u8]) -> Result<usize, Miss>;
    fn stat(&self, node: usize) -> Stat;
    /// Opens `node` for the descriptor table.
    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno>;
    /// The bytes of file `node`, as a handle that keeps them as they are.
    /// The ELF loader reads `PT_INTERP` this way; trees and exports do too.
    /// `None` for a directory, or a file made at each open.
    fn contents(&self, node: usize) -> Option<Bytes>;
    /// True if nothing in it can be written (`access(W_OK)` says `EROFS`).
    fn read_only(&self) -> bool {
        false
    }
    /// What to wait for if `node`'s contents aren't here: a file's bytes,
    /// as in a tree read from the action cache ([`Fetch`]), or, for the
    /// root, a whole tree still to come. Opening or running the file waits
    /// for them, and every path into the tree for that. `None` once
    /// they're here.
    fn fetch(&self, _node: usize) -> Option<Coming> {
        None
    }
    /// The SHA-256 of file `node`'s bytes, if it's known without opening
    /// the file (read tracking records it): a fetched file's, or one the
    /// file system keeps.
    fn content_hash(&self, _node: usize) -> Option<[u8; 32]> {
        None
    }
    /// The target of symbolic link `node`; `None` if it isn't one.
    fn readlink(&self, _node: usize) -> Option<Rc<[u8]>> {
        None
    }
    /// The names and nodes in directory `node`, without `.` and `..`. For
    /// the kernel's own use, such as exporting a tree at exit.
    fn children(&self, _node: usize) -> Vec<(Vec<u8>, usize)> {
        Vec::new()
    }
}

/// Why a lookup in a [`FileSystem`] gives no node.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    Errno(Errno),
    /// What is there isn't known: the tree isn't here yet, or can't be
    /// had. What to wait for is this node's, its root's
    /// ([`FileSystem::fetch`]).
    Contents(usize),
}

impl From<Errno> for Miss {
    fn from(e: Errno) -> Miss {
        Miss::Errno(e)
    }
}

/// Why looking at a path in [`Files`] gives no answer. Code that looks
/// doesn't wait: [`Files::looking`] does, for a syscall.
pub(crate) enum Stopped {
    Errno(Errno),
    /// The contents of `node` aren't here ([`Miss::Contents`]); `at` is
    /// the path looked at.
    Contents {
        fs: &'static dyn FileSystem,
        node: usize,
        at: Path,
    },
}

impl From<Errno> for Stopped {
    fn from(e: Errno) -> Stopped {
        Stopped::Errno(e)
    }
}

impl Stopped {
    /// For code outside a syscall, which can't wait: `EIO` for contents
    /// that aren't here, and the log says so.
    fn unwaited(self) -> Errno {
        match self {
            Stopped::Errno(e) => e,
            Stopped::Contents { at, .. } => {
                purebin_machine::klog!(
                    "/{}: looked at before the tree there is here",
                    String::from_utf8_lossy(at.as_bytes())
                );
                Errno::EIO
            }
        }
    }
}

/// `d_type` values for [`put_dirent`].
pub const DT_CHR: u8 = 2;
pub const DT_DIR: u8 = 4;
pub const DT_REG: u8 = 8;
pub const DT_LNK: u8 = 10;

/// Writes one `linux_dirent64` record at `out[at..]`: inode, offset of the
/// next record, `DT_*` type and name, padded to 8 bytes. Returns where the
/// next record goes, or `None` if this one doesn't fit.
pub fn put_dirent(
    out: &mut [u8],
    at: usize,
    ino: u64,
    next: u64,
    dtype: u8,
    name: &[u8],
) -> Option<usize> {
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
/// listing, as many as fit in `out`. `entry(pos)` gives the inode, `DT_*`
/// type, name and next position, or `None` past the end. Returns the bytes
/// filled and the position after them; `EINVAL` if not even one record
/// fits.
pub fn put_dirents<'a>(
    out: &mut [u8],
    mut pos: usize,
    entry: impl Fn(usize) -> Option<(u64, u8, &'a [u8], usize)>,
) -> Result<(usize, usize), Errno> {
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

/// [`put_dirents`] over a directory listed as `.` (inode `dot`) at
/// position 0, `..` (inode `dotdot`) at 1, then child `i` at `i + 2`.
/// `child(i)` gives the inode, `DT_*` type and name, or `None` past the
/// end.
pub fn put_listing<'a>(
    out: &mut [u8],
    pos: usize,
    dot: u64,
    dotdot: u64,
    child: impl Fn(usize) -> Option<(u64, u8, &'a [u8])>,
) -> Result<(usize, usize), Errno> {
    put_dirents(out, pos, |pos| match pos {
        0 => Some((dot, DT_DIR, &b"."[..], 1)),
        1 => Some((dotdot, DT_DIR, &b".."[..], 2)),
        _ => child(pos - 2).map(|(ino, dtype, name)| (ino, dtype, name, pos + 1)),
    })
}

/// The fixed `st_dev`s: the terminal (stdin, stdout, stderr), anonymous
/// inodes (pipes, sockets, eventfds, epolls) and `/dev`. File system
/// instances are numbered after them ([`next_dev`]).
pub(crate) const DEV_TTY: u64 = 1;
pub(crate) const DEV_ANON: u64 = 2;
pub(crate) const DEV_DEV: u64 = 3;

/// A new `st_dev` for a file system instance.
pub fn next_dev() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(DEV_DEV + 1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Longest name, one component of a path, as on Linux.
pub const MAX_NAME: usize = 255;

/// Longest path, after normalization, without the leading `/` (Linux's
/// `PATH_MAX`, 4096, counts the `/` and the NUL).
pub const MAX_PATH: usize = 4094;

/// A normalized path: no leading `/`, no `.` segments or repeated slashes,
/// `..` resolved. `/data/x.txt` and `data//./x.txt` are both `data/x.txt`.
/// Its bytes are stored once, at their length, and shared by clones: a
/// `Ram` entry and its index, every copy of a `Ram`'s table.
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
                b".." => p.truncate(parent(&p).len()),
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

    pub(crate) fn shared(&self) -> Rc<[u8]> {
        self.0.clone()
    }
}

/// True if `path` ends with `/` or `/.`, so it must name a directory. As on
/// Linux, looking up a file that way fails with `ENOTDIR`, and creating one
/// fails with `EISDIR`.
pub fn names_directory(path: &[u8]) -> bool {
    path.len() > 1 && (path.ends_with(b"/") || path.ends_with(b"/."))
}

/// The directory where a glibc binary built elsewhere than Nix looks for
/// its loader: `/lib` (`ld-linux-aarch64.so.1`), on x86_64 `/lib64`
/// (`ld-linux-x86-64.so.2`). glibc's `lib/` goes here
/// (`purebin_fetch::nix::Nix::glibc`).
pub const LOADER_DIR: &str = if cfg!(target_arch = "x86_64") { "/lib64" } else { "/lib" };

/// Registers on `p` what a dynamically linked glibc program needs whatever
/// else it does: [`process::startup`] (with `ioctl` on its descriptors:
/// `fds.ioctl()`), [`fd::heap`] (the loader maps its libraries) and
/// [`fd::io`]. Also the loader's search for its libraries in
/// `files` (`openat`, `newfstatat`, `faccessat` for `/etc/ld.so.preload`,
/// `fstat`), and glibc's start (`set_robust_list`, `rseq` unavailable,
/// `prlimit64`). What the program can open is what `files` mounts, so a
/// harness's table adds only what says something about the program.
/// Shortcut: `mprotect` does nothing, and every page stays accessible.
///
/// The loader and the libraries are files. A binary from the Nix store
/// names them by store path, so its closure at `/nix/store` is all it
/// needs (`programs/nix-hello`); one built elsewhere names
/// `/lib/ld-linux-aarch64.so.1`, so glibc's `lib/` goes at [`LOADER_DIR`]
/// too.
/// Either is an input of a tool's run, which executes once it's there (a
/// process started at boot can't wait for it).
pub fn glibc(p: &Process, fds: &'static Fds, files: &'static Files) {
    process::start(p);
    fd::heap(p, fds);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        IOCTL           => fds.ioctl(),
        OPENAT          => files.openat(),
        NEWFSTATAT      => files.newfstatat(),
        FACCESSAT       => files.faccessat(),
        FSTAT           => fds.fstat(),
        MPROTECT        => crate::ignore,
        SET_ROBUST_LIST => thread::set_robust_list,
        RSEQ            => crate::unavailable, // glibc registers one per thread and works without
        PRLIMIT64       => process::prlimit64,
    });
}

/// Registers on `p` what a static Go program needs whatever else it does:
/// Go's runtime and reading its files in `files`. The runtime's start
/// (`sched_getaffinity`: every core; `prlimit64`), memory ([`fd::heap`]:
/// the linker maps its output shared), [`fd::io`], its threads' basics
/// (`gettid`, `futex`, `exit`, `nanosleep`, `sched_yield`), its timer
/// (`clock_gettime`), its network poller (epoll and an eventfd, on `fds`),
/// and `openat`, `fstat`, `newfstatat`, `fcntl`, `getcwd`. Starting
/// threads (`clone`) is the harness's: threads only, or a child process.
///
/// Shortcuts: signals are never delivered (handlers, masks and the
/// alternate stack accepted; `tgkill`'s preemption signal `SIGURG`
/// dropped); `madvise` frees pages (Go's scavenger); `prctl` (naming
/// mappings) does nothing.
pub fn go(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    let poll = crate::poll::Poll::new(fds);
    poll.register_epoll(p); // epoll_create1, epoll_ctl, epoll_pwait
    fd::heap(p, fds);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        SCHED_GETAFFINITY => process::sched_getaffinity_all_cpus,
        PRLIMIT64         => process::prlimit64,
        MADVISE           => crate::mem::madvise,
        PRCTL             => crate::ignore,
        RT_SIGACTION      => crate::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => crate::signal::rt_sigprocmask_ignore,
        SIGALTSTACK       => crate::signal::sigaltstack_ignore,
        GETTID            => thread::gettid,
        FUTEX             => thread::futex,
        NANOSLEEP         => thread::nanosleep,
        CLOCK_GETTIME     => crate::time::clock_gettime,
        EVENTFD2          => poll.eventfd2(),
        SCHED_YIELD       => thread::sched_yield,
        TGKILL            => thread::tgkill_drop_sigurg,
        GETPID            => process::getpid,
        EXIT              => thread::exit_thread,
        OPENAT            => files.openat(),
        FCNTL             => fds.fcntl(),
        FSTAT             => fds.fstat(),
        NEWFSTATAT        => files.newfstatat(),
        GETCWD            => files.getcwd(),
        EXIT_GROUP        => process::exit,
    });
}

/// Registers on `p` what a program that works in its files needs beyond
/// opening them, with `files` and `fds`: changing directory (`chdir`),
/// listing one (`getdents64`), `faccessat2`, reading and writing at an
/// offset (`pread64`, `preadv`, `pwrite64`, `pwritev`), making, removing
/// and renaming (`mkdirat`, `unlinkat`, `renameat`), `ftruncate`, `fsync`
/// and `fdatasync`. What it writes goes into its layer, never into its
/// inputs.
///
/// Shortcuts: modes and owners aren't kept (`fchmodat` does nothing), nor
/// are file times (`utimensat` does nothing).
pub fn writes(p: &Process, fds: &'static Fds, files: &'static Files) {
    purebin_machine::syscalls!(p, {
        CHDIR      => files.chdir(),
        GETDENTS64 => fds.getdents64(),
        FACCESSAT2 => files.faccessat(),
        PREAD64    => fds.pread64(),
        PREADV     => fds.preadv(),
        PWRITE64   => fds.pwrite64(),
        PWRITEV    => fds.pwritev(),
        MKDIRAT    => files.mkdirat(),
        UNLINKAT   => files.unlinkat(),
        RENAMEAT   => files.renameat(),
        FTRUNCATE  => fds.ftruncate(),
        FSYNC      => fds.fsync(),
        FDATASYNC  => fds.fsync(),
        FCHMODAT   => files.fchownat_fchmodat_ignore(),
        UTIMENSAT  => crate::ignore,
    });
}

/// Every entry of `fs`, sorted: its path and its node. `EIO` if it's a
/// tree that isn't here.
pub fn walk(fs: &dyn FileSystem) -> Result<Vec<(Vec<u8>, usize)>, Errno> {
    let mut out = Vec::new();
    let mut todo: Vec<Vec<u8>> = alloc::vec![Vec::new()];
    while let Some(rel) = todo.pop() {
        let node = match fs.lookup(&rel) {
            Ok(node) => node,
            Err(Miss::Errno(_)) => continue,
            Err(Miss::Contents(_)) => return Err(Errno::EIO),
        };
        for (name, child) in fs.children(node) {
            let path = join(&rel, &name);
            if is_dir(&fs.stat(child)) {
                todo.push(path.clone());
            }
            out.push((path, child));
        }
    }
    out.sort();
    Ok(out)
}

/// The bytes of the file at `path`, as a process with `mounts` (absolute
/// paths, `/` among them) would find it, links followed; `None` if there is
/// none, or they can't be had. Asks for what isn't here, the trees on the
/// way too, and is pending until it is.
#[doc(hidden)]
pub fn file_at(mounts: &[(&str, TreeFs)], path: &[u8]) -> Poll<Option<Bytes>> {
    // The next component is the last, as in `Files::walk_steps`.
    let steps = |p: &[u8]| -> Vec<Vec<u8>> {
        let names = p.split(|&b| b == b'/').filter(|c| !c.is_empty() && *c != b".");
        names.rev().map(<[u8]>::to_vec).collect()
    };
    let mut todo = steps(path);
    let mut cur = Vec::new();
    let mut links = 0;
    loop {
        match todo.pop() {
            Some(c) if c == b".." => cur.truncate(parent(&cur).len()),
            Some(c) => cur = join(&cur, &c),
            None => return Poll::Ready(None), // a directory
        }
        // On the way to a mount point: a directory, whatever is mounted
        // above it.
        if mounts.iter().any(|(m, _)| under(m.trim_matches('/').as_bytes(), &cur)) {
            continue;
        }
        let at = |m: &str| m.trim_matches('/').len();
        let Some((m, fs)) = mounts
            .iter()
            .filter(|(m, _)| under(&cur, m.trim_matches('/').as_bytes()))
            .max_by_key(|(m, _)| at(m))
        else {
            return Poll::Ready(None);
        };
        // Waits for a node's contents; false if they can't be had.
        let come = |node| match fs.fetch(node).map(FutureExt::now_or_never) {
            Some(None) => Poll::Pending,
            Some(Some(Err(Lost))) => Poll::Ready(false),
            None | Some(Some(Ok(()))) => Poll::Ready(true),
        };
        let node = loop {
            match fs.lookup(&cur[at(m)..]) {
                Ok(node) => break node,
                Err(Miss::Contents(node)) if ready!(come(node)) => {}
                Err(_) => return Poll::Ready(None),
            }
        };
        if let Some(target) = fs.readlink(node) {
            links += 1;
            if links > MAX_LINKS {
                return Poll::Ready(None);
            }
            match target.first() {
                Some(b'/') => cur.clear(),
                _ => cur.truncate(parent(&cur).len()),
            }
            todo.extend(steps(&target));
        } else if todo.is_empty() {
            return Poll::Ready(ready!(come(node)).then(|| fs.contents(node)).flatten());
        }
    }
}

/// Announces `data` as exported file `path`. The host copies it from RAM
/// after the exit, so it's never freed; the kernel exits after this.
fn export(path: &str, data: Option<Bytes>) {
    console::export_file(path, data.as_ref().map(Bytes::as_slice));
    mem::forget(data);
}

/// Sends the file at `path` of `tree`, a run's output, to the host, as
/// [`Files::export`] does with a program's view. For a program that ran as
/// a tool's run, whose own files are let go of when it ends. The tree is
/// whole (`purebin_run::tree`).
pub fn export_from(tree: &Tree, path: &'static str) {
    assert!(
        path.starts_with('/'),
        "export path must be absolute: {path}"
    );
    export(path, tree.read(path));
}

/// Sends the directory tree `dir` of `tree`, a run's output, to the host,
/// as [`Files::export_tree`] does with a program's view.
pub fn export_tree_from(tree: &Tree, dir: &'static str) {
    assert!(dir.starts_with('/'), "export path must be absolute: {dir}");
    send_tree(tree.at(dir), dir);
}

/// Exports `tree` as the directory `dir`: its files, and its listing as
/// `<dir>.tree` (the format: [`Files::export_tree`]).
fn send_tree(tree: Tree, dir: &str) {
    let mut lines: Vec<Vec<u8>> = Vec::new();
    for (path, item) in tree.walk() {
        // The host is told of a file, and reads the listing, by lines of
        // text: a path that can't be one isn't exported.
        let Some(path) = str::from_utf8(&path).ok().filter(|p| !p.contains('\n')) else {
            purebin_machine::klog!(
                "export: {dir}{} isn't text without line breaks: not exported",
                String::from_utf8_lossy(&path)
            );
            continue;
        };
        let rel = &path[1..];
        lines.push(match item {
            Item::Dir => alloc::format!("d {rel}").into_bytes(),
            Item::Link(target) => [alloc::format!("l {rel} -> ").as_bytes(), &target].concat(),
            Item::File { bytes } => {
                let size = match &bytes {
                    Some(b) => alloc::format!("{}", b.len()),
                    None => {
                        purebin_machine::klog!(
                            "export: {dir}/{rel}'s bytes aren't here yet (a tree from \
                             the action cache): exported as missing"
                        );
                        "?".into()
                    }
                };
                export(&alloc::format!("{dir}/{rel}"), bytes);
                alloc::format!("f {rel} {size}").into_bytes()
            }
        });
    }
    lines.sort();
    let mut listing = Vec::new();
    for l in lines {
        listing.extend_from_slice(&l);
        listing.push(b'\n');
    }
    // Stays in memory until the host has copied it, after the exit marker.
    let listing: &'static [u8] = Box::leak(listing.into_boxed_slice());
    console::export_file(&alloc::format!("{dir}.tree"), Some(listing));
}

/// The whole contents of file `node` of `fs`: copied from
/// [`contents`](FileSystem::contents) if it has them, else read.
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

/// The directory of normalized path `p`; empty for a name in the root.
fn parent(p: &[u8]) -> &[u8] {
    p.iter()
        .rposition(|&b| b == b'/')
        .map_or(&p[..0], |i| &p[..i])
}

/// The last segment of normalized path `p`.
fn name_of(p: &[u8]) -> &[u8] {
    p.iter()
        .rposition(|&b| b == b'/')
        .map_or(p, |i| &p[i + 1..])
}

/// `p/name`, normalized.
fn join(p: &[u8], name: &[u8]) -> Vec<u8> {
    if p.is_empty() {
        name.to_vec()
    } else {
        [p, b"/", name].concat()
    }
}

/// True if normalized path `p` is `at` or under it; an empty `at` is the
/// root.
fn under(p: &[u8], at: &[u8]) -> bool {
    at.is_empty() || p == at || (p.starts_with(at) && p.get(at.len()) == Some(&b'/'))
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
    /// Its directory and those above it are in the layer, remade at each
    /// run, because the mount above it is under the layer.
    point_in_layer: bool,
    /// An input's trees as the run sees them.
    shows: Option<&'static var::Shows>,
    /// What the run read of it, if it's an input.
    reads: Option<&'static Reads>,
}

impl Mount {
    /// What it shows, if it's a variable bound at each run's start rather
    /// than live.
    fn bound(&self) -> Option<&'static var::Shows> {
        self.shows.filter(|s| !s.is_live())
    }
}

/// The mount table and the path syscalls of a program, shared by the
/// processes it starts ([`purebin_posix::spawn`](crate::spawn): a child's
/// are its parent's). Each process opens files into its own descriptor
/// table.
pub struct Files {
    /// The descriptor table of each process using it, the program's first.
    /// A process's own is replaced at its `execve`.
    fds: RefCell<Vec<&'static Fds>>,
    mounts: RefCell<Vec<Mount>>,
    exports: RefCell<Vec<&'static str>>,
    trees: RefCell<Vec<&'static str>>,
    /// Missing system paths that lookups asked for, for the summary.
    missing: RefCell<Vec<Vec<u8>>>,
    /// The layer its runs write in, over the root and the mounts it
    /// covers (`fs/overlay.rs`).
    layer: Cell<Option<&'static Ram>>,
    /// The variables its program mounted at setup. They must be ready when
    /// it starts
    /// ([`run_starting`](purebin_machine::subsystem::Subsystem::run_starting)).
    needs: RefCell<Vec<&'static dyn Node>>,
}

/// Where a path leads after following symbolic links: the file system, the
/// node, the path within the file system, and the whole resolved path. The
/// node is `None` if the last component is missing but its directory
/// exists.
pub struct Walked {
    pub fs: &'static dyn FileSystem,
    pub node: Option<usize>,
    pub rel: Path,
    pub full: Path,
    under: Under,
}

impl Files {
    /// The path syscalls over `root`, an input mounted at `/` as with
    /// [`mount`](Self::mount); `openat` puts what it opens into `fds`.
    /// Lives for the rest of the boot. Also tells the kernel where to find
    /// a dynamic loader (`PT_INTERP`), and adds the exports and the
    /// missing-system-files line to the exit. The program writes in a layer
    /// over the root and its mounts, empty at each run's start.
    pub fn new(fds: &'static Fds, root: impl Into<Mounted>) -> &'static Files {
        let files = Box::leak(Box::new(Files {
            fds: RefCell::new(alloc::vec![fds]),
            mounts: RefCell::default(),
            exports: RefCell::default(),
            trees: RefCell::default(),
            missing: RefCell::default(),
            layer: Cell::new(None),
            needs: RefCell::default(),
        }));
        subsystem::register_subsystem_for(fds.process(), files);
        files.mount("/", root);
        files
    }

    /// The process with descriptor table `fds`, one its program started,
    /// uses these files too. Its reads count as the program's, and it sees
    /// the same trees. [`purebin_posix::spawn`](crate::spawn) does this for
    /// each child.
    pub fn share(&'static self, fds: &'static Fds) -> &'static Self {
        // Each image's table, once: a pooled image comes back with its table
        // (its process set), and one released has none.
        self.fds.borrow_mut().push(fds);
        let p = fds.process();
        if p.is_spawned() {
            // Its loader looks for `PT_INTERP` among its own subsystems.
            subsystem::register_subsystem_for(p, Box::leak(Box::new(Loader(self))));
        } else {
            // The program after an `execve` (which dropped its own): its
            // runs reset these files.
            subsystem::register_subsystem_for(p, self);
        }
        self
    }

    fn fds(&self, ctx: &Ctx<'_>) -> &'static Fds {
        let me = ctx.caller();
        let all = self.fds.borrow();
        all.iter()
            .find(|f| f.is_for(me))
            .expect("a process of these files (Files::share)")
    }

    /// What `newfstatat` and `statx` describe: `path` relative to `dirfd`,
    /// following links unless `AT_SYMLINK_NOFOLLOW`, and recorded as a read.
    /// With `AT_EMPTY_PATH` and an empty path, the descriptor `dirfd`.
    fn stat_at(
        &self,
        ctx: &mut Ctx<'_>,
        dirfd: FdNum,
        path: UserPtr<u8>,
        flags: u32,
    ) -> Result<Stat, Errno> {
        if flags & AT_EMPTY_PATH != 0 && path.cstr(ctx, PATH_MAX)?.is_empty() {
            return Ok(self.fds(ctx).get(dirfd.raw())?.file.stat());
        }
        let path = path_arg(self, ctx, dirfd, path)?;
        let (fs, node, rel) = self.lookup_rel(ctx, &path, flags & AT_SYMLINK_NOFOLLOW == 0)?;
        let st = fs.stat(node);
        if let Some(r) = self.reads(fs) {
            r.stated(rel.as_bytes(), &st);
        }
        Ok(st)
    }

    /// Mounts an input or a file system at `at` (absolute); listings of
    /// the directory above show it.
    ///
    /// An input's tree is fixed for each run: a run is given the tree the
    /// variable holds when it starts, and keeps it while the variable takes
    /// new ones. Mounting an input is depending on it. A tool's run executes
    /// once it's ready (a closure's store, once fetched); a process the
    /// harness starts at boot needs it ready then (a tree, a host
    /// directory). What the program writes there goes into its layer, never
    /// into the input, and its reads are recorded ([`inputs`](Self::inputs)).
    ///
    /// Nothing can be created, removed or renamed in a mounted file system
    /// (`/dev`, `/proc`): `EROFS`.
    ///
    /// [`Files::new`] mounts the root, an input, first.
    pub fn mount(&self, at: &str, m: impl Into<Mounted>) -> &Self {
        self.mount_with(at, m, false)
    }

    /// Mounts as [`mount`](Self::mount), but writes there fail with `EROFS`,
    /// as on Linux for a read-only mount. For a Nix store, whose paths name
    /// their contents: programs then see the store they were built for
    /// (Python doesn't write `__pycache__` into it), and nothing can hold
    /// other contents under a store path's name.
    pub fn mount_read_only(&self, at: &str, m: impl Into<Mounted>) -> &Self {
        self.mount_with(at, m, true)
    }

    fn mount_with(&self, at: &str, m: impl Into<Mounted>, read_only: bool) -> &Self {
        let m = m.into();
        let (fs, latest, shows): (&'static dyn FileSystem, &'static dyn FileSystem, _) = match m {
            Mounted::Fs(fs) => (fs, fs, None),
            Mounted::Var(var) => {
                let bound = var::Shows::bound(var);
                if subsystem::setting_up().is_none() {
                    self.needs.borrow_mut().push(var); // an input of its program (at setup: the first)
                }
                (
                    bound as &'static dyn FileSystem,
                    var::Shows::latest(var) as &'static dyn FileSystem,
                    Some(bound),
                )
            }
        };
        let root = self.mounts.borrow().is_empty();
        assert_eq!(root, at == "/", "Files::new mounts the root, first: {at}");
        assert!(
            !root || m.var().is_some(),
            "Files::new: the root is an input (a tree or a variable)"
        );
        if root {
            self.layer.set(Some(Ram::new()));
        }
        self.add_mount(at, fs, latest, shows, m.var(), read_only)
    }

    /// Binds every mounted variable again, so the run is given the trees
    /// they hold now. For the owner of a pooled image that pointed the
    /// variables it mounted at another run's inputs before a start.
    pub fn bind_inputs(&self) {
        for b in self.mounts.borrow().iter().filter_map(Mount::bound) {
            b.bind();
        }
    }

    /// A write-only file appending to `path` (absolute) in the layer of the
    /// run going on at each write; the first write makes it. A tool's
    /// stdout in its output is one (`purebin_run::Tool::stdout_to`).
    pub fn appender(&'static self, path: &'static str) -> Rc<dyn OpenFile> {
        assert!(path.starts_with('/'), "appender: an absolute path: {path}");
        Rc::new(Appender {
            files: self,
            path: Path::parse(path.as_bytes()).expect("appender: a path"),
            stat: fd::new_anon_inode(fd::S_IFREG | 0o755),
        })
    }

    /// Limits the RAM a run's layer may take to `bytes`. A write past it
    /// fails as when RAM runs out: `ENOSPC`, and the run is aborted. For
    /// tests of what happens then.
    pub fn ram_limit(&self, bytes: usize) -> &Self {
        self.layer().ram_limit(bytes);
        self
    }

    /// Mounts a file system or a variable at `at` as it is at each look,
    /// also while it changes. For a program whose job is to show the
    /// current state (the file tree program), not to compute from its
    /// inputs.
    pub fn mount_live(&self, at: &str, m: impl Into<Mounted>) -> &Self {
        let m = m.into();
        let (fs, shows) = match m {
            Mounted::Fs(fs) => (fs, None),
            Mounted::Var(var) => {
                let latest = var::Shows::latest(var);
                (latest as &'static dyn FileSystem, Some(latest))
            }
        };
        self.add_mount(at, fs, fs, shows, m.var(), false)
    }

    /// Mounts `fs`, a per-run view of `latest` or `latest` itself, at `at`.
    fn add_mount(
        &self,
        at: &str,
        fs: &'static dyn FileSystem,
        latest: &'static dyn FileSystem,
        shows: Option<&'static var::Shows>,
        var: Option<&'static dyn Var>,
        read_only: bool,
    ) -> &Self {
        assert!(at.starts_with('/'), "mount point must be absolute: {at}");
        let at = Path::parse(at.as_bytes()).expect("mount point too long");
        // The directories above it, so it can be reached, are made in the
        // layer if the mount above is under it. Not in `/dev`: no mounts
        // there.
        let mut point_in_layer = false;
        if !self.mounts.borrow().is_empty()
            && let Ok((_, _, under)) = self.mount_at(at.as_bytes())
            && under.overlaid
        {
            self.layer().mount_point(at.as_bytes());
            point_in_layer = true;
        }
        // An input is under the layer, and its reads are recorded. A file
        // system (written in place, made at each open) isn't.
        let overlaid = var.is_some();
        let reads = overlaid.then(|| Reads::new(fs, latest, var.zip(shows), at.as_bytes()));
        self.mounts.borrow_mut().push(Mount {
            at,
            fs,
            under: Under {
                overlaid,
                read_only,
            },
            point_in_layer,
            shows,
            reads,
        });
        self
    }

    /// What the program read of its inputs, the root and the mounts under
    /// its layer, but not of what it wrote. One [`Reads`] per mount, in
    /// mount order, the root's first. A tool's executions take them from
    /// here.
    pub fn inputs(&self) -> Vec<&'static Reads> {
        self.mounts
            .borrow()
            .iter()
            .filter_map(|m| m.reads)
            .collect()
    }

    /// The reads to record for `fs`, if it's an input.
    fn reads(&self, fs: &dyn FileSystem) -> Option<&'static Reads> {
        self.mounts
            .borrow()
            .iter()
            .filter_map(|m| m.reads)
            .find(|r| r.is_for(fs))
    }

    /// Sends the file at `path`, as it is when the kernel exits, to the host.
    /// `cargo xtask run` saves it under `target/purebin-files/<program>/`;
    /// `cargo xtask test` compares it with `programs/<program>/expected_files/<path>`.
    pub fn export(&self, path: &'static str) -> &Self {
        assert!(
            path.starts_with('/'),
            "export path must be absolute: {path}"
        );
        self.exports.borrow_mut().push(path);
        self
    }

    /// Sends a whole directory tree, as it is when the kernel exits, to the
    /// host: every regular file under `dir`, as with [`export`](Self::export),
    /// and a listing `<dir>.tree`. The listing has one line per entry,
    /// sorted bytewise: `d <path>`, `f <path> <size>`, `l <path> -> <target>`,
    /// with paths relative to `dir`. On Linux the same listing is
    /// `find <dir> -mindepth 1 \( -type l -printf 'l %P -> %l\n' \) -o \( -type d -printf 'd %P\n' \) -o \( -type f -printf 'f %P %s\n' \) | LC_ALL=C sort`.
    pub fn export_tree(&self, dir: &'static str) -> &Self {
        assert!(dir.starts_with('/'), "export path must be absolute: {dir}");
        self.trees.borrow_mut().push(dir);
        self
    }

    /// Exports the program's view under `dir`, following links to where they
    /// lead, as a tree.
    fn send_tree(&self, dir: &str) {
        let found = self.walk_now(dir.as_bytes(), true);
        let tree = found.map_err(Stopped::unwaited).map_or_else(
            |_| Tree::empty(),
            |w| {
                let at = w.full.as_bytes();
                let view = self.view_tree(&|p, _| under(&p[1..], at) || under(at, &p[1..]));
                view.at([&b"/"[..], at].concat())
            },
        );
        send_tree(tree, dir);
    }

    /// The file system mounted at the longest prefix of `p`, the rest of `p`
    /// within it, and how it's under the layer. `p` is resolved and
    /// normalized, without links.
    fn mount_at(&self, p: &[u8]) -> Result<(&'static dyn FileSystem, Path, Under), Errno> {
        self.with_mount_at(p, |m| {
            Ok((m.fs, Path::parse(&p[m.at.as_bytes().len()..])?, m.under))
        })
    }

    /// `f` of the mount normalized path `p` is in: the longest mount point
    /// that is `p` or above it.
    fn with_mount_at<R>(&self, p: &[u8], f: impl FnOnce(&Mount) -> R) -> R {
        let mounts = self.mounts.borrow();
        let m = mounts
            .iter()
            .filter(|m| under(p, m.at.as_bytes()))
            .max_by_key(|m| m.at.as_bytes().len())
            .expect("the root is always mounted");
        f(m)
    }

    /// Shares what is at normalized path `p` in the input mounted there into
    /// `b` at `at`. False if there's no input there.
    fn input_entry(&self, p: &[u8], at: &[u8], b: &mut TreeBuilder) -> bool {
        self.with_mount_at(p, |m| {
            m.shows
                .is_some_and(|s| b.entry_of(at, &s.tree(), &p[m.at.as_bytes().len()..]))
        })
    }

    /// The contents of what is at `p` (resolved, normalized) or of a
    /// directory above it can't be had, nor made again as they were
    /// ([`Lost`]). If the input has another tree by now, or will, the
    /// caller's run is aborted and decided again, for that one. Else the
    /// caller gets `EIO`.
    fn lost(&self, ctx: &mut Ctx<'_>, p: &[u8]) -> Errno {
        purebin_machine::klog!(
            "{}/{}: its contents can't be had",
            Label,
            String::from_utf8_lossy(p)
        );
        if self.with_mount_at(p, |m| m.shows).is_some_and(|s| s.outdated()) {
            ctx.caller().abort(INPUT_LOST, true);
        }
        Errno::EIO
    }

    /// Waits for the contents of what is at `path`
    /// ([`wait_for`](Self::wait_for)); `Ok` if nothing is.
    #[doc(hidden)]
    pub fn wait_at(&self, ctx: &mut Ctx<'_>, path: &[u8]) -> Result<(), Errno> {
        let found = self.looking(ctx, || match self.walk_now(path, true) {
            Err(Stopped::Errno(_)) => Ok(None),
            w => w.map(Some),
        })?;
        match found {
            Some(w @ Walked { node: Some(node), .. }) => {
                self.wait_for(ctx, w.fs, node, w.full.as_bytes())
            }
            _ => Ok(()),
        }
    }

    /// Waits for the files `program` starts from, its binary and its dynamic
    /// loader ([`wait_at`](Self::wait_at)); the binary, if it's there.
    pub(crate) fn wait_for_program(
        &self,
        ctx: &mut Ctx<'_>,
        program: &Program,
    ) -> Result<Option<Bytes>, Errno> {
        if let Some(path) = program.path() {
            self.wait_at(ctx, path.as_bytes())?;
        }
        let binary = program.binary_for(ctx.caller());
        if let Some(loader) = binary.as_ref().and_then(dynamic_loader) {
            self.wait_at(ctx, loader.as_slice())?;
        }
        Ok(binary)
    }

    /// What `look` finds, for a syscall: if it needs a mounted tree that
    /// isn't here, waits for it ([`wait_for`](Self::wait_for)) and looks
    /// again. The syscall starts over after the wait, so a
    /// handler looks before it changes anything, or changes only what may
    /// be done twice (directories copied up).
    pub(super) fn looking<T>(
        &self,
        ctx: &mut Ctx<'_>,
        look: impl Fn() -> Result<T, Stopped>,
    ) -> Result<T, Errno> {
        loop {
            match look() {
                Ok(t) => return Ok(t),
                Err(Stopped::Errno(e)) => return Err(e),
                Err(Stopped::Contents { fs, node, at }) => {
                    self.wait_for(ctx, fs, node, at.as_bytes())?;
                }
            }
        }
    }

    /// Waits for `node`'s contents if they aren't here yet, a file's bytes
    /// or the whole tree it's the root of ([`FileSystem::fetch`]): every
    /// path that opens, runs or copies up a file, or leads into a mounted
    /// tree, goes through here. `Err` stops the
    /// handler: while they're coming, the caller waits for them
    /// ([`Ctx::run_again_after`]) and the syscall starts over when they
    /// came (the error is never seen); if they can't be had,
    /// [`lost`](Self::lost). Contents already here cost one poll. `p` is
    /// the resolved path.
    pub(super) fn wait_for(
        &self,
        ctx: &mut Ctx<'_>,
        fs: &dyn FileSystem,
        node: usize,
        p: &[u8],
    ) -> Result<(), Errno> {
        let Some(f) = fs.fetch(node) else {
            return Ok(());
        };
        ctx.kernel_lock()?;
        let waiting = Waiting::of(ctx.caller());
        let f = async move {
            let _waiting = waiting;
            f.await
        };
        match ctx.run_again_after(f, true)? {
            Ok(_) => Ok(()),
            Err(Lost) => Err(self.lost(ctx, p)),
        }
    }

    fn is_mount_point(&self, p: &[u8]) -> bool {
        self.mounts.borrow().iter().any(|m| m.at.as_bytes() == p)
    }

    /// Resolves `path` one component at a time, as Linux does. A relative
    /// path starts at the calling process's current directory. `..` goes to
    /// the parent of what has been resolved so far. A symbolic link is
    /// replaced by its target, and an absolute target starts over at `/`;
    /// past 40 links it's `ELOOP`. Every step can cross into
    /// another mount. A link as the last component is followed only with
    /// `follow_last`, or if `path` ends with `/`, which also requires a
    /// directory. A missing last component is not an error (`node: None`);
    /// a missing directory on the way is `ENOENT`, a file on the way
    /// `ENOTDIR`.
    ///
    /// Most paths take one lookup instead ([`walk_direct`](Self::walk_direct)):
    /// a walk is a step per component, each a lookup from the mount's root
    /// and a recorded read, and programs look up paths by the thousands
    /// under the kernel lock.
    ///
    /// Waits for mounted trees on the way that aren't here yet
    /// (`looking`): return its error from the handler.
    pub fn walk(
        &self,
        ctx: &mut Ctx<'_>,
        path: &[u8],
        follow_last: bool,
    ) -> Result<Walked, Errno> {
        self.looking(ctx, || self.walk_now(path, follow_last))
    }

    /// [`walk`](Self::walk), stopping where it would wait.
    fn walk_now(&self, path: &[u8], follow_last: bool) -> Result<Walked, Stopped> {
        if let Some(w) = self.walk_direct(path, follow_last)? {
            return Ok(w);
        }
        self.walk_steps(path, follow_last)
    }

    /// The walk's answer for `path` from one lookup of the whole path, if
    /// that's what the walk would find: a node that isn't a link to follow,
    /// or nothing in a directory there. A lookup in one file system never
    /// passes through a link, so finding the node means there was none on
    /// the way; the mounts answer as for the walk's last step, and so does
    /// the layer once nothing it has on the way changes what's below (a
    /// deleted directory, a link or file in its place). The read recorded is the whole path's (and its directory's,
    /// for nothing there), which changes whenever a directory on the way
    /// does. `None` for the rest: `..`, a link at the end, a missing
    /// directory or a file on the way, which the walk sorts out.
    fn walk_direct(&self, path: &[u8], follow_last: bool) -> Result<Option<Walked>, Stopped> {
        let dir_hint = names_directory(path);
        let follow_last = follow_last || dir_hint;
        let mut full: Vec<u8> = Vec::with_capacity(path.len() + 32);
        let mut push = |p: &[u8]| -> bool {
            for c in p
                .split(|&b| b == b'/')
                .filter(|c| !c.is_empty() && *c != b".")
            {
                if c == b".." {
                    return false;
                }
                if !full.is_empty() {
                    full.push(b'/');
                }
                full.extend_from_slice(c);
            }
            true
        };
        if !path.starts_with(b"/") {
            let cwd = purebin_machine::process::try_current_process().map(|p| p.cwd());
            if !push(&cwd.unwrap_or_default()) {
                return Ok(None);
            }
        }
        if !push(path)
            || full.is_empty()
            || full.len() > MAX_PATH
            || !self.layer().passes_through(&full)
        {
            return Ok(None);
        }
        let r = self.resolve(&full)?;
        match r.node {
            Ok(node) => {
                let st = r.fs.stat(node);
                if is_link(&st) && follow_last {
                    return Ok(None);
                }
                if dir_hint && !is_dir(&st) {
                    return Err(Errno::ENOTDIR.into());
                }
                Ok(Some(Walked {
                    fs: r.fs,
                    node: Some(node),
                    rel: r.rel,
                    full: Path::parse(&full)?,
                    under: r.under,
                }))
            }
            Err(Errno::ENOENT) => {
                let dir = parent(&full);
                if !dir.is_empty() {
                    let d = self.resolve(dir)?;
                    if !d.node.is_ok_and(|n| is_dir(&d.fs.stat(n))) {
                        return Ok(None);
                    }
                }
                Ok(Some(Walked {
                    fs: r.fs,
                    node: None,
                    rel: r.rel,
                    full: Path::parse(&full)?,
                    under: r.under,
                }))
            }
            Err(_) => Ok(None),
        }
    }

    /// [`walk_now`](Self::walk_now), a step per component.
    fn walk_steps(&self, path: &[u8], follow_last: bool) -> Result<Walked, Stopped> {
        let dir_hint = names_directory(path);
        let follow_last = follow_last || dir_hint;
        let comps = |p: &[u8]| -> Vec<Vec<u8>> {
            p.split(|&b| b == b'/')
                .filter(|c| !c.is_empty() && *c != b".")
                .rev()
                .map(|c| c.to_vec())
                .collect()
        };
        let cwd = match path.starts_with(b"/") {
            true => Vec::new(),
            false => purebin_machine::process::try_current_process()
                .map(|p| p.cwd())
                .unwrap_or_default(),
        };
        let mut todo = comps(path); // a stack: the next component is last
        // Relative: from the calling process's current directory.
        todo.extend(comps(&cwd));
        let mut cur: Vec<u8> = Vec::new();
        let mut links = 0;
        loop {
            let Some(c) = todo.pop() else {
                let r = self.resolve(&cur)?;
                let node = r.node?;
                if dir_hint && !is_dir(&r.fs.stat(node)) {
                    return Err(Errno::ENOTDIR.into());
                }
                return Ok(Walked {
                    fs: r.fs,
                    node: Some(node),
                    rel: r.rel,
                    full: Path::parse(&cur)?,
                    under: r.under,
                });
            };
            if c == b".." {
                cur.truncate(parent(&cur).len());
                continue;
            }
            let mut next = cur.clone();
            if !next.is_empty() {
                next.push(b'/');
            }
            next.extend_from_slice(&c);
            if next.len() > MAX_PATH {
                return Err(Errno::ENAMETOOLONG.into());
            }
            let Resolved {
                fs,
                rel,
                node,
                under,
            } = self.resolve(&next)?;
            let reads = self.reads(fs);
            let node = match node {
                Ok(node) => node,
                Err(Errno::ENOENT) if todo.is_empty() => {
                    return Ok(Walked {
                        fs,
                        node: None,
                        rel,
                        full: Path::parse(&next)?,
                        under,
                    });
                }
                Err(e) => {
                    if e == Errno::ENOENT {
                        self.note_if_system_path(&next);
                    }
                    return Err(e.into());
                }
            };
            let st = fs.stat(node);
            if is_link(&st) && (!todo.is_empty() || follow_last) {
                links += 1;
                if links > MAX_LINKS {
                    return Err(Errno::ELOOP.into());
                }
                let target = fs.readlink(node).unwrap_or_else(|| Rc::from(&b""[..]));
                if let Some(r) = reads {
                    r.read_link(rel.as_bytes(), &target);
                }
                if target.is_empty() {
                    return Err(Errno::ENOENT.into());
                }
                if target.starts_with(b"/") {
                    cur.clear();
                }
                todo.extend(comps(&target));
                continue;
            }
            if !todo.is_empty() && !is_dir(&st) {
                return Err(Errno::ENOTDIR.into());
            }
            cur = next;
        }
    }

    /// The file system and node at `path`, following symbolic links;
    /// `ENOENT` if it doesn't exist. Waits as [`walk`](Self::walk) does.
    pub fn lookup(
        &self,
        ctx: &mut Ctx<'_>,
        path: &[u8],
    ) -> Result<(&'static dyn FileSystem, usize), Errno> {
        self.lookup_with(ctx, path, true)
    }

    /// Like [`lookup`](Self::lookup); `follow_last: false` stops at a link
    /// at the end of the path (`lstat`, `readlink`, `unlink`).
    pub fn lookup_with(
        &self,
        ctx: &mut Ctx<'_>,
        path: &[u8],
        follow_last: bool,
    ) -> Result<(&'static dyn FileSystem, usize), Errno> {
        self.lookup_rel(ctx, path, follow_last)
            .map(|(fs, node, _)| (fs, node))
    }

    /// Like [`lookup_with`](Self::lookup_with), also giving the path within
    /// the file system.
    fn lookup_rel(
        &self,
        ctx: &mut Ctx<'_>,
        path: &[u8],
        follow_last: bool,
    ) -> Result<(&'static dyn FileSystem, usize, Path), Errno> {
        self.looking(ctx, || self.lookup_now(path, follow_last))
    }

    /// [`lookup_rel`](Self::lookup_rel), stopping where it would wait.
    fn lookup_now(
        &self,
        path: &[u8],
        follow_last: bool,
    ) -> Result<(&'static dyn FileSystem, usize, Path), Stopped> {
        let w = self.walk_now(path, follow_last)?;
        match w.node {
            Some(node) => Ok((w.fs, node, w.rel)),
            None => {
                self.note_if_system_path(w.full.as_bytes());
                Err(Errno::ENOENT.into())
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

struct Appender {
    files: &'static Files,
    path: Path,
    stat: Stat,
}

impl OpenFile for Appender {
    fn write(&self, ctx: &mut Ctx<'_>, buf: &[u8], _off: usize) -> Result<usize, Errno> {
        let layer = self.files.layer();
        layer
            .append(self.path.as_bytes(), buf)
            .map_err(|e| limit_error(ctx, layer, e))?;
        Ok(buf.len())
    }
    fn stat(&self) -> Stat {
        self.stat
    }
    fn readiness(&self) -> Option<u32> {
        Some(fd::EPOLLOUT)
    }
}

/// A process's view of the [`Files`] it shares with its program, for the
/// loader ([`Subsystem::file`]).
struct Loader(&'static Files);

impl Subsystem for Loader {
    fn file(&self, path: &[u8]) -> Option<Bytes> {
        Subsystem::file(self.0, path)
    }
}

impl Subsystem for Files {
    /// Its program starts another run. The layer is emptied, so nothing the
    /// last run wrote is an input of this one, and the variables give the
    /// trees they hold now. A process the harness started must mount only
    /// what's ready: a tool's run waits for its inputs, a process doesn't.
    fn run_starting(&self, process: &'static Process) {
        if self.fds.borrow()[0].is_for(process) {
            for n in self.needs.borrow().iter() {
                assert!(
                    n.ready(),
                    "[{}] what it mounts isn't ready when it starts (a store path, a run's output): a process doesn't wait for the graph; make it a tool's run",
                    process.name()
                );
            }
        }
        if let Some(layer) = self.layer.get() {
            layer.clear(); // what the last run wrote is gone
            for m in self.mounts.borrow().iter().filter(|m| m.point_in_layer) {
                layer.mount_point(m.at.as_bytes());
            }
        }
        for m in self.mounts.borrow().iter() {
            if let Some(b) = m.bound() {
                b.bind(); // the run is given the trees its variables hold now
            }
            if let Some(r) = m.reads {
                r.clear(); // a new run records afresh
            }
        }
    }

    /// Its image is another process's now (a pooled image, as for a map's
    /// runs). If these are that process's own files, not shared ones, they
    /// start afresh as for a run.
    fn attached(&self, process: &'static Process) {
        if self.fds.borrow()[0].is_for(process) {
            self.run_starting(process);
        }
    }

    /// A binary the kernel loads for the program: its own, its dynamic
    /// loader, or one it execs. It's read as the program would read it, so
    /// an input records its contents, unless it's recorded as a whole.
    fn file(&self, path: &[u8]) -> Option<Bytes> {
        let found = self.lookup_now(path, true).map_err(Stopped::unwaited);
        let (fs, node, rel) = found.ok()?;
        if let Some(r) = self.reads(fs) {
            r.opened(rel.as_bytes(), node, &fs.open(node, Access::READ).ok()?);
        }
        fs.contents(node)
    }

    fn summary(&self) {
        let m = self.missing.borrow();
        if m.is_empty() {
            return;
        }
        let mut line = Line::new();
        for p in m.iter() {
            let _ = fmt::Write::write_fmt(
                &mut line,
                format_args!(" /{}", str::from_utf8(p).unwrap_or("?")),
            );
        }
        purebin_machine::klog!(
            "system files looked up but not provided (add them to a file system if needed):{}",
            line.as_str()
        );
    }

    fn at_exit(&self) {
        for path in self.exports.borrow().iter() {
            export(
                path,
                self.lookup_now(path.as_bytes(), true)
                    .map_err(Stopped::unwaited)
                    .ok()
                    .and_then(|(fs, node, _)| fs.contents(node)),
            );
        }
        for dir in self.trees.borrow().iter() {
            self.send_tree(dir);
        }
    }
}

/// Why an execution is aborted if a file of an input, as it was given,
/// can't be had, and the input is another by now (`Files::lost`). The
/// execution has no result; its run decides again at once.
#[doc(hidden)]
pub const INPUT_LOST: &str = "an input's file can't be had, and the input is another by now";

/// How many threads of each domain wait for contents
/// ([`Files::wait_for`]).
static WAITING: KernelLocked<RefCell<BTreeMap<Domain, u32>>> =
    KernelLocked::new(RefCell::new(BTreeMap::new()));

/// A thread waiting for contents, while it does.
struct Waiting(Domain);

impl Waiting {
    fn of(p: &Process) -> Waiting {
        *WAITING.borrow_mut().entry(p.domain()).or_default() += 1;
        Waiting(p.domain())
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let mut waiting = WAITING.borrow_mut();
        let n = waiting.get_mut(&self.0).expect("a waiting domain");
        *n -= 1;
        if *n == 0 {
            waiting.remove(&self.0);
        }
    }
}

/// True if a thread of `p`, or of a process it started, waits for an
/// input's contents.
#[doc(hidden)]
pub fn waits_for_contents(p: &Process) -> bool {
    WAITING.borrow().contains_key(&p.domain())
}

/// Turns a file system error into the handler's error. An error from a
/// kernel limit (out of RAM) isn't the program's, so its run is aborted
/// ([`Process::abort`](purebin_machine::Process::abort)).
fn limit_error(ctx: &mut Ctx<'_>, layer: &Ram, e: Errno) -> Errno {
    if let Some(why) = layer.take_limit() {
        ctx.caller().abort(why, true);
    }
    e
}

/// Reads the path argument: absolute, relative to the current directory
/// (`AT_FDCWD`), or relative to directory `dirfd`, joined to the path it
/// was opened at.
fn path_arg(
    files: &Files,
    ctx: &mut Ctx<'_>,
    dirfd: FdNum,
    path: UserPtr<u8>,
) -> Result<Vec<u8>, Errno> {
    let p = path.cstr(ctx, PATH_MAX)?;
    if p.is_empty() {
        return Err(Errno::ENOENT);
    }
    if p.starts_with(b"/") || dirfd == FdNum::AT_FDCWD {
        return Ok(p);
    }
    let dir = files.fds(ctx).get(dirfd.raw())?;
    if !is_dir(&dir.file.stat()) {
        return Err(Errno::ENOTDIR);
    }
    let Some(at) = dir.opened_at() else {
        return Err(ctx.unsupported(format_args!(
            "a path relative to a directory fd not opened by path"
        )));
    };
    // Where it was opened, made absolute so it isn't taken as relative to
    // the current directory (a walk's paths have no leading `/`).
    let mut full = alloc::vec![b'/'];
    full.extend_from_slice(at.strip_prefix(b"/").unwrap_or(&at));
    if !full.ends_with(b"/") {
        full.push(b'/');
    }
    full.extend_from_slice(&p);
    Ok(full)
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
        /// aren't supported. `EPERM`, as a Linux file system without them
        /// (FAT) says, after `ENOENT` (no source) and `EEXIST` (the target
        /// exists). Programs such as git fall back to copying or renaming.
        pub fn linkat(this: &Files, ctx, olddirfd: FdNum, oldpath: UserPtr<u8>, newdirfd: FdNum, newpath: UserPtr<u8>) -> SysResult {
            let (old, new) = (path_arg(this, ctx, olddirfd, oldpath)?, path_arg(this, ctx, newdirfd, newpath)?);
            this.lookup_with(ctx, &old, false)?;
            if this.walk(ctx, &new, false)?.node.is_some() {
                return Err(Errno::EEXIST);
            }
            Err(Errno::EPERM)
        }
    }

    handler! {
        /// `chdir(path)`: the caller's relative paths start at `path` from
        /// now on. Its children and an `execve` start there too.
        pub fn chdir(this: &Files, ctx, path: UserPtr<u8>) -> SysResult {
            let path = path_arg(this, ctx, FdNum::AT_FDCWD, path)?;
            let w = this.walk(ctx, &path, true)?;
            let node = w.node.ok_or(Errno::ENOENT)?;
            if w.fs.stat(node).file_type() != S_IFDIR {
                return Err(Errno::ENOTDIR);
            }
            ctx.caller().set_cwd(w.full.as_bytes());
            Ok(0)
        }
    }

    handler! {
        /// `getcwd(buf, size)`: the current directory. Returns the length
        /// including the NUL, like the raw Linux syscall.
        pub fn getcwd(this: &Files, ctx, buf: UserPtr<u8>, size: usize) -> SysResult {
            let cwd = [&b"/"[..], &ctx.caller().cwd(), b"\0"].concat();
            if size < cwd.len() {
                return Err(Errno::ERANGE);
            }
            buf.write_from(ctx, &cwd)?;
            Ok(cwd.len() as u64)
        }
    }

    handler! {
        /// `openat(dirfd, path, flags, mode)`: opens or creates a file, or
        /// opens a directory read-only (list it with `getdents64`). Follows
        /// symbolic links; with `O_NOFOLLOW` a link at the end is `ELOOP`.
        /// Supports `O_RDONLY`/`O_WRONLY`/`O_RDWR`, `O_CREAT`, `O_EXCL`,
        /// `O_TRUNC`, `O_APPEND`, `O_DIRECTORY`, `O_CLOEXEC`; other flags
        /// are accepted and ignored. `mode` is ignored.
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
            let w = this.walk(ctx, p, flags & O_NOFOLLOW == 0 && !excl)?;
            let (fs, node) = match w.node {
                Some(_) if excl => return Err(Errno::EEXIST),
                Some(node) => (w.fs, node),
                None if flags & O_CREAT != 0 => {
                    if names_directory(p) {
                        return Err(Errno::EISDIR);
                    }
                    let p = this.writable(ctx, &w)?;
                    let layer = this.layer();
                    let node = layer.create(p.as_bytes()).map_err(|e| limit_error(ctx, layer, e))?;
                    (layer as &'static dyn FileSystem, node)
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
            this.wait_for(ctx, fs, node, w.full.as_bytes())?;
            if flags & O_DIRECTORY != 0 && !is_dir {
                return Err(Errno::ENOTDIR);
            }
            if is_dir && (access.write || flags & O_CREAT != 0) {
                return Err(Errno::EISDIR);
            }
            let truncates = flags & O_TRUNC != 0 && access.write;
            let (fs, node) = if access.write {
                match this.for_write(ctx, &w, node, !truncates)? {
                    Written::Layer(node) => {
                        if truncates {
                            let layer = this.layer();
                            layer.truncate(node, 0).map_err(|e| limit_error(ctx, layer, e))?;
                        }
                        (this.layer() as &'static dyn FileSystem, node)
                    }
                    // `O_TRUNC` on a device does nothing, as on Linux (`> /dev/null`).
                    Written::InPlace(fs, node) => (fs, node),
                }
            } else {
                (fs, node)
            };
            let file = match is_dir.then(|| this.looking(ctx, || this.open_dir(&w, node))).transpose()?.flatten() {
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
        /// `newfstatat(dirfd, path, statbuf, flags)`: `stat`; `lstat` with
        /// `AT_SYMLINK_NOFOLLOW`; with `AT_EMPTY_PATH`, the descriptor
        /// `dirfd` itself.
        pub fn newfstatat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, buf: UserPtr<fd::LinuxStat>, flags: u32) -> SysResult {
            let st = this.stat_at(ctx, dirfd, path, flags)?;
            buf.write(ctx, fd::LinuxStat::from(st))?;
            Ok(0)
        }
    }

    handler! {
        /// `statx(dirfd, path, flags, mask, statxbuf)`: what `newfstatat`
        /// reports, with the same flags, in `struct statx`. All basic fields
        /// are filled in whatever `mask` asks for; there's no birth time.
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
        /// flags)`: existing files are readable and writable, as the program
        /// runs as root, except that `W_OK` on a read-only file system is
        /// `EROFS`. Every file and directory is executable (`X_OK`), as
        /// files have no `x` bit. Missing files are `ENOENT`.
        pub fn faccessat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, mode: u32) -> SysResult {
            const W_OK: u32 = 2;
            let path = path_arg(this, ctx, dirfd, path)?;
            let w = this.walk(ctx, &path, true)?;
            w.node.ok_or(Errno::ENOENT)?;
            let fs = w.fs;
            let read_only = w.under.read_only || !w.under.overlaid && fs.read_only();
            if mode & W_OK != 0 && read_only {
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
            let path = path_arg(this, ctx, FdNum::AT_FDCWD, path)?;
            let w = this.walk(ctx, &path, true)?;
            let node = w.node.ok_or(Errno::ENOENT)?;
            if is_dir(&w.fs.stat(node)) {
                return Err(Errno::EISDIR);
            }
            let Written::Layer(node) = this.for_write(ctx, &w, node, length > 0)? else { return Err(Errno::EINVAL) }; // a device
            let layer = this.layer();
            layer.truncate(node, length as usize).map_err(|e| limit_error(ctx, layer, e))?;
            Ok(0)
        }
    }

    handler! {
        /// `unlinkat(dirfd, path, flags)`: removes a file or symbolic link,
        /// not what it points to, or with `AT_REMOVEDIR` an empty directory.
        /// Open descriptors keep working until closed. A mount point or `/`
        /// is `EBUSY`.
        pub fn unlinkat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>, flags: u32) -> SysResult {
            let p = &*path_arg(this, ctx, dirfd, path)?;
            let w = this.walk(ctx, p, false)?;
            let Some(node) = w.node else { return Err(Errno::ENOENT) };
            let dir = is_dir(&w.fs.stat(node));
            if flags & AT_REMOVEDIR != 0 {
                if !dir {
                    return Err(Errno::ENOTDIR);
                }
                if w.rel.as_bytes().is_empty() || this.is_mount_point(w.full.as_bytes()) {
                    return Err(Errno::EBUSY);
                }
                this.remove(ctx, &w, true)?;
            } else {
                if dir {
                    return Err(Errno::EISDIR);
                }
                this.remove(ctx, &w, false)?;
            }
            Ok(0)
        }
    }

    handler! {
        /// `mkdirat(dirfd, path, mode)`: creates a directory. `EEXIST` if
        /// anything, a link too, is at `path`; `ENOENT` if its parent is
        /// missing. `mode` is ignored.
        pub fn mkdirat(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>) -> SysResult {
            let path = path_arg(this, ctx, dirfd, path)?;
            let w = this.walk(ctx, &path, false)?;
            if w.node.is_some() {
                return Err(Errno::EEXIST);
            }
            this.mkdir_at(ctx, &w)?;
            Ok(0)
        }
    }

    handler! {
        /// `renameat(olddirfd, oldpath, newdirfd, newpath)` and
        /// `renameat2(..., flags)`: renames a file or link, not what it
        /// points to, replacing any file at the new path. `RENAME_NOREPLACE`
        /// is honored. Across mounts is `EXDEV`, a mount's root `EBUSY`.
        /// `RENAME_EXCHANGE` and renaming a directory are UNSUPPORTED.
        pub fn renameat(this: &Files, ctx, olddirfd: FdNum, oldpath: UserPtr<u8>, newdirfd: FdNum, newpath: UserPtr<u8>, flags: u32) -> SysResult {
            const RENAME_NOREPLACE: u32 = 1;
            // Plain renameat has only four arguments; whatever is in x4 isn't flags.
            let flags = if ctx.nr == nr::RENAMEAT2 { flags } else { 0 };
            if flags & !RENAME_NOREPLACE != 0 {
                return Err(ctx.unsupported(format_args!("rename flags {flags:#x}")));
            }
            let from = &*path_arg(this, ctx, olddirfd, oldpath)?;
            let to = &*path_arg(this, ctx, newdirfd, newpath)?;
            let wf = this.walk(ctx, from, false)?;
            let Some(node) = wf.node else { return Err(Errno::ENOENT) };
            let wt = this.walk(ctx, to, false)?;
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
        /// `linkpath` holding `target`, unchecked: a link may dangle.
        /// `EEXIST` if anything is at `linkpath`.
        pub fn symlinkat(this: &Files, ctx, target: UserPtr<u8>, newdirfd: FdNum, linkpath: UserPtr<u8>) -> SysResult {
            let t = target.cstr(ctx, PATH_MAX)?;
            if t.is_empty() {
                return Err(Errno::ENOENT);
            }
            let path = path_arg(this, ctx, newdirfd, linkpath)?;
            let w = this.walk(ctx, &path, false)?;
            if w.node.is_some() {
                return Err(Errno::EEXIST);
            }
            let p = this.writable(ctx, &w)?;
            this.layer().make_link(p.as_bytes(), &t)?;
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
            let path = path_arg(this, ctx, dirfd, path)?;
            let (fs, node, rel) = this.lookup_rel(ctx, &path, false)?;
            let target = fs.readlink(node).ok_or(Errno::EINVAL)?;
            if let Some(r) = this.reads(fs) {
                r.read_link(rel.as_bytes(), &target);
            }
            let n = target.len().min(size);
            buf.write_from(ctx, &target[..n])?;
            Ok(n as u64)
        }
    }

    handler! {
        /// `fchownat(dirfd, path, ...)` and `fchmodat(dirfd, path, ...)`:
        /// checks that the file exists and does nothing. Shortcut: every file
        /// is owned by root with mode 0755.
        pub fn fchownat_fchmodat_ignore(this: &Files, ctx, dirfd: FdNum, path: UserPtr<u8>) -> SysResult {
            let path = path_arg(this, ctx, dirfd, path)?;
            this.lookup(ctx, &path)?;
            Ok(0)
        }
    }
}
