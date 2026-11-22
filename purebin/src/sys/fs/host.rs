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
use virtio_drivers::device::virtio_9p::VirtIO9p;
use virtio_drivers::transport::mmio::MmioTransport;
use virtio_drivers::transport::DeviceType;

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

/// Largest message, both ways.
const MSIZE: usize = 64 << 10;
const NOFID: u32 = !0;
const ROOT_FID: u32 = 0;
/// Most names in one `Twalk`.
const MAX_WALK: usize = 16;

const RLERROR: u8 = 7;
const TLOPEN: u8 = 12;
const TREADLINK: u8 = 22;
const TGETATTR: u8 = 24;
const TREADDIR: u8 = 40;
const TVERSION: u8 = 100;
const TATTACH: u8 = 104;
const TWALK: u8 = 110;
const TREAD: u8 = 116;
const TCLUNK: u8 = 120;

/// qid types.
const QTDIR: u8 = 0x80;
const QTSYMLINK: u8 = 0x02;

/// A response body being parsed (short reads give zeros).
struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> &'a [u8] {
        let start = self.at.min(self.b.len());
        let end = (start + n).min(self.b.len());
        self.at = end;
        &self.b[start..end]
    }
    fn u8(&mut self) -> u8 {
        self.bytes(1).first().copied().unwrap_or(0)
    }
    fn u16(&mut self) -> u16 {
        self.bytes(2).try_into().map_or(0, u16::from_le_bytes)
    }
    fn u32(&mut self) -> u32 {
        self.bytes(4).try_into().map_or(0, u32::from_le_bytes)
    }
    fn u64(&mut self) -> u64 {
        self.bytes(8).try_into().map_or(0, u64::from_le_bytes)
    }
    fn str(&mut self) -> &'a [u8] {
        let n = self.u16() as usize;
        self.bytes(n)
    }
    /// A qid: (type, path).
    fn qid(&mut self) -> (u8, u64) {
        let typ = self.u8();
        self.u32(); // version
        (typ, self.u64())
    }
}

/// A request's body being built.
struct Msg(Vec<u8>);

impl Msg {
    fn u16(mut self, v: u16) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(mut self, v: u64) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn str(self, s: &[u8]) -> Self {
        let mut m = self.u16(s.len() as u16);
        m.0.extend_from_slice(s);
        m
    }
}

/// Basic attributes from `Tgetattr`.
struct Attr {
    qid: (u8, u64),
    mode: u32,
    nlink: u64,
    size: u64,
}

/// A directory entry from `Treaddir`.
struct DirEntry {
    name: Vec<u8>,
    ino: u64,
    dtype: u8,
}

/// A 9P2000.L client on one virtio queue, one request at a time.
struct Client {
    device: VirtIO9p<crate::virtio::Hal, MmioTransport<'static>>,
    /// The request being sent (header and body), reused.
    out: Vec<u8>,
    /// The response buffer, `MSIZE` bytes.
    inp: Vec<u8>,
    free_fids: Vec<u32>,
    next_fid: u32,
}

impl Client {
    /// Sends request `typ` with `body`; the response body, or the host's
    /// error number.
    fn call(&mut self, typ: u8, body: Msg) -> Result<Reader<'_>, Errno> {
        self.out.clear();
        self.out.extend_from_slice(&((7 + body.0.len()) as u32).to_le_bytes());
        self.out.push(typ);
        self.out.extend_from_slice(&1u16.to_le_bytes()); // tag
        self.out.extend_from_slice(&body.0);
        let n = self.device.request(&self.out, &mut self.inp).map_err(|_| Errno::EIO)? as usize;
        let n = n.min(MSIZE);
        let size = u32::from_le_bytes(self.inp[..4].try_into().unwrap()) as usize;
        let mut r = Reader { b: &self.inp[..size.min(n)], at: 0 };
        r.u32(); // size
        let rtyp = r.u8();
        r.u16(); // tag
        if rtyp == RLERROR {
            return Err(Errno(r.u32()));
        }
        if rtyp != typ + 1 {
            return Err(Errno::EIO);
        }
        Ok(r)
    }

    fn new_fid(&mut self) -> u32 {
        self.free_fids.pop().unwrap_or_else(|| {
            self.next_fid += 1;
            self.next_fid
        })
    }

    fn clunk(&mut self, fid: u32) {
        let _ = self.call(TCLUNK, Msg(Vec::new()).u32(fid));
        self.free_fids.push(fid);
    }

    /// A new fid for `path` (normalized, relative to the shared directory).
    /// Doesn't follow symbolic links (`Files::walk` does that).
    fn walk(&mut self, path: &[u8]) -> Result<u32, Errno> {
        let names: Vec<&[u8]> = path.split(|&b| b == b'/').filter(|s| !s.is_empty()).collect();
        let fid = self.new_fid();
        let mut from = ROOT_FID;
        let mut chunks = names.chunks(MAX_WALK).peekable();
        if chunks.peek().is_none() {
            // The root itself: a clone.
            if let Err(e) = self.call(TWALK, Msg(Vec::new()).u32(ROOT_FID).u32(fid).u16(0)) {
                self.free_fids.push(fid);
                return Err(e);
            }
            return Ok(fid);
        }
        for chunk in chunks {
            let mut m = Msg(Vec::new()).u32(from).u32(fid).u16(chunk.len() as u16);
            for name in chunk {
                m = m.str(name);
            }
            let result = self.call(TWALK, m).map(|mut r| {
                let n = r.u16() as usize;
                let mut last = (QTDIR, 0);
                for _ in 0..n {
                    last = r.qid();
                }
                (n, last)
            });
            let failed = match result {
                Ok((n, _)) if n == chunk.len() => None,
                // Part of the way: the name after the last one walked is
                // missing, or that one isn't a directory.
                Ok((_, (typ, _))) => Some(if typ & QTDIR != 0 || typ & QTSYMLINK != 0 { Errno::ENOENT } else { Errno::ENOTDIR }),
                Err(e) => Some(e),
            };
            if let Some(e) = failed {
                if from == fid {
                    self.clunk(fid); // walked by an earlier chunk
                } else {
                    self.free_fids.push(fid);
                }
                return Err(e);
            }
            from = fid;
        }
        Ok(fid)
    }

    fn getattr(&mut self, fid: u32) -> Result<Attr, Errno> {
        let mut r = self.call(TGETATTR, Msg(Vec::new()).u32(fid).u64(0x7ff))?; // P9_GETATTR_BASIC
        r.u64(); // valid
        let qid = r.qid();
        let mode = r.u32();
        r.u32(); // uid
        r.u32(); // gid
        let nlink = r.u64();
        r.u64(); // rdev
        let size = r.u64();
        Ok(Attr { qid, mode, nlink, size })
    }

    /// Opens `fid` for reading; returns the largest read worth asking for.
    fn lopen(&mut self, fid: u32) -> Result<usize, Errno> {
        let mut r = self.call(TLOPEN, Msg(Vec::new()).u32(fid).u32(0))?; // O_RDONLY
        r.qid();
        let iounit = r.u32() as usize;
        Ok(if iounit == 0 { MSIZE - 24 } else { iounit.min(MSIZE - 24) })
    }

    /// The whole contents of the file at `fid` (opened here).
    fn read_all(&mut self, fid: u32) -> Result<Vec<u8>, Errno> {
        let count = self.lopen(fid)?;
        let mut data = Vec::new();
        loop {
            let mut r = self.call(TREAD, Msg(Vec::new()).u32(fid).u64(data.len() as u64).u32(count as u32))?;
            let n = r.u32() as usize;
            let chunk = r.bytes(n);
            data.extend_from_slice(chunk);
            if chunk.is_empty() {
                return Ok(data);
            }
        }
    }

    /// The entries of the directory at `fid` (opened here), `.` and `..`
    /// included, in the host's order.
    fn read_dir(&mut self, fid: u32) -> Result<Vec<DirEntry>, Errno> {
        let count = self.lopen(fid)?;
        let mut entries = Vec::new();
        let mut offset = 0;
        loop {
            let mut r = self.call(TREADDIR, Msg(Vec::new()).u32(fid).u64(offset).u32(count as u32))?;
            let n = r.u32() as usize;
            if n == 0 {
                return Ok(entries);
            }
            let mut e = Reader { b: r.bytes(n), at: 0 };
            while e.at < e.b.len() {
                let (_, ino) = e.qid();
                offset = e.u64();
                let dtype = e.u8();
                let name = e.str().to_vec();
                entries.push(DirEntry { name, ino, dtype });
            }
        }
    }

    fn readlink(&mut self, fid: u32) -> Result<Vec<u8>, Errno> {
        let mut r = self.call(TREADLINK, Msg(Vec::new()).u32(fid))?;
        Ok(r.str().to_vec())
    }

    /// Runs `f` on a fid for `path`, clunked afterwards.
    fn with<T>(&mut self, path: &[u8], f: impl FnOnce(&mut Client, u32) -> Result<T, Errno>) -> Result<T, Errno> {
        let fid = self.walk(path)?;
        let result = f(self, fid);
        self.clunk(fid);
        result
    }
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
        let tag = dir.tag();
        // The device whose mount tag (in its configuration) is ours.
        let slot = crate::virtio::devices(DeviceType::_9P)
            .find(|s| {
                let len = s.config(0) as usize | (s.config(1) as usize) << 8;
                len == tag.len() && (0..len).all(|i| s.config(2 + i) == tag[i])
            })
            .unwrap_or_else(|| panic!("host directory {} is not shared (run the kernel with xtask)", dir.path()));
        let transport = slot.transport();
        let mut client = Client {
            device: VirtIO9p::new(transport).expect("9P: device setup failed"),
            out: Vec::with_capacity(MSIZE),
            inp: alloc::vec![0; MSIZE],
            free_fids: Vec::new(),
            next_fid: ROOT_FID,
        };
        let version = client.call(TVERSION, Msg(Vec::new()).u32(MSIZE as u32).str(b"9P2000.L")).map(|mut r| {
            r.u32();
            r.str() == b"9P2000.L"
        });
        assert!(version == Ok(true), "9P: the host doesn't speak 9P2000.L");
        let attach = Msg(Vec::new()).u32(ROOT_FID).u32(NOFID).str(b"").str(b"").u32(0);
        if let Err(e) = client.call(TATTACH, attach) {
            panic!("9P: attaching {} failed: errno {}", dir.path(), e.0);
        }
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
