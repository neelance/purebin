//! The kernel heap: lets kernel code use `alloc` (`Box`, `Rc`, `Vec`,
//! `String`) for its own data. Program memory is separate (see
//! [`mmu`] and [`sys::mem`](crate::sys::mem)).
//!
//! - Small blocks (up to 2 KiB) come in power-of-two size classes from 16
//!   bytes, carved from 64 KiB chunks of RAM. Freed blocks go on a list per
//!   class and are reused; a block is aligned to its size.
//! - Larger blocks are whole pages from [`mmu::alloc_contiguous`]. Freed
//!   ones go on one list and are reused first-fit, splitting a larger one.
//!
//! Shortcuts: RAM the heap took is never given back to the frame
//! allocator, freed neighbors are not merged, and alignments above 4 KiB
//! fail. Running out of RAM panics ("memory allocation of N bytes failed").
//!
//! Like everything else, the heap is only linked into a kernel that uses
//! it: nothing in the core allocates.

use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ptr;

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

/// A free run of pages.
struct FreePages {
    next: *mut FreePages,
    size: usize,
}

struct State {
    free: [*mut FreeBlock; CLASSES],
    /// The rest of the current chunk, where new small blocks come from.
    bump: usize,
    bump_end: usize,
    pages: *mut FreePages,
    in_use: usize,
    reserved: usize,
}

struct Heap(UnsafeCell<State>);

// Single core, and the kernel never runs concurrently with itself.
unsafe impl Sync for Heap {}

#[global_allocator]
static HEAP: Heap = Heap(UnsafeCell::new(State {
    free: [ptr::null_mut(); CLASSES],
    bump: 0,
    bump_end: 0,
    pages: ptr::null_mut(),
    in_use: 0,
    reserved: 0,
}));

/// How much the heap holds: bytes in live allocations (rounded up to their
/// size class or to pages) and bytes of RAM it has taken in total.
#[derive(Clone, Copy, Debug)]
pub struct Stats {
    pub in_use: usize,
    pub reserved: usize,
}

pub fn stats() -> Stats {
    let s = unsafe { &*HEAP.0.get() };
    Stats { in_use: s.in_use, reserved: s.reserved }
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
            self.free[class] = unsafe { (*head).next };
            self.in_use += size;
            return head.cast();
        }
        let mut at = align_up(self.bump, size);
        if self.bump == 0 || at + size > self.bump_end {
            // The rest of the old chunk (under 2 KiB) is left unused.
            let Some(chunk) = mmu::alloc_contiguous(CHUNK) else { return ptr::null_mut() };
            self.reserved += CHUNK;
            (self.bump, self.bump_end) = (chunk, chunk + CHUNK);
            at = chunk;
        }
        self.bump = at + size;
        self.in_use += size;
        at as *mut u8
    }

    fn alloc_pages(&mut self, size: usize) -> *mut u8 {
        // First fit; the rest of a larger run goes back on the list.
        let mut link: *mut *mut FreePages = &mut self.pages;
        unsafe {
            while !(*link).is_null() {
                let run = *link;
                if (*run).size >= size {
                    *link = (*run).next;
                    if (*run).size > size {
                        self.free_pages(run as usize + size, (*run).size - size);
                    }
                    self.in_use += size;
                    return run.cast();
                }
                link = &mut (*run).next;
            }
        }
        let Some(addr) = mmu::alloc_contiguous(size) else { return ptr::null_mut() };
        self.reserved += size;
        self.in_use += size;
        addr as *mut u8
    }

    fn free_pages(&mut self, addr: usize, size: usize) {
        let run = addr as *mut FreePages;
        unsafe { run.write(FreePages { next: self.pages, size }) };
        self.pages = run;
    }
}

unsafe impl GlobalAlloc for Heap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let s = unsafe { &mut *self.0.get() };
        match class(layout) {
            Some(c) => s.alloc_small(c),
            None if layout.align() > PAGE_SIZE => ptr::null_mut(),
            None => s.alloc_pages(pages(layout)),
        }
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        let s = unsafe { &mut *self.0.get() };
        match class(layout) {
            Some(c) => {
                let block = p.cast::<FreeBlock>();
                unsafe { block.write(FreeBlock { next: s.free[c] }) };
                s.free[c] = block;
                s.in_use -= MIN_BLOCK << c;
            }
            None => {
                let size = pages(layout);
                s.free_pages(p as usize, size);
                s.in_use -= size;
            }
        }
    }

    unsafe fn realloc(&self, p: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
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
        let q = unsafe { self.alloc(new) };
        if !q.is_null() {
            unsafe {
                ptr::copy_nonoverlapping(p, q, layout.size().min(new_size));
                self.dealloc(p, layout);
            }
        }
        q
    }
}
