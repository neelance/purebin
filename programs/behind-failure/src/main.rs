//! Kernel for a program behind a failed run: the tool "fail"
//! (`user/fail.rs`) writes a file and exits 2, and a run of the tool `show`
//! (`user/show.rs`) mounts that run's output. A run's output is ready only
//! after a success, so `show` is behind a failure: it never executes, and
//! its status (the exit code) is 105 (`Failure::BEHIND_FAILURE`), not a
//! deadlock (103) or an abort (104). The kernel names the failure first.
//! With the action cache, whose proxy waits for the host for as long as
//! the kernel runs, too. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::{Failure, Kernel};
use purebin_posix::fs::Tree;
use purebin_posix::{fd, mem, process};
use purebin_run::Tool;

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
    let shown = show.run(&[]); // its output: ready only after a success
    purebin_run::wait(shown)
}
