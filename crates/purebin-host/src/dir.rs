//! [`Host`]: a directory on the host machine, as a variable holding trees
//! of it, each the directory as it was at one time.

use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::str;

use purebin_graph::Node;
use purebin_machine::subsystem::Subsystem;
use purebin_machine::{Bytes, Process, clock, hash, process, record, subsystem};
use purebin_posix::fs::{Fetch, Listed, Listing, Mounted, Tree, Var};

use crate::p9::Client;

/// The shortest interval (ms) between reads of a host directory's root
/// while the kernel polls.
pub(crate) const CHECK_MS: u64 = 100;

/// A host directory declared by [`host_dir!`](crate::host_dir): the record
/// xtask finds in the kernel image. Its fields: the source file that
/// declared it (`file!()`) and the path relative to that file's directory
/// (256 bytes each, NUL-padded); the 9P mount tag (32 bytes, derived from
/// the rest); the command listing the files (512 bytes, its arguments each
/// ended by NUL; empty for all files); what goes before each path given to
/// it (32 bytes); the patterns of paths whose change lists all again (256
/// bytes, each ended by NUL).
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

    /// The record for `path` with only the files that `list` (a command and
    /// its arguments, run in the directory) prints, NUL-separated. For the
    /// paths that changed, it runs again with them appended, each after
    /// `path_prefix`. A change at a path a `relist` pattern matches lists
    /// all again (`*`: within a name, `**/`: any directories, `/**`:
    /// anything under).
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
            record::hashed_name(b"pb", &[file.as_bytes(), path.as_bytes()])
        } else {
            record::hashed_name(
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
        let path_prefix = record::padded(path_prefix);
        HostDir {
            file: record::padded(file),
            path: record::padded(path),
            tag,
            list,
            path_prefix,
            relist,
        }
    }

    /// The record for `path` with only the files git lists.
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
        record::unpadded(&self.tag).as_bytes()
    }

    fn path(&self) -> &str {
        record::unpadded(&self.path)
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
/// `host_dir!("../share")`, relative to the current file as for
/// `include_bytes!`. xtask shares it with QEMU, read-only.
///
/// `host_dir!(path, list = [command and arguments], path_prefix = "..",
/// relist = [patterns])` has only some of its files ([`HostDir::listed`]).
/// xtask runs the command in the directory, on the host as the build
/// does, and again for the paths that change.
///
/// `host_dir!("../../..", git_files)` has only the files git lists (`git
/// ls-files --cached --others --exclude-standard`): tracked ones, and
/// untracked ones unless ignored, but not `.git`. What counts is what the
/// directory's repository says (its `.gitignore` files,
/// `.git/info/exclude`, its index), not the host's git configuration.
/// Directories with none of these files aren't there.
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

/// A host directory, as a variable holding its trees.
pub struct Host {
    dir: &'static HostDir,
    /// The share of the directory itself, for the files' bytes.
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

// SAFETY: the kernel lock: the kernel never runs concurrently with itself.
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
                str::from_utf8(tag).unwrap_or("?")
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
        subsystem::register_subsystem(host);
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

    /// Reads the root again. If it changed, the variable holds its tree and
    /// this returns true.
    pub fn check(&self) -> bool {
        self.checked.set(clock::uptime_ns() / 1_000_000);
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

/// Reads the root while the kernel polls and when a program exits. Keeps
/// the kernel up, since a change can come from outside.
impl Subsystem for Host {
    /// True if it holds a new tree: the graph has a step to take.
    fn poll(&self) -> bool {
        clock::uptime_ns() / 1_000_000 >= self.checked.get() + CHECK_MS && self.check()
    }

    fn process_exited(&self, _process: &'static Process) {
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
                str::from_utf8(path).unwrap_or("?")
            );
            return Vec::new();
        };
        let mut out = Vec::new();
        for line in text.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
            let f: Vec<Vec<u8>> = line.split(|&b| b == b'\t').map(unescape).collect();
            let entry = match (&f[0][..], f.len()) {
                (b"f", 4) => {
                    let (Some(size), Some(sha)) = (
                        str::from_utf8(&f[2]).ok().and_then(|s| s.parse().ok()),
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
            && hash::sha256(d) == self.sha
        {
            return Bytes::copy_of(d).ok_or(None);
        }
        // Changed since its root was written: what reads it would mix two
        // states of the directory.
        purebin_machine::klog!(
            "host directory: /{} changed since it was listed",
            str::from_utf8(&self.path).unwrap_or("?")
        );
        if let Some(p) = process::try_current_process()
            && p.is_running()
        {
            p.abort("a host file changed while it was read");
        }
        Err(None)
    }
}

fn hex(b: &[u8]) -> String {
    use core::fmt::Write;
    let mut s = String::new();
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
        *o = u8::from_str_radix(str::from_utf8(&s[2 * i..2 * i + 2]).ok()?, 16).ok()?;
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
