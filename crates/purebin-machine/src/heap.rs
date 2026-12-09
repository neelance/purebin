//! The kernel heap: lets kernel code use `alloc` (`Box`, `Rc`, `Vec`,
//! `String`) for its own data. Process memory is separate ([`mmu`] and
//! `purebin_posix::mem`).
//!
//! - Small blocks (up to 2 KiB) come in power-of-two size classes from 16
//!   bytes, carved from 64 KiB chunks of RAM. Freed blocks go on a list per
//!   class and are reused; a block is aligned to its size.
//! - Larger blocks are whole pages from [`mmu::alloc_contiguous`], given
//!   back to it when freed ([`mmu::free_contiguous`]). Their frames are
//!   free again, for programs or, joined with freed neighbours, for the
//!   next contiguous block. So a decompressed store path's NAR (hundreds
//!   of MB) is RAM again once unpacked.
//!
//! Shortcuts: chunks of small blocks are never given back, freed
//! neighbors are not merged, and alignments above 4 KiB fail. Running out
//! of RAM panics ("memory allocation of N bytes failed").
//!
//! Like everything else, the heap is only linked into a kernel that uses
//! it: nothing the machine always runs allocates (`programs/hello-asm`
//! checks).

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr;

use crate::lock::Lock;
use crate::mmu::{self, PAGE_SIZE, align_up};

const MIN_BLOCK: usize = 16;
/// Size classes 16, 32, ..., 2048.
const CLASSES: usize = 8;
const MAX_SMALL: usize = MIN_BLOCK << (CLASSES - 1);
const CHUNK: usize = 64 << 10;

/// A free small block (the list link lives in the block itself).
struct FreeBlock {
    next: *mut FreeBlock,
}

struct State {
    free: [*mut FreeBlock; CLASSES],
    /// The rest of the current chunk, where new small blocks come from.
    bump: usize,
    bump_end: usize,
    in_use: usize,
    reserved: usize,
}

struct Heap(UnsafeCell<State>);

/// The lock of the heap's state. Page blocks come from the frame
/// allocator, which has its own (`mmu::MEM`), taken after this one.
static LOCK: Lock = Lock::new();

// SAFETY: `LOCK`: the state is never touched from two places at once.
unsafe impl Sync for Heap {}

#[global_allocator]
static HEAP: Heap = Heap(UnsafeCell::new(State {
    free: [ptr::null_mut(); CLASSES],
    bump: 0,
    bump_end: 0,
    in_use: 0,
    reserved: 0,
}));

/// How much the heap holds.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
    /// Bytes in live allocations, rounded up to their size class or to
    /// pages.
    pub in_use: usize,
    /// Bytes of RAM it holds: its small-block chunks and its live page
    /// blocks.
    pub reserved: usize,
}

pub fn stats() -> Stats {
    let _heap = LOCK.guard();
    // SAFETY: `LOCK`, and the allocator never runs inside itself: this is
    // the only reference to the state while it lives.
    let s = unsafe { &*HEAP.0.get() };
    Stats {
        in_use: s.in_use,
        reserved: s.reserved,
    }
}

/// The size class for `layout`, or `None` for a page-sized allocation.
fn class(layout: Layout) -> Option<usize> {
    let size = layout.size().max(layout.align()).max(MIN_BLOCK);
    (size <= MAX_SMALL).then(|| (size.next_power_of_two() / MIN_BLOCK).trailing_zeros() as usize)
}

fn pages(layout: Layout) -> usize {
    align_up(layout.size().max(1), PAGE_SIZE)
}

impl State {
    fn alloc_small(&mut self, class: usize) -> *mut u8 {
        let size = MIN_BLOCK << class;
        let head = self.free[class];
        if !head.is_null() {
            // SAFETY: a block on a free list was given back by `dealloc`
            // (of this class, at least a `FreeBlock` in size and alignment)
            // and nothing else uses it.
            self.free[class] = unsafe { (*head).next };
            self.in_use += size;
            return head.cast();
        }
        let mut at = align_up(self.bump, size);
        if self.bump == 0 || at + size > self.bump_end {
            // The rest of the old chunk (under 2 KiB) is left unused.
            let Some(chunk) = mmu::alloc_contiguous(CHUNK) else {
                return ptr::null_mut();
            };
            self.reserved += CHUNK;
            (self.bump, self.bump_end) = (chunk, chunk + CHUNK);
            at = chunk;
        }
        self.bump = at + size;
        self.in_use += size;
        at as *mut u8
    }
}

/// The heap's state, while the caller holds [`LOCK`].
fn state() -> &'static mut State {
    debug_assert!(LOCK.held());
    // SAFETY: `LOCK`, and the allocator never runs inside itself: no caller
    // keeps the reference.
    unsafe { &mut *HEAP.0.get() }
}

/// A block of whole pages. The frame allocator zeroes it, without the
/// heap's lock.
fn alloc_pages(size: usize) -> *mut u8 {
    let Some(addr) = mmu::alloc_contiguous(size) else {
        return ptr::null_mut();
    };
    let _heap = LOCK.guard();
    let s = state();
    s.reserved += size;
    s.in_use += size;
    addr as *mut u8
}

fn free_pages(addr: usize, size: usize) {
    mmu::free_contiguous(addr, size);
    let _heap = LOCK.guard();
    let s = state();
    s.reserved -= size;
    s.in_use -= size;
}

// SAFETY: blocks are at least `layout.size()` bytes and aligned to
// `layout.align()` (classes are powers of two up from `MIN_BLOCK`, pages
// beyond), and each is handed out once until it's given back.
unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        match class(layout) {
            Some(c) => {
                let _heap = LOCK.guard();
                state().alloc_small(c)
            }
            None if layout.align() > PAGE_SIZE => ptr::null_mut(),
            None => alloc_pages(pages(layout)),
        }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        match class(layout) {
            Some(_) => {
                // SAFETY: as `alloc`'s.
                let p = unsafe { self.alloc(layout) };
                if !p.is_null() {
                    // SAFETY: a fresh block of at least `layout.size()`.
                    unsafe { ptr::write_bytes(p, 0, layout.size()) };
                }
                p
            }
            // Pages from the frame allocator are zeroed already.
            None if layout.align() > PAGE_SIZE => ptr::null_mut(),
            None => alloc_pages(pages(layout)),
        }
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        match class(layout) {
            Some(c) => {
                let _heap = LOCK.guard();
                let s = state();
                let block = p.cast::<FreeBlock>();
                // SAFETY: `p` came from `alloc` with this layout's class,
                // so it's a free block of at least `MIN_BLOCK` bytes,
                // aligned for a `FreeBlock`, that no one uses any more.
                unsafe { block.write(FreeBlock { next: s.free[c] }) };
                s.free[c] = block;
                s.in_use -= MIN_BLOCK << c;
            }
            None => free_pages(p as usize, pages(layout)),
        }
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: `new_size` is non-zero and doesn't overflow when rounded
        // up to `layout.align()` (realloc's contract); the alignment is a
        // valid one already.
        let new = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        // Same block size: nothing to do (e.g. a Vec growing within its class).
        let same = match (class(layout), class(new)) {
            (Some(a), Some(b)) => a == b,
            (None, None) => pages(layout) == pages(new),
            _ => false,
        };
        if same {
            return p;
        }
        // SAFETY: `new` has a non-zero size (realloc's contract).
        let q = unsafe { self.alloc(new) };
        if !q.is_null() {
            // SAFETY: `q` is fresh, so it doesn't overlap `p`; both hold at
            // least the bytes copied; `p` was allocated with `layout` and
            // isn't used after.
            unsafe {
                ptr::copy_nonoverlapping(p, q, layout.size().min(new_size));
                self.dealloc(p, layout);
            }
        }
        q
    }
}
