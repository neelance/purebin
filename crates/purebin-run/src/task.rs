//! A harness's own steps, written as an `async` block: a node of the graph
//! ([`task`]) whose inputs are what it waits for now.
//!
//! ```ignore
//! k.exit_code(purebin_run::task(async move {
//!     let status = purebin_run::wait(build).await;   // build is evaluated, then this goes on
//!     println!("build: exit {status}");
//!     purebin_run::wait(test).await                  // test only now: the task's code
//! }));
//! ```
//!
//! The block runs once, from top to bottom: what it reports is final.
//! [`wait`] makes a node an input of the task until its code is known; a
//! node the block hasn't waited for yet isn't needed by it, so it isn't
//! evaluated before (a later step's run). A step that moves an input on
//! (`Timeline::advance`) and waits again sees the code for the new
//! version: each wait takes a step of the evaluator of its own, never an
//! answer from before. The block's value is the task's exit code.
//!
//! The evaluator polls the block when the task's inputs are ready, from
//! the task's [`Node::advance`], so it needs no executor: a future it
//! awaits that isn't a [`wait`] (a process ending, [`job`]) is polled at
//! every step.

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::cell::{Cell, RefCell};
use core::future::Future;
use core::pin::Pin;
use core::ptr;
use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

use purebin_graph::{ExitCode, Node, Step, status_of};
use purebin_machine::Job;

use crate::graph;

/// `steps` as a node of the graph, its code the block's value (the
/// module's docs). It's a job for `k.exit_code` or `k.serve` too, and
/// another task may [`wait`] for it.
pub fn task(steps: impl Future<Output = u32> + 'static) -> &'static Task {
    graph::graph();
    Box::leak(Box::new(Task {
        steps: RefCell::new(Box::pin(steps)),
        waits: RefCell::new(Vec::new()),
        known: RefCell::new(Vec::new()),
        waited: Cell::new(false),
        done: Cell::new(None),
    }))
}

/// `code`'s exit code, once known, in a [`task`]: it's the task's input
/// until then. A node behind a failure is known as
/// [`BEHIND_FAILURE`](purebin_graph::BEHIND_FAILURE).
pub fn wait(code: &'static dyn ExitCode) -> impl Future<Output = u32> {
    Wait { code, asked: false }
}

/// `job`'s code once known, begun when first polled: a process, which
/// isn't a node of the graph. The task asks for it at every step.
pub fn job(job: &'static dyn Job) -> impl Future<Output = u32> {
    let mut begun = false;
    core::future::poll_fn(move |_| {
        if !begun {
            begun = true;
            job.begin();
        }
        job.status().map_or(Poll::Pending, Poll::Ready)
    })
}

/// A [`task`]: an `async` block as a node of the graph.
pub struct Task {
    steps: RefCell<Pin<Box<dyn Future<Output = u32>>>>,
    /// What it waits for now: its inputs.
    waits: RefCell<Vec<&'static dyn Node>>,
    /// One per node it ever waited for, reused.
    known: RefCell<Vec<&'static Known>>,
    /// True if a [`wait`] asked during this poll.
    waited: Cell<bool>,
    done: Cell<Option<u32>>,
}

impl Task {
    /// Makes `code` an input until the next poll.
    fn wait_for(&self, code: &'static dyn ExitCode) {
        self.waited.set(true);
        let mut known = self.known.borrow_mut();
        let at = known.iter().position(|k| ptr::addr_eq(k.0, code));
        let k = match at {
            Some(i) => known[i],
            None => {
                let k: &'static Known = Box::leak(Box::new(Known(code)));
                known.push(k);
                k
            }
        };
        self.waits.borrow_mut().push(k);
    }
}

impl Node for Task {
    fn ready(&self) -> bool {
        self.done.get().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        for w in self.waits.borrow().iter() {
            each(*w);
        }
    }
    /// Polls the block: it goes on until it waits for a node whose code
    /// isn't known yet in this step, or is done.
    fn advance(&self) -> Step {
        self.waits.borrow_mut().clear();
        self.waited.set(false);
        let waker = waker(self);
        let mut cx = Context::from_waker(&waker);
        let poll = self.steps.borrow_mut().as_mut().poll(&mut cx);
        match poll {
            Poll::Ready(code) => {
                self.done.set(Some(code));
                Step::Moved
            }
            Poll::Pending if self.waited.get() => Step::Moved,
            Poll::Pending => Step::Waits,
        }
    }
}

impl ExitCode for Task {
    fn status(&self) -> Option<u32> {
        self.done.get()
    }
}

/// Begun, it's a goal: the kernel's evaluator keeps it ready.
impl Job for Task {
    fn begin(&self) {
        // SAFETY: only `task` makes one, and it lives for the rest of the
        // run.
        graph::goal(unsafe { &*(self as *const Task) });
    }
    fn status(&self) -> Option<u32> {
        self.done.get()
    }
}

/// Ready once `0`'s code is known, behind a failure too: what a task
/// waits for, so it isn't behind that failure itself.
struct Known(&'static dyn ExitCode);

impl Node for Known {
    fn ready(&self) -> bool {
        status_of(self.0).is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
    /// Never: behind a failure it's ready. Asking its input instead would
    /// ask it twice per wait, exponential in tasks waiting for tasks.
    fn failed(&self) -> bool {
        false
    }
}

struct Wait {
    code: &'static dyn ExitCode,
    /// False until polled once: the first poll only asks, so the code
    /// comes from a step after what the block did before it.
    asked: bool,
}

impl Future for Wait {
    type Output = u32;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<u32> {
        if self.asked
            && let Some(code) = status_of(self.code)
        {
            return Poll::Ready(code);
        }
        self.asked = true;
        polling(cx).wait_for(self.code);
        Poll::Pending
    }
}

/// The task polling, which put itself in the waker.
fn polling(cx: &Context<'_>) -> &'static Task {
    let w = cx.waker();
    assert!(
        ptr::eq(w.vtable(), &VTABLE),
        "purebin_run::wait: awaited outside a purebin_run::task"
    );
    // SAFETY: only `waker` makes a waker with this table, from a task
    // that lives for the rest of the run.
    unsafe { &*(w.data() as *const Task) }
}

/// The evaluator polls a task when its inputs are ready, so waking does
/// nothing.
static VTABLE: RawWakerVTable =
    RawWakerVTable::new(|data| RawWaker::new(data, &VTABLE), |_| {}, |_| {}, |_| {});

fn waker(task: &Task) -> Waker {
    // SAFETY: the table does nothing with the pointer but hand it to
    // `polling`.
    unsafe { Waker::new(task as *const Task as *const (), &VTABLE) }
}
