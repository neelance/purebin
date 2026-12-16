//! [`Host`]: a directory on the host machine, as a variable holding trees
//! of it, each the directory as it was at one time.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::{fmt, str};

use futures_channel::oneshot::Canceled;
use futures_util::future::{FutureExt, LocalBoxFuture, TryFutureExt, try_join_all};
use purebin_graph::{Node, Step};
use purebin_machine::subsystem::Subsystem;
use purebin_machine::{Bytes, Process, clock, hash, process, record, subsystem};
use purebin_posix::fs::{Lost, Mounted, Tree, TreeBuilder, Var};

use crate::link::{GET, LIST, link};

/// A host directory declared by [`host_dir!`](crate::host_dir): the record
/// xtask finds in the kernel image. Its fields: the source file that
/// declared it (`file!()`) and the path relative to that file's directory
/// (256 bytes each, NUL-padded); its tag (32 bytes, derived from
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

/// How long (ns) the first tree may take before xtask is taken to be gone.
const WAIT_NS: u64 = 30_000_000_000;

/// A host directory, as a variable holding its trees.
pub struct Host {
    dir: &'static HostDir,
    files: HostFiles,
    /// The last root xtask sent.
    root: Cell<Option<[u8; 32]>>,
    /// That root's tree, while its listings are on the way.
    coming: RefCell<Option<LocalBoxFuture<'static, Result<Tree, Lost>>>>,
    /// True if it couldn't be had.
    lost: Cell<bool>,
    /// The last tree that came.
    tree: RefCell<Tree>,
}

impl Host {
    /// The host directory `dir` (declared with [`host_dir!`](crate::host_dir))
    /// as a variable holding trees of it. Returns once the first one came.
    /// Panics if xtask doesn't serve it, e.g. the kernel wasn't started by
    /// xtask.
    pub fn new(dir: &'static HostDir) -> &'static Host {
        let host: &'static Host = Box::leak(Box::new(Host {
            dir,
            files: HostFiles {
                tag: dir.tag(),
                unreadable: Box::leak(Box::new(Cell::new(false))),
            },
            root: Cell::new(None),
            coming: RefCell::new(None),
            lost: Cell::new(false),
            tree: RefCell::new(Tree::empty()),
        }));
        let mut since = clock::uptime_ns();
        while host.root.get().is_none() || host.coming.borrow().is_some() {
            if host.check() {
                since = clock::uptime_ns();
            }
            assert!(
                clock::uptime_ns() < since + WAIT_NS,
                "host directory {}: no answer from xtask (run the kernel with xtask)",
                dir.path()
            );
            core::hint::spin_loop();
        }
        subsystem::register_subsystem(host);
        host
    }

    /// Takes in what xtask sent: a new root, whose tree it then asks for,
    /// or the rest of that tree, which the variable holds from then on.
    /// True if it became ready or stopped being it.
    pub fn check(&self) -> bool {
        let root = {
            let mut l = link().borrow_mut();
            l.poll();
            l.root(self.files.tag)
        };
        let mut changed = false;
        if let Some(root) = root.filter(|&r| self.root.get() != Some(r)) {
            self.root.set(Some(root));
            self.lost.set(false);
            // A file that couldn't be read stays so in its tree: none of it
            // is taken over, until a tree made anew came.
            let unreadable = self.files.unreadable;
            let anew = unreadable.get();
            let had = (!anew).then(|| self.tree());
            let tree = self.files.tree(Vec::new(), root, had);
            let tree = tree.inspect_ok(move |_| unreadable.set(unreadable.get() && !anew));
            *self.coming.borrow_mut() = Some(tree.boxed_local());
            changed = true;
        }
        let came = self.coming.borrow_mut().as_mut().and_then(|f| f.now_or_never());
        let Some(came) = came else { return changed };
        *self.coming.borrow_mut() = None;
        match came {
            Ok(tree) => {
                purebin_machine::klog!("host directory {}: a new tree", self.dir.path());
                *self.tree.borrow_mut() = tree;
            }
            Err(Lost) => self.lost.set(true),
        }
        true
    }
}

/// Ready while it holds the tree of the last root: not while a newer
/// one's listings are on the way.
impl Node for Host {
    fn ready(&self) -> bool {
        self.coming.borrow().is_none() && !self.lost.get()
    }
    fn advance(&self) -> Step {
        Step::WaitsOutside
    }
    fn failed(&self) -> bool {
        self.lost.get()
    }
    fn why_failed(&self, report: &mut dyn FnMut(fmt::Arguments<'_>)) {
        if self.lost.get() {
            report(format_args!("host directory {}: its tree can't be had", self.dir.path()));
        }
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

/// Takes in what xtask sent while the kernel polls and when a program
/// exits (a change it made shows before its run ends). Keeps the kernel
/// up, since a change can come from outside.
impl Subsystem for Host {
    /// True if it became ready or stopped being it: the graph has a step
    /// to take.
    fn poll(&self) -> bool {
        self.check()
    }

    fn process_exited(&self, _process: &'static Process) {
        self.check();
    }

    fn keeps_alive(&self) -> bool {
        true
    }
}

/// A host directory's files, as xtask serves them.
#[derive(Clone, Copy)]
struct HostFiles {
    tag: &'static [u8],
    /// Set once a file couldn't be read.
    unreadable: &'static Cell<bool>,
}

impl HostFiles {
    /// The directory at `path` whose hash is `hash`: its listing, then its
    /// directories', asked for at once. What didn't change is taken from
    /// `had`, what was there before. [`Lost`] if a listing can't be had or
    /// doesn't match its hash.
    fn tree(
        self,
        path: Vec<u8>,
        hash: [u8; 32],
        had: Option<Tree>,
    ) -> LocalBoxFuture<'static, Result<Tree, Lost>> {
        async move {
            if let Some(had) = had.as_ref().filter(|t| t.hash() == hash) {
                return Ok(had.clone());
            }
            let answered = link().borrow_mut().ask(LIST, &[&hash]);
            let listing = answered.await.ok().flatten().unwrap_or_default();
            let mut tree = TreeBuilder::new();
            let mut dirs = Vec::new();
            for line in listing.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
                let f: Vec<Vec<u8>> = line.split(|&b| b == b'\t').map(unescape).collect();
                // A line that says something else is missing from the hash.
                match &f[..] {
                    [kind, name, size, sha] if kind == b"f" => {
                        let size = str::from_utf8(size).ok().and_then(|s| s.parse().ok());
                        if let (Some(size), Some(sha)) = (size, unhex(sha)) {
                            let bytes = self.read(join(&path, name), sha);
                            tree.file_fetched(name, size, sha, bytes.boxed_local().shared());
                        }
                    }
                    [kind, name, hash] if kind == b"d" => {
                        if let Some(hash) = unhex(hash) {
                            let had = had.as_ref().filter(|t| t.contains(name)).map(|t| t.at(name));
                            let dir = self.tree(join(&path, name), hash, had);
                            let name = name.clone();
                            dirs.push(async move { Ok((name, dir.await?)) });
                        }
                    }
                    [kind, name, target] if kind == b"l" => tree.symlink(name, target),
                    _ => {}
                }
            }
            for (name, dir) in try_join_all(dirs).await? {
                tree.tree(name, dir);
            }
            let tree = tree.finish();
            if tree.hash() != hash {
                purebin_machine::klog!(
                    "host directory: the listing of /{} is missing or doesn't match its hash {}",
                    str::from_utf8(&path).unwrap_or("?"),
                    hash::hex(&hash)
                );
                return Err(Lost);
            }
            Ok(tree)
        }
        .boxed_local()
    }

    /// The bytes of the file at `path`, read when a program opens it: asks
    /// xtask for them, by their hash, and is pending until they come. The
    /// thread opening the file waits without holding up the kernel.
    async fn read(self, path: Vec<u8>, sha: [u8; 32]) -> Result<Bytes, Lost> {
        let answered = {
            let tag = [&[self.tag.len() as u8][..], self.tag].concat();
            link().borrow_mut().ask(GET, &[&sha, &tag, &path])
        };
        // The host subsystem takes in answers as they come (`Host::check`).
        match answered.await {
            Ok(Some(d)) => return Bytes::copy_of(&d).ok_or(Lost),
            Ok(None) => {}
            Err(Canceled) => return Err(Lost),
        }
        // Changed since its root was hashed: what reads it would mix two
        // states of the directory.
        self.unreadable.set(true);
        purebin_machine::klog!(
            "host directory: /{} changed since it was listed",
            str::from_utf8(&path).unwrap_or("?")
        );
        if let Some(p) = process::try_current_process()
            && p.is_running()
        {
            p.abort("a host file changed while it was read", true);
        }
        Err(Lost)
    }
}

/// The entry `name` of the directory at `path`, `b""` for the root.
fn join(path: &[u8], name: &[u8]) -> Vec<u8> {
    match path {
        b"" => name.to_vec(),
        _ => [path, b"/", name].concat(),
    }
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
