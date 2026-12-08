//! [`Lock`]: the spin lock of state that cores share below the kernel
//! lock (`cores`): memory (`mmu`, the heap), the thread table (`thread`),
//! a domain's processes (`domain`), the console. Each is held briefly;
//! the order they are taken in is in `cores`' module docs.

use core::cell::UnsafeCell;
use core::hint;
use core::sync::atomic::AtomicUsize;
use core::sync::atomic::Ordering::{Acquire, Relaxed, Release};

use crate::cores;

/// A spin lock that the core holding it may take again (each [`lock`]
/// with its [`unlock`]).
///
/// [`lock`]: Lock::lock
/// [`unlock`]: Lock::unlock
pub(crate) struct Lock {
    /// The core holding it, plus one (0: none).
    owner: AtomicUsize,
    /// How often the holder took it.
    depth: UnsafeCell<u32>,
}

// SAFETY: `depth` is touched only by the core holding the lock.
unsafe impl Sync for Lock {}

impl Lock {
    pub(crate) const fn new() -> Lock {
        Lock {
            owner: AtomicUsize::new(0),
            depth: UnsafeCell::new(0),
        }
    }

    /// Waits for the lock and takes it.
    pub(crate) fn lock(&self) {
        if !self.try_lock() {
            let me = cores::index() + 1;
            loop {
                while self.owner.load(Relaxed) != 0 {
                    hint::spin_loop();
                }
                if self
                    .owner
                    .compare_exchange_weak(0, me, Acquire, Relaxed)
                    .is_ok()
                {
                    break;
                }
            }
            // SAFETY: held by this core.
            unsafe { *self.depth.get() = 1 };
        }
    }

    /// Takes the lock if no other core holds it.
    pub(crate) fn try_lock(&self) -> bool {
        let me = cores::index() + 1;
        let owner = self.owner.load(Relaxed);
        if owner == me {
            // SAFETY: held by this core.
            unsafe { *self.depth.get() += 1 };
            return true;
        }
        if owner != 0
            || self
                .owner
                .compare_exchange(0, me, Acquire, Relaxed)
                .is_err()
        {
            return false;
        }
        // SAFETY: held by this core.
        unsafe { *self.depth.get() = 1 };
        true
    }

    /// Lets go of one [`lock`](Self::lock); the last frees it.
    pub(crate) fn unlock(&self) {
        assert!(
            self.held(),
            "a lock let go of by a core that doesn't hold it"
        );
        // SAFETY: held by this core.
        let depth = unsafe { &mut *self.depth.get() };
        *depth -= 1;
        if *depth == 0 {
            self.owner.store(0, Release);
        }
    }

    /// True if the calling core holds it.
    pub(crate) fn held(&self) -> bool {
        self.owner.load(Relaxed) == cores::index() + 1
    }

    /// Takes the lock until the guard is dropped.
    pub(crate) fn guard(&self) -> Guard<'_> {
        self.lock();
        Guard(self)
    }
}

/// A held [`Lock`], let go of when dropped.
pub(crate) struct Guard<'a>(&'a Lock);

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        self.0.unlock();
    }
}
