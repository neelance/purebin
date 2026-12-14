//! Kernel for `stuck` (`programs/stuck`'s binary, which reads from a pipe
//! whose write end it holds) awaited after a race of two waits: one for a
//! code known at once, one for a node that waits for the outside. The
//! first answers and the other is dropped, so nothing the graph has is
//! needed any more: a goal nobody needs doesn't keep the kernel up, which
//! must report the deadlock (103). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use core::future::Future;
use core::task::Poll;

use purebin_graph::{Node, Step};
use purebin_machine::{Failure, Kernel};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::{fd, process};
use purebin_run::{ExitCode, wait};

purebin_machine::entry!(setup);

/// A code known from the start: 1. Nodes are told apart by address, and
/// zero-sized ones leaked share one: hence the field.
struct Failed(#[allow(dead_code)] u8);

impl Node for Failed {
    fn ready(&self) -> bool {
        true
    }
}

impl ExitCode for Failed {
    fn status(&self) -> Option<Result<(), Failure>> {
        Some(Err(Failure::code(1)))
    }
}

/// A code that never becomes known: it waits for the outside (as a
/// download waiting for an answer).
struct Outside(#[allow(dead_code)] u8);

impl Node for Outside {
    fn ready(&self) -> bool {
        false
    }
    fn advance(&self) -> Step {
        Step::WaitsOutside
    }
}

impl ExitCode for Outside {
    fn status(&self) -> Option<Result<(), Failure>> {
        None
    }
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let p = k.process(
        purebin_machine::include_aligned!("../../stuck/bin/stuck"),
        &["stuck"],
    );
    let fds = Fds::new(p);
    let files = Files::new(fds, Tree::empty());
    process::startup(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT => files.openat(),
        PIPE2  => fds.pipe2(),
    });
    // Made in setup, as the kernel's evaluator is.
    let failed = wait(Box::leak(Box::new(Failed(0))));
    let outside = wait(Box::leak(Box::new(Outside(0))));
    async move {
        // Both asked in the same step; the first to answer is taken, and
        // both waits are dropped at the end of the race.
        let first = {
            let mut a = core::pin::pin!(failed);
            let mut b = core::pin::pin!(outside);
            core::future::poll_fn(|cx| match a.as_mut().poll(cx) {
                Poll::Ready(status) => Poll::Ready(status),
                Poll::Pending => b.as_mut().poll(cx),
            })
            .await
        };
        purebin_machine::klog!("first answer: {}", purebin_machine::exit::code(first));
        p.await
    }
}
