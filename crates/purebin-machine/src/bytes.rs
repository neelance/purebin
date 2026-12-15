//! [`Bytes`]: file contents with an owner. They are either bytes in the
//! kernel image (embedded, never freed), or a range of page frames from the
//! frame allocator that every handle holds ([`mmu::hold_frame`]). Cloning a
//! handle holds its frames again, dropping it lets go, and a frame goes
//! back to the allocator with its last holder. A program's page mapped
//! from the bytes (its code, an `mmap`) is a holder too, so contents stay
//! while any process maps them, whoever dropped the file.
//!
//! Several handles may share a frame when small files are packed into one
//! block (a Nix store path, a cached tree). A handle holds every frame its
//! range touches.

use alloc::vec::Vec;
use core::ops::{Deref, Range};
use core::{fmt, ptr, slice};

use crate::mmu::{self, PAGE_SIZE, align_down, align_up};

/// File contents with an owner.
pub struct Bytes(Repr);

enum Repr {
    Static(&'static [u8]),
    /// `len` bytes at `addr` in frames of the allocator, `cap` of them
    /// writable by an owner that doesn't share them.
    Frames {
        addr: usize,
        len: usize,
        cap: usize,
    },
}

impl Bytes {
    /// No bytes.
    pub const EMPTY: Bytes = Bytes(Repr::Static(&[]));

    /// Bytes embedded in the kernel image, never freed.
    pub const fn from_static(bytes: &'static [u8]) -> Bytes {
        Bytes(Repr::Static(bytes))
    }

    /// `cap` bytes (rounded up to pages) of zeroed frames, none in use
    /// yet. `None` if RAM is short.
    pub fn alloc(cap: usize) -> Option<Bytes> {
        let cap = align_up(cap.max(1), PAGE_SIZE);
        let addr = mmu::alloc_contiguous(cap)?;
        for f in (addr..addr + cap).step_by(PAGE_SIZE) {
            mmu::hold_frame(f);
        }
        Some(Bytes(Repr::Frames { addr, len: 0, cap }))
    }

    /// A copy of `data` in frames of its own, page-aligned so it can be
    /// mapped.
    pub fn copy_of(data: &[u8]) -> Option<Bytes> {
        let mut b = Bytes::alloc(data.len())?;
        b.write_at(0, data);
        Some(b)
    }

    /// Copies of `parts` in one block of frames, each part's `Bytes`
    /// holding its piece; the block goes with the last. Every ELF file
    /// (`\x7fELF`: a binary, a shared library) starts on a page, so its
    /// pages can be mapped in place. Other parts are packed, 8-byte
    /// aligned. `None` if the RAM isn't there.
    pub fn pack(parts: &[&[u8]]) -> Option<Vec<Bytes>> {
        let mut size: usize = 0;
        let mut at = Vec::with_capacity(parts.len());
        for data in parts {
            size = size.next_multiple_of(if data.starts_with(b"\x7fELF") {
                PAGE_SIZE
            } else {
                8
            });
            at.push(size);
            size += data.len();
        }
        if size == 0 {
            return Some(parts.iter().map(|_| Bytes::EMPTY).collect());
        }
        let mut block = Bytes::alloc(size)?;
        for (data, &at) in parts.iter().zip(&at) {
            block.write_at(at, data);
        }
        block.set_len(size);
        Some(
            parts
                .iter()
                .zip(at)
                .map(|(data, at)| block.slice(at..at + data.len()))
                .collect(),
        )
    }

    /// The bytes `range` of these (sharing their frames).
    pub fn slice(&self, range: Range<usize>) -> Bytes {
        assert!(
            range.start <= range.end && range.end <= self.len(),
            "Bytes::slice out of range"
        );
        match self.0 {
            Repr::Static(b) => Bytes(Repr::Static(&b[range])),
            Repr::Frames { addr, .. } => {
                let (start, len) = (addr + range.start, range.end - range.start);
                hold(start, len);
                Bytes(Repr::Frames {
                    addr: start,
                    len,
                    cap: len,
                })
            }
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        match self.0 {
            Repr::Static(b) => b,
            // SAFETY: the frames are held while this handle lives.
            Repr::Frames { addr, len, .. } => unsafe {
                slice::from_raw_parts(addr as *const u8, len)
            },
        }
    }

    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The frame holding byte `offset`, for a shared mapping of its page
    /// ([`mmu::map_user_shared`]). Only where the page starts at a page
    /// boundary of the bytes, as in page-aligned contents (a binary's, a
    /// library's).
    pub fn frame_at(&self, offset: usize) -> Option<usize> {
        let at = self.as_slice().as_ptr() as usize + offset;
        ((self.as_slice().as_ptr() as usize).is_multiple_of(PAGE_SIZE) && offset < self.len())
            .then_some(align_down(at, PAGE_SIZE))
    }

    /// True if anyone else holds these bytes (another handle, a mapping),
    /// so an owner copies before writing. Embedded bytes always are
    /// shared.
    pub fn is_shared(&self) -> bool {
        self.is_shared_in(0..self.capacity())
    }

    /// True if anyone else holds a frame of bytes `range` (of the
    /// capacity): what a write to just those bytes must not change. Its
    /// cost is the range's pages, not the capacity's.
    pub fn is_shared_in(&self, range: Range<usize>) -> bool {
        match self.0 {
            Repr::Static(_) => true,
            _ if range.is_empty() => false,
            Repr::Frames { addr, .. } => {
                frames(addr + range.start, range.len()).any(|f| mmu::holders(f) != 1)
            }
        }
    }

    /// Bytes `len` can grow to without moving (unshared frames).
    pub fn capacity(&self) -> usize {
        match self.0 {
            Repr::Static(b) => b.len(),
            Repr::Frames { cap, .. } => cap,
        }
    }

    /// Writes `data` at `offset` (within the capacity), growing the
    /// length to cover it. Only where nobody else holds the frames written
    /// ([`is_shared_in`](Self::is_shared_in)), which it checks: the cost
    /// is the bytes written, so appends are linear.
    pub fn write_at(&mut self, offset: usize, data: &[u8]) {
        assert!(
            !self.is_shared_in(offset..offset + data.len()),
            "Bytes: writing bytes someone else holds"
        );
        self.set_len(self.len().max(offset + data.len()));
        let Repr::Frames { addr, .. } = self.0 else {
            unreachable!()
        };
        // SAFETY: inside the capacity (set_len checked), and nobody else
        // holds the frames.
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), (addr + offset) as *mut u8, data.len()) };
    }

    /// Sets the length (within the capacity), zeroing bytes it exposes,
    /// which nobody else may hold.
    pub fn set_len(&mut self, new: usize) {
        assert!(
            !self.is_shared_in(self.len()..new.max(self.len())),
            "Bytes: writing bytes someone else holds"
        );
        let Repr::Frames { addr, len, cap } = &mut self.0 else {
            panic!("Bytes::set_len of embedded bytes")
        };
        assert!(new <= *cap, "Bytes::set_len past the capacity");
        if new > *len {
            // SAFETY: within the capacity, unshared.
            unsafe { ptr::write_bytes((*addr + *len) as *mut u8, 0, new - *len) };
        }
        *len = new;
    }

    /// Lets go of the frames past the length's last page: capacity it
    /// grew into ahead of its writes and won't use (a file no longer open,
    /// grown by doubling). Another handle holding them keeps them.
    pub fn trim(&mut self) {
        if let Repr::Frames { addr, len, cap } = &mut self.0 {
            let keep = align_up((*len).max(1), PAGE_SIZE);
            if keep < *cap {
                mmu::release_block(*addr + keep, *cap - keep);
                *cap = keep;
            }
        }
    }

    /// Grows the capacity in place to `new_cap`, which only the newest
    /// allocation can ([`mmu::extend_contiguous`]). False if it can't.
    pub fn extend(&mut self, new_cap: usize) -> bool {
        let Repr::Frames { addr, cap, .. } = &mut self.0 else {
            return false;
        };
        let new_cap = align_up(new_cap, PAGE_SIZE);
        if !mmu::extend_contiguous(*addr, *cap, new_cap) {
            return false;
        }
        for f in (*addr + *cap..*addr + new_cap).step_by(PAGE_SIZE) {
            mmu::hold_frame(f);
        }
        *cap = new_cap;
        true
    }
}

/// The frames `len` bytes at `addr` touch.
fn frames(addr: usize, len: usize) -> impl Iterator<Item = usize> {
    (align_down(addr, PAGE_SIZE)..align_up(addr + len.max(1), PAGE_SIZE)).step_by(PAGE_SIZE)
}

fn hold(addr: usize, len: usize) {
    for f in frames(addr, len) {
        mmu::hold_frame(f);
    }
}

impl Clone for Bytes {
    fn clone(&self) -> Bytes {
        match self.0 {
            Repr::Static(b) => Bytes(Repr::Static(b)),
            Repr::Frames { addr, len, cap } => {
                hold(addr, cap);
                Bytes(Repr::Frames { addr, len, cap })
            }
        }
    }
}

impl Drop for Bytes {
    /// Lets go of its frames: those left without a holder are freed, as
    /// one block when it was the whole of it.
    fn drop(&mut self) {
        if let Repr::Frames { addr, cap, .. } = self.0 {
            mmu::release_block(addr, cap);
        }
    }
}

impl fmt::Debug for Bytes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Bytes({} bytes)", self.len())
    }
}

impl Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        self.as_slice()
    }
}
