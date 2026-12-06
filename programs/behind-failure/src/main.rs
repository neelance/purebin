//! Kernel for a program behind a failed run: the tool "fail" (`user/fail.c`)
//! writes a file and exits 2; a run of the tool `show` (`user/show.c`)
//! mounts that run's output. A run's output is ready only after a
//! success, so `show` never executes, and its status (the exit code) never becomes
//! known: the kernel names the failure and exits with 105
//! (`EXIT_BEHIND_FAILURE`), not with a deadlock (103) or an abort (104).
//! See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::Kernel;
use purebin_run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let fail = Tool::new(k, "/bin/fail", &[], |p, fds, files| {
        purebin_posix::process::startup(p);
        purebin_posix::mem::heap(p);
        purebin_posix::fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => files.openat(),
        });
    })
    .files(
        "/bin",
        purebin_posix::fs::Tree::empty()
            .file("/fail", purebin_machine::include_aligned!("../bin/fail")),
    );
    let made = fail.run(&[], &[]);
    let show = Tool::new(k, "/bin/show", &["/made"], |p, fds, files| {
        purebin_posix::process::startup(p);
        purebin_posix::mem::heap(p);
        purebin_posix::fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            OPENAT => files.openat(),
        });
    })
    .files(
        "/bin",
        purebin_posix::fs::Tree::empty()
            .file("/show", purebin_machine::include_aligned!("../bin/show")),
    );
    let shown = show.run(&[], &[made.output().into()]); // its output: ready only after a success
    k.exit_code(purebin_run::evaluate(shown));
}
