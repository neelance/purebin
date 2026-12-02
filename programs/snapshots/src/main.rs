//! Kernel for a file system that changes from outside, seen through
//! snapshots (`purebin_posix::fs::Snapshot`, what a host directory is): a `Ram`
//! the harness edits stands for the host's. Two runs of a tool copy
//! `/a.txt` and `/b.txt` of the snapshots. Each edit is followed by a
//! check: an edit of a file a run read makes a new snapshot and only that
//! run executes again; a file added where nothing was listed or looked up
//! changes nothing. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use purebin_machine::{Kernel, println};
use purebin_posix::fs::{Ram, Snapshot, Var};
use purebin_posix::run::{Run, Tool};

purebin_machine::entry!(setup);

/// What `run`'s output says.
fn out(run: &'static Run) -> String {
    run.output().tree().read("/out/copy.txt").map_or(String::from("-"), |b| String::from(String::from_utf8_lossy(&b).trim_end()))
}

fn setup(k: &mut Kernel) {
    // The file system that changes from outside, and its snapshots.
    let outside = Ram::new();
    outside.file("/a.txt", b"a1\n").file("/b.txt", b"b1\n");
    let snap = Snapshot::of(outside);
    let copy = Tool::new(k, "copy", purebin_machine::include_aligned!("../bin/copy"), &["/"], c_syscalls);
    let a = copy.run(&["copy", "/a.txt"], &[snap.into()]);
    let b = copy.run(&["copy", "/b.txt"], &[snap.into()]);
    let all = purebin_posix::graph::first_failure(&[a, b]);
    k.exit_code(purebin_posix::evaluate(purebin_timeline::steps(all, 4, move |step, _| {
        println!("   a: {} (executed {}x), b: {} (executed {}x); snapshots taken: {}", out(a), a.executions(), out(b), b.executions(), snap.snapshots());
        let edit = match step {
            0 => {
                outside.file("/a.txt", b"a2\n");
                "a.txt edited"
            }
            1 => {
                outside.file("/c.txt", b"c\n");
                "c.txt added (nothing listed /)"
            }
            2 => {
                outside.file("/b.txt", b"b2\n");
                "b.txt edited"
            }
            _ => return,
        };
        println!("-- {edit}: a new snapshot: {}", snap.check());
    })));
}

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(p: &'static purebin_machine::Process, fds: &'static purebin_posix::fd::Fds, files: &'static purebin_posix::fs::Files) {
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
}
