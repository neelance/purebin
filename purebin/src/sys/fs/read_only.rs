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
//! created. Files are mode 0444 and directories 0555 (from a tar archive,
//! its read and execute bits), all owned by root, all dated 2026-01-01.
//! Listings are in the order files were added.
//!
//! [`ReadOnly::from_tar`] builds one from an embedded tar archive: a whole
//! tree (npm's ~2,000 files) in one line of setup.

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
    /// Permission bits (no write bits: everything is read-only).
    perm: u32,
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
        let root = Node { path: Vec::new(), parent: 0, kind: Kind::Dir(Vec::new()), perm: 0o555 };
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
        assert!(self.put(path.as_bytes(), Kind::File(data), 0o444), "ReadOnly::file: bad path {path}");
        self
    }

    /// Adds (or replaces) the entry at `path`, creating missing parent
    /// directories. False if the path is empty, too long, or under a file.
    fn put(&self, path: &[u8], kind: Kind, perm: u32) -> bool {
        let Ok(p) = Path::parse(path) else { return false };
        let p = p.as_bytes();
        if p.is_empty() {
            return false;
        }
        let parent = p.iter().rposition(|&b| b == b'/').map_or(&p[..0], |i| &p[..i]);
        let Some(dir) = self.try_dir(parent) else { return false };
        let existing = self.by_path.borrow().get(p).copied();
        match existing {
            // A later entry for the same path replaces it (as tar does).
            Some(n) => {
                let mut nodes = self.nodes.borrow_mut();
                if matches!(nodes[n].kind, Kind::Dir(_)) {
                    return matches!(kind, Kind::Dir(_)); // keep the directory's children
                }
                nodes[n].kind = kind;
                nodes[n].perm = perm;
            }
            None => {
                let n = self.add(p, dir, kind);
                self.nodes.borrow_mut()[n].perm = perm;
            }
        }
        true
    }

    /// Adds a symbolic link at `path` (absolute within this file system) to
    /// `target` (any path; it may dangle), creating missing parent
    /// directories.
    pub fn symlink(&self, path: &'static str, target: &'static str) -> &Self {
        assert!(path.starts_with('/'), "link path must be absolute: {path}");
        assert!(self.put(path.as_bytes(), Kind::Link(target.as_bytes()), 0o777), "ReadOnly::symlink: bad path {path}");
        self
    }

    /// A file system holding the contents of a tar archive embedded in the
    /// kernel (`include_bytes!`), served in place. The archive is indexed
    /// once, here. Understands ustar (with its 155-byte prefix), pax
    /// extended headers (`path`, `linkpath`, `size`) and GNU long names
    /// (`L`, `K`): regular files, directories, symbolic links and hard links
    /// (another name for an earlier file's contents). Devices, FIFOs and
    /// global pax headers are skipped. Paths are taken relative to the
    /// archive's top (a leading `./` or `/` is dropped), so make the archive
    /// from the directory to mount (`tar -C dir -cf x.tar .`). Permission
    /// bits keep their read and execute bits.
    pub fn from_tar(tar: &'static [u8]) -> &'static ReadOnly {
        let fs = ReadOnly::new();
        let mut at = 0;
        let (mut long_path, mut long_link, mut pax_size): (Option<&'static [u8]>, Option<&'static [u8]>, Option<usize>) = (None, None, None);
        while at + 512 <= tar.len() {
            let h = &tar[at..at + 512];
            if h.iter().all(|&b| b == 0) {
                break; // end of archive
            }
            let header_at = at;
            let field = move |from: usize, len: usize| -> &'static [u8] {
                let f = &tar[header_at + from..header_at + from + len];
                &f[..f.iter().position(|&b| b == 0).unwrap_or(len)]
            };
            let size = pax_size.take().unwrap_or_else(|| tar_number(&h[124..136]));
            let data_at = at + 512;
            let data: &'static [u8] = &tar[data_at..data_at.saturating_add(size).min(tar.len())];
            at = data_at.saturating_add(size.div_ceil(512).saturating_mul(512));
            let typ = h[156];
            match typ {
                b'L' => {
                    long_path = Some(&data[..data.iter().position(|&b| b == 0).unwrap_or(data.len())]);
                    continue;
                }
                b'K' => {
                    long_link = Some(&data[..data.iter().position(|&b| b == 0).unwrap_or(data.len())]);
                    continue;
                }
                b'x' => {
                    for (key, value) in pax_records(data) {
                        match key {
                            b"path" => long_path = Some(value),
                            b"linkpath" => long_link = Some(value),
                            b"size" => pax_size = core::str::from_utf8(value).ok().and_then(|v| v.parse().ok()),
                            _ => {}
                        }
                    }
                    continue;
                }
                b'g' => continue,
                _ => {}
            }
            let path: alloc::borrow::Cow<'static, [u8]> = match long_path.take() {
                Some(p) => p.into(),
                None => {
                    let (name, prefix) = (field(0, 100), field(345, 155));
                    if &h[257..263] == b"ustar\0" && !prefix.is_empty() {
                        let mut p = prefix.to_vec();
                        p.push(b'/');
                        p.extend_from_slice(name);
                        p.into()
                    } else {
                        name.into()
                    }
                }
            };
            let link = long_link.take().unwrap_or_else(|| field(157, 100));
            let perm = tar_number(&h[100..108]) as u32 & 0o555;
            let rel = path.strip_prefix(b"./").unwrap_or(&path);
            let rel = rel.trim_ascii_start().strip_prefix(b"/").unwrap_or(rel);
            if rel.is_empty() || rel == b"." {
                continue;
            }
            match typ {
                b'0' | 0 | b'7' => {
                    fs.put(rel, Kind::File(data), perm);
                }
                b'5' => {
                    let p: Vec<u8> = rel.strip_suffix(b"/").unwrap_or(rel).to_vec();
                    fs.try_dir(&Path::parse(&p).map(|p| p.as_bytes().to_vec()).unwrap_or_default());
                }
                b'2' => {
                    fs.put(rel, Kind::Link(link), 0o777);
                }
                b'1' => {
                    // A hard link: the same contents under another name.
                    let target = link.strip_prefix(b"./").unwrap_or(link);
                    let contents = fs.lookup(Path::parse(target).map(|p| p.as_bytes().to_vec()).unwrap_or_default().as_slice()).ok().and_then(|n| fs.contents(n));
                    if let Some(d) = contents {
                        fs.put(rel, Kind::File(d), perm);
                    }
                }
                _ => {} // devices, FIFOs: skipped
            }
        }
        fs
    }

    /// The directory node at `p` (normalized), created (with its parents)
    /// if missing; `None` if a file is in the way.
    fn try_dir(&self, p: &[u8]) -> Option<usize> {
        if let Some(&n) = self.by_path.borrow().get(p) {
            return matches!(self.nodes.borrow()[n].kind, Kind::Dir(_)).then_some(n);
        }
        let parent = p.iter().rposition(|&b| b == b'/').map_or(&p[..0], |i| &p[..i]);
        let up = self.try_dir(parent)?;
        let n = self.add(p, up, Kind::Dir(Vec::new()));
        self.nodes.borrow_mut()[n].perm = 0o555;
        Some(n)
    }

    fn add(&self, p: &[u8], parent: usize, kind: Kind) -> usize {
        let mut nodes = self.nodes.borrow_mut();
        let n = nodes.len();
        nodes.push(Node { path: p.to_vec(), parent, kind, perm: 0o444 });
        if let Kind::Dir(children) = &mut nodes[parent].kind {
            children.push(n);
        }
        self.by_path.borrow_mut().insert(p.to_vec(), n);
        n
    }

    fn stat_node(&self, n: usize) -> Stat {
        let nodes = self.nodes.borrow();
        let t = crate::sys::time::BOOT_EPOCH as i64;
        let perm = nodes[n].perm;
        let (mode, size, nlink) = match &nodes[n].kind {
            Kind::File(d) => (S_IFREG | perm, d.len(), 1),
            Kind::Link(t) => (S_IFLNK | 0o777, t.len(), 1),
            Kind::Dir(_) => (S_IFDIR | perm, 4096, 2),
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

    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        let nodes = self.nodes.borrow();
        match &nodes[node].kind {
            Kind::Dir(children) => children.iter().map(|&c| (nodes[c].name().to_vec(), c)).collect(),
            _ => Vec::new(),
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

/// A tar number field: octal digits (spaces and NULs around them), or
/// base-256 (GNU, for large sizes) if the first byte has its top bit set.
/// Saturates instead of overflowing (a malformed header).
pub(crate) fn tar_number(f: &[u8]) -> usize {
    if f.first().is_some_and(|&b| b & 0x80 != 0) {
        return f[1..].iter().fold(0usize, |n, &b| n.checked_shl(8).map_or(usize::MAX, |n| n | b as usize));
    }
    f.iter().filter(|&&b| (b'0'..=b'7').contains(&b)).fold(0usize, |n, &b| n.saturating_mul(8).saturating_add((b - b'0') as usize))
}

/// The records of a pax extended header: `"<len> <key>=<value>\n"` each.
pub(crate) fn pax_records(mut data: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    core::iter::from_fn(move || {
        let space = data.iter().position(|&b| b == b' ')?;
        let len: usize = core::str::from_utf8(&data[..space]).ok()?.parse().ok()?;
        if len <= space || len > data.len() {
            return None;
        }
        let record = &data[space + 1..len];
        data = &data[len..];
        let record = record.strip_suffix(b"\n").unwrap_or(record);
        let eq = record.iter().position(|&b| b == b'=')?;
        Some((&record[..eq], &record[eq + 1..]))
    })
}
