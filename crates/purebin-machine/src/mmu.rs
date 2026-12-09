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
//! | `0x0800_0000..0x0A20_0000`  | devices (GIC, UART, ...), kernel only    |
//! | `0x4000_0000..0x6_4000_0000`| RAM identity map (24 GiB), kernel only   |
//! | anything else below 2^48    | free for the program (EL0 pages)         |

use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::ops::Range;
use core::sync::atomic::{AtomicBool, AtomicU16, AtomicUsize, Ordering};
use core::{mem, ptr};

use bitmap_allocator::{BitAlloc, BitAlloc16M};

use crate::cores::{self, MAX_CORES, Padded};
use crate::lock::{Locked, LockedGuard};
use crate::trap;

pub const PAGE_SIZE: usize = 4096;
/// QEMU virt places RAM here.
pub const RAM_START: usize = 0x4000_0000;
/// Must match `-m` in xtask's QEMU command line. Whole GiBs, below the
/// programs' addresses (`process::PIE_BASE`). QEMU and the host give a
/// page RAM only once it's touched, and frames freed are reused first.
pub const RAM_SIZE: usize = 24 << 30;
/// Kernel identity-mapped RAM (an L1 entry per GiB).
pub const KERNEL_REGION: Range<usize> = RAM_START..RAM_START + RAM_SIZE;
/// Device MMIO, mapped with 2 MiB blocks.
pub const DEVICE_REGION: Range<usize> = 0x0800_0000..0x0A20_0000;
/// Exclusive upper bound of virtual addresses (T0SZ = 16).
pub const VA_LIMIT: usize = 1 << 48;

// Descriptor bits.
const VALID: u64 = 1 << 0;
const TABLE_OR_PAGE: u64 = 1 << 1;
const ATTR_NORMAL: u64 = 0 << 2; // MAIR index 0
const ATTR_DEVICE: u64 = 1 << 2; // MAIR index 1
const AP_EL0: u64 = 1 << 6;
const SH_INNER: u64 = 3 << 8;
const AF: u64 = 1 << 10;
/// AP[2]: read-only (at EL0 and EL1).
const AP_RO: u64 = 1 << 7;
const PXN: u64 = 1 << 53;
/// Software bit (ignored by the MMU): this read-only page shares a frame
/// with embedded data; the first write copies it ([`copy_on_write`]).
const SHARED: u64 = 1 << 55;
/// APTable[1] of a table descriptor: no writes to anything under it, at
/// any level. With [`SHARED`] (ignored by the hardware in a table
/// descriptor too), a level-3 table that several spaces point to
/// ([`share_space`]).
const AP_TABLE_RO: u64 = 1 << 62;
const UXN: u64 = 1 << 54;
const ADDR_MASK: u64 = 0x0000_ffff_ffff_f000;

const USER_PAGE: u64 = VALID | TABLE_OR_PAGE | ATTR_NORMAL | AP_EL0 | SH_INNER | AF | PXN;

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
    let _frames = frames();
    if addr + old != NEXT_FRAME.load(Ordering::Relaxed) || new < old {
        return false;
    }
    if (new - old).saturating_add(BULK_HEADROOM) > free_bytes() {
        return false;
    }
    NEXT_FRAME.store(addr + new, Ordering::Relaxed);
    // SAFETY: the bytes past the old end were never handed out, and
    // `NEXT_FRAME` now gives them to this block.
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
    table(root)[0] = l1 as u64 | VALID | TABLE_OR_PAGE;
    cores::of(0).root.store(root, Ordering::Relaxed);
    TEMPLATE.store(root, Ordering::Relaxed);

    // Kernel RAM in 2 MiB blocks: an L2 table per GiB, shared by every
    // address space. Single pages can then be left unmapped, for the
    // stacks' guards.
    for i in RAM_L1 {
        let ram_l2 = alloc_frame();
        for (j, e) in table(ram_l2).iter_mut().enumerate() {
            *e = ((i << 30) + (j << 21)) as u64 | VALID | ATTR_NORMAL | SH_INNER | AF | UXN;
        }
        table(l1)[i] = ram_l2 as u64 | VALID | TABLE_OR_PAGE;
    }
    for guard in trap::stack_guards() {
        unmap_kernel_page((table(l1)[index(guard, 1)] & ADDR_MASK) as usize, guard);
    }

    for pa in DEVICE_REGION.step_by(2 << 20) {
        let l2 = next_table(l1, index(pa, 1));
        table(l2)[index(pa, 2)] = pa as u64 | VALID | ATTR_DEVICE | AF | UXN | PXN;
    }

    #[allow(clippy::identity_op)] // attribute 1 spelled out, though it's 0
    let mair: u64 = 0xff | (0x00 << 8); // 0: normal write-back, 1: device nGnRnE
    let tcr: u64 = 16            // T0SZ: 48-bit VA
        | (1 << 8)               // IRGN0: write-back
        | (1 << 10)              // ORGN0: write-back
        | (3 << 12)              // SH0: inner shareable
        | (1 << 23)              // EPD1: no TTBR1 walks
        | (2 << 30)              // TG1: 4 KiB (must be valid even if unused)
        | (2 << 32); // IPS: 40-bit PA
    let sctlr: u64 = 0x30d0_0800 // RES1 bits
        | (1 << 0)               // M: MMU on
        | (1 << 2)               // C: data cache
        | (1 << 3)               // SA: SP alignment check EL1
        | (1 << 4)               // SA0: SP alignment check EL0
        | (1 << 12)              // I: instruction cache
        | (1 << 14)              // DZE: EL0 may use DC ZVA
        | (1 << 15)              // UCT: EL0 may read CTR_EL0
        | (1 << 16)              // nTWI: EL0 WFI does not trap
        | (1 << 18)              // nTWE: EL0 WFE does not trap
        | (1 << 26); // UCI: EL0 cache maintenance
    // For the other cores, which turn their MMU on before running Rust
    // (`boot`). Written with the MMU off, so to RAM itself, where they
    // read it with theirs off.
    // SAFETY: boot, one core: no other reference to BOOT_REGS.
    unsafe { *ptr::addr_of_mut!(BOOT_REGS) = BootRegs([mair, tcr, root as u64, sctlr]) };
    // SAFETY: boot, before any program: system registers for the
    // translation regime this module set up above (tables built, identity
    // map in place).
    unsafe {
        asm!(
            "msr mair_el1, {mair}",
            "msr tcr_el1, {tcr}",
            "msr ttbr0_el1, {ttbr}",
            "isb",
            "tlbi vmalle1",
            "dsb ish",
            "isb",
            "msr sctlr_el1, {sctlr}",
            "isb",
            // Let EL0 read the counters (CNTVCT/CNTPCT).
            "mov {tmp}, #3",
            "msr cntkctl_el1, {tmp}",
            mair = in(reg) mair,
            tcr = in(reg) tcr,
            ttbr = in(reg) root,
            sctlr = in(reg) sctlr,
            tmp = out(reg) _,
            options(nostack),
        );
    }
    MMU_ON.store(true, Ordering::Relaxed);
}

/// MAIR, TCR, TTBR0 (the kernel's table) and SCTLR, as the boot core set
/// them up, for the other cores (`boot`).
#[repr(C, align(64))]
pub(crate) struct BootRegs([u64; 4]);
#[unsafe(no_mangle)]
pub(crate) static mut BOOT_REGS: BootRegs = BootRegs([0; 4]);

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
    trap::stack_guards().any(|g| (g..g + PAGE_SIZE).contains(&addr))
}

/// Leaves the kernel RAM page at `addr` unmapped, splitting its 2 MiB
/// block into pages first.
fn unmap_kernel_page(ram_l2: usize, addr: usize) {
    let j = index(addr, 2);
    let e2 = table(ram_l2)[j];
    let l3 = if e2 & TABLE_OR_PAGE == 0 {
        let base = align_down(addr, 2 << 20);
        let l3 = alloc_frame();
        for (k, e) in table(l3).iter_mut().enumerate() {
            *e = (base + k * PAGE_SIZE) as u64
                | VALID
                | TABLE_OR_PAGE
                | ATTR_NORMAL
                | SH_INNER
                | AF
                | UXN;
        }
        table(ram_l2)[j] = l3 as u64 | VALID | TABLE_OR_PAGE;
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
}

// SAFETY: `root` and `doomed` are atomic; `lazy` is touched by one core at
// a time (`with_lazy`).
unsafe impl Sync for Space {}
static SPACES: [Space; MAX_SPACES] = [const {
    Space {
        root: AtomicUsize::new(0),
        doomed: AtomicBool::new(false),
        lazy: UnsafeCell::new(LazyRegions {
            ranges: [(0, 0); MAX_LAZY],
            len: 0,
        }),
    }
}; MAX_SPACES];
/// Each core's current address space.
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

/// The calling core's current address space.
fn current_space() -> usize {
    cores::mine().space.load(Ordering::Relaxed)
}

/// True if another core has address space `idx` loaded: a thread of it
/// runs there.
pub fn loaded_elsewhere(idx: usize) -> bool {
    let root = root_of(idx);
    let me = cores::index();
    (0..cores::count()).any(|c| c != me && cores::of(c).root.load(Ordering::Relaxed) == root)
}

/// True if the calling core has address space `idx` loaded.
pub fn loaded_here(idx: usize) -> bool {
    loaded_root() == root_of(idx)
}

/// True if a core, maybe the caller, has address space `idx` loaded.
pub fn loaded_anywhere(idx: usize) -> bool {
    let root = root_of(idx);
    (0..cores::count()).any(|c| cores::of(c).root.load(Ordering::Relaxed) == root)
}

/// After a change to the current space's tables (written, not yet
/// invalidated): true if another core has the space loaded, a thread of
/// its process running there, so the invalidation must reach that core's
/// TLB too. A core that loads the space later sees the change: it
/// publishes its root before it flushes its TLB and walks the tables
/// (`switch_to_table`), and the barrier here orders the change before
/// the look at the roots.
fn loaded_elsewhere_now() -> bool {
    // SAFETY: a barrier only.
    unsafe { asm!("dsb ish", options(nostack)) };
    loaded_elsewhere(current_space())
}

/// Drops the TLB entries for page `va` of the current space: on every
/// core if `everywhere`, else on this one.
fn invalidate_page(va: usize, everywhere: bool) {
    let page = (va >> 12) as u64;
    // SAFETY: TLB maintenance only.
    unsafe {
        if everywhere {
            asm!("dsb ishst", "tlbi vaae1is, {}", "dsb ish", "isb", in(reg) page, options(nostack));
        } else {
            asm!("dsb ishst", "tlbi vaae1, {}", "dsb ish", "isb", in(reg) page, options(nostack));
        }
    }
}

/// Drops every TLB entry: on every core if `everywhere`, else on this
/// one.
fn invalidate_all(everywhere: bool) {
    // SAFETY: TLB maintenance only.
    unsafe {
        if everywhere {
            asm!(
                "dsb ishst",
                "tlbi vmalle1is",
                "dsb ish",
                "isb",
                options(nostack)
            );
        } else {
            asm!(
                "dsb ishst",
                "tlbi vmalle1",
                "dsb ish",
                "isb",
                options(nostack)
            );
        }
    }
}

/// The calling core loads the kernel's table alone, while it has nothing
/// to run, so other cores may run what it ran.
pub fn park() {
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
        table(l1)[i] = if !RAM_L1.contains(&i) && entry & VALID != 0 && entry & TABLE_OR_PAGE != 0 {
            let l2 = alloc_frame();
            *table(l2) = *table((entry & ADDR_MASK) as usize);
            l2 as u64 | (entry & !ADDR_MASK)
        } else {
            entry
        };
    }
    table(root)[0] = l1 as u64 | VALID | TABLE_OR_PAGE;
    SPACES[idx].root.store(root, Ordering::Relaxed);
    idx
}

/// The table an entry points to (valid, not a block).
fn next(entry: u64) -> Option<usize> {
    (entry & VALID != 0 && entry & TABLE_OR_PAGE != 0).then_some((entry & ADDR_MASK) as usize)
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

/// Calls `f` with each L3 table of program pages under `root`, and the
/// address its range starts at.
fn user_l3_tables(root: usize, mut f: impl FnMut(usize, usize)) {
    user_l3_entries(root, |base, l2, i2| {
        f(base, (table(l2)[i2] & ADDR_MASK) as usize);
    });
}

/// The level-3 table for `va` under root table `root`, made with the
/// tables above it if missing, and the space's own ([`own_l3`]).
fn l3_made_in(root: usize, va: usize) -> usize {
    let l2 = next_table(next_table(root, index(va, 0)), index(va, 1));
    let i2 = index(va, 2);
    if table(l2)[i2] & (VALID | SHARED) == VALID | SHARED {
        return own_l3(l2, i2);
    }
    next_table(l2, i2)
}

/// Before a change under entry `i2` of L2 table `l2`, of the calling
/// core's loaded space: if the L3 table there is shared ([`share_space`]),
/// the space gets its own. That's a copy, holding every page again, or the
/// table itself if no other space has it: then no other can get it, since
/// only a space no program runs in is shared. Its pages stay shared, each
/// copied on its first write ([`copy_on_write`]). Returns the table.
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
        for e3 in table(copy).iter().filter(|e| **e & VALID != 0) {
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
    table(l2)[i2] = own as u64 | VALID | TABLE_OR_PAGE;
    sync();
    own
}

/// Frees L3 table `l3`, which no space has any more, and lets go of its
/// pages.
fn release_l3(l3: usize) {
    for e3 in table(l3).iter() {
        if e3 & VALID != 0 {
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
    SPACES[idx].doomed.store(false, Ordering::Relaxed);
    SPACES[idx].root.store(0, Ordering::Relaxed);
}

/// A new address space sharing space `src`'s program pages, each copied on
/// its first write in either ([`copy_on_write`]). It's for the space of a
/// stopped process ([`Stopped`](crate::process::Stopped)), which no
/// program runs in again: a core that still has it loaded forgets its
/// translations, made read-only here. The demand-zero regions are the
/// same. Returns its number.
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
                if *e3 & (VALID | SHARED) == VALID {
                    hold_frame((*e3 & ADDR_MASK) as usize); // `src`'s, now shared
                    *e3 |= AP_RO | SHARED;
                }
            }
            hold_frame(l3); // `src`'s
            table(l2)[i2] = entry | SHARED | AP_TABLE_RO;
        }
        hold_frame(l3);
        let to_l2 = next_table(next_table(to, index(base, 0)), index(base, 1));
        table(to_l2)[index(base, 2)] = table(l2)[i2];
    });
    if loaded_anywhere(src) {
        // SAFETY: TLB maintenance only, on every core: `src`'s pages are
        // read-only now.
        unsafe {
            asm!(
                "dsb ishst",
                "tlbi vmalle1is",
                "dsb ish",
                "isb",
                options(nostack)
            )
        };
    }
    let lazy = with_lazy(src, |l| *l);
    with_lazy(idx, |l| *l = lazy);
    idx
}

/// A new address space with a copy of space `src`'s program pages
/// (`fork`). Private pages are copied now, not shared copy-on-write
/// between running processes. Shared ones (embedded data) stay shared. The
/// demand-zero regions are the same. Returns its number.
pub fn copy_space(src: usize) -> usize {
    let idx = new_space();
    let (from, to) = (root_of(src), root_of(idx));
    user_l3_tables(from, |base, l3| {
        let new_l3 = l3_made_in(to, base);
        for k in 0..512 {
            let e3 = table(l3)[k];
            if e3 & VALID == 0 {
                continue;
            }
            table(new_l3)[k] = if e3 & SHARED != 0 {
                hold_frame((e3 & ADDR_MASK) as usize);
                e3
            } else {
                let frame = alloc_frame();
                let old = (e3 & ADDR_MASK) as usize;
                // SAFETY: both are whole frames of RAM, identity-mapped;
                // `frame` is fresh, so they don't overlap.
                unsafe { ptr::copy_nonoverlapping(old as *const u8, frame as *mut u8, PAGE_SIZE) };
                frame as u64 | (e3 & !ADDR_MASK)
            };
        }
    });
    let lazy = with_lazy(src, |l| *l);
    with_lazy(idx, |l| *l = lazy);
    idx
}

/// Loads root table `root` into TTBR0. There are no ASIDs, so it forgets
/// the old table's translations and any instructions cached for its
/// addresses.
///
/// The instruction cache is invalidated here even where it is physically
/// tagged (an `ic iallu`: ~50 ns accelerated, beside the TLB's refill):
/// code the kernel copies without [`sync_icache`] (a fork's pages, an
/// `mremap`'s) is then fetched afresh by any core that runs it, with no
/// rule for each copy to follow.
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
    // (`new_space`): the kernel's code, stack and RAM stay mapped.
    unsafe {
        asm!(
            // The root published (`loaded_elsewhere_now`) before this
            // core flushes its TLB and walks the table.
            "dsb ish",
            "msr ttbr0_el1, {}",
            "isb",
            "tlbi vmalle1",
            "dsb ish",
            "ic iallu",
            "dsb ish",
            "isb",
            in(reg) root,
            options(nostack),
        );
    }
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
    let previous = current_space();
    switch_space(space);
    let ok = va.is_multiple_of(4) && user_range(va, 4, true);
    if ok {
        // SAFETY: `va` is aligned, mapped and writable in `space` (made
        // so just above); `space` is the current one.
        unsafe { ptr::write_volatile(va as *mut u32, value) };
    }
    switch_space(previous);
    ok
}

/// Returns the next-level table under `parent[idx]`, creating it if needed.
fn next_table(parent: usize, idx: usize) -> usize {
    let entry = table(parent)[idx];
    if entry & VALID == 0 {
        let t = alloc_frame();
        table(parent)[idx] = t as u64 | VALID | TABLE_OR_PAGE;
        t
    } else {
        assert!(
            entry & TABLE_OR_PAGE != 0,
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
    let entry = &mut table(l3_table_made(va))[index(va, 3)];
    if *entry & VALID == 0 {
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
    hold_frame(pa);
    set_pte(va, pa as u64 | USER_PAGE | AP_RO | SHARED);
    SHARED_PAGES.fetch_add(1, Ordering::Relaxed);
}

/// Pages mapped shared so far, and how many of them were copied on write,
/// for the summary.
pub static SHARED_PAGES: AtomicUsize = AtomicUsize::new(0);
pub static COPIED_PAGES: AtomicUsize = AtomicUsize::new(0);

/// Writes the level-3 entry for `va`. Something mapped there before is
/// replaced break before make, as other cores may run the space: the
/// entry cleared, its translations dropped, then the new one written. The
/// page it replaces goes ([`drop_page`]) once no core can reach it.
fn set_pte(va: usize, entry: u64) {
    let l3 = l3_table_made(va);
    let old = table(l3)[index(va, 3)];
    if old & VALID != 0 {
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
        if old & VALID != 0 {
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
    let everywhere = loaded_elsewhere_now();
    if freed <= FLUSH_PAGES {
        // SAFETY: TLB maintenance only: the entries' writes are seen by
        // the table walker, then their stale translations are dropped.
        unsafe {
            asm!("dsb ishst", options(nostack));
            for &(va, _) in &dropped[..freed] {
                let page = (va >> 12) as u64;
                if everywhere {
                    asm!("tlbi vaae1is, {}", in(reg) page, options(nostack));
                } else {
                    asm!("tlbi vaae1, {}", in(reg) page, options(nostack));
                }
            }
            asm!("dsb ish", "isb", options(nostack));
        }
    } else {
        invalidate_all(everywhere);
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
    (entry & VALID != 0 && entry & TABLE_OR_PAGE != 0).then_some(entry)
}

/// True if the page holding `va` is a shared (copy-on-write) page.
pub fn is_shared(va: usize) -> bool {
    pte(va).is_some_and(|e| e & SHARED != 0)
}

/// If `va`'s page is shared, replaces it with a private copy and returns
/// true: a faulting write can be retried. Also true if it's private and
/// writable already: another thread of the space copied it since the
/// write faulted.
pub fn copy_on_write(va: usize) -> bool {
    let page = align_down(va, PAGE_SIZE);
    let Some(entry) = pte(page) else {
        return false;
    };
    if entry & SHARED == 0 {
        // Another thread of the space copied it meanwhile, if it's
        // writable now.
        return entry & VALID != 0 && entry & AP_EL0 != 0 && entry & AP_RO == 0;
    }
    // The copy writes all of it: zeroing first would double the writes.
    let frame = alloc_frame_unzeroed();
    let old = (entry & ADDR_MASK) as usize;
    // SAFETY: both are whole frames of RAM, identity-mapped; `frame` is
    // fresh, so they don't overlap.
    unsafe { ptr::copy_nonoverlapping(old as *const u8, frame as *mut u8, PAGE_SIZE) };
    // The page may hold code (a JIT's), and the frame other code before,
    // so instruction fetch must see the copy.
    sync_icache(frame, frame + PAGE_SIZE);
    set_pte(page, frame as u64 | USER_PAGE);
    COPIED_PAGES.fetch_add(1, Ordering::Relaxed);
    true
}

/// Replaces `va`'s page with a fresh zeroed one, for a new anonymous
/// mapping over a shared page: zeroing it in place would copy it first.
pub fn replace_with_zero_page(va: usize) {
    let page = align_down(va, PAGE_SIZE);
    set_pte(page, alloc_frame() as u64 | USER_PAGE);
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

/// Reserves `start..end` (page-aligned outwards) as demand-zero memory:
/// pages are mapped, zeroed, on first access. Adjacent or overlapping
/// reservations are merged. Pages already mapped keep their contents.
/// Returns false, reserving nothing, if the range overlaps the kernel's,
/// exceeds the address space, or would be one region more than a space
/// holds (`MAX_LAZY`): `mmap`'s `ENOMEM`, as Linux's at its map count.
pub fn reserve_lazy(start: usize, end: usize) -> bool {
    let (start, end) = (align_down(start, PAGE_SIZE), align_up(end, PAGE_SIZE));
    let overlaps = |r: &Range<usize>| start < r.end && end > r.start;
    if end > VA_LIMIT || start >= end || overlaps(&KERNEL_REGION) || overlaps(&DEVICE_REGION) {
        return false;
    }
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
    pte(va).is_some_and(|e| e & AP_EL0 != 0)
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
    // SAFETY: barriers only.
    unsafe { asm!("dsb ishst", "isb", options(nostack)) };
}

/// Writes `start..end` from the data cache back to RAM, so that an observer
/// reading physical memory directly (the host, via QEMU) sees it.
pub fn clean_dcache(start: usize, end: usize) {
    // SAFETY: cache maintenance on lines the caller's range covers; it
    // changes no data.
    each_dcache_line(start, end, |a| unsafe {
        asm!("dc cvac, {}", in(reg) a, options(nostack))
    });
    // SAFETY: a barrier only.
    unsafe { asm!("dsb sy", options(nostack)) };
}

/// Makes freshly written code in `start..end` visible to instruction fetch.
/// Only the maintenance the CPU needs, as `CTR_EL0` says (and Linux does):
/// with IDC, instruction fetch sees the data cache, so no line is cleaned
/// to the point of unification; with DIC, the instruction cache keeps up
/// by itself. Apple's CPUs under HVF have IDC, not DIC. The instruction
/// cache is invalidated whole: per line, a page's 64 lines cost more than
/// that (measured on a copy-on-write fault: ~300 ns against ~120).
pub fn sync_icache(start: usize, end: usize) {
    let ctr: u64;
    // SAFETY: reading CTR_EL0 has no effect.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
    if ctr & CTR_IDC == 0 {
        // SAFETY: cache maintenance on lines the caller's range covers; it
        // changes no data.
        each_dcache_line(start, end, |a| unsafe {
            asm!("dc cvau, {}", in(reg) a, options(nostack))
        });
    }
    // SAFETY: barriers only.
    unsafe { asm!("dsb ish", options(nostack)) };
    if ctr & CTR_DIC == 0 {
        // SAFETY: an instruction-cache invalidation and a barrier only.
        unsafe { asm!("ic ialluis", "dsb ish", options(nostack)) };
    }
    // SAFETY: a barrier only.
    unsafe { asm!("isb", options(nostack)) };
}

/// `CTR_EL0.IDC`: cleaning the data cache isn't needed for instruction
/// fetch to see data.
const CTR_IDC: u64 = 1 << 28;
/// `CTR_EL0.DIC`: invalidating the instruction cache isn't needed.
const CTR_DIC: u64 = 1 << 29;

/// Calls `op` with each data-cache line's address in `start..end`. None
/// for an empty range, whose pointer may be dangling (an empty slice's).
fn each_dcache_line(start: usize, end: usize, op: impl Fn(usize)) {
    if start >= end {
        return;
    }
    let ctr: u64;
    // SAFETY: reading CTR_EL0 has no effect.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
    let line = 4usize << ((ctr >> 16) & 0xf);
    let mut a = align_down(start, line);
    while a < end {
        op(a);
        a += line;
    }
}
