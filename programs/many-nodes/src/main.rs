//! Kernel whose graph is deeper than 256 nodes, so one pass of the
//! scheduler must hold more: the exit status of a run of `hello` observed
//! through 300 nested nodes (`purebin_run::graph::first_failure`), each
//! waiting for the one below. See NOTES.md.

#![no_std]
#![no_main]

use purebin_graph::ExitCode;
use purebin_machine::{Kernel, println};
use purebin_posix::fs::Tree;
use purebin_posix::{console, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

/// How many nodes stack on the run's status.
const DEPTH: usize = 300;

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
    for _ in 0..DEPTH {
        code = purebin_run::graph::first_failure(&[code]);
    }
    async move {
        let status = purebin_run::wait(code).await;
        println!("{DEPTH} nodes above the run, exit status {status}");
        status
    }
}
