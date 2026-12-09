//! The spin locks of state that cores share below the kernel lock
//! (`cores`). Each is held briefly; the order they are taken in is in
//! `cores`' module docs. [`Locked`] owns its data and is never taken twice
//! by one core: the thread table (`thread`), the heap, the address spaces
//! and the frames (`mmu`). [`Lock`] may be taken again by the core holding
//! it: a domain's (code under the kernel lock reaches a process's state
//! while its trap may hold it) and the console's (a panic while printing
//! prints).

use core::cell::UnsafeCell;
use core::hint;
use core::ops::{Deref, DerefMut};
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

/// A spin lock that owns its data `T`: the guard is the only way to it,
/// so no two references to it exist at once. Unlike [`Lock`], the core
/// holding it may not take it again (a panic, not a second `&mut T`):
/// code under it passes the guard's `&mut T` on instead.
pub(crate) struct Locked<T> {
    /// The core holding it, plus one (0: none).
    owner: AtomicUsize,
    data: UnsafeCell<T>,
}

// SAFETY: the data is reached only through the guard, which one core holds
// at a time: it moves between cores, so it must be `Send`.
unsafe impl<T: Send> Sync for Locked<T> {}

impl<T> Locked<T> {
    pub(crate) const fn new(data: T) -> Locked<T> {
        Locked {
            owner: AtomicUsize::new(0),
            data: UnsafeCell::new(data),
        }
    }

    /// Waits for the lock and takes it, until the guard is dropped.
    #[track_caller]
    pub(crate) fn lock(&self) -> LockedGuard<'_, T> {
        let me = cores::index() + 1;
        assert!(
            self.owner.load(Relaxed) != me,
            "a lock taken again by the core holding it (kernel bug)"
        );
        while self
            .owner
            .compare_exchange_weak(0, me, Acquire, Relaxed)
            .is_err()
        {
            while self.owner.load(Relaxed) != 0 {
                hint::spin_loop();
            }
        }
        LockedGuard(self)
    }

    /// The data without the lock, at boot before the MMU is on, when the
    /// exclusive accesses a lock needs aren't allowed yet.
    ///
    /// # Safety
    /// Only the boot core runs, and no other reference to the data lives
    /// while this one does.
    #[allow(clippy::mut_from_ref)]
    pub(crate) unsafe fn boot_mut(&self) -> &mut T {
        // SAFETY: the caller's.
        unsafe { &mut *self.data.get() }
    }

    /// True if the calling core holds it.
    pub(crate) fn held(&self) -> bool {
        self.owner.load(Relaxed) == cores::index() + 1
    }
}

/// A held [`Locked`]: its data, let go of when dropped.
pub(crate) struct LockedGuard<'a, T>(&'a Locked<T>);

impl<T> Deref for LockedGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // SAFETY: held by this core, and this guard is the only way in.
        unsafe { &*self.0.data.get() }
    }
}

impl<T> DerefMut for LockedGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as `deref`.
        unsafe { &mut *self.0.data.get() }
    }
}

impl<T> Drop for LockedGuard<'_, T> {
    fn drop(&mut self) {
        self.0.owner.store(0, Release);
    }
}
