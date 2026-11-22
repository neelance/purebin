//! Memory: program break and anonymous mappings.
//!
//! Shortcuts:
//! - All program memory except the loaded image is demand-zero: anonymous
//!   mappings, the program break and the stack get a page of RAM when it is
//!   first touched. Running out of RAM then shows up as a fault report at
//!   that access, not as `ENOMEM` from the call (Linux overcommits similarly).
//! - Memory is never freed: a shrinking `brk` keeps its pages (zeroed, as
//!   Linux would give fresh ones when it grows again), and `munmap` can be
//!   [`sys::ignore`](crate::sys::ignore)d. Fine for
//!   programs that don't churn through more than the 128 MiB of RAM.
//! - All pages are read/write/execute, so `mprotect` can be ignored too.
//! - File mappings are copies: `mmap` of a file copies its bytes into fresh
//!   memory (what a private mapping looks like until someone writes the
//!   file). Enough for the dynamic loader mapping shared libraries; shared
//!   writable mappings are UNSUPPORTED.

use crate::mmu::{self, PAGE_SIZE, align_up};
use crate::args::{FdNum, UserPtr};
use crate::fs::Fd;
use crate::handler;
use crate::syscall::Errno;

/// How far the program break may grow past the end of the image.
pub const BRK_MAX: usize = 64 << 20;
/// Where anonymous mappings without `MAP_FIXED` are placed, growing upwards.
pub const MMAP_BASE: usize = 0x20_0000_0000;

const MAP_FIXED: u32 = 0x10;
const MAP_ANONYMOUS: u32 = 0x20;
const MAP_FIXED_NOREPLACE: u32 = 0x10_0000;

/// Address space kept free below the stack: anonymous mappings never come
/// closer to it than this.
pub const STACK_GAP: usize = 256 << 20;

/// Picks the address for a new anonymous mapping of `len` bytes (page-aligned)
/// and reserves it as demand-zero memory. `ENOMEM` if it would come within
/// [`STACK_GAP`] of the stack.
fn alloc_range(ctx: &mut crate::Ctx, len: usize) -> Result<usize, Errno> {
    let p = ctx.process();
    let addr = p.mmap_next;
    let end = addr.checked_add(len).ok_or(Errno::ENOMEM)?;
    if end > p.stack_bottom.saturating_sub(STACK_GAP) || !mmu::reserve_lazy(addr, end) {
        return Err(Errno::ENOMEM);
    }
    p.mmap_next = end;
    Ok(addr)
}

/// Fails with `ENOMEM` unless `len` bytes (plus page tables) fit in free RAM.
fn reserve(len: usize) -> Result<(), Errno> {
    if len.saturating_add(64 << 10) > mmu::free_memory() { Err(Errno::ENOMEM) } else { Ok(()) }
}

handler! {
    /// `brk(addr)`: returns the new break, or the current one if `addr` is 0
    /// or not allowed. The break may grow up to [`BRK_MAX`] past the image;
    /// that whole range is demand-zero memory from the start.
    pub fn brk(ctx, addr: usize) -> SysResult {
        let p = ctx.process();
        let (start, current) = (p.image_end, p.brk);
        if addr < start || addr > start + BRK_MAX {
            return Ok(current as u64);
        }
        if addr < current {
            // Shrinking: Linux unmaps the whole pages past the new break, so
            // growing again gives zeroed pages. We keep the pages (memory is
            // never freed) but zero the ones that were touched.
            let mut page = align_up(addr, PAGE_SIZE);
            while page < current {
                if mmu::is_user_mapped(page) {
                    unsafe { core::ptr::write_bytes(page as *mut u8, 0, PAGE_SIZE) };
                }
                page += PAGE_SIZE;
            }
        }
        ctx.process().brk = addr;
        Ok(addr as u64)
    }
}

handler! {
    /// `mmap(addr, len, prot, flags, fd, offset)`: anonymous memory, or a
    /// copy of a file's bytes.
    ///
    /// Pages are demand-zero: mapped when first touched, so reserving a large
    /// range (Go reserves hundreds of MiB with `PROT_NONE`) costs no RAM.
    /// Mappings that aren't `PROT_NONE` fail with `ENOMEM` if they are larger
    /// than the free RAM. `MAP_FIXED` replaces what was there (zeroed);
    /// `MAP_FIXED_NOREPLACE` fails with `EEXIST` instead. Mappings stay
    /// [`STACK_GAP`] below the stack. Shortcuts: the address hint is ignored
    /// without `MAP_FIXED`; `PROT_NONE` pages are accessible like any other.
    ///
    /// A file mapping copies the file's bytes from `offset` into the new
    /// memory (the rest of the last page stays zero, as on Linux), so later
    /// writes to the file don't show up in the mapping, nor the other way
    /// round. That is exactly a private mapping (`MAP_PRIVATE`); `MAP_SHARED`
    /// is accepted read-only and UNSUPPORTED with `PROT_WRITE`.
    pub fn mmap(ctx, addr: usize, len: usize, prot: u32, flags: u32, fd: FdNum, offset: u64) -> SysResult {
        const MAP_SHARED: u32 = 0x01;
        const PROT_WRITE: u32 = 0x2;
        if len == 0 {
            return Err(Errno::EINVAL);
        }
        // The file's bytes to copy in, and its index, if this is a file mapping.
        let file_bytes: Option<(&'static [u8], usize)> = if flags & MAP_ANONYMOUS != 0 {
            None
        } else {
            let file = match *ctx.fs().get(fd.raw())? {
                Fd::File { access, .. } if !access.read => return Err(Errno::EACCES),
                Fd::File { file, .. } => file,
                _ => return Err(Errno::ENODEV),
            };
            if ctx.fs().file(file).is_dir() {
                return Err(Errno::ENODEV);
            }
            if offset as usize % PAGE_SIZE != 0 {
                return Err(Errno::EINVAL);
            }
            if flags & MAP_SHARED != 0 && prot & PROT_WRITE != 0 {
                return Err(ctx.unsupported(Errno::ENODEV, format_args!("shared writable file mapping (fd {})", fd.0)));
            }
            let data = ctx.fs().file(file).data();
            Some((data.get(offset as usize..).unwrap_or(&[]), file))
        };
        let len = len.checked_add(PAGE_SIZE - 1).ok_or(Errno::ENOMEM)? & !(PAGE_SIZE - 1);
        if prot != 0 {
            reserve(len)?;
        }
        let addr = if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) != 0 {
            let end = addr.checked_add(len).ok_or(Errno::ENOMEM)?;
            if addr % PAGE_SIZE != 0 {
                return Err(Errno::EINVAL);
            }
            // MAP_FIXED_NOREPLACE: fail instead of replacing what's there.
            if flags & MAP_FIXED == 0 && (addr..end).step_by(PAGE_SIZE).any(|a| mmu::is_lazy(a) || mmu::is_user_mapped(a)) {
                return Err(Errno::EEXIST);
            }
            if !mmu::reserve_lazy(addr, end) {
                return Err(Errno::ENOMEM);
            }
            // The range may have held data before; a new mapping starts zeroed.
            // Pages not touched yet are zero anyway.
            let mut page = addr;
            while page < end {
                if mmu::is_user_mapped(page) {
                    UserPtr::<u8>::new(page as u64).bytes_mut(ctx, PAGE_SIZE)?.fill(0);
                }
                page += PAGE_SIZE;
            }
            addr
        } else {
            alloc_range(ctx, len)?
        };
        if let Some((data, file)) = file_bytes {
            const PROT_EXEC: u32 = 0x4;
            let n = data.len().min(len);
            UserPtr::<u8>::new(addr as u64).bytes_mut(ctx, n)?.copy_from_slice(&data[..n]);
            // The mapping may hold code (shared libraries).
            mmu::sync_icache(addr, addr + n);
            if prot & PROT_EXEC != 0 {
                let path = ctx.fs().file(file).path();
                crate::process::add_module(path, addr - offset as usize, addr, addr + len);
            }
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
        let len = new_len.checked_add(PAGE_SIZE - 1).ok_or(Errno::ENOMEM)? & !(PAGE_SIZE - 1);
        reserve(len)?;
        let new = alloc_range(ctx, len)?;
        let from = UserPtr::<u8>::new(old as u64).bytes(ctx, old_len)?;
        UserPtr::<u8>::new(new as u64).bytes_mut(ctx, old_len)?.copy_from_slice(from);
        Ok(new as u64)
    }
}
