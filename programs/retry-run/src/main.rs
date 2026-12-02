//! Kernel for a run whose executions the kernel aborts: the tool
//! "writer" (`programs/aborted-child`'s `bin/writer`) writes 1 MiB to
//! `/tmp/big` in a root (`Tool::root`) that may hold 256 KiB, so its execution
//! is aborted (out of RAM: not a result of its inputs). Its status is
//! known at once (104), and the run is executed again after a backoff
//! (the tool's: 50 ms, then 100 ms) without any input changing. The exit
//! code is the run's status once it was executed three times. See
//! NOTES.md.

#![no_std]
#![no_main]

use purebin_graph::ExitCode;
use purebin_graph::Node;
use purebin_machine::{Kernel, println};
use purebin_posix::fs::Tree;
use purebin_posix::run::{Run, Tool};

purebin_machine::entry!(setup);

/// `run`'s status once it was executed three times.
struct Thrice(&'static Run);

impl Node for Thrice {
    fn ready(&self) -> bool {
        self.0.executions() >= 3 && self.0.status().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
    }
}

impl ExitCode for Thrice {
    fn status(&self) -> Option<u32> {
        if self.ready() { self.0.status() } else { None }
    }
}

fn setup(k: &mut Kernel) {
    let tool = Tool::new(k, "writer", "/bin/writer", &[], |p, fds, files| {
        files.ram_limit(256 << 10); // the writer wants 1 MiB
        purebin_posix::process::startup(p);
        purebin_posix::mem::heap(p);
        purebin_posix::fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => files.openat(),
        });
    }).files("/bin", purebin_posix::fs::Tree::empty().executable("/writer", purebin_machine::include_aligned!("../bin/writer")));
    tool.root(Tree::empty().dir("/tmp")).retry_backoff(50, 1_000);
    let run = tool.run(&["writer"], &[]);
    let thrice: &'static Thrice = alloc::boxed::Box::leak(alloc::boxed::Box::new(Thrice(run)));
    let start = purebin_machine::clock::uptime_ns();
    k.exit_code(purebin_machine::exit_code::phases(&[purebin_posix::evaluate(thrice)], move |_, status| {
        // Two waits, 50 and 100 ms: at least 150 ms in all.
        let waited = (purebin_machine::clock::uptime_ns() - start) / 1_000_000 >= 150;
        let aborted = matches!(run.last_execution().state, purebin_posix::run::execution::State::Aborted(_));
        println!("writer: executed {}x, the last aborted: {aborted}; waited 150 ms or more: {waited}; status {status}", run.executions());
    }));
}

extern crate alloc;
