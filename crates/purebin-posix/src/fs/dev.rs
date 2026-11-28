//! [`Dev`]: the device files programs expect in `/dev`: `null` (reads end
//! at once, writes are dropped) and `zero` (reads give zeros, writes are
//! dropped). Mount it: `files.mount("/dev", sys::fs::Dev::new())`.

use alloc::rc::Rc;
use alloc::vec::Vec;

use super::{Access, DT_CHR, DT_DIR, FileSystem, put_dirents};
use crate::fd::{OpenFile, S_IFCHR, S_IFDIR, Stat};
use purebin::syscall::{Ctx, Errno};

/// The device files (see the [module docs](self)).
pub struct Dev;

/// Its entries: name, node, device number (major << 8 | minor).
const ENTRIES: [(&[u8], usize, u64); 2] = [(b"null", 1, 0x103), (b"zero", 2, 0x105)];

impl Dev {
    pub fn new() -> &'static Dev {
        &Dev
    }
}

fn stat(node: usize) -> Stat {
    match ENTRIES.iter().find(|e| e.1 == node) {
        Some(&(_, ino, rdev)) => Stat { dev: 5, ino: ino as u64 + 1, mode: S_IFCHR | 0o666, nlink: 1, rdev, blksize: 4096, ..Stat::default() },
        None => Stat { dev: 5, ino: 1, mode: S_IFDIR | 0o755, nlink: 2, blksize: 4096, ..Stat::default() },
    }
}

impl FileSystem for Dev {
    fn kind(&self) -> super::Kind {
        super::Kind::Fixed // the same in every kernel
    }
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        if path.is_empty() {
            return Ok(0);
        }
        ENTRIES.iter().find(|e| e.0 == path).map(|e| e.1).ok_or(Errno::ENOENT)
    }
    fn stat(&self, node: usize) -> Stat {
        stat(node)
    }
    fn open(&'static self, node: usize, _access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        Ok(Rc::new(DevFile(node)))
    }
    fn contents(&self, _node: usize) -> Option<purebin::Bytes> {
        None
    }
    /// `O_TRUNC` on a device does nothing, as on Linux (`> /dev/null`).
    fn truncate(&self, node: usize, _len: usize) -> Result<(), Errno> {
        if node == 0 { Err(Errno::EISDIR) } else { Ok(()) }
    }
    fn children(&self, node: usize) -> Vec<(Vec<u8>, usize)> {
        if node != 0 {
            return Vec::new();
        }
        ENTRIES.iter().map(|e| (e.0.to_vec(), e.1)).collect()
    }
}

/// An open device file (or the directory).
struct DevFile(usize);

impl OpenFile for DevFile {
    fn read(&self, buf: &mut [u8], _off: usize) -> Result<usize, Errno> {
        match self.0 {
            0 => Err(Errno::EISDIR),
            1 => Ok(0),
            _ => {
                buf.fill(0);
                Ok(buf.len())
            }
        }
    }
    fn write(&self, _ctx: &mut Ctx, buf: &[u8], _off: usize) -> Result<usize, Errno> {
        if self.0 == 0 { Err(Errno::EISDIR) } else { Ok(buf.len()) }
    }
    fn stat(&self) -> Stat {
        stat(self.0)
    }
    fn getdents(&self, out: &mut [u8], pos: usize) -> Result<(usize, usize), Errno> {
        if self.0 != 0 {
            return Err(Errno::ENOTDIR);
        }
        put_dirents(out, pos, |i| match i {
            0 => Some((1, DT_DIR, &b"."[..], 1)),
            1 => Some((1, DT_DIR, &b".."[..], 2)),
            _ => ENTRIES.get(i - 2).map(|e| (e.1 as u64 + 1, DT_CHR, e.0, i + 1)),
        })
    }
    /// Always ready, as on Linux.
    fn readiness(&self) -> Option<u32> {
        (self.0 != 0).then_some(crate::fd::EPOLLIN | crate::fd::EPOLLOUT)
    }
}
