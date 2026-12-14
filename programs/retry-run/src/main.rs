//! Kernel for a run whose executions the kernel aborts. The tool "writer"
//! (`programs/waitpid-kill`'s `bin/writer`) writes 1 MiB to `/tmp/big` in
//! a root (`Tool::mount` at `/`) that may hold 256 KiB, so its execution is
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

use purebin_machine::{Failure, Kernel, clock, println};
use purebin_posix::fs::Tree;
use purebin_posix::{fd, mem, process};
use purebin_run::{ExitCode, Tool};
use purebin_run::execution::State;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let tool = Tool::new(k, "/bin/writer", |p, fds, files| {
        files.ram_limit(256 << 10); // the writer wants 1 MiB
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => files.openat(),
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file(
            "/writer",
            purebin_machine::include_aligned!("../../waitpid-kill/bin/writer"),
        ),
    )
    .mount("/", Tree::empty().dir("/tmp"))
    .retry_backoff(50, 1_000);
    let run = tool.run(&[]);

    let refused = Tool::new(k, "/bin/writer", |p, fds, _files| {
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => |ctx, _args| Err(ctx.unsupported(format_args!("this kernel opens no files"))),
        });
    })
    .mount_read_only(
        "/bin",
        Tree::empty().file(
            "/writer",
            purebin_machine::include_aligned!("../../waitpid-kill/bin/writer"),
        ),
    )
    .retry_backoff(50, 1_000);
    let refused = refused.run(&[]);
    let start = clock::uptime_ns();
    async move {
        // The writer's status once it was executed three times: until
        // then each answer is an abort's, and the wait asks again (the
        // writer executes again after its backoff). Both runs are needed
        // all along, and both codes known.
        let status = loop {
            let status = purebin_run::first_failure(&[run, refused]).await;
            if run.executions() >= 3 && refused.status().is_some() {
                break status;
            }
        };
        // Two waits, 50 and 100 ms: at least 150 ms in all.
        let waited = (clock::uptime_ns() - start) / 1_000_000 >= 150;
        let aborted = matches!(run.last_execution().state, State::Aborted(_));
        println!(
            "writer: executed {}x, the last aborted: {aborted}; waited 150 ms or more: {waited}; status {}",
            run.executions(),
            purebin_machine::exit::code(status)
        );
        let not_retried = matches!(refused.last_execution().state, State::Aborted(a) if !a.retry);
        println!(
            "refused: executed {}x, aborted not to be retried: {not_retried}; status {}",
            refused.executions(),
            purebin_run::shown(refused.status())
        );
        status
    }
}
