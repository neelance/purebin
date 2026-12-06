//! Memory: program break and anonymous mappings.
//!
//! Shortcuts:
//! - All program memory except the loaded image is demand-zero: anonymous
//!   mappings, the program break and the stack get a page of RAM when it is
//!   first touched. Running out of RAM then shows up as a fault report at
//!   that access, not as `ENOMEM` from the call (Linux overcommits similarly).
//! - Address space is never reused: [`munmap`] frees the RAM of the
//!   pages, but the addresses stay reserved (demand-zero). A shrinking
//!   `brk` keeps its pages (zeroed, as Linux would give fresh ones when it
//!   grows again).
//! - All pages are read/write/execute, so `mprotect` can be ignored too.
//! - [`mmap`] is anonymous memory only; mapping a file needs a descriptor
//!   table: `fds.mmap()` ([`purebin_posix::fd`](crate::fd)), which copies the
//!   file's bytes into memory from [`map_anonymous`].

use purebin_machine::args::{FdNum, UserPtr};
use purebin_machine::handler;
use purebin_machine::mmu::{self, PAGE_SIZE, align_up};
use purebin_machine::syscall::Errno;

/// Registers on `p` the memory malloc asks for: `brk`, anonymous `mmap`,
/// `munmap` (its own address space: nothing beyond the process). See
/// [`process::startup`](crate::process::startup); for a program that maps
/// files too, [`fd::heap`](crate::fd::heap).
pub fn heap(p: &purebin_machine::Process) {
    purebin_machine::syscalls!(p, {
        BRK    => brk,
        MMAP   => mmap,
        MUNMAP => munmap,
    });
}

const MAP_FIXED: u32 = 0x10;
pub const MAP_ANONYMOUS: u32 = 0x20;
const MAP_FIXED_NOREPLACE: u32 = 0x10_0000;

/// Address space kept free below the stack: anonymous mappings never come
/// closer to it than this.
pub const STACK_GAP: usize = 256 << 20;

/// Picks the address for a new anonymous mapping of `len` bytes (page-aligned)
/// and reserves it as demand-zero memory. `ENOMEM` if it would come within
/// [`STACK_GAP`] of the stack.
fn alloc_range(ctx: &mut purebin_machine::Ctx<'_>, len: usize) -> Result<usize, Errno> {
    let mut p = ctx.process();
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
    if len.saturating_add(64 << 10) > mmu::free_memory() {
        Err(Errno::ENOMEM)
    } else {
        Ok(())
    }
}

handler! {
    /// `munmap(addr, len)`: frees the pages of `addr..addr+len` that were
    /// touched (their RAM goes back). Shortcut: the addresses stay reserved
    /// and are never handed out again; touching them gives zeroed pages
    /// (Linux: `SIGSEGV`).
    pub fn munmap(_ctx, addr: usize, len: usize) -> SysResult {
        if addr % PAGE_SIZE != 0 || len == 0 {
            return Err(Errno::EINVAL);
        }
        let end = addr.checked_add(len).ok_or(Errno::EINVAL)?;
        mmu::unmap_range(addr, align_up(end, PAGE_SIZE));
        Ok(0)
    }
}

/// `madvise` advice that drops pages.
const MADV_DONTNEED: u32 = 4;
const MADV_FREE: u32 = 8;

handler! {
    /// `madvise(addr, len, advice)`: `MADV_DONTNEED` and `MADV_FREE` free
    /// the pages of the range that were touched, which read as zero again
    /// (as for anonymous memory on Linux: Go's scavenger releases memory
    /// this way and then reuses it as zeroed). Other advice (hints, guard
    /// pages) does nothing. Shortcut: a file mapping (`fds.mmap()`, a
    /// copy) reads as zero after `MADV_DONTNEED`, where Linux gives the
    /// file's bytes again.
    pub fn madvise(_ctx, addr: usize, len: usize, advice: u32) -> SysResult {
        if addr % PAGE_SIZE != 0 {
            return Err(Errno::EINVAL);
        }
        if advice == MADV_DONTNEED || advice == MADV_FREE {
            let end = addr.checked_add(len).ok_or(Errno::EINVAL)?;
            mmu::unmap_range(addr, align_up(end, PAGE_SIZE));
        }
        Ok(0)
    }
}

handler! {
    /// `brk(addr)`: returns the new break, or the current one if `addr` is 0
    /// or not allowed. The break may grow up to [`BRK_MAX`](purebin_machine::process::BRK_MAX) past the image
    /// (less if the kernel's regions come first: `ProcessInfo::brk_end`);
    /// that whole range is demand-zero memory from the start.
    pub fn brk(ctx, addr: usize) -> SysResult {
        let (start, current, end) = {
            let p = ctx.process();
            (p.image_end, p.brk, p.brk_end)
        };
        if addr < start || addr > end {
            return Ok(current as u64);
        }
        if addr < current {
            // Shrinking: Linux unmaps the whole pages past the new break, so
            // growing again gives zeroed pages. We keep the pages (the break
            // range stays reserved) but zero the ones that were touched.
            zero_pages(ctx, align_up(addr, PAGE_SIZE), align_up(current, PAGE_SIZE))?;
        }
        ctx.process().brk = addr;
        Ok(addr as u64)
    }
}

/// Places a new anonymous mapping of `len` bytes, as `mmap` does: at `addr`
/// with `MAP_FIXED` (replacing what was there, zeroed) or
/// `MAP_FIXED_NOREPLACE` (`EEXIST` if anything is there), otherwise where
/// `alloc_range` puts it. Demand-zero. `ENOMEM` unless it fits in free RAM
/// (`PROT_NONE` mappings are free). Returns the address.
pub fn map_anonymous(
    ctx: &mut purebin_machine::Ctx<'_>,
    addr: usize,
    len: usize,
    prot: u32,
    flags: u32,
) -> Result<usize, Errno> {
    if len == 0 {
        return Err(Errno::EINVAL);
    }
    let len = len.checked_add(PAGE_SIZE - 1).ok_or(Errno::ENOMEM)? & !(PAGE_SIZE - 1);
    if prot != 0 {
        reserve(len)?;
    }
    if flags & (MAP_FIXED | MAP_FIXED_NOREPLACE) == 0 {
        return alloc_range(ctx, len);
    }
    let end = addr.checked_add(len).ok_or(Errno::ENOMEM)?;
    if addr % PAGE_SIZE != 0 {
        return Err(Errno::EINVAL);
    }
    // MAP_FIXED_NOREPLACE: fail instead of replacing what's there.
    if flags & MAP_FIXED == 0
        && (addr..end)
            .step_by(PAGE_SIZE)
            .any(|a| mmu::is_lazy(a) || mmu::is_user_mapped(a))
    {
        return Err(Errno::EEXIST);
    }
    if !mmu::reserve_lazy(addr, end) {
        return Err(Errno::ENOMEM);
    }
    // The range may have held data before; a new mapping starts zeroed.
    zero_pages(ctx, addr, end)?;
    Ok(addr)
}

/// Zeroes the touched pages in `start..end` (page-aligned). Pages not
/// touched yet are zero anyway; a shared page gets a fresh zeroed one
/// (zeroing it in place would copy it first).
fn zero_pages(ctx: &mut purebin_machine::Ctx<'_>, start: usize, end: usize) -> Result<(), Errno> {
    for page in (start..end).step_by(PAGE_SIZE) {
        if mmu::is_shared(page) {
            mmu::replace_with_zero_page(page);
        } else if mmu::is_user_mapped(page) {
            UserPtr::<u8>::new(page as u64)
                .bytes_mut(ctx, PAGE_SIZE)?
                .fill(0);
        }
    }
    Ok(())
}

handler! {
    /// `mmap(addr, len, prot, flags, fd, offset)` for anonymous memory.
    /// Pages are demand-zero: mapped when first touched, so reserving a large
    /// range (Go reserves hundreds of MiB with `PROT_NONE`) costs no RAM.
    /// Mappings that aren't `PROT_NONE` fail with `ENOMEM` if they are larger
    /// than the free RAM. `MAP_FIXED` replaces what was there (zeroed);
    /// `MAP_FIXED_NOREPLACE` fails with `EEXIST` instead. Mappings stay
    /// [`STACK_GAP`] below the stack. Shortcuts: the address hint is ignored
    /// without `MAP_FIXED`; `PROT_NONE` pages are accessible like any other.
    /// A file mapping is UNSUPPORTED (`ENODEV`): that needs `fds.mmap()`.
    pub fn mmap(ctx, addr: usize, len: usize, prot: u32, flags: u32, fd: FdNum) -> SysResult {
        if flags & MAP_ANONYMOUS == 0 {
            return Err(ctx.unsupported(Errno::ENODEV, format_args!("file mapping (fd {}): register fds.mmap() instead", fd.0)));
        }
        Ok(map_anonymous(ctx, addr, len, prot, flags)? as u64)
    }
}

handler! {
    /// `mremap(old, old_len, new_len, flags, new_addr)`: shrinking keeps the
    /// address; growing with `MREMAP_MAYMOVE` maps a fresh region and copies
    /// the old contents there (realloc of a large block does this), and
    /// frees the old pages (as [`munmap`]). Growing without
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
            // Shrinking: the pages past the new end go.
            mmu::unmap_range(old + align_up(new_len, PAGE_SIZE), old + align_up(old_len, PAGE_SIZE));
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
        mmu::unmap_range(old, old + align_up(old_len, PAGE_SIZE)); // the old pages' RAM goes back
        Ok(new as u64)
    }
}
