//! Kernel for `late` (`user/late.rs`): a file whose bytes come late, as a
//! large result's from the action cache do, and a signal while the
//! program waits for them. The wait is a future (`Ctx::wait`), which a
//! signal doesn't interrupt. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use core::cell::{Cell, RefCell};
use core::future::poll_fn;
use core::task::{Poll, Waker};

use futures_util::FutureExt;
use purebin_machine::{Bytes, Kernel, Process, Subsystem, clock, hash};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Lost, TreeBuilder};
use purebin_posix::{fd, mem, process, signal};

purebin_machine::entry!(setup);

const SIGUSR1: u32 = 10;
/// After the bytes are first asked for: when the signal comes, and when
/// the bytes do (ns).
const SIGNAL_AFTER: u64 = 50_000_000;
const BYTES_AFTER: u64 = 100_000_000;

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let p = k.process(purebin_machine::include_aligned!("../bin/late"), &["late"]);
    let late: &'static Late = Box::leak(Box::new(Late {
        process: p,
        asked_at: Cell::new(None),
        raised: Cell::new(false),
        waker: RefCell::new(None),
    }));
    purebin_machine::register_subsystem(late);
    let mut b = TreeBuilder::new();
    let bytes = poll_fn(move |cx| LateFetch(late).get(cx.waker()));
    b.file_fetched("/late/f", 3, hash::sha256(b"abc"), bytes.boxed_local().shared());
    let fds = Fds::new(p);
    let files = Files::new(fds, b.finish());
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT         => files.openat(),
        RT_SIGACTION   => signal::rt_sigaction,
        RT_SIGPROCMASK => signal::rt_sigprocmask_ignore,
        RT_SIGRETURN   => signal::rt_sigreturn,
    });
    p
}

/// Bytes `abc` that come [`BYTES_AFTER`] they're first asked for, and
/// SIGUSR1 for the process [`SIGNAL_AFTER`] then, from its polls at those
/// times.
struct Late {
    process: &'static Process,
    asked_at: Cell<Option<u64>>,
    raised: Cell<bool>,
    /// Its fetch's: the file's `Shared` future is the only one that
    /// polls it.
    waker: RefCell<Option<Waker>>,
}

impl Late {
    fn due(&self) -> Option<u64> {
        self.asked_at.get().map(|a| a + BYTES_AFTER)
    }
}

struct LateFetch(&'static Late);

impl LateFetch {
    fn get(&self, waker: &Waker) -> Poll<Result<Bytes, Lost>> {
        let l = self.0;
        let now = clock::uptime_ns();
        if l.asked_at.get().is_none() {
            l.asked_at.set(Some(now));
        }
        if l.due().is_some_and(|d| now >= d) {
            return Poll::Ready(Ok(Bytes::from_static(b"abc")));
        }
        *l.waker.borrow_mut() = Some(waker.clone());
        Poll::Pending
    }
}

impl Subsystem for Late {
    fn poll(&self) -> bool {
        let (Some(asked), now) = (self.asked_at.get(), clock::uptime_ns()) else {
            return false;
        };
        if !self.raised.get() && now >= asked + SIGNAL_AFTER {
            self.raised.set(true);
            self.process.raise(SIGUSR1);
        }
        if now >= asked + BYTES_AFTER
            && let Some(w) = self.waker.take()
        {
            w.wake();
        }
        false
    }
    fn poll_at(&self) -> Option<u64> {
        let asked = self.asked_at.get()?;
        if self.waker.borrow().is_none() {
            None
        } else if self.raised.get() {
            Some(asked + BYTES_AFTER)
        } else {
            Some(asked + SIGNAL_AFTER)
        }
    }
    fn keeps_alive(&self) -> bool {
        self.waker.borrow().is_some()
    }
}
