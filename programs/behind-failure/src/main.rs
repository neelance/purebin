//! Kernel for a program behind a failed run: the tool "fail"
//! (`user/fail.rs`) writes a file and exits 2, and a run of the tool `show`
//! (`user/show.rs`) mounts that run's output. A run's output is ready only
//! after a success, so `show` is behind a failure: it never executes, and
//! its status (the exit code) is 105 (`Failure::BEHIND_FAILURE`), not a
//! deadlock (103) or an abort (104). The kernel names the failure first.
//! With the action cache, whose proxy waits for the host for as long as
//! the kernel runs, too. Before that, how codes combine
//! (`purebin_run::first_failure`). See NOTES.md.

#![no_std]
#![no_main]

use core::future::Future;
use core::task::Poll;

use purebin_machine::{Failure, Kernel, println};
use purebin_posix::fs::Tree;
use purebin_posix::{fd, mem, process};
use purebin_run::{Tool, first_failure, shown, wait};

purebin_machine::entry!(setup);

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

    // Codes to combine: `fail 0` and `fail 3`, and a run whose code is
    // never known, `programs/stuck`'s binary (it reads from a pipe whose
    // write end it holds).
    let ok = fail.run(&["0"]);
    let three = fail.run(&["3"]);
    let stuck = Tool::new(k, "/bin/stuck", |p, fds, files| {
        process::startup(p);
        fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => files.openat(),
            PIPE2  => fds.pipe2(),
        });
    })
    .identity("behind-failure stuck 1")
    .mount_read_only(
        "/bin",
        Tree::empty().file("/stuck", purebin_machine::include_aligned!("../../stuck/bin/stuck")),
    )
    .run(&[]);
    async move {
        // The first failure in the given order, whichever is known first.
        let in_order = first_failure(&[made, shown_run]).await;
        println!("made, shown: {}", shown(Some(in_order)));
        let reversed = first_failure(&[shown_run, made]).await;
        println!("shown, made: {}", shown(Some(reversed)));
        let mixed = first_failure(&[ok, three, made]).await;
        println!("ok, 3, made: {}", shown(Some(mixed)));
        println!("ok: {}", shown(Some(first_failure(&[ok]).await)));
        // Known only once every code is: a failure before one never known
        // doesn't answer.
        let unknown_after = [three, stuck];
        let first = {
            let mut a = core::pin::pin!(first_failure(&unknown_after));
            let mut b = core::pin::pin!(wait(made));
            core::future::poll_fn(|cx| match a.as_mut().poll(cx) {
                Poll::Ready(_) => Poll::Ready("3, stuck"),
                Poll::Pending => b.as_mut().poll(cx).map(|_| "made alone"),
            })
            .await
        };
        println!("first to answer: {first}");
        println!("made: {}; shown: {}", shown(made.status()), shown(shown_run.status()));
        wait(shown_run).await
    }
}
