//! A 9P2000.L client on a virtio-9p device (QEMU's `virtio-9p-device`):
//! the protocol under [`purebin_host::Host`](crate::Host) (reading a
//! host directory) and the cache (writing one). One request at a time,
//! waiting by polling.

use alloc::vec::Vec;

use virtio_drivers::device::virtio_9p::VirtIO9p;
use virtio_drivers::transport::DeviceType;
use virtio_drivers::transport::mmio::MmioTransport;

use purebin_machine::syscall::Errno;

/// Largest message, both ways.
pub(crate) const MSIZE: usize = 64 << 10;
pub(crate) const NOFID: u32 = !0;
pub(crate) const ROOT_FID: u32 = 0;
/// Most names in one `Twalk`.
pub(crate) const MAX_WALK: usize = 16;

pub(crate) const RLERROR: u8 = 7;
pub(crate) const TLOPEN: u8 = 12;
pub(crate) const TLCREATE: u8 = 14;
pub(crate) const TREADLINK: u8 = 22;
pub(crate) const TGETATTR: u8 = 24;
pub(crate) const TREADDIR: u8 = 40;
pub(crate) const TMKDIR: u8 = 72;
pub(crate) const TRENAMEAT: u8 = 74;
pub(crate) const TVERSION: u8 = 100;
pub(crate) const TATTACH: u8 = 104;
pub(crate) const TWALK: u8 = 110;
pub(crate) const TREAD: u8 = 116;
pub(crate) const TWRITE: u8 = 118;
pub(crate) const TCLUNK: u8 = 120;

/// qid types.
pub(crate) const QTDIR: u8 = 0x80;
pub(crate) const QTSYMLINK: u8 = 0x02;

/// A response body being parsed (short reads give zeros).
pub(crate) struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    pub(crate) fn bytes(&mut self, n: usize) -> &'a [u8] {
        let start = self.at.min(self.b.len());
        let end = (start + n).min(self.b.len());
        self.at = end;
        &self.b[start..end]
    }
    pub(crate) fn u8(&mut self) -> u8 {
        self.bytes(1).first().copied().unwrap_or(0)
    }
    pub(crate) fn u16(&mut self) -> u16 {
        self.bytes(2).try_into().map_or(0, u16::from_le_bytes)
    }
    pub(crate) fn u32(&mut self) -> u32 {
        self.bytes(4).try_into().map_or(0, u32::from_le_bytes)
    }
    pub(crate) fn u64(&mut self) -> u64 {
        self.bytes(8).try_into().map_or(0, u64::from_le_bytes)
    }
    pub(crate) fn str(&mut self) -> &'a [u8] {
        let n = self.u16() as usize;
        self.bytes(n)
    }
    /// A qid: (type, path).
    pub(crate) fn qid(&mut self) -> (u8, u64) {
        let typ = self.u8();
        self.u32(); // version
        (typ, self.u64())
    }
}

/// A request's body being built.
pub(crate) struct Msg(Vec<u8>);

impl Msg {
    pub(crate) fn u16(mut self, v: u16) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub(crate) fn u32(mut self, v: u32) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub(crate) fn u64(mut self, v: u64) -> Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    pub(crate) fn str(self, s: &[u8]) -> Self {
        let mut m = self.u16(s.len() as u16);
        m.0.extend_from_slice(s);
        m
    }
}

/// Basic attributes from `Tgetattr`.
pub(crate) struct Attr {
    pub(crate) qid: (u8, u64),
    pub(crate) mode: u32,
    pub(crate) nlink: u64,
    pub(crate) size: u64,
}

/// A directory entry from `Treaddir`.
pub(crate) struct DirEntry {
    pub(crate) name: Vec<u8>,
    pub(crate) ino: u64,
    pub(crate) dtype: u8,
}

/// A 9P2000.L client on one virtio queue, one request at a time.
#[doc(hidden)]
pub struct Client {
    device: VirtIO9p<purebin_machine::virtio::Hal, MmioTransport<'static>>,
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
    pub(crate) fn call(&mut self, typ: u8, body: Msg) -> Result<Reader<'_>, Errno> {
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

    pub(crate) fn new_fid(&mut self) -> u32 {
        self.free_fids.pop().unwrap_or_else(|| {
            self.next_fid += 1;
            self.next_fid
        })
    }

    pub(crate) fn clunk(&mut self, fid: u32) {
        let _ = self.call(TCLUNK, Msg(Vec::new()).u32(fid));
        self.free_fids.push(fid);
    }

    /// A new fid for `path` (normalized, relative to the shared directory).
    /// Doesn't follow symbolic links (`Files::walk` does that).
    pub(crate) fn walk(&mut self, path: &[u8]) -> Result<u32, Errno> {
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

    pub(crate) fn getattr(&mut self, fid: u32) -> Result<Attr, Errno> {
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
    pub(crate) fn lopen(&mut self, fid: u32) -> Result<usize, Errno> {
        let mut r = self.call(TLOPEN, Msg(Vec::new()).u32(fid).u32(0))?; // O_RDONLY
        r.qid();
        let iounit = r.u32() as usize;
        Ok(if iounit == 0 { MSIZE - 24 } else { iounit.min(MSIZE - 24) })
    }

    /// The whole contents of the file at `fid` (opened here).
    pub(crate) fn read_all(&mut self, fid: u32) -> Result<Vec<u8>, Errno> {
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
    pub(crate) fn read_dir(&mut self, fid: u32) -> Result<Vec<DirEntry>, Errno> {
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

    pub(crate) fn readlink(&mut self, fid: u32) -> Result<Vec<u8>, Errno> {
        let mut r = self.call(TREADLINK, Msg(Vec::new()).u32(fid))?;
        Ok(r.str().to_vec())
    }

    /// Runs `f` on a fid for `path`, clunked afterwards.
    pub(crate) fn with<T>(&mut self, path: &[u8], f: impl FnOnce(&mut Client, u32) -> Result<T, Errno>) -> Result<T, Errno> {
        let fid = self.walk(path)?;
        let result = f(self, fid);
        self.clunk(fid);
        result
    }
}


impl Client {
    /// Connects to the shared directory with mount tag `tag` (version
    /// negotiation and attach); `None` if QEMU doesn't share one.
    pub(crate) fn connect(tag: &[u8]) -> Option<Client> {
        // The device whose mount tag (in its configuration) is ours.
        let slot = purebin_machine::virtio::devices(DeviceType::_9P).find(|s| {
            let len = s.config(0) as usize | (s.config(1) as usize) << 8;
            len == tag.len() && (0..len).all(|i| s.config(2 + i) == tag[i])
        })?;
        let mut client = Client {
            device: VirtIO9p::new(slot.transport()).expect("9P: device setup failed"),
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
            panic!("9P: attaching failed: errno {}", e.0);
        }
        Some(client)
    }

    /// Creates file `name` in directory `dir` (relative to the share's
    /// root), fails with `EEXIST` if it's there, writes `data` into it.
    pub(crate) fn write_new(&mut self, dir: &[u8], name: &[u8], data: &[u8]) -> Result<(), Errno> {
        self.with(dir, |c, fid| {
            // Tlcreate turns the directory's fid into the new file's, open.
            const O_WRONLY: u32 = 1;
            const O_CREAT: u32 = 0o100;
            const O_EXCL: u32 = 0o200;
            let mut r = c.call(TLCREATE, Msg(Vec::new()).u32(fid).str(name).u32(O_WRONLY | O_CREAT | O_EXCL).u32(0o644).u32(0))?;
            r.qid();
            let iounit = r.u32() as usize;
            let chunk = if iounit == 0 { MSIZE - 24 } else { iounit.min(MSIZE - 24) };
            let mut at = 0;
            while at < data.len() {
                let part = &data[at..(at + chunk).min(data.len())];
                let mut m = Msg(Vec::new()).u32(fid).u64(at as u64).u32(part.len() as u32);
                m.0.extend_from_slice(part);
                let n = c.call(TWRITE, m)?.u32() as usize;
                if n == 0 {
                    return Err(Errno::EIO);
                }
                at += n;
            }
            Ok(())
        })
    }

    /// Creates directory `name` in `dir`; fine if it's there already.
    pub(crate) fn mkdir(&mut self, dir: &[u8], name: &[u8]) -> Result<(), Errno> {
        match self.with(dir, |c, fid| c.call(TMKDIR, Msg(Vec::new()).u32(fid).str(name).u32(0o755).u32(0)).map(|_| ())) {
            Err(Errno::EEXIST) => Ok(()),
            r => r,
        }
    }

    /// Renames `old` in directory `dir` to `new` (same directory),
    /// replacing what's there.
    pub(crate) fn rename(&mut self, dir: &[u8], old: &[u8], new: &[u8]) -> Result<(), Errno> {
        self.with(dir, |c, fid| c.call(TRENAMEAT, Msg(Vec::new()).u32(fid).str(old).u32(fid).str(new)).map(|_| ()))
    }

    /// True if something is at `path` (a walk, nothing read).
    pub(crate) fn exists(&mut self, path: &[u8]) -> bool {
        self.with(path, |_, _| Ok(())).is_ok()
    }

    /// The whole file at `path` (relative to the share's root).
    #[doc(hidden)]
    pub fn read_file(&mut self, path: &[u8]) -> Result<Vec<u8>, Errno> {
        self.with(path, |c, fid| c.read_all(fid))
    }

    /// The names in directory `path`, without `.` and `..`.
    pub(crate) fn list(&mut self, path: &[u8]) -> Result<Vec<Vec<u8>>, Errno> {
        let entries = self.with(path, |c, fid| c.read_dir(fid))?;
        Ok(entries.into_iter().map(|e| e.name).filter(|n| n != b"." && n != b"..").collect())
    }
}
