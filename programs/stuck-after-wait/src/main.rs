//! Kernel for `stuck` (`programs/stuck`'s binary, which reads from a pipe
//! whose write end it holds) awaited after a wait whose node needed one
//! that waits for the outside. Once that wait has its answer, nothing the
//! graph has is needed, so the kernel must report the deadlock (103),
//! not stay up for the node it no longer needs. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;

use purebin_graph::{ExitCode, Node, Step};
use purebin_machine::Kernel;
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Tree};
use purebin_posix::{fd, process};
use purebin_run::graph::first_failure;

purebin_machine::entry!(setup);

/// A code known from the start: 1. Nodes are told apart by address, and
/// zero-sized ones leaked share one: hence the field.
struct Failed(#[allow(dead_code)] u8);

impl Node for Failed {
    fn ready(&self) -> bool {
        true
    }
    fn failed(&self) -> bool {
        true
    }
}

impl ExitCode for Failed {
    fn status(&self) -> Option<u32> {
        Some(1)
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
    fn status(&self) -> Option<u32> {
        None
    }
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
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
    let either = first_failure(&[
        Box::leak(Box::new(Failed(0))),
        Box::leak(Box::new(Outside(0))),
    ]);
    async move {
        let status = purebin_run::wait(either).await;
        purebin_machine::klog!("first failure: {status}");
        p.await
    }
}
