//! Memory: program break and anonymous mappings.
//!
//! Shortcuts:
//! - Memory is mapped eagerly and never freed: `munmap` does nothing and a
//!   shrinking `brk` keeps its pages. Fine for programs that don't churn
//!   through more than the 128 MiB of RAM.
//! - All pages are read/write/execute, so `mprotect` does nothing.
//! - No file mappings (yet): `mmap` with a file descriptor fails with `ENODEV`.

use crate::mmu::{self, PAGE_SIZE, align_up};
use crate::nr;
use crate::syscall::{Ctx, Errno, SysResult, Syscall};

/// How far the program break may grow past the end of the image.
pub const BRK_MAX: usize = 64 << 20;
/// Where anonymous mappings without `MAP_FIXED` are placed, growing upwards.
pub const MMAP_BASE: usize = 0x20_0000_0000;

const MAP_FIXED: u64 = 0x10;
const MAP_ANONYMOUS: u64 = 0x20;
const MAP_FIXED_NOREPLACE: u64 = 0x10_0000;

/// Fails with `ENOMEM` unless `len` bytes (plus page tables) fit in free RAM.
fn reserve(len: usize) -> Result<(), Errno> {
    if len.saturating_add(64 << 10) > mmu::free_memory() { Err(Errno::ENOMEM) } else { Ok(()) }
}

/// `brk(addr)`: returns the new break, or the current one if `addr` is 0 or not allowed.
pub const BRK: Syscall = Syscall { nr: nr::BRK, handler: brk };

fn brk(ctx: &mut Ctx, [addr, ..]: [u64; 6]) -> SysResult {
    let p = ctx.process();
    let (start, current) = (p.image_end, p.brk);
    let addr = addr as usize;
    if addr < start || addr > start + BRK_MAX {
        return Ok(current as u64);
    }
    if addr > current {
        let grow_from = align_up(current, PAGE_SIZE);
        if reserve(addr.saturating_sub(grow_from)).is_err() {
            return Ok(current as u64);
        }
        mmu::map_user_range(grow_from, addr);
    }
    ctx.process().brk = addr;
    Ok(addr as u64)
}

/// `mmap(addr, len, prot, flags, fd, offset)` for anonymous memory only.
pub const MMAP: Syscall = Syscall { nr: nr::MMAP, handler: mmap };

fn mmap(ctx: &mut Ctx, [addr, len, _prot, flags, _fd, _off]: [u64; 6]) -> SysResult {
    if flags & MAP_ANONYMOUS == 0 {
        return Err(Errno::ENODEV);
    }
    if len == 0 {
        return Err(Errno::EINVAL);
    }
    let len = align_up(len as usize, PAGE_SIZE);
    reserve(len)?;
    if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0 {
        let addr = addr as usize;
        if addr % PAGE_SIZE != 0 {
            return Err(Errno::EINVAL);
        }
        mmu::map_user_range(addr, addr + len);
        // The range may have held data before; a new mapping starts zeroed.
        ctx.user_bytes_mut(addr as u64, len as u64)?.fill(0);
        return Ok(addr as u64);
    }
    let p = ctx.process();
    let addr = p.mmap_next;
    p.mmap_next += len;
    mmu::map_user_range(addr, addr + len);
    Ok(addr as u64)
}

/// `munmap(addr, len)`. Shortcut: does nothing (memory is never freed).
pub const MUNMAP: Syscall = Syscall { nr: nr::MUNMAP, handler: |_, _| Ok(0) };

/// `mprotect(addr, len, prot)`. Shortcut: does nothing (all pages are RWX).
pub const MPROTECT: Syscall = Syscall { nr: nr::MPROTECT, handler: |_, _| Ok(0) };

/// `madvise(addr, len, advice)`. Shortcut: advice is ignored.
pub const MADVISE: Syscall = Syscall { nr: nr::MADVISE, handler: |_, _| Ok(0) };
