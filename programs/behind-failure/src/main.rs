//! Kernel for a program behind a failed run: the tool "fail" (`user/fail.c`)
//! writes a file and exits 2; a run of the tool `show` (`user/show.c`)
//! mounts that run's output. A run's output is ready only after a
//! success, so `show` never executes, and its status (the exit code) never becomes
//! known: the kernel names the failure and exits with 105
//! (`EXIT_BEHIND_FAILURE`), not with a deadlock (103) or an abort (104).
//! See NOTES.md.

#![no_std]
#![no_main]

use purebin::Kernel;
use purebin_posix as sys;
use sys::run::Tool;

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let fail = Tool::new(k, "fail", purebin::include_aligned!("../bin/fail"), &[], |p, fds, files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS   => sys::process::set_tid_address,
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            IOCTL             => sys::console::ioctl_not_a_tty,
            OPENAT            => files.openat(),
            WRITEV            => fds.writev(),
            CLOSE             => fds.close(),
            MMAP              => sys::mem::mmap,
            MUNMAP            => sys::mem::munmap,
            EXIT_GROUP        => sys::process::exit,
        });
    });
    let made = fail.run(&["fail"], &[]);
    let show = Tool::new(k, "show", purebin::include_aligned!("../bin/show"), &["/made"], |p, fds, files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS   => sys::process::set_tid_address,
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            IOCTL             => sys::console::ioctl_not_a_tty,
            OPENAT            => files.openat(),
            READV             => fds.readv(),
            WRITEV            => fds.writev(),
            CLOSE             => fds.close(),
            MMAP              => sys::mem::mmap,
            MUNMAP            => sys::mem::munmap,
            EXIT_GROUP        => sys::process::exit,
        });
    });
    let shown = show.run(&["show"], &[made.output().at("/out").into()]); // its output: ready only after a success
    k.exit_code(purebin::evaluate(shown));
}
