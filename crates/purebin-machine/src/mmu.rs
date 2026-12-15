//! Physical frame allocator and stage-1 page tables: 4 KiB granule, 48-bit
//! VA, four levels, as Linux on arm64 has by default. tcmalloc's
//! reservations (workerd) go anywhere below 2^47.
//!
//! Each process has its own address space (TTBR0 table), and every one
//! contains the kernel's identity map too. The kernel runs in the address
//! space of the process whose thread trapped, so it reads and writes that
//! process's memory directly through user virtual addresses. Switching
//! processes switches TTBR0 ([`switch_space`]).
//!
//! Each core has its own TTBR0. There are no ASIDs: a core that loads a
//! space forgets what its TLB held, and an idle core loads the kernel's
//! table alone ([`park`]). A process's threads run on several cores at
//! once, each with the space loaded, and change its tables under their
//! domain's lock. A change drops the old translations on every core that
//! has the space loaded, or only on this one if none other has
//! ([`loaded_elsewhere`]: most processes have one thread). An entry
//! replaced is replaced break before make (cleared, invalidated, then
//! written), and a page unmapped or replaced is freed only after the
//! invalidation, so no core reaches a frame through a stale translation.
//! A thread that faults on a page another thread mapped or copied
//! meanwhile retries ([`fault_in`], [`copy_on_write`]). Instruction-cache
//! invalidation always reaches every core: a frame may hold code another
//! core ran. A space freed while its process still runs on another core
//! (ended from here) is freed once that core leaves it ([`free_space`]).
//!
//! Handlers reach program memory only by copies
//! ([`Ctx::read_user_bytes`](crate::Ctx::read_user_bytes) and its kin),
//! never as Rust references. They check that the range is mapped
//! ([`user_range`]), and before a write they give shared pages
//! (embedded binaries' frames, read-only) a private copy
//! ([`copy_on_write`]). Writing through a raw user address could write
//! into the kernel image's bytes that every process shares.
//!
//! | Virtual range               | Contents                                 |
//! |-----------------------------|------------------------------------------|
//! | `DEVICE_REGION`             | devices (interrupt controller, ...), kernel only |
//! | `RAM_START..` + 24 GiB      | RAM identity map, kernel only            |
//! | anything else below 2^48    | free for the program (EL0 pages)         |
//!
//! (AArch64: devices at `0x0800_0000..0x0A20_0000`, RAM from
//! `0x4000_0000`; x86_64: devices at `0xFEA0_0000..0xFF00_0000`, RAM from
//! 4 GiB, the RAM below 4 GiB unused but for boot.)

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use core::{fmt, mem, ptr};

use bitmap_allocator::{BitAlloc, BitAlloc16M};

use crate::cores::{self, MAX_CORES, Padded};
use crate::lock::{Locked, LockedGuard};
use crate::written::{self, Written};

pub const PAGE_SIZE: usize = 4096;
/// Where the kernel's RAM starts (the architecture's machine places it).
pub const RAM_START: usize = crate::arch::RAM_START;
/// Must match `-m` in xtask's QEMU command line. Whole GiBs, below the
/// programs' addresses (`process::PIE_BASE`). QEMU and the host give a
/// page RAM only once it's touched, and frames freed are reused first.
pub const RAM_SIZE: usize = 24 << 30;
/// Kernel identity-mapped RAM (an L1 entry per GiB).
pub const KERNEL_REGION: Range<usize> = RAM_START..RAM_START + RAM_SIZE;
/// Device MMIO, mapped with 2 MiB blocks.
pub const DEVICE_REGION: Range<usize> = crate::arch::DEVICE_REGION;
/// Exclusive upper bound of virtual addresses (T0SZ = 16).
pub const VA_LIMIT: usize = 1 << 48;

use crate::arch::pte as desc;
use crate::arch::pte::{
    ADDR_MASK, DEVICE_BLOCK, KERNEL_BLOCK, KERNEL_PAGE, SHARED, TABLE, USER_PAGE,
};

static NEXT_FRAME: AtomicUsize = AtomicUsize::new(0);
/// The calling core's current root table.
fn loaded_root() -> usize {
    cores::mine().root.load(Ordering::Relaxed)
}
/// The kernel-only root table that new address spaces are copied from.
/// The kernel's mappings are all under its first entry (the first 512
/// GiB): one L1 table.
static TEMPLATE: AtomicUsize = AtomicUsize::new(0);

unsafe extern "C" {
    static __kernel_end: u8;
}

pub const fn align_down(x: usize, a: usize) -> usize {
    x & !(a - 1)
}

pub const fn align_up(x: usize, a: usize) -> usize {
    (x + a - 1) & !(a - 1)
}

/// The lock of the address spaces' table: a slot claimed or freed, a
/// space doomed and released ([`SPACES`]). Taken before [`FRAMES`]; never
/// twice (a caller holding it passes its guard on: `switch_with`).
pub(crate) static MEM: Padded<Locked<()>> = Padded(Locked::new(()));

/// Set once the MMU is on ([`init`]). Before, only the boot core runs, and
/// the exclusive accesses a lock needs aren't allowed.
static MMU_ON: AtomicBool = AtomicBool::new(false);

/// Holds [`MEM`] until dropped, once the MMU is on.
fn mem_lock() -> Option<LockedGuard<'static, ()>> {
    MMU_ON.load(Ordering::Relaxed).then(|| MEM.lock())
}

/// The frame allocator's state. Beside it, as atomics changed under its
/// lock and read by [`free_bytes`]: `NEXT_FRAME` (where never-used RAM
/// starts) and [`FREED_BYTES`].
struct Frames {
    /// A bit per frame of RAM (set: free), in a segment tree
    /// (`bitmap-allocator`). Neighbours freed apart are one run again, so a
    /// contiguous block can come from frames programs let go of. Frames
    /// never used (above `NEXT_FRAME`) are not in it.
    freed: BitAlloc16M,
}

/// The frame allocator and its lock, taken after [`MEM`] and the heap's,
/// never twice: what is done under it is [`Frames`]' methods.
static FRAMES: Padded<Locked<Frames>> = Padded(Locked::new(Frames {
    freed: BitAlloc16M::DEFAULT,
}));
/// Bytes free in [`Frames::freed`].
static FREED_BYTES: AtomicUsize = AtomicUsize::new(0);

/// [`FRAMES`], locked once the MMU is on; before, the boot core's alone.
enum FramesRef {
    Held(LockedGuard<'static, Frames>),
    Boot(&'static mut Frames),
}

impl core::ops::Deref for FramesRef {
    type Target = Frames;
    fn deref(&self) -> &Frames {
        match self {
            FramesRef::Held(g) => g,
            FramesRef::Boot(f) => f,
        }
    }
}

impl core::ops::DerefMut for FramesRef {
    fn deref_mut(&mut self) -> &mut Frames {
        match self {
            FramesRef::Held(g) => g,
            FramesRef::Boot(f) => f,
        }
    }
}

fn frames() -> FramesRef {
    if MMU_ON.load(Ordering::Relaxed) {
        FramesRef::Held(FRAMES.lock())
    } else {
        // SAFETY: before the MMU is on only the boot core runs, and each
        // caller lets go of this before another `frames()`.
        FramesRef::Boot(unsafe { FRAMES.boot_mut() })
    }
}

const _: () = assert!(BitAlloc16M::CAP >= RAM_SIZE / PAGE_SIZE);

fn frame_index(addr: usize) -> usize {
    (addr - RAM_START) / PAGE_SIZE
}

/// `size` bytes (whole pages) of RAM for good, at boot before [`init`]
/// (the other cores' stacks).
pub(crate) fn boot_alloc(size: usize) -> usize {
    frames()
        .bump(align_up(size, PAGE_SIZE))
        .expect("out of physical memory at boot")
}

/// Returns a zeroed 4 KiB physical frame, identity-mapped, so also its
/// kernel VA. A freed one if there is one, else the next never-used one.
pub fn alloc_frame() -> usize {
    let frame = alloc_frame_unzeroed();
    // SAFETY: a frame just taken from the allocator, identity-mapped RAM no
    // one else holds.
    unsafe { ptr::write_bytes(frame as *mut u8, 0, PAGE_SIZE) };
    frame
}

/// [`alloc_frame`] without the zeroing, for a caller that writes the whole
/// frame at once (a page copied on write): it holds what it held before.
fn alloc_frame_unzeroed() -> usize {
    if MMU_ON.load(Ordering::Relaxed)
        && let Some(f) = cache().take()
    {
        return f;
    }
    let mut f = frames();
    f.take(1)
        .or_else(|| f.bump(PAGE_SIZE))
        .unwrap_or_else(|| panic!("out of physical memory ({} MiB RAM)", RAM_SIZE >> 20))
}

impl Frames {
    /// `n` contiguous freed frames, if there's such a run (first fit). A run
    /// starts at a multiple of the largest power of two up to `n` frames, at
    /// most 2 MiB. The search walks the free frames of each candidate one by
    /// one, so unaligned it would walk every free frame before the run, and
    /// RAM freed page by page has hundreds of thousands.
    fn take(&mut self, n: usize) -> Option<usize> {
        if FREED_BYTES.load(Ordering::Relaxed) < n * PAGE_SIZE {
            return None;
        }
        let align_log2 = (usize::BITS - 1 - n.leading_zeros()).min(9) as usize;
        let first = if n == 1 {
            self.freed.alloc()
        } else {
            self.freed.alloc_contiguous(None, n, align_log2)
        }?;
        FREED_BYTES.store(
            FREED_BYTES.load(Ordering::Relaxed) - n * PAGE_SIZE,
            Ordering::Relaxed,
        );
        Some(RAM_START + first * PAGE_SIZE)
    }

    /// Puts `frame` back among the freed ones.
    fn give_back(&mut self, frame: usize) {
        let fresh = self.freed.dealloc(frame_index(frame));
        debug_assert!(fresh, "a frame freed twice");
        FREED_BYTES.store(
            FREED_BYTES.load(Ordering::Relaxed) + PAGE_SIZE,
            Ordering::Relaxed,
        );
    }

    /// The next `size` bytes of never-used RAM, if there are that many.
    fn bump(&mut self, size: usize) -> Option<usize> {
        // Only plain loads/stores here: exclusive-access atomics are not allowed
        // before the MMU (and thus normal memory) is on.
        let mut next = NEXT_FRAME.load(Ordering::Relaxed);
        if next == 0 {
            next = align_up(&raw const __kernel_end as usize, PAGE_SIZE);
        }
        if next + size > RAM_START + RAM_SIZE {
            return None;
        }
        NEXT_FRAME.store(next + size, Ordering::Relaxed);
        Some(next)
    }

    /// `size` bytes (whole pages) of contiguous RAM, not zeroed: freed
    /// frames first, then never-used RAM.
    fn contiguous(&mut self, size: usize) -> Option<usize> {
        self.take(size / PAGE_SIZE).or_else(|| self.bump(size))
    }
}

/// Gives a frame from [`alloc_frame`] back.
pub fn free_frame(frame: usize) {
    debug_assert!(
        frame.is_multiple_of(PAGE_SIZE) && (RAM_START..RAM_START + RAM_SIZE).contains(&frame)
    );
    if MMU_ON.load(Ordering::Relaxed) {
        cache().keep(frame);
        return;
    }
    frames().give_back(frame);
}

/// Most frames a core keeps ([`cache`]).
const CACHE: usize = 64;

/// Frames a core keeps for itself: page faults on all cores at once
/// allocate and free frames one by one, and taking [`FRAMES`] for each kept
/// the cores waiting for each other. A core takes frames from the
/// allocator, and gives them back, `CACHE / 2` at a time. They count as
/// free ([`free_memory`]), but can't be part of a contiguous block until
/// given back.
///
/// Only its core changes it, through [`cache`], whose methods hold no
/// reference into it when they return; other cores read just `len`.
#[repr(align(128))] // a line of its own: each core writes its own
struct Cache {
    frames: UnsafeCell<[usize; CACHE]>,
    len: AtomicUsize,
}

// SAFETY: `frames` is touched only by its own core (`cache`), which kernel
// code never interrupts or preempts; `len` is atomic.
unsafe impl Sync for Cache {}

static CACHES: [Cache; MAX_CORES] = [const {
    Cache {
        frames: UnsafeCell::new([0; CACHE]),
        len: AtomicUsize::new(0),
    }
}; MAX_CORES];

/// The calling core's [`Cache`].
fn cache() -> &'static Cache {
    &CACHES[cores::index()]
}

impl Cache {
    /// A frame, taking `CACHE / 2` from the allocator if none is kept.
    fn take(&self) -> Option<usize> {
        let kept = self.frames.get();
        let mut len = self.len.load(Ordering::Relaxed);
        if len == 0 {
            let mut all = frames();
            while len < CACHE / 2
                && let Some(f) = all.take(1).or_else(|| all.bump(PAGE_SIZE))
            {
                // SAFETY: this core's own cache (`cache`); a raw write.
                unsafe { (*kept)[len] = f };
                len += 1;
            }
        }
        let f = len.checked_sub(1).map(|i| {
            len = i;
            // SAFETY: as above.
            unsafe { (*kept)[i] }
        });
        self.len.store(len, Ordering::Relaxed);
        f
    }

    /// Keeps `frame`, giving `CACHE / 2` back first if the cache is full.
    fn keep(&self, frame: usize) {
        let kept = self.frames.get();
        let mut len = self.len.load(Ordering::Relaxed);
        if len == CACHE {
            let mut all = frames();
            while len > CACHE / 2 {
                len -= 1;
                // SAFETY: this core's own cache (`cache`); a raw read.
                all.give_back(unsafe { (*kept)[len] });
            }
        }
        // SAFETY: as above.
        unsafe { (*kept)[len] = frame };
        self.len.store(len + 1, Ordering::Relaxed);
    }
}

/// Physical memory always left for page tables and program pages when
/// handing out bulk memory with [`alloc_contiguous`].
const BULK_HEADROOM: usize = 1 << 20;

/// Returns `bytes` (rounded up to pages) of zeroed, physically contiguous
/// memory: freed frames first (first fit), then never-used RAM. `None` if
/// that would leave less than `BULK_HEADROOM` (1 MiB) free or no run is long enough.
pub fn alloc_contiguous(bytes: usize) -> Option<usize> {
    let size = align_up(bytes.max(1), PAGE_SIZE);
    if size.saturating_add(BULK_HEADROOM) > free_memory() {
        return None;
    }
    let addr = frames().contiguous(size)?;
    // SAFETY: `contiguous` gave these `size` bytes of identity-mapped RAM
    // to us alone.
    unsafe { ptr::write_bytes(addr as *mut u8, 0, size) };
    Some(addr)
}

/// Gives a block from [`alloc_contiguous`] back (`bytes` as allocated).
pub fn free_contiguous(addr: usize, bytes: usize) {
    let size = align_up(bytes.max(1), PAGE_SIZE);
    let fresh = frames()
        .freed
        .dealloc_contiguous(frame_index(addr), size / PAGE_SIZE);
    debug_assert!(fresh, "a block freed twice");
    FREED_BYTES.store(
        FREED_BYTES.load(Ordering::Relaxed) + size,
        Ordering::Relaxed,
    );
}

/// Grows a block from [`alloc_contiguous`] in place to `new_size` bytes, if
/// it is still the most recent allocation and enough memory is left. The
/// added bytes are zeroed. Otherwise it returns false and changes nothing.
pub fn extend_contiguous(addr: usize, old_size: usize, new_size: usize) -> bool {
    let (old, new) = (align_up(old_size, PAGE_SIZE), align_up(new_size, PAGE_SIZE));
    let mut all = frames();
    if addr + old != NEXT_FRAME.load(Ordering::Relaxed) || new < old {
        return false;
    }
    if (new - old).saturating_add(BULK_HEADROOM) > free_bytes() {
        return false;
    }
    // Never-used RAM right after the block, up to RAM's end: `bump` is the
    // one place that hands it out. `free_bytes` counts freed and cached
    // frames too, which aren't there.
    if all.bump(new - old).is_none() {
        return false;
    }
    // SAFETY: the bytes past the old end were never handed out, and
    // `bump` just gave them to this block.
    unsafe { ptr::write_bytes((addr + old) as *mut u8, 0, new - old) };
    true
}

/// How many holders each frame of RAM after the kernel image has, for
/// frames that are shared. Those are file contents
/// ([`Bytes`](crate::Bytes): each handle holds every frame of its block)
/// and their pages mapped into programs (each mapping holds one). Zero for
/// a frame nobody counts (page tables, a program's private pages, the
/// heap). Made when first needed, so a kernel that never shares a frame
/// doesn't have it.
static COUNTS: AtomicUsize = AtomicUsize::new(0);

/// The first frame after the kernel image. The kernel image's frames are
/// never counted or freed.
fn first_counted() -> usize {
    align_up(&raw const __kernel_end as usize, PAGE_SIZE)
}

fn count_of(frame: usize) -> Option<&'static AtomicU16> {
    if frame < first_counted() || frame >= RAM_START + RAM_SIZE {
        return None;
    }
    let mut table = COUNTS.load(Ordering::Acquire);
    if table == 0 {
        let mut all = frames();
        table = COUNTS.load(Ordering::Acquire);
        if table == 0 {
            let bytes = (RAM_SIZE / PAGE_SIZE) * size_of::<u16>();
            table = all
                .contiguous(align_up(bytes, PAGE_SIZE))
                .expect("out of memory for the frame counts");
            // SAFETY: `contiguous` gave these bytes of identity-mapped RAM
            // to the table alone.
            unsafe { ptr::write_bytes(table as *mut u8, 0, bytes) };
            COUNTS.store(table, Ordering::Release);
        }
    }
    // SAFETY: the table has an entry per frame of RAM, never freed.
    Some(unsafe { &*(table as *const AtomicU16).add((frame - RAM_START) / PAGE_SIZE) })
}

/// Adds a holder to `frame`. Nothing to do for a frame of the kernel
/// image.
pub fn hold_frame(frame: usize) {
    if let Some(c) = count_of(frame) {
        let old = c.fetch_add(1, Ordering::Relaxed);
        assert!(old != u16::MAX, "a frame with 65535 holders");
    }
}

/// Takes a holder from `frame` and returns its count after: `u16::MAX`
/// for a frame of the kernel image, which is never freed. The caller frees
/// it at zero.
fn unhold_frame(frame: usize) -> u16 {
    match count_of(frame) {
        Some(c) => {
            let old = c.fetch_sub(1, Ordering::AcqRel);
            assert!(old != 0, "a frame let go of more often than held");
            old - 1
        }
        None => u16::MAX,
    }
}

/// Takes a holder from each frame of the block `addr..addr+bytes` (from
/// [`alloc_contiguous`]) and frees those it took the last from: the
/// block at once if that's all of them. Only a holder's own release
/// decides that a frame is free: [`holders`] read afterwards may already
/// count another's release, or a new use of a frame freed meanwhile.
pub fn release_block(addr: usize, bytes: usize) {
    let (start, end) = (
        align_down(addr, PAGE_SIZE),
        align_up(addr + bytes.max(1), PAGE_SIZE),
    );
    let mut all = true;
    for f in (start..end).step_by(PAGE_SIZE) {
        let last = unhold_frame(f) == 0;
        if all && !last {
            all = false;
            for g in (start..f).step_by(PAGE_SIZE) {
                free_frame(g);
            }
        } else if !all && last {
            free_frame(f);
        }
    }
    if all {
        free_contiguous(start, end - start);
    }
}

/// Holders of `frame` (`u16::MAX` for the kernel image's). Only for
/// whether the caller, a holder, is the only one (no other can add one
/// then): never to decide that a frame is free ([`release_block`]).
pub fn holders(frame: usize) -> u16 {
    count_of(frame).map_or(u16::MAX, |c| c.load(Ordering::Acquire))
}

/// A page mapping `pa` went (unmapped, copied on write, its address space
/// freed). A private page is freed; a shared one loses a holder and is
/// freed with its last.
fn drop_page(entry: u64) {
    let frame = (entry & ADDR_MASK) as usize;
    if entry & SHARED == 0 || unhold_frame(frame) == 0 {
        free_frame(frame);
    }
}

/// Bytes of physical memory still available: never used, plus freed
/// (also those the cores keep, [`Cache`]). Read under [`FRAMES`], which a
/// core holds while it moves frames between its cache and the allocator,
/// so none is counted twice or missed; another core may still take or give
/// one from its cache meanwhile, as it uses or frees it.
pub fn free_memory() -> usize {
    let _frames = frames();
    free_bytes()
}

/// [`free_memory`], under [`FRAMES`].
fn free_bytes() -> usize {
    let next = NEXT_FRAME.load(Ordering::Relaxed);
    let never_used = RAM_START + RAM_SIZE
        - if next == 0 {
            align_up(&raw const __kernel_end as usize, PAGE_SIZE)
        } else {
            next
        };
    let cached: usize = CACHES[..cores::count()]
        .iter()
        .map(|c| c.len.load(Ordering::Relaxed))
        .sum();
    never_used + FREED_BYTES.load(Ordering::Relaxed) + cached * PAGE_SIZE
}

fn table(addr: usize) -> &'static mut [u64; 512] {
    // SAFETY: `addr` is a page-table frame (from `alloc_frame`, page-
    // aligned, identity-mapped) of a space that one core changes at a time:
    // the core running it, under its process's lock, or the kernel's code
    // copying a space no program runs in. A level-3 table that spaces share
    // (`share_space`) is only read until one of them owns it (`own_l3`).
    // Callers don't keep the reference across another `table` of the same
    // frame.
    unsafe { &mut *(addr as *mut [u64; 512]) }
}

fn index(va: usize, level: u32) -> usize {
    (va >> (12 + 9 * (3 - level))) & 511
}

/// Builds the kernel's page tables and turns on the MMU and caches.
pub fn init() {
    let (root, l1) = (alloc_frame(), alloc_frame());
    table(root)[0] = l1 as u64 | TABLE;
    cores::of(0).root.store(root, Ordering::Relaxed);
    TEMPLATE.store(root, Ordering::Relaxed);

    // Kernel RAM in 2 MiB blocks: an L2 table per GiB, shared by every
    // address space. Single pages can then be left unmapped, for the
    // stacks' guards.
    for i in RAM_L1 {
        let ram_l2 = alloc_frame();
        for (j, e) in table(ram_l2).iter_mut().enumerate() {
            *e = ((i << 30) + (j << 21)) as u64 | KERNEL_BLOCK;
        }
        table(l1)[i] = ram_l2 as u64 | TABLE;
    }
    for guard in crate::kstack::stack_guards() {
        unmap_kernel_page((table(l1)[index(guard, 1)] & ADDR_MASK) as usize, guard);
    }

    for pa in DEVICE_REGION.step_by(2 << 20) {
        let l2 = next_table(l1, index(pa, 1));
        table(l2)[index(pa, 2)] = pa as u64 | DEVICE_BLOCK;
    }

    // SAFETY: boot, before any program: the tables built above, with the
    // identity map in place.
    unsafe { crate::arch::enable_mmu(root) };
    MMU_ON.store(true, Ordering::Relaxed);
}

/// A core other than the boot core, its MMU on (`boot`): its current table
/// is the kernel's.
pub(crate) fn init_core() {
    cores::mine()
        .root
        .store(TEMPLATE.load(Ordering::Relaxed), Ordering::Relaxed);
}

/// The L1 entries for kernel RAM, under the root's first entry. Their
/// tables are the kernel's, shared by every address space, never copied or
/// freed with one.
const RAM_L1: Range<usize> = KERNEL_REGION.start >> 30..KERNEL_REGION.end >> 30;

/// True if `addr` is in a kernel stack's guard page: a fault there is a
/// kernel stack overflow.
pub fn is_stack_guard(addr: usize) -> bool {
    crate::kstack::stack_guards().any(|g| (g..g + PAGE_SIZE).contains(&addr))
}

/// Leaves the kernel RAM page at `addr` unmapped, splitting its 2 MiB
/// block into pages first.
fn unmap_kernel_page(ram_l2: usize, addr: usize) {
    let j = index(addr, 2);
    let e2 = table(ram_l2)[j];
    let l3 = if !desc::is_table(e2) {
        let base = align_down(addr, 2 << 20);
        let l3 = alloc_frame();
        for (k, e) in table(l3).iter_mut().enumerate() {
            *e = (base + k * PAGE_SIZE) as u64 | KERNEL_PAGE;
        }
        table(ram_l2)[j] = l3 as u64 | TABLE;
        l3
    } else {
        (e2 & ADDR_MASK) as usize
    };
    table(l3)[index(addr, 3)] = 0;
}

/// Address spaces: a root table each, and its demand-zero regions. A
/// process has one (a `vfork` child shares its parent's, a stopped one
/// may keep one), so as many as domains at once, at least
/// ([`MAX_DOMAINS`](crate::domain::MAX_DOMAINS)); ~1 KiB each, in zeroed
/// RAM.
const MAX_SPACES: usize = crate::domain::MAX_DOMAINS;
struct Space {
    /// Read on any core (which spaces are loaded where); set when the
    /// slot is claimed or freed, under [`MEM`].
    root: AtomicUsize,
    /// Freed while loaded on another core: freed once no core has it.
    /// Under [`MEM`].
    doomed: AtomicBool,
    /// Its process's, reached only through [`with_lazy`].
    lazy: UnsafeCell<LazyRegions>,
    /// As `lazy`, through [`with_clones`].
    clones: UnsafeCell<Clones>,
}

/// What is known of the pages clones write ([`written`]).
struct Clones {
    /// Of a stopped process's space: what its clones copied.
    of_it: Option<Arc<Written>>,
    /// Of a clone's space: what it does with its copies.
    it: Option<written::Clone>,
}

// SAFETY: `root` and `doomed` are atomic; `lazy` and `clones` are touched by
// one core at a time (`with_lazy`, `with_clones`).
unsafe impl Sync for Space {}
static SPACES: [Space; MAX_SPACES] = [const {
    Space {
        root: AtomicUsize::new(0),
        doomed: AtomicBool::new(false),
        lazy: UnsafeCell::new(LazyRegions {
            ranges: [(0, 0); MAX_LAZY],
            len: 0,
        }),
        clones: UnsafeCell::new(Clones {
            of_it: None,
            it: None,
        }),
    }
}; MAX_SPACES];
/// How many spaces are doomed.
static DOOMED: AtomicUsize = AtomicUsize::new(0);

/// Space `idx`'s root table (0 for a free slot).
fn root_of(idx: usize) -> usize {
    SPACES[idx].root.load(Ordering::Relaxed)
}

/// `f` with space `idx`'s demand-zero regions. They're changed only by
/// the space's process, under its domain's lock, or while no process has
/// the space (made, copied, freed); `f` can't keep them.
fn with_lazy<R>(idx: usize, f: impl FnOnce(&mut LazyRegions) -> R) -> R {
    // SAFETY: as above: one core at a time, and the reference ends with
    // `f`, which doesn't come back here.
    f(unsafe { &mut *SPACES[idx].lazy.get() })
}

/// `f` with what space `idx` knows of clones, under the rules of
/// [`with_lazy`].
fn with_clones<R>(idx: usize, f: impl FnOnce(&mut Clones) -> R) -> R {
    // SAFETY: as in `with_lazy`.
    f(unsafe { &mut *SPACES[idx].clones.get() })
}

/// The calling core's current address space. Only while it has one: a
/// parked core's user pages are nobody's.
fn current_space() -> usize {
    let space = cores::mine().space.load(Ordering::Relaxed);
    assert!(space != cores::NONE, "user memory used by a core in no address space");
    space
}

/// The cores that have address space `idx` loaded, a bit each, maybe the
/// caller: threads of it run there.
fn cores_with(idx: usize) -> u64 {
    let root = root_of(idx);
    (0..cores::count())
        .filter(|&c| cores::of(c).root.load(Ordering::Relaxed) == root)
        .fold(0, |set, c| set | 1 << c)
}

/// [`cores_with`] but the caller.
fn others_with(idx: usize) -> u64 {
    cores_with(idx) & !(1 << cores::index())
}

/// True if another core has address space `idx` loaded: a thread of it
/// runs there.
pub fn loaded_elsewhere(idx: usize) -> bool {
    others_with(idx) != 0
}

/// True if the calling core has address space `idx` loaded.
pub fn loaded_here(idx: usize) -> bool {
    loaded_root() == root_of(idx)
}

/// True if a core, maybe the caller, has address space `idx` loaded.
pub fn loaded_anywhere(idx: usize) -> bool {
    cores_with(idx) != 0
}

/// After a change to the tables of space `idx` (written, not yet
/// invalidated): the other cores that have it loaded, a thread of its
/// process running there, whose TLBs the invalidation must reach too. No
/// other core needs it: a core that loads the space later sees the
/// change, as it publishes its root before it flushes its TLB and walks
/// the tables (`switch_to_table`), and the barrier here orders the change
/// before the look at the roots; an idle core has none loaded
/// (`park`).
fn others_with_now(idx: usize) -> u64 {
    crate::arch::barrier();
    others_with(idx)
}

/// [`others_with_now`] for the current space.
fn loaded_elsewhere_now() -> u64 {
    others_with_now(current_space())
}

/// Drops the TLB entries for page `va` of the current space: here, and on
/// the cores `others` (a bit each).
fn invalidate_page(va: usize, others: u64) {
    crate::arch::invalidate_pages(core::iter::once(va), others);
}

/// Drops every TLB entry: here, and on the cores `others` (a bit each).
fn invalidate_all(others: u64) {
    crate::arch::invalidate_all(others);
}

/// The calling core loads the kernel's table alone, while it has nothing
/// to run, so other cores may run what it ran.
pub fn park() {
    cores::mine().space.store(cores::NONE, Ordering::Relaxed);
    let template = TEMPLATE.load(Ordering::Relaxed);
    if loaded_root() != template {
        switch_to_table(template);
    }
}

/// Creates an empty address space (just the kernel's mappings) and returns
/// its number for [`switch_space`]. The kernel's tables are copied two
/// levels deep: its L1 table holds user pages too, and so does the first
/// GiB, with the device mappings, so its L2 table must not be shared.
pub fn new_space() -> usize {
    let _mem = mem_lock();
    let idx = (0..MAX_SPACES)
        .position(|i| root_of(i) == 0)
        .expect("too many address spaces (MAX_SPACES)");
    let template = (table(TEMPLATE.load(Ordering::Relaxed))[0] & ADDR_MASK) as usize;
    let (root, l1) = (alloc_frame(), alloc_frame());
    for i in 0..512 {
        let entry = table(template)[i];
        table(l1)[i] = if !RAM_L1.contains(&i) && desc::is_table(entry) {
            let l2 = alloc_frame();
            *table(l2) = *table((entry & ADDR_MASK) as usize);
            l2 as u64 | (entry & !ADDR_MASK)
        } else {
            entry
        };
    }
    table(root)[0] = l1 as u64 | TABLE;
    SPACES[idx].root.store(root, Ordering::Relaxed);
    idx
}

/// The table an entry points to (valid, not a block).
fn next(entry: u64) -> Option<usize> {
    desc::is_table(entry).then_some((entry & ADDR_MASK) as usize)
}

/// Calls `f` with each L2 table of program pages under root table `root`,
/// and the address its range starts at. That includes the first GiB's,
/// with its device blocks, but not the kernel's RAM.
fn user_l2_tables(root: usize, mut f: impl FnMut(usize, usize)) {
    for i0 in 0..512 {
        let Some(l1) = next(table(root)[i0]) else {
            continue;
        };
        for i1 in 0..512 {
            if i0 == 0 && RAM_L1.contains(&i1) {
                continue; // the kernel's RAM (shared tables)
            }
            if let Some(l2) = next(table(l1)[i1]) {
                f((i0 << 39) | (i1 << 30), l2);
            }
        }
    }
}

/// Calls `f` with each L2 table of program pages under `root` and the
/// index in it of each entry that points to an L3 table, and the address
/// that table's range starts at.
fn user_l3_entries(root: usize, mut f: impl FnMut(usize, usize, usize)) {
    user_l2_tables(root, |base, l2| {
        for i2 in 0..512 {
            // Nothing, or a device block (copied by new_space).
            if next(table(l2)[i2]).is_some() {
                f(base | (i2 << 21), l2, i2);
            }
        }
    });
}

/// The level-3 table for `va` under root table `root`, made with the
/// tables above it if missing, and the space's own ([`own_l3`]).
fn l3_made_in(root: usize, va: usize) -> usize {
    let l2 = next_table(next_table(root, index(va, 0)), index(va, 1));
    let i2 = index(va, 2);
    if desc::is_valid(table(l2)[i2]) && table(l2)[i2] & SHARED != 0 {
        return own_l3(l2, i2);
    }
    next_table(l2, i2)
}

/// Before a change under entry `i2` of L2 table `l2`, of the calling
/// core's loaded space: if the L3 table there is shared ([`share_space`]),
/// the space gets its own. That's a copy, holding every page again, or the
/// table itself if no other space has it: then no other can get it, since
/// only a space that has a table shares it ([`share_space`], under that
/// space's domain lock, which the caller holds). Its pages stay shared,
/// each copied on its first write ([`copy_on_write`]). Returns the table.
fn own_l3(l2: usize, i2: usize) -> usize {
    let entry = table(l2)[i2];
    let shared = (entry & ADDR_MASK) as usize;
    if entry & SHARED == 0 {
        return shared;
    }
    let own = if holders(shared) == 1 {
        unhold_frame(shared);
        shared
    } else {
        let copy = alloc_frame_unzeroed();
        *table(copy) = *table(shared);
        for e3 in table(copy).iter().filter(|e| desc::is_valid(**e)) {
            debug_assert!(e3 & SHARED != 0, "a private page in a shared table");
            hold_frame((e3 & ADDR_MASK) as usize);
        }
        // After the copy: another space that finds itself the last one
        // takes the table and changes it.
        if unhold_frame(shared) == 0 {
            release_l3(shared);
        }
        copy
    };
    // Break before make: the translations under the entry are the same,
    // now writable, but a core running the space may hold the old ones. A
    // thread faulting meanwhile retries once its trap gets the domain lock.
    table(l2)[i2] = 0;
    invalidate_all(loaded_elsewhere_now());
    table(l2)[i2] = own as u64 | TABLE;
    sync();
    own
}

/// Frees L3 table `l3`, which no space has any more, and lets go of its
/// pages.
fn release_l3(l3: usize) {
    for e3 in table(l3).iter() {
        if desc::is_valid(*e3) {
            drop_page(*e3);
        }
    }
    free_frame(l3);
}

/// Frees address space `idx` (from [`new_space`]): its page tables, the
/// program pages they map, and its demand-zero regions. Shared pages (data
/// embedded in the kernel image) and the kernel's own mappings stay. If it
/// is the current space, the CPU first switches to the kernel-only table.
pub fn free_space(idx: usize) {
    let mem = mem_lock();
    let root = root_of(idx);
    assert!(
        root != 0 && !SPACES[idx].doomed.load(Ordering::Relaxed),
        "address space {idx} is not in use"
    );
    if loaded_elsewhere(idx) {
        // Its process was ended from here while it ran there: that core
        // still runs in it until its next trap.
        SPACES[idx].doomed.store(true, Ordering::Relaxed);
        DOOMED.fetch_add(1, Ordering::Relaxed);
        return;
    }
    if loaded_root() == root {
        cores::mine().space.store(cores::NONE, Ordering::Relaxed);
        switch_with(TEMPLATE.load(Ordering::Relaxed), &mem);
    }
    release_space(idx);
}

/// Frees address space `idx`'s tables and pages; no core has it loaded.
fn release_space(idx: usize) {
    let root = root_of(idx);
    user_l3_entries(root, |_, l2, i2| {
        let entry = table(l2)[i2];
        let l3 = (entry & ADDR_MASK) as usize;
        // A shared table goes with the last space that has it.
        if entry & SHARED == 0 || unhold_frame(l3) == 0 {
            release_l3(l3);
        }
    });
    user_l2_tables(root, |_, l2| free_frame(l2)); // this space's own, also the first GiB's copy
    for e0 in table(root).iter() {
        if let Some(l1) = next(*e0) {
            free_frame(l1);
        }
    }
    free_frame(root);
    with_lazy(idx, |l| l.len = 0);
    let clones = with_clones(idx, |c| (c.of_it.take(), c.it.take()));
    if let (_, Some(written::Clone::Counts(w))) = clones {
        w.clone_ended();
    }
    SPACES[idx].doomed.store(false, Ordering::Relaxed);
    SPACES[idx].root.store(0, Ordering::Relaxed);
}

/// A new address space sharing space `src`'s program pages, each copied on
/// its first write in either ([`copy_on_write`]): a fork child's, or a
/// clone of a stopped process ([`Stopped`](crate::process::Stopped)).
/// Cores that have `src` loaded (its other threads, running on) forget its
/// translations, made read-only here. The demand-zero regions are the
/// same. Returns its number.
///
/// Called under `src`'s domain lock. Only a space that has a table shares
/// it, so that lock is what [`own_l3`] relies on.
///
/// The spaces share `src`'s level-3 tables too, so this takes time per
/// 2 MiB of the program, not per page. A shared table's entry above it
/// lets nothing under it be written, so the first write there (or a page
/// mapped or unmapped) gives that space its own copy of the table
/// ([`own_l3`]). Its frame's count is how many spaces have it. `src`'s
/// tables are shared from the first time on, and its private pages too
/// (read-only).
pub fn share_space(src: usize) -> usize {
    let idx = new_space();
    let (from, to) = (root_of(src), root_of(idx));
    user_l3_entries(from, |base, l2, i2| {
        let entry = table(l2)[i2];
        let l3 = (entry & ADDR_MASK) as usize;
        if entry & SHARED == 0 {
            for e3 in table(l3).iter_mut() {
                if desc::is_valid(*e3) && *e3 & SHARED == 0 {
                    hold_frame((*e3 & ADDR_MASK) as usize); // `src`'s, now shared
                    *e3 = desc::read_only(*e3) | SHARED;
                }
            }
            hold_frame(l3); // `src`'s
            table(l2)[i2] = desc::table_read_only(entry) | SHARED;
        }
        hold_frame(l3);
        let to_l2 = next_table(next_table(to, index(base, 0)), index(base, 1));
        table(to_l2)[index(base, 2)] = table(l2)[i2];
    });
    if loaded_anywhere(src) {
        // On every core running `src`: its pages are read-only now.
        invalidate_all(others_with_now(src));
    }
    let lazy = with_lazy(src, |l| *l);
    with_lazy(idx, |l| *l = lazy);
    idx
}

/// [`share_space`] for a clone of the stopped process that has `src`: one
/// of many, which write mostly the same pages. What the first ones copied
/// the later ones copy at their first write, together ([`written`]).
pub fn clone_space(src: usize) -> usize {
    let idx = share_space(src);
    let it = with_clones(src, |c| c.of_it.get_or_insert_with(Written::new).clone_made());
    with_clones(idx, |c| c.it = Some(it));
    idx
}

/// Loads root table `root` ([`arch::load_root`](crate::arch::load_root):
/// the old table's translations, and instructions cached for its
/// addresses, are forgotten).
fn switch_to_table(root: usize) {
    // A space freed elsewhere while this core had it loaded (`free_space`)
    // is released by the core that loads another, under the same lock:
    // without it, `free_space` could see the space still loaded here and
    // mark it doomed just after this core looked for doomed ones.
    switch_with(root, &mem_lock());
}

/// [`switch_to_table`] by a caller holding [`MEM`] (`mem`).
fn switch_with(root: usize, _mem: &Option<LockedGuard<'static, ()>>) {
    let old = cores::mine().root.swap(root, Ordering::Relaxed);
    // SAFETY: `root` is a space's table, a copy of the kernel's template
    // (`new_space`): the kernel's code, stack and RAM stay mapped. The
    // root is published (`loaded_elsewhere_now`) before the core walks it.
    unsafe { crate::arch::load_root(root) };
    if DOOMED.load(Ordering::Relaxed) > 0 {
        let doomed = (0..MAX_SPACES).find(|&i| {
            SPACES[i].doomed.load(Ordering::Relaxed) && root_of(i) == old && !loaded_anywhere(i)
        });
        if let Some(i) = doomed {
            DOOMED.fetch_sub(1, Ordering::Relaxed);
            release_space(i);
        }
    }
}

/// Makes address space `idx` (from [`new_space`]) the calling core's
/// current one: the one whose pages it and the functions here see.
pub fn switch_space(idx: usize) {
    let root = root_of(idx);
    cores::mine().space.store(idx, Ordering::Relaxed);
    if loaded_root() == root {
        return;
    }
    switch_to_table(root);
}

/// Writes `value` at user address `va` of another process's address space
/// `space` (a fork child's tid, `CLONE_CHILD_SETTID`). It goes through the
/// same checks as the kernel's own writes: demand-zero pages are mapped,
/// shared ones copied. False if `va` isn't mapped there.
pub fn write_user_u32(space: usize, va: usize, value: u32) -> bool {
    let previous = cores::mine().space.load(Ordering::Relaxed);
    switch_space(space);
    let ok = put_user_u32(UserAddr::new(va as u64), value);
    match previous {
        cores::NONE => park(),
        p => switch_space(p),
    }
    ok
}

/// An address a program gave or controls (a register, a field it
/// wrote), as the kernel holds it. It can't be dereferenced: only the
/// checked copies below read or write through it. Arithmetic on it
/// wraps, so a value near 0 or the top gives an address no program has,
/// which they refuse: a bad value is the program's fault (`EFAULT`,
/// `SIGSEGV`), never a kernel panic.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct UserAddr(u64);

impl UserAddr {
    pub(crate) const NULL: UserAddr = UserAddr(0);

    pub(crate) fn new(addr: u64) -> UserAddr {
        UserAddr(addr)
    }
    /// The address as the program sees it: for its registers and the
    /// frames it reads, never to dereference.
    pub(crate) fn get(self) -> u64 {
        self.0
    }
    pub(crate) fn is_null(self) -> bool {
        self.0 == 0
    }
    /// `n` bytes lower, wrapping.
    pub(crate) fn below(self, n: usize) -> UserAddr {
        UserAddr(self.0.wrapping_sub(n as u64))
    }
    /// `n` bytes higher, wrapping.
    pub(crate) fn above(self, n: usize) -> UserAddr {
        UserAddr(self.0.wrapping_add(n as u64))
    }
    /// Rounded down to a multiple of `align`, a power of two.
    pub(crate) fn align_down(self, align: u64) -> UserAddr {
        UserAddr(self.0 & !(align - 1))
    }
    pub(crate) fn is_aligned(self, align: u64) -> bool {
        self.0 & (align - 1) == 0
    }
}

impl fmt::LowerHex for UserAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::LowerHex::fmt(&self.0, f)
    }
}

/// Writes `value` at the program's `va` in the current space, if it is
/// aligned, mapped and writable; false otherwise, writing nothing.
pub(crate) fn put_user_u32(va: UserAddr, value: u32) -> bool {
    let ok = va.is_aligned(4) && user_range(va.0 as usize, 4, true);
    if ok {
        // SAFETY: `va` is aligned, mapped and writable in the current
        // space (made so just above).
        unsafe { ptr::write_volatile(va.0 as *mut u32, value) };
    }
    ok
}

/// Copies `data` to the program's memory at `va` in the current space (a
/// frame is built in the kernel's memory, then copied: program memory is
/// never a Rust reference, `Ctx::read_user_bytes`). False if it isn't
/// mapped and writable, writing nothing.
pub(crate) fn copy_out(va: UserAddr, data: &[u8]) -> bool {
    if !user_range(va.0 as usize, data.len(), true) {
        return false;
    }
    // SAFETY: mapped and writable in the current space (made so just
    // above); `data` is the kernel's.
    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), va.0 as *mut u8, data.len()) };
    true
}

/// Copies the program's memory at `va` in the current space into `out`.
/// False if it isn't mapped.
pub(crate) fn copy_in(va: UserAddr, out: &mut [u8]) -> bool {
    if !user_range(va.0 as usize, out.len(), false) {
        return false;
    }
    // SAFETY: mapped in the current space (made so just above); `out` is
    // the kernel's.
    unsafe { ptr::copy_nonoverlapping(va.0 as *const u8, out.as_mut_ptr(), out.len()) };
    true
}

/// Returns the next-level table under `parent[idx]`, creating it if needed.
fn next_table(parent: usize, idx: usize) -> usize {
    let entry = table(parent)[idx];
    if !desc::is_valid(entry) {
        let t = alloc_frame();
        table(parent)[idx] = t as u64 | TABLE;
        t
    } else {
        assert!(
            desc::is_table(entry),
            "address range is covered by a kernel block mapping"
        );
        (entry & ADDR_MASK) as usize
    }
}

/// The level-3 table for `va`, made with the tables above it if missing.
fn l3_table_made(va: usize) -> usize {
    l3_made_in(loaded_root(), va)
}

/// The level-3 table for `va`, if there is one, to read.
fn l3_table(va: usize) -> Option<usize> {
    let (l2, i2) = l2_entry(va)?;
    next(table(l2)[i2])
}

/// The L2 table above `va`'s level-3 table and the entry's index in it, if
/// it points to a table.
fn l2_entry(va: usize) -> Option<(usize, usize)> {
    let mut t = loaded_root();
    for level in 0..2 {
        t = next(table(t)[index(va, level)])?;
    }
    next(table(t)[index(va, 2)]).map(|_| (t, index(va, 2)))
}

fn is_user_va(va: usize) -> bool {
    va < VA_LIMIT && !KERNEL_REGION.contains(&va) && !DEVICE_REGION.contains(&va)
}

/// Asserts the calling core has an address space loaded, not the
/// kernel's table, which every new space copies.
fn in_a_space() {
    assert!(
        loaded_root() != TEMPLATE.load(Ordering::Relaxed),
        "user pages mapped with the kernel's table loaded"
    );
}

/// Maps a zeroed page at user address `va` (rounded down to a page) with
/// read/write/execute access for the program. Does nothing if already mapped.
///
/// Shortcut: all user pages are RWX; ELF segment permissions are ignored.
pub fn map_user_page(va: usize) {
    let va = align_down(va, PAGE_SIZE);
    assert!(
        is_user_va(va),
        "cannot map user page at {va:#x}: reserved for the kernel or out of range"
    );
    in_a_space();
    let entry = &mut table(l3_table_made(va))[index(va, 3)];
    if !desc::is_valid(*entry) {
        *entry = alloc_frame() as u64 | USER_PAGE;
    }
}

/// Maps user page `va` (page-aligned) to the physical frame `pa`, shared
/// and read-only. The frame holds file contents that must never change (a
/// program's code, a library). It's embedded in the kernel image, or a
/// frame of [`Bytes`](crate::Bytes), which the mapping holds until it goes.
/// The first write to the page, by the program or the kernel, gives it a
/// private copy ([`copy_on_write`]). Replaces whatever `va` mapped before.
/// Callers must [`sync`] afterwards, as with [`map_user_page`].
pub fn map_user_shared(va: usize, pa: usize) {
    assert!(
        va.is_multiple_of(PAGE_SIZE) && pa.is_multiple_of(PAGE_SIZE) && is_user_va(va),
        "bad shared mapping {va:#x} -> {pa:#x}"
    );
    assert!(
        holders(pa) > 0,
        "a shared mapping of a frame nobody holds ({pa:#x})"
    );
    in_a_space();
    hold_frame(pa);
    set_pte(va, desc::read_only(pa as u64 | USER_PAGE) | SHARED);
    SHARED_PAGES.fetch_add(1, Ordering::Relaxed);
}

/// Pages mapped shared so far, how many of them were copied on write, and
/// how many taken by their last holder instead, for the summary.
pub static SHARED_PAGES: AtomicUsize = AtomicUsize::new(0);
pub static COPIED_PAGES: AtomicUsize = AtomicUsize::new(0);
pub static TAKEN_PAGES: AtomicUsize = AtomicUsize::new(0);

/// Writes the level-3 entry for `va`. Something mapped there before is
/// replaced break before make, as other cores may run the space: the
/// entry cleared, its translations dropped, then the new one written. The
/// page it replaces goes ([`drop_page`]) once no core can reach it.
fn set_pte(va: usize, entry: u64) {
    let l3 = l3_table_made(va);
    let old = table(l3)[index(va, 3)];
    if desc::is_valid(old) {
        table(l3)[index(va, 3)] = 0;
        invalidate_page(va, loaded_elsewhere_now());
        drop_page(old);
    }
    table(l3)[index(va, 3)] = entry;
}

/// Unmaps the pages in `start..end` (page-aligned) that are mapped,
/// freeing private ones (`munmap`). Returns how many were mapped. Skips
/// 2 MiB at a time where no page table exists. Demand-zero reservations
/// stay: touching an unmapped page again gives a zero page.
///
/// The pages' translations are dropped together at the end: the entries
/// written, one barrier, an invalidation per page, one barrier to
/// complete them. Past [`FLUSH_PAGES`] pages the whole TLB is flushed
/// instead: a program leaving unmaps thousands of pages (Node: about
/// 8,000), and refilling the TLB costs less than invalidating each.
pub fn unmap_range(start: usize, end: usize) -> usize {
    const BLOCK: usize = PAGE_SIZE * 512;
    let mut freed = 0;
    // The first pages' addresses and entries; the rest's entries.
    let mut dropped = [(0usize, 0u64); FLUSH_PAGES];
    let mut more: Vec<u64> = Vec::new();
    let mut va = start;
    while va < end {
        if !is_user_va(va) {
            va += PAGE_SIZE;
            continue;
        }
        let Some((l2, i2)) = l2_entry(va) else {
            va = align_down(va, BLOCK) + BLOCK;
            continue;
        };
        let l3 = own_l3(l2, i2);
        let slot = &mut table(l3)[index(va, 3)];
        let old = mem::replace(slot, 0);
        if desc::is_valid(old) {
            match dropped.get_mut(freed) {
                Some(d) => *d = (va, old),
                None => more.push(old),
            }
            freed += 1;
        }
        va += PAGE_SIZE;
    }
    if freed == 0 {
        return 0;
    }
    let others = loaded_elsewhere_now();
    if freed <= FLUSH_PAGES {
        crate::arch::invalidate_pages(dropped[..freed].iter().map(|&(va, _)| va), others);
    } else {
        invalidate_all(others);
    }
    // Freed once no core can reach them through a stale translation (the
    // kernel reaches frames through its own mapping).
    for &(_, e) in dropped.iter().take(freed) {
        drop_page(e);
    }
    for e in more {
        drop_page(e);
    }
    freed
}

/// Pages [`unmap_range`] drops one by one before it flushes the whole TLB
/// instead.
const FLUSH_PAGES: usize = 64;

fn pte(va: usize) -> Option<u64> {
    if !is_user_va(va) {
        return None;
    }
    let entry = table(l3_table(va)?)[index(va, 3)];
    desc::is_table(entry).then_some(entry)
}

/// If `va`'s page is shared, makes it private and returns true: a
/// faulting write can be retried. Also true if it's private and writable
/// already: another thread of the space made it so since the write
/// faulted.
///
/// A page no one else holds any more (the other side of a fork exec'd, a
/// snapshot was freed) is taken as it is; any other is copied. Only its
/// holder can give a page another holder (sharing its space, under its
/// domain lock, which the caller holds), so a count of one stays one.
///
/// A page taken keeps its frame and only becomes writable: a core holding
/// its read-only translation faults on a write and drops it there (the
/// first case), so no other core is interrupted for it. A copy changes
/// the frame, so every core running the space must drop the old
/// translation first, which on x86 interrupts them and waits for them (a
/// shootdown). Then the space's other shared pages of the same
/// [`COW_GROUP`] pages go along, taken or copied, for one shootdown: they
/// are mostly a cloned heap's, written soon after.
///
/// A stopped process's clone that knows what it will write
/// ([`clone_space`]) makes all of that its own at its first copy.
pub fn copy_on_write(va: usize) -> bool {
    let page = align_down(va, PAGE_SIZE);
    let Some(entry) = pte(page) else {
        return false;
    };
    if entry & SHARED == 0 {
        // Another thread of the space copied or took it meanwhile, if
        // it's writable now. This core may still hold the read-only
        // translation, which a fault drops on x86 but not on AArch64.
        let writable = desc::is_valid(entry) && desc::is_user(entry) && desc::is_writable(entry);
        if writable {
            invalidate_page(page, 0);
        }
        return writable;
    }
    let known = with_clones(current_space(), |c| {
        c.it.take_if(|it| matches!(it, written::Clone::Knows(_)))
    });
    if let Some(written::Clone::Knows(pages)) = known {
        for (base, which) in pages.iter() {
            if let Some((l2, i2)) = l2_entry(*base) {
                own_pages(own_l3(l2, i2), *base, which, loaded_elsewhere_now());
            }
        }
        if pte(page).is_some_and(|e| e & SHARED == 0) {
            return true;
        }
    }
    // Its own table first: taking a shared one holds every page again.
    let l3 = l3_table_made(page);
    let i = index(page, 3);
    let old = (table(l3)[i] & ADDR_MASK) as usize;
    if holders(old) == 1 {
        table(l3)[i] = taken_frame(old) as u64 | USER_PAGE;
        invalidate_page(page, 0); // this core's, read-only
        return true;
    }
    let others = loaded_elsewhere_now();
    if others == 0 {
        // No other core to reach: just this page.
        let new = copied_frame(old);
        table(l3)[i] = 0;
        invalidate_page(page, 0);
        table(l3)[i] = new as u64 | USER_PAGE;
        drop_page(old as u64 | SHARED);
        count_copied(page - i * PAGE_SIZE, &written::bits(core::iter::once(i)));
        return true;
    }
    let first = i & !(COW_GROUP - 1);
    let group = written::bits(first..first + COW_GROUP);
    let base = page - i * PAGE_SIZE;
    count_copied(base, &own_pages(l3, base, &group, others));
    true
}

/// A clone that counts what it copies ([`clone_space`]) copied the pages
/// `which` of the 2 MiB at `base`.
fn count_copied(base: usize, which: &written::Bits) {
    with_clones(current_space(), |c| {
        if let Some(written::Clone::Counts(w)) = &c.it {
            w.copied(base, which);
        }
    });
}

/// Makes the shared pages among `which` of the 2 MiB at `base`, which L3
/// table `l3` (the current space's own) maps, the space's own too: taken or
/// copied. Returns which those were. Break before make, for all of them:
/// the entries cleared, their translations dropped at once, here and on
/// the cores `others`, then the new ones written.
fn own_pages(l3: usize, base: usize, which: &written::Bits, others: u64) -> written::Bits {
    let l3 = table(l3);
    let shared = written::bits((0..512).filter(|&i| {
        let e = l3[i];
        written::has(which, i) && desc::is_valid(e) && desc::is_user(e) && e & SHARED != 0
    }));
    let pages = || (0..512).filter(|&i| written::has(&shared, i));
    let mut old = [0u64; 512];
    for i in pages() {
        old[i] = mem::replace(&mut l3[i], 0);
    }
    match pages().count() {
        0 => return shared,
        1..=FLUSH_PAGES => crate::arch::invalidate_pages(pages().map(|i| base + i * PAGE_SIZE), others),
        _ => invalidate_all(others),
    }
    for i in pages() {
        let frame = (old[i] & ADDR_MASK) as usize;
        l3[i] = if holders(frame) == 1 {
            taken_frame(frame) as u64 | USER_PAGE
        } else {
            let copy = copied_frame(frame);
            drop_page(old[i]);
            copy as u64 | USER_PAGE
        };
    }
    shared
}

/// Shared pages made private together, when other cores must drop the
/// old translations ([`copy_on_write`]): 64 KiB.
const COW_GROUP: usize = 16;

/// Frame `frame`, which no one else holds, as the space's own: with no
/// count.
fn taken_frame(frame: usize) -> usize {
    unhold_frame(frame);
    TAKEN_PAGES.fetch_add(1, Ordering::Relaxed);
    frame
}

/// A fresh frame holding a copy of frame `old`.
fn copied_frame(old: usize) -> usize {
    // The copy writes all of it: zeroing first would double the writes.
    let frame = alloc_frame_unzeroed();
    // SAFETY: both are whole frames of RAM, identity-mapped; `frame` is
    // fresh, so they don't overlap.
    unsafe { ptr::copy_nonoverlapping(old as *const u8, frame as *mut u8, PAGE_SIZE) };
    // The page may hold code (a JIT's), and the frame other code before,
    // so instruction fetch must see the copy.
    sync_icache(frame, frame + PAGE_SIZE);
    COPIED_PAGES.fetch_add(1, Ordering::Relaxed);
    frame
}

/// Demand-zero regions: user address ranges that are reserved but get their
/// pages only when first touched (by the program, or by the kernel through
/// [`user_range`]). Anonymous `mmap` uses these, so a program can reserve
/// far more address space than there is RAM (Go reserves ~600 MiB at startup).
/// Each address space has its own.
const MAX_LAZY: usize = 64;
#[derive(Clone, Copy)]
struct LazyRegions {
    ranges: [(usize, usize); MAX_LAZY],
    len: usize,
}

/// True if `start..end` (page-aligned outwards) is user memory a program
/// may have: not empty, below [`VA_LIMIT`], clear of the kernel's and the
/// devices' regions. A program's segments are checked with it before
/// they're mapped.
pub(crate) fn user_span(start: usize, end: usize) -> bool {
    if start >= end || end > VA_LIMIT {
        return false;
    }
    let (start, end) = (align_down(start, PAGE_SIZE), align_up(end, PAGE_SIZE));
    let overlaps = |r: &Range<usize>| start < r.end && end > r.start;
    !overlaps(&KERNEL_REGION) && !overlaps(&DEVICE_REGION)
}

/// Reserves `start..end` (page-aligned outwards) as demand-zero memory:
/// pages are mapped, zeroed, on first access. Adjacent or overlapping
/// reservations are merged. Pages already mapped keep their contents.
/// Returns false, reserving nothing, if the range overlaps the kernel's,
/// exceeds the address space, or would be one region more than a space
/// holds (`MAX_LAZY`): `mmap`'s `ENOMEM`, as Linux's at its map count.
pub fn reserve_lazy(start: usize, end: usize) -> bool {
    if !user_span(start, end) {
        return false;
    }
    let (start, end) = (align_down(start, PAGE_SIZE), align_up(end, PAGE_SIZE));
    with_lazy(current_space(), |l| {
        for r in l.ranges[..l.len].iter_mut() {
            if start <= r.1 && end >= r.0 {
                *r = (r.0.min(start), r.1.max(end));
                return true;
            }
        }
        if l.len == MAX_LAZY {
            return false;
        }
        l.ranges[l.len] = (start, end);
        l.len += 1;
        true
    })
}

/// True if `va` lies in a demand-zero region (mapped yet or not).
pub fn is_lazy(va: usize) -> bool {
    with_lazy(current_space(), |l| {
        l.ranges[..l.len].iter().any(|r| r.0 <= va && va < r.1)
    })
}

/// If `va` is in a demand-zero region and not mapped yet, maps a zeroed
/// page there and returns true: the faulting access can be retried. Also
/// true if it's mapped already: another thread of the space mapped it
/// since the access faulted.
pub fn fault_in(va: usize) -> bool {
    if is_user_mapped(va) {
        // Another thread of the space mapped it meanwhile.
        return true;
    }
    if !is_lazy(va) {
        return false;
    }
    map_user_page(va);
    sync();
    true
}

/// True if the page containing `va` is mapped for the program.
pub fn is_user_mapped(va: usize) -> bool {
    pte(va).is_some_and(desc::is_user)
}

/// Readies `va..va+len` of the current space for the kernel to access
/// directly, page by page in one walk: a demand-zero page not touched yet
/// is mapped, and with `write` a shared page gets its private copy
/// ([`copy_on_write`]). False at the first page that is neither mapped nor
/// demand-zero, or outside the program's addresses; the pages before it
/// stay ready. So no range costs more than the pages it really has.
pub fn user_range(va: usize, len: usize, write: bool) -> bool {
    if len == 0 {
        return true;
    }
    let Some(end) = va.checked_add(len).filter(|&end| end <= VA_LIMIT) else {
        return false;
    };
    let mut page = align_down(va, PAGE_SIZE);
    let mut mapped = false;
    let ready = loop {
        if page >= end {
            break true;
        }
        if !is_user_va(page) {
            break false;
        }
        if !is_user_mapped(page) {
            if !is_lazy(page) {
                break false;
            }
            map_user_page(page);
            mapped = true;
        } else if write {
            copy_on_write(page);
        }
        page += PAGE_SIZE;
    };
    if mapped {
        sync();
    }
    ready
}

/// Makes page-table writes visible to the table walker.
pub fn sync() {
    crate::arch::sync_tables();
}

pub use crate::arch::{clean_dcache, sync_icache};
