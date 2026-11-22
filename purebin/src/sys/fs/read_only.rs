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
use core::cell::{Cell, RefCell};

use super::{Access, FileSystem, Path};
use crate::sys::fd::{OpenFile, S_IFDIR, S_IFLNK, S_IFREG, Stat, copy_at, seek_to};
use crate::syscall::{Ctx, Errno};

enum Kind {
    File(&'static [u8]),
    /// A symbolic link's target.
    Link(&'static [u8]),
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

    /// Adds the file `path` (absolute within this file system) with
    /// contents `data`, creating missing parent directories.
    pub fn file(&self, path: &'static str, data: &'static [u8]) -> &Self {
        assert!(path.starts_with('/'), "file path must be absolute: {path}");
        let p = Path::parse(path.as_bytes()).expect("ReadOnly::file: path too long");
        let p = p.as_bytes();
        assert!(!p.is_empty(), "ReadOnly::file: needs a file name: {path}");
        let parent = p.iter().rposition(|&b| b == b'/').map_or(&p[..0], |i| &p[..i]);
        let dir = self.dir(parent);
        assert!(!self.by_path.borrow().contains_key(p), "ReadOnly::file: {path} added twice");
        self.add(p, dir, Kind::File(data));
        self
    }

    /// Adds a symbolic link at `path` (absolute within this file system) to
    /// `target` (any path; it may dangle), creating missing parent
    /// directories.
    pub fn symlink(&self, path: &'static str, target: &'static str) -> &Self {
        assert!(path.starts_with('/'), "link path must be absolute: {path}");
        let p = Path::parse(path.as_bytes()).expect("ReadOnly::symlink: path too long");
        let p = p.as_bytes();
        let parent = p.iter().rposition(|&b| b == b'/').map_or(&p[..0], |i| &p[..i]);
        let dir = self.dir(parent);
        assert!(!self.by_path.borrow().contains_key(p), "ReadOnly::symlink: {path} added twice");
        self.add(p, dir, Kind::Link(target.as_bytes()));
        self
    }

    /// The directory node at `p`, created (with its parents) if missing.
    fn dir(&self, p: &[u8]) -> usize {
        if let Some(&n) = self.by_path.borrow().get(p) {
            assert!(matches!(self.nodes.borrow()[n].kind, Kind::Dir(_)), "ReadOnly: {:?} is a file", core::str::from_utf8(p));
            return n;
        }
        let parent = p.iter().rposition(|&b| b == b'/').map_or(&p[..0], |i| &p[..i]);
        let up = self.dir(parent);
        self.add(p, up, Kind::Dir(Vec::new()))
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
        let t = crate::sys::time::BOOT_EPOCH as i64;
        let (mode, size, nlink) = match &nodes[n].kind {
            Kind::File(d) => (S_IFREG | 0o444, d.len(), 1),
            Kind::Link(t) => (S_IFLNK | 0o777, t.len(), 1),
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
        Ok(Rc::new(ReadOnlyFile { fs: self, node, pos: Cell::new(0) }))
    }

    fn contents(&self, node: usize) -> Option<&'static [u8]> {
        match self.nodes.borrow()[node].kind {
            Kind::File(d) => Some(d),
            Kind::Dir(_) | Kind::Link(_) => None,
        }
    }

    fn readlink(&self, node: usize) -> Option<&'static [u8]> {
        match self.nodes.borrow()[node].kind {
            Kind::Link(t) => Some(t),
            _ => None,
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
    /// Offset; for a directory, the position in its listing (0 is `.`,
    /// 1 is `..`, then the children).
    pos: Cell<usize>,
}

impl OpenFile for ReadOnlyFile {
    fn read(&self, _ctx: &mut Ctx, buf: &mut [u8]) -> Result<usize, Errno> {
        let n = self.read_at(buf, self.pos.get())?;
        self.pos.set(self.pos.get() + n);
        Ok(n)
    }

    fn read_at(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        match self.fs.contents(self.node) {
            Some(d) => Ok(copy_at(d, off, buf)),
            None => Err(Errno::EISDIR),
        }
    }

    fn seek(&self, off: i64, whence: u32) -> Result<u64, Errno> {
        let len = self.fs.contents(self.node).map_or(0, |d| d.len());
        let new = seek_to(self.pos.get(), len, off, whence)?;
        self.pos.set(new);
        Ok(new as u64)
    }

    fn stat(&self) -> Stat {
        self.fs.stat_node(self.node)
    }

    fn status_flags(&self) -> u32 {
        0 // O_RDONLY
    }

    fn getdents(&self, _ctx: &mut Ctx, out: &mut [u8]) -> Result<usize, Errno> {
        let nodes = self.fs.nodes.borrow();
        let Kind::Dir(children) = &nodes[self.node].kind else { return Err(Errno::ENOTDIR) };
        let (mut pos, mut n) = (self.pos.get(), 0);
        loop {
            let (entry, name): (usize, &[u8]) = match pos {
                0 => (self.node, b"."),
                1 => (nodes[self.node].parent, b".."),
                _ => match children.get(pos - 2) {
                    Some(&c) => (c, nodes[c].name()),
                    None => break,
                },
            };
            let dtype = match nodes[entry].kind {
                Kind::Dir(_) => super::DT_DIR,
                Kind::Link(_) => super::DT_LNK,
                Kind::File(_) => super::DT_REG,
            };
            let Some(end) = super::put_dirent(out, n, entry as u64 + 10, pos as u64 + 1, dtype, name) else {
                if n == 0 {
                    return Err(Errno::EINVAL); // buffer too small for the next record
                }
                break;
            };
            n = end;
            pos += 1;
        }
        self.pos.set(pos);
        Ok(n)
    }

    fn path(&self) -> Option<Vec<u8>> {
        Some(self.fs.nodes.borrow()[self.node].path.clone())
    }

    fn fixed_contents(&self) -> Option<&'static [u8]> {
        self.fs.contents(self.node)
    }
}
