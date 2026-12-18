//! The kernel's clock: the architecture's counter (`arch::counter`), and
//! futures ready at a time ([`Timer`]).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::future::Future;
use core::pin::Pin;
use core::sync::atomic::AtomicU64;
use core::sync::atomic::Ordering::Relaxed;
use core::task::{Context, Poll, Waker};

use crate::subsystem::{self, Subsystem};

/// The wall clock at boot, ns since 1970.
static BOOT_UNIX_NS: AtomicU64 = AtomicU64::new(0);

/// Reads the host's real time from QEMU's real-time clock
/// (`arch::rtc_unix_secs`), to the second. At boot, before setup.
pub(crate) fn init() {
    let secs = crate::arch::rtc_unix_secs();
    BOOT_UNIX_NS.store((secs * 1_000_000_000).saturating_sub(uptime_ns()), Relaxed);
}

/// The wall clock (`CLOCK_REALTIME`) at boot: the host's real time, in ns
/// since 1970 (to the second the real-time clock gives).
pub fn boot_unix_ns() -> u64 {
    BOOT_UNIX_NS.load(Relaxed)
}

/// The wall clock now, ns since 1970: [`boot_unix_ns`] advanced by the
/// uptime.
pub fn unix_ns() -> u64 {
    boot_unix_ns() + uptime_ns()
}

/// Nanoseconds since boot.
pub fn uptime_ns() -> u64 {
    let (count, freq) = crate::arch::counter();
    ((count as u128) * 1_000_000_000 / freq as u128) as u64
}

/// One tick of the counter every clock reads, in ns (rounded up).
pub fn resolution_ns() -> u64 {
    1_000_000_000u64.div_ceil(crate::arch::counter().1)
}

/// Futures ready at a time ([`until`](Self::until)), for a harness's
/// futures that wait for one (a source whose bytes come late). A
/// subsystem: created in setup, its polls wake what is due. A pending
/// wait keeps the kernel alive.
pub struct Timer {
    /// The pending waits, by id: when each is due, and its waker.
    waits: RefCell<BTreeMap<u64, (u64, Waker)>>,
    next: Cell<u64>,
}

impl Timer {
    /// A timer, registered.
    pub fn new() -> &'static Timer {
        let t: &'static Timer = Box::leak(Box::new(Timer {
            waits: RefCell::new(BTreeMap::new()),
            next: Cell::new(0),
        }));
        subsystem::register_subsystem(t);
        t
    }

    /// Ready once the uptime is `at` (ns since boot, [`uptime_ns`]).
    pub fn until(&'static self, at: u64) -> Until {
        let id = self.next.get();
        self.next.set(id + 1);
        Until { timer: self, at, id }
    }
}

/// A wait for a time ([`Timer::until`]). Dropped, it no longer keeps the
/// kernel alive.
pub struct Until {
    timer: &'static Timer,
    at: u64,
    id: u64,
}

impl Future for Until {
    type Output = ();
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        let mut waits = self.timer.waits.borrow_mut();
        if uptime_ns() >= self.at {
            waits.remove(&self.id);
            return Poll::Ready(());
        }
        if waits.insert(self.id, (self.at, cx.waker().clone())).is_none() {
            // A new deadline: the devices' next poll is computed again.
            subsystem::poll_soon();
        }
        Poll::Pending
    }
}

impl Drop for Until {
    fn drop(&mut self) {
        self.timer.waits.borrow_mut().remove(&self.id);
    }
}

impl Subsystem for Timer {
    /// Wakes the waits that came due: a change the graph's next step asks
    /// about, as what waited may have been polled without a waker that
    /// reaches anyone (a node asking a tree whether a file is here).
    fn poll(&self) -> bool {
        let now = uptime_ns();
        // Taken out before they wake: a wake may poll a wait again.
        let due: Vec<_> =
            self.waits.borrow_mut().extract_if(.., |_, (at, _)| *at <= now).collect();
        let woke = !due.is_empty();
        for (_, (_, w)) in due {
            w.wake();
        }
        woke
    }
    fn poll_at(&self) -> Option<u64> {
        self.waits.borrow().values().map(|(at, _)| *at).min()
    }
    fn keeps_alive(&self) -> bool {
        !self.waits.borrow().is_empty()
    }
}
