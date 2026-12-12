//! Kernel for a run whose executions the kernel aborts. The tool "writer"
//! (`programs/waitpid-kill`'s `bin/writer`) writes 1 MiB to `/tmp/big` in
//! a root (`Tool::root`) that may hold 256 KiB, so its execution is
//! aborted: out of RAM, which isn't a result of its inputs. Its status is
//! known at once (104), and the run is executed again after the tool's
//! backoff (50 ms, then 100 ms) without any input changing. The exit code
//! is the run's status once it was executed three times.
//!
//! The tool "refused" runs the same writer, but its `openat` is a call the
//! kernel doesn't serve (`Ctx::unsupported`): its execution is aborted not
//! to be retried, so it executes once while the writer's backoff goes on,
//! though the graph needs it all along. See NOTES.md.

#![no_std]
#![no_main]

use alloc::boxed::Box;

use purebin_graph::{ExitCode, Node};
use purebin_machine::{Kernel, clock, println};
use purebin_posix::fs::Tree;
use purebin_posix::{fd, mem, process};
use purebin_run::execution::State;
use purebin_run::{Run, Tool};

purebin_machine::entry!(setup);

/// The first run's status once it was executed three times; the second
/// is needed all along.
struct Thrice(&'static Run, &'static Run);

impl Node for Thrice {
    fn ready(&self) -> bool {
        self.0.executions() >= 3 && self.0.status().is_some() && self.1.status().is_some()
    }
    fn inputs(&self, each: &mut dyn FnMut(&'static dyn Node)) {
        each(self.0);
        each(self.1);
    }
}

impl ExitCode for Thrice {
    fn status(&self) -> Option<u32> {
        if self.ready() { self.0.status() } else { None }
    }
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = u32> {
    let tool = Tool::new(k, "/bin/writer", &[], |p, fds, files| {
        files.ram_limit(256 << 10); // the writer wants 1 MiB
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => files.openat(),
        });
    })
    .files(
        "/bin",
        Tree::empty().file(
            "/writer",
            purebin_machine::include_aligned!("../../waitpid-kill/bin/writer"),
        ),
    );
    tool.root(Tree::empty().dir("/tmp"))
        .retry_backoff(50, 1_000);
    let run = tool.run(&[], &[]);

    let refused = Tool::new(k, "/bin/writer", &[], |p, fds, _files| {
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => |ctx, _args| Err(ctx.unsupported(format_args!("this kernel opens no files"))),
        });
    })
    .files(
        "/bin",
        Tree::empty().file(
            "/writer",
            purebin_machine::include_aligned!("../../waitpid-kill/bin/writer"),
        ),
    );
    refused.retry_backoff(50, 1_000);
    let refused = refused.run(&[], &[]);
    let thrice: &'static Thrice = Box::leak(Box::new(Thrice(run, refused)));
    let start = clock::uptime_ns();
    purebin_run::task(async move {
        let status = purebin_run::wait(thrice).await;
        // Two waits, 50 and 100 ms: at least 150 ms in all.
        let waited = (clock::uptime_ns() - start) / 1_000_000 >= 150;
        let aborted = matches!(run.last_execution().state, State::Aborted(_));
        println!(
            "writer: executed {}x, the last aborted: {aborted}; waited 150 ms or more: {waited}; status {status}",
            run.executions()
        );
        let not_retried = matches!(refused.last_execution().state, State::Aborted(a) if !a.retry);
        println!(
            "refused: executed {}x, aborted not to be retried: {not_retried}; status {:?}",
            refused.executions(),
            refused.status()
        );
        status
    })
}

extern crate alloc;
