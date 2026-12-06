//! [`Host`]: a directory on the host machine, as a variable holding trees
//! of it, each the directory as it was at one time.
//!
//! ```ignore
//! let app = purebin_host::Host::new(purebin_host::host_dir!("../../../example/app"));
//! files.mount("/app", app);                // or a tool's run's input
//! ```
//!
//! [`host_dir!`](crate::host_dir) declares the directory in the harness:
//! its path (relative to the current file) goes into a section of the
//! kernel image (`.purebin_host_dirs`), and xtask reads it from there to
//! share the directory with QEMU. Nothing else decides what a kernel sees
//! of the host.
//!
//! With a list command (`host_dir!(path, list = [..], ..)`) the directory
//! has only the files the command prints; xtask runs it on the host, in
//! the directory (as it runs a kernel's build scripts), and knows nothing
//! else of it. `host_dir!(path, git_files)` is such a command: only the
//! files git lists (tracked, and untracked unless ignored; not `.git`).
//!
//! xtask hashes the directory as a Merkle tree (`xtask/src/host_tree.rs`):
//! each directory's listing an object named by its hash, the root's hash
//! in a file, written again when FSEvents says something changed. All
//! three are shared over 9P2000.L (QEMU's `virtio-9p-device`, read-only;
//! the transport is `virtio-drivers`' `VirtIO9p`, the client `p9`): the
//! directory itself (its tag the record's), the listings (`pbtrees`) and
//! the roots (`pbroots`, a file per directory, named by its tag). The
//! variable holds the tree of the root it last read
//! ([`Tree::listed`]): a directory is listed on the first look inside, a
//! file read from the directory when a program opens it and checked
//! against its hash. It reads the root again at most every [`CHECK_MS`]
//! while the kernel polls, and whenever a program exits; a new root is a
//! new tree, and runs that read what changed run again.
//!
//! Programs see what a tree shows: files and directories 0755 (the
//! host's `x` bits aren't kept), links 0777, owned by root, all
//! times 2026-01-01 (a program should depend on contents, not on when they
//! were written), listings sorted by name; sizes are the host's. Sockets
//! and pipes aren't there.
//!
//! Shortcuts: requests are synchronous (the CPU waits for the host, no
//! other thread runs); a file is copied into RAM when opened. A file that
//! changed after its root was written doesn't match its hash: the
//! process reading it is aborted (`Process::abort`; a tool's run retries
//! it, by then with the new root). A change xtask learns of late
//! (FSEvents' latency) can miss a program that exits right after it: its
//! result stands until the new root is read.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use purebin_graph::Node;
use purebin_machine::Bytes;
use purebin_posix::fs::{Fetch, Listed, Listing, Mounted, Tree, Var};

use crate::p9::Client;

/// How often (ms) a host directory's root is read while the kernel
/// polls, at most.
pub(crate) const CHECK_MS: u64 = 100;

/// A host directory declared by [`host_dir!`](crate::host_dir): the record
/// xtask finds in the kernel image. The source file that declared it
/// (`file!()`), the path relative to that file's directory (256 bytes
/// each, NUL-padded), the 9P mount tag (32 bytes, derived from the rest),
/// then which files: the command listing them (512 bytes: its arguments,
/// each ended by NUL; none: all files), what goes before each path given
/// to it (32 bytes), and the patterns of paths whose change lists all
/// again (256 bytes, each ended by NUL).
#[repr(C)]
pub struct HostDir {
    file: [u8; 256],
    path: [u8; 256],
    tag: [u8; 32],
    list: [u8; 512],
    path_prefix: [u8; 32],
    relist: [u8; 256],
}

impl HostDir {
    /// The record for `path`, relative to the directory of source `file`:
    /// all its files.
    pub const fn new(file: &str, path: &str) -> HostDir {
        HostDir::listed(file, path, &[], "", &[])
    }

    /// The record for `path` with only the files `list` (a command and its
    /// arguments) prints, NUL-separated, run in the directory; for the
    /// paths that changed, each after `path_prefix`, appended to it. A
    /// change at a path `relist` matches (`*`: within a name, `**/`: any
    /// directories, `/**`: anything under) lists all again.
    pub const fn listed(
        file: &str,
        path: &str,
        list: &[&str],
        path_prefix: &str,
        relist: &[&str],
    ) -> HostDir {
        assert!(
            file.len() < 256 && !path.is_empty() && path.len() < 256,
            "host_dir!: path must be 1 to 255 bytes"
        );
        assert!(
            path_prefix.len() < 32,
            "host_dir!: the path prefix must be at most 31 bytes"
        );
        let (list, relist): ([u8; 512], [u8; 256]) = (joined(list), joined(relist));
        let tag = if list[0] == 0 {
            purebin_machine::record::hashed_name(b"pb", &[file.as_bytes(), path.as_bytes()])
        } else {
            purebin_machine::record::hashed_name(
                b"pb",
                &[
                    file.as_bytes(),
                    path.as_bytes(),
                    list.as_slice(),
                    path_prefix.as_bytes(),
                    relist.as_slice(),
                ],
            )
        };
        let path_prefix = purebin_machine::record::padded(path_prefix);
        HostDir {
            file: purebin_machine::record::padded(file),
            path: purebin_machine::record::padded(path),
            tag,
            list,
            path_prefix,
            relist,
        }
    }

    /// The record for `path` with only the files git lists (see
    /// [`host_dir!`](crate::host_dir)).
    pub const fn git_files(file: &str, path: &str) -> HostDir {
        HostDir::listed(
            file,
            path,
            &[
                "env",
                "GIT_CONFIG_GLOBAL=/dev/null",
                "GIT_CONFIG_NOSYSTEM=1",
                "git",
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--exclude-standard",
                "--",
            ],
            ":(literal)",
            &[".git/index", ".git/info/**", "**/.gitignore"],
        )
    }

    fn tag(&self) -> &[u8] {
        purebin_machine::record::unpadded(&self.tag).as_bytes()
    }

    fn path(&self) -> &str {
        purebin_machine::record::unpadded(&self.path)
    }
}

/// `parts` in a field of `N` bytes, each ended by NUL.
const fn joined<const N: usize>(parts: &[&str]) -> [u8; N] {
    let (mut out, mut at, mut p) = ([0u8; N], 0, 0);
    while p < parts.len() {
        let b = parts[p].as_bytes();
        assert!(!b.is_empty(), "host_dir!: an empty argument or pattern");
        let mut i = 0;
        while i < b.len() {
            assert!(
                b[i] != 0 && at + 1 < N,
                "host_dir!: the list command or the patterns are too long, or hold a NUL"
            );
            out[at] = b[i];
            at += 1;
            i += 1;
        }
        at += 1; // its NUL
        p += 1;
    }
    out
}

/// Declares a host directory for [`purebin_host::Host`](crate::Host):
/// `host_dir!("../share")`, relative to the current file (as for
/// `include_bytes!`). xtask shares it with QEMU (read-only).
///
/// Only some of its files: `host_dir!(path, list = [command and arguments],
/// path_prefix = "..", relist = [patterns])` ([`HostDir::listed`]): xtask
/// runs the command in the directory (on the host, as the build does),
/// and again for the paths that change.
///
/// `host_dir!("../../..", git_files)`: only the files git lists (`git
/// ls-files --cached --others --exclude-standard`: tracked, and untracked
/// unless ignored; not `.git`), as the directory's repository says
/// (its `.gitignore` files, `.git/info/exclude`, its index; not the
/// host's git configuration). Directories with none of them aren't there.
#[macro_export]
macro_rules! host_dir {
    ($path:literal) => {{
        ::purebin_machine::record!(".purebin_host_dirs", $crate::HostDir, $crate::HostDir::new(file!(), $path))
    }};
    ($path:literal, git_files) => {{
        ::purebin_machine::record!(".purebin_host_dirs", $crate::HostDir, $crate::HostDir::git_files(file!(), $path))
    }};
    ($path:literal, list = [$($arg:literal),+ $(,)?], path_prefix = $prefix:literal, relist = [$($pattern:literal),* $(,)?]) => {{
        ::purebin_machine::record!(
            ".purebin_host_dirs",
            $crate::HostDir,
            $crate::HostDir::listed(file!(), $path, &[$($arg),+], $prefix, &[$($pattern),*])
        )
    }};
}

/// A host directory (see `dir.rs`'s module docs).
pub struct Host {
    dir: &'static HostDir,
    /// The directory itself: the files' bytes.
    files: &'static RefCell<Client>,
    trees: &'static Trees,
    root: Cell<[u8; 32]>,
    tree: RefCell<Tree>,
    /// When the root was last read (ms since boot).
    checked: Cell<u64>,
}

/// The listings and the roots, shared by every host directory.
struct Trees {
    listings: RefCell<Client>,
    roots: RefCell<Client>,
}

struct Slot(Cell<Option<&'static Trees>>);

// SAFETY: one CPU, and the kernel never runs concurrently with itself.
unsafe impl Sync for Slot {}

static TREES: Slot = Slot(Cell::new(None));

fn trees() -> &'static Trees {
    if let Some(t) = TREES.0.get() {
        return t;
    }
    let connect = |tag: &[u8]| {
        Client::connect(tag).unwrap_or_else(|| {
            panic!(
                "host directories: no {} share (run the kernel with xtask)",
                core::str::from_utf8(tag).unwrap_or("?")
            )
        })
    };
    let t: &'static Trees = Box::leak(Box::new(Trees {
        listings: RefCell::new(connect(b"pbtrees")),
        roots: RefCell::new(connect(b"pbroots")),
    }));
    TREES.0.set(Some(t));
    t
}

impl Host {
    /// The host directory `dir` (declared with [`host_dir!`](crate::host_dir))
    /// as a variable holding trees of it. Panics if QEMU doesn't share it,
    /// e.g. the kernel wasn't started by xtask.
    pub fn new(dir: &'static HostDir) -> &'static Host {
        let client = Client::connect(dir.tag()).unwrap_or_else(|| {
            panic!(
                "host directory {} is not shared (run the kernel with xtask)",
                dir.path()
            )
        });
        let host: &'static Host = Box::leak(Box::new(Host {
            dir,
            files: Box::leak(Box::new(RefCell::new(client))),
            trees: trees(),
            root: Cell::new([0; 32]),
            tree: RefCell::new(Tree::empty()),
            checked: Cell::new(0),
        }));
        let root = host
            .read_root()
            .unwrap_or_else(|| panic!("host directory {}: no root hash", dir.path()));
        host.take(root);
        purebin_machine::subsystem::register_subsystem(host);
        host
    }

    /// The root's hash xtask last wrote.
    fn read_root(&self) -> Option<[u8; 32]> {
        let text = self
            .trees
            .roots
            .borrow_mut()
            .with(self.dir.tag(), |c, fid| c.read_all(fid))
            .ok()?;
        unhex(text.get(..64)?)
    }

    fn take(&self, root: [u8; 32]) {
        self.root.set(root);
        *self.tree.borrow_mut() = Tree::listed(
            root,
            Rc::new(Lister {
                trees: self.trees,
                files: self.files,
            }),
        );
    }

    /// Reads the root again: if it changed, the variable holds its tree.
    /// True then.
    pub fn check(&self) -> bool {
        self.checked
            .set(purebin_machine::clock::uptime_ns() / 1_000_000);
        match self.read_root() {
            Some(root) if root != self.root.get() => {
                purebin_machine::klog!("host directory {}: changed: a new tree", self.dir.path());
                self.take(root);
                true
            }
            _ => false,
        }
    }
}

/// Always holds a tree.
impl Node for Host {
    fn ready(&self) -> bool {
        true
    }
}

impl Var for Host {
    fn tree(&self) -> Tree {
        self.tree.borrow().clone()
    }
}

impl From<&'static Host> for Mounted {
    fn from(var: &'static Host) -> Mounted {
        Mounted::Var(var)
    }
}

/// Reads the root while the kernel polls (at most every `CHECK_MS`) and
/// when a program exits; keeps the kernel up: a change can come from
/// outside.
impl purebin_machine::subsystem::Subsystem for Host {
    /// True if it holds a new tree (the graph has a step to take).
    fn poll(&self) -> bool {
        purebin_machine::clock::uptime_ns() / 1_000_000 >= self.checked.get() + CHECK_MS
            && self.check()
    }

    fn process_exited(&self, _process: &'static purebin_machine::Process) {
        self.check();
    }

    fn keeps_alive(&self) -> bool {
        true
    }
}

/// Lists a host directory's directories from xtask's listings.
struct Lister {
    trees: &'static Trees,
    files: &'static RefCell<Client>,
}

impl Listing for Lister {
    fn list(&self, path: &[u8], hash: &[u8; 32]) -> Vec<(Rc<[u8]>, Listed)> {
        let name = hex(hash);
        let Ok(text) = self
            .trees
            .listings
            .borrow_mut()
            .with(name.as_bytes(), |c, fid| c.read_all(fid))
        else {
            purebin_machine::klog!(
                "host directory: no listing {name} (/{})",
                core::str::from_utf8(path).unwrap_or("?")
            );
            return Vec::new();
        };
        let mut out = Vec::new();
        for line in text.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let f: Vec<Vec<u8>> = line.split(|&b| b == b'\t').map(unescape).collect();
            let entry = match (&f[0][..], f.len()) {
                (b"f", 4) => {
                    let (Some(size), Some(sha)) = (
                        core::str::from_utf8(&f[2])
                            .ok()
                            .and_then(|s| s.parse().ok()),
                        unhex(&f[3]),
                    ) else {
                        continue;
                    };
                    let file = if path.is_empty() {
                        f[1].clone()
                    } else {
                        [path, b"/", &f[1]].concat()
                    };
                    Listed::File {
                        size,
                        sha,
                        fetch: Rc::new(HostFile {
                            files: self.files,
                            path: file,
                            sha,
                        }),
                    }
                }
                (b"d", 3) => {
                    let Some(h) = unhex(&f[2]) else { continue };
                    Listed::Dir(h)
                }
                (b"l", 3) => Listed::Link(Rc::from(&f[2][..])),
                _ => continue,
            };
            out.push((Rc::from(&f[1][..]), entry));
        }
        out
    }
}

/// A file of a host directory, read when a program opens it.
struct HostFile {
    files: &'static RefCell<Client>,
    path: Vec<u8>,
    sha: [u8; 32],
}

impl Fetch for HostFile {
    fn get(&self) -> Result<Bytes, Option<u64>> {
        let data = self
            .files
            .borrow_mut()
            .with(&self.path, |c, fid| c.read_all(fid));
        if let Ok(d) = &data
            && purebin_machine::hash::sha256(d) == self.sha
        {
            return Bytes::copy_of(d).ok_or(None);
        }
        // Changed since its root was written: what reads it would mix two
        // states of the directory.
        purebin_machine::klog!(
            "host directory: /{} changed since it was listed",
            core::str::from_utf8(&self.path).unwrap_or("?")
        );
        if let Some(p) = purebin_machine::process::try_current_process()
            && p.is_running()
        {
            p.abort("a host file changed while it was read");
        }
        Err(None)
    }
}

fn hex(b: &[u8]) -> alloc::string::String {
    use core::fmt::Write;
    let mut s = alloc::string::String::new();
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

fn unhex(s: &[u8]) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(core::str::from_utf8(&s[2 * i..2 * i + 2]).ok()?, 16).ok()?;
    }
    Some(out)
}

/// Undoes xtask's escapes (`\\`, `\t`, `\n`).
fn unescape(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if s[i] == b'\\' && i + 1 < s.len() {
            out.push(match s[i + 1] {
                b't' => b'\t',
                b'n' => b'\n',
                c => c,
            });
            i += 2;
        } else {
            out.push(s[i]);
            i += 1;
        }
    }
    out
}
