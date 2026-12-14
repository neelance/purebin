//! Kernel for a program behind a failed run: the tool "fail"
//! (`user/fail.rs`) writes a file and exits 2, and a run of the tool `show`
//! (`user/show.rs`) mounts that run's output. A run's output is ready only
//! after a success, so `show` is behind a failure: it never executes, and
//! its status (the exit code) is 105 (`Failure::BEHIND_FAILURE`), not a
//! deadlock (103) or an abort (104). The kernel names the failure first.
//! With the action cache, whose proxy waits for the host for as long as
//! the kernel runs, too. Before that, how codes combine
//! (`purebin_run::first_failure`, `status_of`). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use core::future::Future;
use core::task::Poll;

use purebin_graph::{Node, Step};
use purebin_machine::{Failure, Kernel, println};
use purebin_posix::fs::Tree;
use purebin_posix::{fd, mem, process};
use purebin_run::{ExitCode, Tool, first_failure, shown, status_of, wait};

purebin_machine::entry!(setup);

/// A harness's own code, known from the start.
struct Known(Result<(), Failure>);

impl Node for Known {
    fn ready(&self) -> bool {
        true
    }
}

impl ExitCode for Known {
    fn status(&self) -> Option<Result<(), Failure>> {
        Some(self.0)
    }
}

/// A code never known: it waits for the outside. Nodes are told apart by
/// address, and zero-sized ones leaked share one: hence the field.
struct Never(#[allow(dead_code)] u8);

impl Node for Never {
    fn ready(&self) -> bool {
        false
    }
    fn advance(&self) -> Step {
        Step::WaitsOutside
    }
}

impl ExitCode for Never {
    fn status(&self) -> Option<Result<(), Failure>> {
        None
    }
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let net = purebin_net::Net::new();
    purebin_cache::open(k, net, purebin_cache::host_cache!()).use_for_runs();
    let fail = Tool::new(k, "/bin/fail", |p, fds, files| {
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => files.openat(),
        });
    })
    .identity("behind-failure fail 1")
    .mount_read_only(
        "/bin",
        Tree::empty().file("/fail", purebin_machine::include_aligned!("../bin/fail")),
    );
    let made = fail.run(&[]);
    let show = Tool::new(k, "/bin/show", |p, fds, files| {
        process::startup(p);
        mem::heap(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => files.openat(),
        });
    })
    .identity("behind-failure show 1")
    .mount("/made", made.output())
    .mount_read_only(
        "/bin",
        Tree::empty().file("/show", purebin_machine::include_aligned!("../bin/show")),
    );
    let shown_run = show.run(&[]); // its output: ready only after a success

    let ok: &'static dyn ExitCode = Box::leak(Box::new(Known(Ok(()))));
    let three: &'static dyn ExitCode = Box::leak(Box::new(Known(Err(Failure::code(3)))));
    let never: &'static dyn ExitCode = Box::leak(Box::new(Never(0)));
    // The first failure in the given order, whichever is known first.
    let in_order = first_failure(&[made, shown_run]);
    let reversed = first_failure(&[shown_run, made]);
    let mixed = first_failure(&[ok, three, made]);
    let all_ok = first_failure(&[ok]);
    // Known only once every code is: a failure before one never known
    // doesn't answer.
    let unknown_after = first_failure(&[three, never]);
    let made_alone = wait(made);
    let exit = wait(shown_run);
    async move {
        println!("made, shown: {}", shown(Some(in_order.await)));
        println!("shown, made: {}", shown(Some(reversed.await)));
        println!("ok, 3, made: {}", shown(Some(mixed.await)));
        println!("ok: {}", shown(Some(all_ok.await)));
        let first = {
            let mut a = core::pin::pin!(unknown_after);
            let mut b = core::pin::pin!(made_alone);
            core::future::poll_fn(|cx| match a.as_mut().poll(cx) {
                Poll::Ready(_) => Poll::Ready("3, never"),
                Poll::Pending => b.as_mut().poll(cx).map(|_| "made alone"),
            })
            .await
        };
        println!("first to answer: {first}");
        println!(
            "made: {}; shown: {}, status_of {}",
            shown(made.status()),
            shown(shown_run.status()),
            shown(status_of(shown_run))
        );
        exit.await
    }
}
