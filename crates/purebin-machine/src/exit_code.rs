//! The kernel's output: its exit code. The harness's `setup` returns
//! where it comes from ([`entry!`](crate::entry)): a future of the code
//! as a result (`Ok(())` or a [`Failure`]),
//! such as a process (its exit status), a graph's (`purebin_run::wait`),
//! or an `async` block of steps. The kernel polls it at boot and whenever
//! its idle work runs, and exits with the code once it's ready and
//! nothing more can happen.
//!
//! ```ignore
//! p                                                         // p's exit status
//! purebin_run::wait(tool.mount("/src", src).run(&[]))     // a graph's code
//! purebin_run::first_failure(&[a, b])                      // 0 once both are; else the first failure in order
//! async move { /* wait, report, return a result */ }        // steps one after another
//! ```
//!
//! A process and a graph meet only here: a process isn't a node of the
//! graph. It starts when first polled (at boot, or when a block awaits
//! it), so what it mounts must be ready then. A program that waits for
//! what the graph computes is a tool's run, and several runs whose codes
//! combine are waited for together (`purebin_run::first_failure`). There
//! is no implicit rule.

use core::cell::{Cell, RefCell};
use core::future::{Future, IntoFuture};
use core::pin::Pin;
use core::ptr;
use core::sync::atomic::AtomicBool;
use core::sync::atomic::Ordering::Relaxed;
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use alloc::boxed::Box;

use crate::cores::KernelLocked;
use crate::kernel;
use crate::exit::{self, Failure};
use crate::process::Process;

/// A future the kernel polls, kept with its code once ready (a future
/// isn't polled again after that).
pub(crate) trait Goal {
    /// Its result, once known; polls it until then. A future that made
    /// progress wakes itself ([`woken`]): the idle work goes on at once.
    fn poll(&self) -> Option<Result<(), Failure>>;
    /// Its result, if known, without polling it.
    fn code(&self) -> Option<Result<(), Failure>>;
}

/// `future` as a goal, kept for good.
pub(crate) fn goal(
    future: impl Future<Output = Result<(), Failure>> + 'static,
) -> &'static dyn Goal {
    Box::leak(Box::new(Polled {
        future: RefCell::new(future),
        code: Cell::new(None),
    }))
}

struct Polled<F> {
    future: RefCell<F>,
    code: Cell<Option<Result<(), Failure>>>,
}

impl<F: Future<Output = Result<(), Failure>>> Goal for Polled<F> {
    fn poll(&self) -> Option<Result<(), Failure>> {
        if self.code.get().is_none() {
            // SAFETY: the table ignores the pointer.
            let waker = unsafe { Waker::new(ptr::null(), &VTABLE) };
            let mut cx = Context::from_waker(&waker);
            let mut future = self.future.borrow_mut();
            // SAFETY: it lives for good where `goal` put it, never moved.
            let future = unsafe { Pin::new_unchecked(&mut *future) };
            if let Poll::Ready(result) = future.poll(&mut cx) {
                self.code.set(Some(result));
            }
        }
        self.code.get()
    }
    fn code(&self) -> Option<Result<(), Failure>> {
        self.code.get()
    }
}

/// True if a goal polled since the last call woke itself: it made
/// progress (a graph's wait made its node a goal) and wants another
/// round soon.
pub(crate) fn woken() -> bool {
    WOKEN.swap(false, Relaxed)
}

static WOKEN: AtomicBool = AtomicBool::new(false);

/// The goals' waker: the kernel polls every pending goal at each round of
/// its idle work anyway, so waking only says that the round did something.
static VTABLE: RawWakerVTable = RawWakerVTable::new(
    |_| RawWaker::new(ptr::null(), &VTABLE),
    |_| WOKEN.store(true, Relaxed),
    |_| WOKEN.store(true, Relaxed),
    |_| {},
);

/// The kernel's output: what `setup` returns ([`entry!`](crate::entry)),
/// a future of the exit code polled from boot on. Once the code is known
/// and nothing more can happen, the kernel exits with it, also while a
/// server or a run it doesn't depend on still runs or watches.
#[doc(hidden)]
pub fn set<F: IntoFuture<Output = Result<(), Failure>>>(code: F)
where
    F::IntoFuture: 'static,
{
    let goal = goal(code.into_future());
    kernel::get().goals.push(goal, "goals");
    RESULT.set(Some(goal));
}

/// What setup's future gave, once known; polls it until then.
pub(crate) fn code() -> Option<Result<(), Failure>> {
    RESULT.get().expect("setup returned the exit code").poll()
}

/// What setup's future gave, if known when it was last polled.
pub(crate) fn known() -> Option<Result<(), Failure>> {
    RESULT.get().expect("setup returned the exit code").code()
}

/// What setup returned.
static RESULT: KernelLocked<Cell<Option<&'static dyn Goal>>> = KernelLocked::new(Cell::new(None));

/// A process's exit status as a result ([`exit::status`]), or
/// [`Failure::ABORTED`] for an aborted run; it starts when first polled.
impl IntoFuture for &'static Process {
    type Output = Result<(), Failure>;
    type IntoFuture = Status;
    fn into_future(self) -> Status {
        Status {
            process: self,
            started: false,
        }
    }
}

/// A process's status as a future (`p.await`, `p` returned by setup).
pub struct Status {
    process: &'static Process,
    started: bool,
}

impl Future for Status {
    type Output = Result<(), Failure>;
    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Result<(), Failure>> {
        if !self.started {
            self.started = true;
            self.process.start();
        }
        match self.process.ended() {
            Some(e) => Poll::Ready(e.status().map_or(Err(Failure::ABORTED), exit::status)),
            None => Poll::Pending,
        }
    }
}
