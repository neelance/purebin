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
use purebin_posix::run::Tool;

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let fail = Tool::new(k, "fail", purebin_machine::include_aligned!("../bin/fail"), &[], |p, fds, files| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
            SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
            IOCTL             => purebin_posix::console::ioctl_not_a_tty,
            OPENAT            => files.openat(),
            WRITEV            => fds.writev(),
            CLOSE             => fds.close(),
            MMAP              => purebin_posix::mem::mmap,
            MUNMAP            => purebin_posix::mem::munmap,
            EXIT_GROUP        => purebin_posix::process::exit,
        });
    });
    let made = fail.run(&["fail"], &[]);
    let show = Tool::new(k, "show", purebin_machine::include_aligned!("../bin/show"), &["/made"], |p, fds, files| {
        purebin_machine::syscalls!(p, {
            SET_TID_ADDRESS   => purebin_posix::process::set_tid_address,
            SCHED_GETAFFINITY => purebin_posix::process::sched_getaffinity_one_cpu,
            IOCTL             => purebin_posix::console::ioctl_not_a_tty,
            OPENAT            => files.openat(),
            READV             => fds.readv(),
            WRITEV            => fds.writev(),
            CLOSE             => fds.close(),
            MMAP              => purebin_posix::mem::mmap,
            MUNMAP            => purebin_posix::mem::munmap,
            EXIT_GROUP        => purebin_posix::process::exit,
        });
    });
    let shown = show.run(&["show"], &[made.output().at("/out").into()]); // its output: ready only after a success
    k.exit_code(purebin_posix::evaluate(shown));
}
