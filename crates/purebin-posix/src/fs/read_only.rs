//! [`ReadOnly`]: a file system of files compiled into the kernel, served
//! in place (no copy into RAM). Everything that would change it fails with
//! `EROFS`, as on a read-only mount. Good for libraries and data a program
//! only reads.
//!
//! ```ignore
//! let libs = sys::fs::ReadOnly::new();
//! libs.file("/libc.so.6", include_bytes!("../bin/lib/libc.so.6"));
//! files.mount("/lib64", libs);
//! ```
//!
//! Paths given to [`file`](ReadOnly::file) are absolute within the file
//! system (as for [`Ram`](super::Ram)); missing parent directories are
//! created. Files are mode 0444 and directories 0555, all owned by root,
//! all dated 2026-01-01. Listings are in the order files were added.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use super::{Access, FileSystem, Path};
use crate::fd::{OpenFile, S_IFDIR, S_IFREG, Stat, copy_at};
use purebin::syscall::Errno;

enum Kind {
    File(&'static [u8]),
    /// Children's node numbers, in the order they were added.
    Dir(Vec<usize>),
}

struct Node {
    /// Normalized path (no leading `/`; empty for the root).
    path: Vec<u8>,
    parent: usize,
    kind: Kind,
}

impl Node {
    fn name(&self) -> &[u8] {
        let p = &self.path;
        p.iter().rposition(|&b| b == b'/').map_or(&p[..], |i| &p[i + 1..])
    }
}

/// A read-only file system (see the [module docs](self)).
pub struct ReadOnly {
    nodes: RefCell<Vec<Node>>,
    by_path: RefCell<BTreeMap<Vec<u8>, usize>>,
    dev: u64,
}

impl ReadOnly {
    /// The embedded bytes of file `node` (`None`: not a file).
    fn data(&self, node: usize) -> Option<&'static [u8]> {
        match self.nodes.borrow()[node].kind {
            Kind::File(d) => Some(d),
            Kind::Dir(_) => None,
        }
    }

    /// An empty file system (just its root directory). Lives for the rest
    /// of the run.
    pub fn new() -> &'static ReadOnly {
        let root = Node { path: Vec::new(), parent: 0, kind: Kind::Dir(Vec::new()) };
        let mut by_path = BTreeMap::new();
        by_path.insert(Vec::new(), 0);
        Box::leak(Box::new(ReadOnly {
            nodes: RefCell::new(alloc::vec![root]),
            by_path: RefCell::new(by_path),
            dev: super::next_dev(),
        }))
    }

    /// Adds (or replaces) the file `path` (absolute within this file
    /// system) with contents `data`, creating missing parent directories.
    pub fn file(&self, path: &'static str, data: &'static [u8]) -> &Self {
        assert!(path.starts_with('/'), "file path must be absolute: {path}");
        assert!(self.put(path.as_bytes(), data), "ReadOnly::file: bad path {path}");
        self
    }

    /// Adds (or replaces) the file at `path`, creating missing parent
    /// directories. False if the path is empty, too long, under a file, or
    /// a directory.
    fn put(&self, path: &[u8], data: &'static [u8]) -> bool {
        let Ok(p) = Path::parse(path) else { return false };
        let p = p.as_bytes();
        if p.is_empty() {
            return false;
        }
        let parent = p.iter().rposition(|&b| b == b'/').map_or(&p[..0], |i| &p[..i]);
        let Some(dir) = self.try_dir(parent) else { return false };
        let existing = self.by_path.borrow().get(p).copied();
        match existing {
            Some(n) => {
                let mut nodes = self.nodes.borrow_mut();
                if matches!(nodes[n].kind, Kind::Dir(_)) {
                    return false;
                }
                nodes[n].kind = Kind::File(data);
            }
            None => {
                self.add(p, dir, Kind::File(data));
            }
        }
        true
    }

    /// The directory node at `p` (normalized), created (with its parents)
    /// if missing; `None` if a file is in the way.
    fn try_dir(&self, p: &[u8]) -> Option<usize> {
        if let Some(&n) = self.by_path.borrow().get(p) {
            return matches!(self.nodes.borrow()[n].kind, Kind::Dir(_)).then_some(n);
        }
        let parent = p.iter().rposition(|&b| b == b'/').map_or(&p[..0], |i| &p[..i]);
        let up = self.try_dir(parent)?;
        Some(self.add(p, up, Kind::Dir(Vec::new())))
    }

    fn add(&self, p: &[u8], parent: usize, kind: Kind) -> usize {
        let mut nodes = self.nodes.borrow_mut();
        let n = nodes.len();
        nodes.push(Node { path: p.to_vec(), parent, kind });
        if let Kind::Dir(children) = &mut nodes[parent].kind {
            children.push(n);
        }
        self.by_path.borrow_mut().insert(p.to_vec(), n);
        n
    }

    fn stat_node(&self, n: usize) -> Stat {
        let nodes = self.nodes.borrow();
        let t = crate::time::BOOT_EPOCH as i64;
        let (mode, size, nlink) = match &nodes[n].kind {
            Kind::File(d) => (S_IFREG | 0o444, d.len(), 1),
            Kind::Dir(_) => (S_IFDIR | 0o555, 4096, 2),
        };
        Stat {
            dev: self.dev,
            ino: n as u64 + 10,
            mode,
            nlink,
            size: size as i64,
            blksize: 4096,
            blocks: size.div_ceil(512) as i64,
            atime: t,
            mtime: t,
            ctime: t,
            ..Stat::default()
        }
    }
}

impl FileSystem for ReadOnly {
    fn kind(&self) -> super::Kind {
        super::Kind::Fixed // embedded in the kernel image
    }
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        if let Some(&n) = self.by_path.borrow().get(path) {
            return Ok(n);
        }
        // "a.txt/b" is ENOTDIR on Linux when a.txt is a file.
        let nodes = self.nodes.borrow();
        let by_path = self.by_path.borrow();
        let parent_is_file = path.iter().enumerate().filter(|&(_, &b)| b == b'/').any(|(i, _)| {
            by_path.get(&path[..i]).is_some_and(|&n| matches!(nodes[n].kind, Kind::File(_)))
        });
        Err(if parent_is_file { Errno::ENOTDIR } else { Errno::ENOENT })
    }

    fn stat(&self, node: usize) -> Stat {
        self.stat_node(node)
    }

    fn open(&'static self, node: usize, access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        if access.write {
            return Err(Errno::EROFS);
        }
        Ok(Rc::new(ReadOnlyFile { fs: self, node }))
    }

    fn contents(&self, node: usize) -> Option<purebin::Bytes> {
        self.data(node).map(purebin::Bytes::from_static)
    }

    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        let nodes = self.nodes.borrow();
        match &nodes[node].kind {
            Kind::Dir(children) => children.iter().map(|&c| (nodes[c].name().to_vec(), c)).collect(),
            _ => Vec::new(),
        }
    }

    fn read_only(&self) -> bool {
        true
    }
}

/// An open file or directory of a [`ReadOnly`].
struct ReadOnlyFile {
    fs: &'static ReadOnly,
    node: usize,
}

impl OpenFile for ReadOnlyFile {
    fn read(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        match self.fs.data(self.node) {
            Some(d) => Ok(copy_at(d, off, buf)),
            None => Err(Errno::EISDIR),
        }
    }

    fn seekable(&self) -> bool {
        true
    }

    fn stat(&self) -> Stat {
        self.fs.stat_node(self.node)
    }

    /// Positions: 0 is `.`, 1 is `..`, then the children.
    fn getdents(&self, out: &mut [u8], pos: usize) -> Result<(usize, usize), Errno> {
        let nodes = self.fs.nodes.borrow();
        let Kind::Dir(children) = &nodes[self.node].kind else { return Err(Errno::ENOTDIR) };
        super::put_dirents(out, pos, |pos| {
            let (entry, name): (usize, &[u8]) = match pos {
                0 => (self.node, b"."),
                1 => (nodes[self.node].parent, b".."),
                _ => children.get(pos - 2).map(|&c| (c, nodes[c].name()))?,
            };
            let dtype = match nodes[entry].kind {
                Kind::Dir(_) => super::DT_DIR,
                Kind::File(_) => super::DT_REG,
            };
            Some((entry as u64 + 10, dtype, name, pos + 1))
        })
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(self.fs.nodes.borrow()[self.node].path.clone())
    }

    fn contents(&self) -> Option<purebin::Bytes> {
        self.fs.contents(self.node)
    }
}

