//! Kernel whose graph is deeper than 256 nodes, so one pass of the
//! scheduler must hold more: the exit status of a run of `hello` observed
//! through 300 nested nodes (`Above`), each waiting for the one below.
//! See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;

use purebin_graph::{ExitCode, Node, status_of};
use purebin_machine::{Kernel, println};
use purebin_posix::fs::Tree;
use purebin_posix::{console, process};
use purebin_run::Tool;

purebin_machine::entry!(setup);

/// A node above another, with its code: ready once it is.
struct Above(&'static dyn ExitCode);

impl Node for Above {
    fn ready(&self) -> bool {
        self.status().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
}

impl ExitCode for Above {
    fn status(&self) -> Option<u32> {
        status_of(self.0)
    }
}

/// How many nodes stack on the run's status.
const DEPTH: usize = 300;

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let hello = Tool::new(k, "/bin/hello", |p, _, _| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS => process::set_tid_address,
            WRITE           => console::write,
            EXIT_GROUP      => process::exit,
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file(
            "/hello",
            purebin_machine::include_aligned!("../../hello-asm/bin/hello"),
        ),
    );
    let mut code: &'static dyn ExitCode = hello.run(&[]);
    for _ in 0..DEPTH {
        code = Box::leak(Box::new(Above(code)));
    }
    async move {
        let status = purebin_run::wait(code).await;
        println!("{DEPTH} nodes above the run, exit status {status}");
        status
    }
}
