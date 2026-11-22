//! Memory: program break and anonymous mappings.
//!
//! Shortcuts:
//! - Anonymous mappings are demand-zero (mapped on first touch); the
//!   program break is mapped eagerly. Memory is never freed: a shrinking `brk` keeps its
//!   pages, and `munmap` can be [`sys::ignore`](crate::sys::ignore)d. Fine for
//!   programs that don't churn through more than the 128 MiB of RAM.
//! - All pages are read/write/execute, so `mprotect` can be ignored too.
//! - No file mappings (yet): `mmap` with a file descriptor fails with `ENODEV`.

use crate::mmu::{self, PAGE_SIZE, align_up};
use crate::args::{FdNum, UserPtr};
use crate::handler;
use crate::syscall::Errno;

/// How far the program break may grow past the end of the image.
pub const BRK_MAX: usize = 64 << 20;
/// Where anonymous mappings without `MAP_FIXED` are placed, growing upwards.
pub const MMAP_BASE: usize = 0x20_0000_0000;

const MAP_FIXED: u32 = 0x10;
const MAP_ANONYMOUS: u32 = 0x20;
const MAP_FIXED_NOREPLACE: u32 = 0x10_0000;

/// Fails with `ENOMEM` unless `len` bytes (plus page tables) fit in free RAM.
fn reserve(len: usize) -> Result<(), Errno> {
    if len.saturating_add(64 << 10) > mmu::free_memory() { Err(Errno::ENOMEM) } else { Ok(()) }
}

handler! {
    /// `brk(addr)`: returns the new break, or the current one if `addr` is 0
    /// or not allowed.
    pub fn brk(ctx, addr: usize) -> SysResult {
        let p = ctx.process();
        let (start, current) = (p.image_end, p.brk);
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
}

handler! {
    /// `mmap(addr, len, prot, flags, fd, offset)` for anonymous memory only.
    /// Pages are demand-zero: mapped when first touched, so reserving a large
    /// range (Go reserves hundreds of MiB with `PROT_NONE`) costs no RAM.
    /// Mappings that aren't `PROT_NONE` fail with `ENOMEM` if they are larger
    /// than the free RAM. Shortcuts: the address hint is ignored without
    /// `MAP_FIXED`; `PROT_NONE` pages are accessible like any other.
    pub fn mmap_anonymous(ctx, addr: usize, len: usize, prot: u32, flags: u32, fd: FdNum) -> SysResult {
        if flags & MAP_ANONYMOUS == 0 {
            return Err(ctx.unsupported(Errno::ENODEV, format_args!("file mappings (fd {}) are not supported", fd.0)));
        }
        if len == 0 {
            return Err(Errno::EINVAL);
        }
        let len = align_up(len, PAGE_SIZE);
        if prot != 0 {
            reserve(len)?;
        }
        if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0 {
            if addr % PAGE_SIZE != 0 {
                return Err(Errno::EINVAL);
            }
            if !mmu::reserve_lazy(addr, addr + len) {
                return Err(Errno::ENOMEM);
            }
            // The range may have held data before; a new mapping starts zeroed.
            // Pages not touched yet are zero anyway.
            let mut page = addr;
            while page < addr + len {
                if mmu::is_user_mapped(page) {
                    UserPtr::<u8>::new(page as u64).bytes_mut(ctx, PAGE_SIZE)?.fill(0);
                }
                page += PAGE_SIZE;
            }
            return Ok(addr as u64);
        }
        let p = ctx.process();
        let addr = p.mmap_next;
        p.mmap_next += len;
        if !mmu::reserve_lazy(addr, addr + len) {
            return Err(Errno::ENOMEM);
        }
        Ok(addr as u64)
    }
}

handler! {
    /// `mremap(old, old_len, new_len, flags, new_addr)`: shrinking keeps the
    /// address; growing with `MREMAP_MAYMOVE` maps a fresh region and copies
    /// the old contents there (realloc of a large block does this). Shortcut:
    /// the old region stays mapped (memory is never freed). Growing without
    /// `MAYMOVE` fails with `ENOMEM`, which libc handles; `MREMAP_FIXED` is
    /// UNSUPPORTED.
    pub fn mremap_copy(ctx, old: usize, old_len: usize, new_len: usize, flags: u32) -> SysResult {
        const MREMAP_MAYMOVE: u32 = 1;
        const MREMAP_FIXED: u32 = 2;
        if flags & MREMAP_FIXED != 0 {
            return Err(ctx.unsupported(Errno::EINVAL, format_args!("MREMAP_FIXED")));
        }
        if old % PAGE_SIZE != 0 || new_len == 0 {
            return Err(Errno::EINVAL);
        }
        if align_up(new_len, PAGE_SIZE) <= align_up(old_len, PAGE_SIZE) {
            return Ok(old as u64);
        }
        if flags & MREMAP_MAYMOVE == 0 {
            return Err(Errno::ENOMEM);
        }
        let len = align_up(new_len, PAGE_SIZE);
        reserve(len)?;
        let p = ctx.process();
        let new = p.mmap_next;
        p.mmap_next += len;
        if !mmu::reserve_lazy(new, new + len) {
            return Err(Errno::ENOMEM);
        }
        let from = UserPtr::<u8>::new(old as u64).bytes(ctx, old_len)?;
        UserPtr::<u8>::new(new as u64).bytes_mut(ctx, old_len)?.copy_from_slice(from);
        Ok(new as u64)
    }
}
