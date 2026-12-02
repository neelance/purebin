//! [`Host`]: a directory on the host machine, over 9P (9P2000.L on a
//! virtio-mmio transport: QEMU's `virtio-9p-device` with its `local`
//! backend, read-only). The transport is `virtio-drivers`' `VirtIO9p`;
//! the 9P2000.L client is here.
//!
//! ```ignore
//! let app = purebin_host::Host::new(purebin_host::host_dir!("../../../example/app"));
//! files.mount("/app", app);                // or a tool's run's input
//! ```
//!
//! Programs see it as a variable holding snapshots of it
//! ([`Snapshot`]): each taken on demand, the same for every look, and
//! replaced when something taken changed on the host (checked while the
//! kernel polls and when a program exits).
//!
//! [`host_dir!`](crate::host_dir) declares the directory in the harness:
//! its path (relative to the current file) goes into a section of the
//! kernel image (`.purebin_host_dirs`), and xtask reads it from there to
//! share the directory with QEMU. Nothing else decides what a kernel sees
//! of the host.
//!
//! [`Host`] itself caches nothing: every lookup, stat, open and listing
//! asks the host (the snapshot keeps what it took).
//!
//! Programs see what a tree shows: files 0644 (0755 if any `x` bit is
//! set on the host), directories 0755, links 0777, owned by root, all
//! times 2026-01-01 (a program should depend on contents, not on when they
//! were written), listings sorted by name; sizes are the host's.
//!
//! Shortcuts: requests are synchronous (the CPU waits for the host, no
//! other thread runs); a snapshot's files are copied into RAM when taken.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use purebin_posix::fs::{Access, FileSystem, Snapshot};
use purebin_posix::fd::{OpenFile, S_IFDIR, S_IFLNK, S_IFMT, Stat, copy_at};
use purebin_machine::syscall::Errno;
use crate::p9::{Attr, Client, DirEntry};

/// A host directory declared by [`host_dir!`](crate::host_dir): the record
/// xtask finds in the kernel image. The source file that declared it
/// (`file!()`), the path relative to that file's directory (256 bytes
/// each, NUL-padded), then the 9P mount tag (32 bytes, derived from both).
#[repr(C)]
pub struct HostDir {
    file: [u8; 256],
    path: [u8; 256],
    tag: [u8; 32],
}

impl HostDir {
    /// The record for `path`, relative to the directory of source `file`.
    pub const fn new(file: &str, path: &str) -> HostDir {
        assert!(file.len() < 256 && !path.is_empty() && path.len() < 256, "host_dir!: path must be 1 to 255 bytes");
        let tag = purebin_machine::record::hashed_name(b"pb", &[file.as_bytes(), path.as_bytes()]);
        HostDir { file: purebin_machine::record::padded(file), path: purebin_machine::record::padded(path), tag }
    }

    fn tag(&self) -> &[u8] {
        purebin_machine::record::unpadded(&self.tag).as_bytes()
    }

    fn path(&self) -> &str {
        purebin_machine::record::unpadded(&self.path)
    }
}

/// Declares a host directory for [`purebin_host::Host`](crate::Host):
/// `host_dir!("../share")`, relative to the current file (as for
/// `include_bytes!`). xtask shares it with QEMU (read-only).
#[macro_export]
macro_rules! host_dir {
    ($path:literal) => {{
        ::purebin_machine::record!(".purebin_host_dirs", $crate::HostDir, $crate::HostDir::new(file!(), $path))
    }};
}

/// A host directory (see `dir.rs`'s module docs).
pub struct Host {
    client: RefCell<Client>,
    /// Each node's path (normalized), numbered in the order first looked up.
    nodes: RefCell<Vec<Vec<u8>>>,
    by_path: RefCell<BTreeMap<Vec<u8>, usize>>,
    dev: u64,
}

impl Host {
    /// The host directory `dir` (declared with [`host_dir!`](crate::host_dir))
    /// as a variable holding snapshots of it. Panics if QEMU doesn't share
    /// it, e.g. the kernel wasn't started by xtask.
    pub fn new(dir: &'static HostDir) -> &'static Snapshot {
        Snapshot::of(Host::connect(dir))
    }

    /// The host directory `dir` itself, read live.
    fn connect(dir: &'static HostDir) -> &'static Host {
        let client = crate::p9::Client::connect(dir.tag())
            .unwrap_or_else(|| panic!("host directory {} is not shared (run the kernel with xtask)", dir.path()));
        let mut by_path = BTreeMap::new();
        by_path.insert(Vec::new(), 0);
        let host: &'static Host = Box::leak(Box::new(Host {
            client: RefCell::new(client),
            nodes: RefCell::new(alloc::vec![Vec::new()]),
            by_path: RefCell::new(by_path),
            dev: purebin_posix::fs::next_dev(),
        }));
        host
    }

    /// The node number for `path` (normalized), assigned on first use.
    fn node(&self, path: &[u8]) -> usize {
        if let Some(&n) = self.by_path.borrow().get(path) {
            return n;
        }
        let mut nodes = self.nodes.borrow_mut();
        nodes.push(path.to_vec());
        self.by_path.borrow_mut().insert(path.to_vec(), nodes.len() - 1);
        nodes.len() - 1
    }

    fn path(&self, node: usize) -> Vec<u8> {
        self.nodes.borrow()[node].clone()
    }

    fn child_path(&self, dir: usize, name: &[u8]) -> Vec<u8> {
        let mut p = self.path(dir);
        if !p.is_empty() {
            p.push(b'/');
        }
        p.extend_from_slice(name);
        p
    }

    fn stat_attr(&self, a: &Attr) -> Stat {
        let t = purebin_machine::clock::BOOT_EPOCH as i64;
        Stat {
            dev: self.dev,
            ino: a.qid.1,
            // Links are 0777 on Linux whatever the host says (0755 on macOS).
            mode: if a.mode & S_IFMT == S_IFLNK { S_IFLNK | 0o777 } else { a.mode },
            nlink: a.nlink as u32,
            size: a.size as i64,
            blksize: 4096,
            blocks: a.size.div_ceil(512) as i64,
            atime: t,
            mtime: t,
            ctime: t,
            ..Stat::default()
        }
    }

    /// The listing of directory `node`, sorted by name (`.` and `..` first).
    fn list(&self, node: usize) -> Result<Vec<DirEntry>, Errno> {
        let path = self.path(node);
        let mut entries = self.client.borrow_mut().with(&path, |c, fid| c.read_dir(fid))?;
        entries.sort_by(|a, b| {
            let rank = |n: &[u8]| match n {
                b"." => 0,
                b".." => 1,
                _ => 2,
            };
            (rank(&a.name), &a.name).cmp(&(rank(&b.name), &b.name))
        });
        Ok(entries)
    }
}

impl FileSystem for Host {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        self.client.borrow_mut().with(path, |_, _| Ok(()))?;
        Ok(self.node(path))
    }

    fn stat(&self, node: usize) -> Stat {
        let path = self.path(node);
        match self.client.borrow_mut().with(&path, |c, fid| c.getattr(fid)) {
            Ok(a) => self.stat_attr(&a),
            // Gone since it was looked up.
            Err(_) => Stat { dev: self.dev, ..Stat::default() },
        }
    }

    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        if access.write {
            return Err(Errno::EROFS);
        }
        let path = self.path(node);
        let (attr, data) = self.client.borrow_mut().with(&path, |c, fid| {
            let attr = c.getattr(fid)?;
            if attr.mode & S_IFMT == S_IFDIR {
                return Ok((attr, None));
            }
            Ok((attr, Some(c.read_all(fid)?)))
        })?;
        let stat = self.stat_attr(&attr);
        let contents = match data {
            Some(d) => Contents::File(d),
            None => Contents::Dir(self.list(node)?),
        };
        Ok(Rc::new(HostFile { fs: self, node, stat, contents }))
    }

    fn contents(&self, _node: usize) -> Option<purebin_machine::Bytes> {
        None
    }

    fn read_only(&self) -> bool {
        true
    }

    fn readlink(&self, node: usize) -> Option<Rc<[u8]>> {
        let path = self.path(node);
        let target = self.client.borrow_mut().with(&path, |c, fid| c.readlink(fid)).ok()?;
        Some(Rc::from(target))
    }

    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        let Ok(entries) = self.list(node) else { return Vec::new() };
        entries
            .into_iter()
            .filter(|e| e.name != b"." && e.name != b"..")
            .map(|e| {
                let child = self.node(&self.child_path(node, &e.name));
                (e.name, child)
            })
            .collect()
    }
}

enum Contents {
    /// The file's bytes when it was opened.
    File(Vec<u8>),
    /// The directory's listing when it was opened.
    Dir(Vec<DirEntry>),
}

/// An open file or directory of a [`Host`]: a snapshot taken at open.
struct HostFile {
    fs: &'static Host,
    node: usize,
    stat: Stat,
    contents: Contents,
}

impl OpenFile for HostFile {
    fn read(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        match &self.contents {
            Contents::File(d) => Ok(copy_at(d, off, buf)),
            Contents::Dir(_) => Err(Errno::EISDIR),
        }
    }

    fn seekable(&self) -> bool {
        true
    }

    fn stat(&self) -> Stat {
        self.stat
    }

    fn getdents(&self, out: &mut [u8], pos: usize) -> Result<(usize, usize), Errno> {
        let Contents::Dir(entries) = &self.contents else { return Err(Errno::ENOTDIR) };
        purebin_posix::fs::put_dirents(out, pos, |i| entries.get(i).map(|e| (e.ino, e.dtype, &e.name[..], i + 1)))
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(self.fs.path(self.node))
    }
}

