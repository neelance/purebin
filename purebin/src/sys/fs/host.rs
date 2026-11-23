//! [`Host`]: a directory on the host machine, read live over 9P
//! (9P2000.L on a virtio-mmio transport: QEMU's `virtio-9p-device` with
//! its `local` backend, read-only). The transport is `virtio-drivers`'
//! `VirtIO9p`; the 9P2000.L client is here.
//!
//! ```ignore
//! let app = sys::fs::Host::new(purebin::host_dir!("../../../example/app"));
//! files.mount("/app", app);
//! ```
//!
//! [`host_dir!`](crate::host_dir) declares the directory in the harness:
//! its path (relative to the current file) goes into a section of the
//! kernel image (`.purebin_host_dirs`), and xtask reads it from there to
//! share the directory with QEMU. Nothing else decides what a kernel sees
//! of the host.
//!
//! Nothing is cached: every lookup, stat, open and listing asks the host,
//! so a program sees edits made while it runs. Opening a file reads all of
//! it into kernel RAM (a snapshot its descriptor reads from); opening a
//! directory reads its whole listing.
//!
//! Deterministic projections of host metadata: owner and group are root,
//! all times are 2026-01-01 (as on the other file systems: a program
//! should depend on contents, not on when they were written), listings are
//! sorted by name, links have mode 0777 (as on Linux). Other modes, sizes
//! and inode numbers are the host's.
//!
//! Shortcuts: read-only (writes fail with `EROFS`); requests are
//! synchronous (the CPU waits for the host, no other thread runs); files
//! can't be `mmap`ped in place (they're copied, like any non-embedded file).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};

use super::{Access, FileSystem};
use crate::sys::fd::{OpenFile, S_IFDIR, S_IFLNK, Stat, copy_at, seek_to};
use crate::syscall::{Ctx, Errno};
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
        let (f, p) = (file.as_bytes(), path.as_bytes());
        assert!(f.len() < 256 && !p.is_empty() && p.len() < 256, "host_dir!: path must be 1 to 255 bytes");
        let mut rec = HostDir { file: [0; 256], path: [0; 256], tag: [0; 32] };
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a
        let mut i = 0;
        while i < f.len() {
            rec.file[i] = f[i];
            hash = (hash ^ f[i] as u64).wrapping_mul(0x0000_0100_0000_01b3);
            i += 1;
        }
        hash = (hash ^ 0).wrapping_mul(0x0000_0100_0000_01b3);
        i = 0;
        while i < p.len() {
            rec.path[i] = p[i];
            hash = (hash ^ p[i] as u64).wrapping_mul(0x0000_0100_0000_01b3);
            i += 1;
        }
        // "pb" and 16 hex digits.
        rec.tag[0] = b'p';
        rec.tag[1] = b'b';
        let mut d = 0;
        while d < 16 {
            let nibble = ((hash >> (60 - 4 * d)) & 0xf) as u8;
            rec.tag[2 + d] = if nibble < 10 { b'0' + nibble } else { b'a' + nibble - 10 };
            d += 1;
        }
        rec
    }

    fn tag(&self) -> &[u8] {
        &self.tag[..self.tag.iter().position(|&b| b == 0).unwrap_or(32)]
    }

    fn path(&self) -> &str {
        let len = self.path.iter().position(|&b| b == 0).unwrap_or(256);
        core::str::from_utf8(&self.path[..len]).unwrap_or("?")
    }
}

/// Declares a host directory for [`sys::fs::Host`](crate::sys::fs::Host):
/// `host_dir!("../share")`, relative to the current file (as for
/// `include_bytes!`). xtask shares it with QEMU (read-only).
#[macro_export]
macro_rules! host_dir {
    ($path:literal) => {{
        #[used]
        #[unsafe(link_section = ".purebin_host_dirs")]
        static RECORD: $crate::sys::fs::HostDir = $crate::sys::fs::HostDir::new(file!(), $path);
        &RECORD
    }};
}

/// A host directory (see the [module docs](self)).
pub struct Host {
    client: RefCell<Client>,
    /// Each node's path (normalized), numbered in the order first looked up.
    nodes: RefCell<Vec<Vec<u8>>>,
    by_path: RefCell<BTreeMap<Vec<u8>, usize>>,
    /// Link targets handed out (`readlink` returns `'static` bytes), kept
    /// so asking again for an unchanged link doesn't use more memory.
    links: RefCell<BTreeMap<usize, &'static [u8]>>,
    dev: u64,
}

impl Host {
    /// Connects to the host directory `dir` (declared with
    /// [`host_dir!`](crate::host_dir)). Panics if QEMU doesn't share it,
    /// e.g. the kernel wasn't started by xtask.
    pub fn new(dir: &'static HostDir) -> &'static Host {
        let client = crate::p9::Client::connect(dir.tag())
            .unwrap_or_else(|| panic!("host directory {} is not shared (run the kernel with xtask)", dir.path()));
        let mut by_path = BTreeMap::new();
        by_path.insert(Vec::new(), 0);
        Box::leak(Box::new(Host {
            client: RefCell::new(client),
            nodes: RefCell::new(alloc::vec![Vec::new()]),
            by_path: RefCell::new(by_path),
            links: RefCell::new(BTreeMap::new()),
            dev: super::next_dev(),
        }))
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
        let t = crate::sys::time::BOOT_EPOCH as i64;
        Stat {
            dev: self.dev,
            ino: a.qid.1,
            // Links are 0777 on Linux whatever the host says (0755 on macOS).
            mode: if a.mode & 0o170000 == S_IFLNK { S_IFLNK | 0o777 } else { a.mode },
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
            if attr.mode & 0o170000 == S_IFDIR {
                return Ok((attr, None));
            }
            Ok((attr, Some(c.read_all(fid)?)))
        })?;
        let stat = self.stat_attr(&attr);
        let contents = match data {
            Some(d) => Contents::File(d),
            None => Contents::Dir(self.list(node)?),
        };
        Ok(Rc::new(HostFile { fs: self, node, stat, contents, pos: Cell::new(0) }))
    }

    fn contents(&self, _node: usize) -> Option<&'static [u8]> {
        None
    }

    fn read_only(&self) -> bool {
        true
    }

    fn readlink(&self, node: usize) -> Option<&'static [u8]> {
        let path = self.path(node);
        let target = self.client.borrow_mut().with(&path, |c, fid| c.readlink(fid)).ok()?;
        let mut links = self.links.borrow_mut();
        match links.get(&node) {
            Some(&old) if old == target.as_slice() => Some(old),
            _ => {
                let leaked: &'static [u8] = Box::leak(target.into_boxed_slice());
                links.insert(node, leaked);
                Some(leaked)
            }
        }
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
    /// Offset; for a directory, the position in its listing.
    pos: Cell<usize>,
}

impl OpenFile for HostFile {
    fn read(&self, _ctx: &mut Ctx, buf: &mut [u8]) -> Result<usize, Errno> {
        let n = self.read_at(buf, self.pos.get())?;
        self.pos.set(self.pos.get() + n);
        Ok(n)
    }

    fn read_at(&self, buf: &mut [u8], off: usize) -> Result<usize, Errno> {
        match &self.contents {
            Contents::File(d) => Ok(copy_at(d, off, buf)),
            Contents::Dir(_) => Err(Errno::EISDIR),
        }
    }

    fn seek(&self, off: i64, whence: u32) -> Result<u64, Errno> {
        let len = match &self.contents {
            Contents::File(d) => d.len(),
            Contents::Dir(_) => 0,
        };
        let new = seek_to(self.pos.get(), len, off, whence)?;
        self.pos.set(new);
        Ok(new as u64)
    }

    fn stat(&self) -> Stat {
        self.stat
    }

    fn status_flags(&self) -> u32 {
        0 // O_RDONLY
    }

    fn getdents(&self, _ctx: &mut Ctx, out: &mut [u8]) -> Result<usize, Errno> {
        let Contents::Dir(entries) = &self.contents else { return Err(Errno::ENOTDIR) };
        let (mut pos, mut n) = (self.pos.get(), 0);
        while let Some(e) = entries.get(pos) {
            let Some(end) = super::put_dirent(out, n, e.ino, pos as u64 + 1, e.dtype, &e.name) else {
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
        Some(self.fs.path(self.node))
    }
}
