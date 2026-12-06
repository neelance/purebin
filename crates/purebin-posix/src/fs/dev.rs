//! [`Dev`]: the device files programs expect in `/dev`: `null` (reads end
//! at once, writes are dropped), `zero` (reads give zeros, writes are
//! dropped), and `random` and `urandom` (reads give the deterministic
//! pseudo-random bytes `getrandom_deterministic` gives, writes are
//! dropped: [`crate::random`]). Mount it: `files.mount("/dev", purebin_posix::fs::Dev::new())`.

use alloc::rc::Rc;
use alloc::vec::Vec;

use purebin_machine::Bytes;
use purebin_machine::syscall::{Ctx, Errno};

use super::{Access, DT_CHR, FileSystem, put_listing};
use crate::fd::{OpenFile, S_IFCHR, S_IFDIR, Stat};
use crate::{fd, random};

/// The device files (see `fs/dev.rs`'s module docs).
pub struct Dev;

/// Its entries: name, node, device number (major << 8 | minor).
const ENTRIES: [(&[u8], usize, u64); 4] = [
    (b"null", 1, 0x103),
    (b"zero", 2, 0x105),
    (b"random", 3, 0x108),
    (b"urandom", 4, 0x109),
];

impl Dev {
    pub fn new() -> &'static Dev {
        &Dev
    }
}

fn stat(node: usize) -> Stat {
    match ENTRIES.iter().find(|e| e.1 == node) {
        Some(&(_, ino, rdev)) => Stat {
            dev: super::DEV_DEV,
            ino: ino as u64 + 1,
            mode: S_IFCHR | 0o666,
            nlink: 1,
            rdev,
            blksize: 4096,
            ..Stat::default()
        },
        None => Stat {
            dev: super::DEV_DEV,
            ino: 1,
            mode: S_IFDIR | 0o755,
            nlink: 2,
            blksize: 4096,
            ..Stat::default()
        },
    }
}

impl FileSystem for Dev {
    fn lookup(&self, path: &[u8]) -> Result<usize, Errno> {
        if path.is_empty() {
            return Ok(0);
        }
        ENTRIES
            .iter()
            .find(|e| e.0 == path)
            .map(|e| e.1)
            .ok_or(Errno::ENOENT)
    }
    fn stat(&self, node: usize) -> Stat {
        stat(node)
    }
    fn open(&'static self, node: usize, _access: Access) -> Result<Rc<dyn OpenFile>, Errno> {
        Ok(Rc::new(DevFile(node)))
    }
    fn contents(&self, _node: usize) -> Option<Bytes> {
        None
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
            2 => {
                buf.fill(0);
                Ok(buf.len())
            }
            _ => {
                random::fill_deterministic(buf);
                Ok(buf.len())
            }
        }
    }
    fn write(&self, _ctx: &mut Ctx<'_>, buf: &[u8], _off: usize) -> Result<usize, Errno> {
        if self.0 == 0 {
            Err(Errno::EISDIR)
        } else {
            Ok(buf.len())
        }
    }
    fn stat(&self) -> Stat {
        stat(self.0)
    }
    fn getdents(&self, out: &mut [u8], pos: usize) -> Result<(usize, usize), Errno> {
        if self.0 != 0 {
            return Err(Errno::ENOTDIR);
        }
        put_listing(out, pos, 1, 1, |i| {
            ENTRIES.get(i).map(|e| (e.1 as u64 + 1, DT_CHR, e.0))
        })
    }
    /// Always ready, as on Linux.
    fn readiness(&self) -> Option<u32> {
        (self.0 != 0).then_some(fd::EPOLLIN | fd::EPOLLOUT)
    }
}
