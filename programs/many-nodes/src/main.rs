//! Kernel whose graph is deeper than 256 nodes, so one pass of the
//! scheduler must hold more: the exit status of a run of `hello` observed
//! through 300 nested tasks (`purebin_run::task`), each waiting for the
//! one below. See NOTES.md.

#![no_std]
#![no_main]

use core::cell::Cell;

use purebin_graph::ExitCode;
use purebin_machine::{Kernel, println};
use purebin_posix::fs::Tree;
use purebin_posix::{console, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

/// How many reports stack on the run's status.
const DEPTH: usize = 300;

static REPORTS: Reports = Reports(Cell::new(0));

struct Reports(Cell<usize>);
// SAFETY: the kernel lock: the kernel never runs concurrently with itself.
unsafe impl Sync for Reports {}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let hello = Tool::new(k, "/bin/hello", &[], |p, _, _| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS => process::set_tid_address,
            WRITE           => console::write,
            EXIT_GROUP      => process::exit,
        });
    })
    .files(
        "/bin",
        Tree::empty().file(
            "/hello",
            purebin_machine::include_aligned!("../../hello-asm/bin/hello"),
        ),
    );
    let mut code: &'static dyn ExitCode = hello.run(&[], &[]);
    for i in 0..DEPTH {
        let below = code;
        code = purebin_run::task(async move {
            let status = purebin_run::wait(below).await;
            REPORTS.0.set(REPORTS.0.get() + 1);
            if i == DEPTH - 1 {
                println!("{} reports of exit status {status}", REPORTS.0.get());
            }
            status
        });
    }
    purebin_run::wait(code)
}
