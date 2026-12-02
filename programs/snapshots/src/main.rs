//! Kernel for a file system that changes from outside, seen through
//! snapshots (`sys::fs::Snapshot`, what a host directory is): a `Ram`
//! the harness edits stands for the host's. Two runs of a tool copy
//! `/a.txt` and `/b.txt` of the snapshots. Each edit is followed by a
//! check: an edit of a file a run read makes a new snapshot and only that
//! run executes again; a file added where nothing was listed or looked up
//! changes nothing. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Ram, Snapshot, Var};
use sys::run::{Run, Tool};

purebin::entry!(setup);

/// What `run`'s output says.
fn out(run: &'static Run) -> String {
    run.output().tree().read("/out/copy.txt").map_or(String::from("-"), |b| String::from(String::from_utf8_lossy(&b).trim_end()))
}

fn setup(k: &mut Kernel) {
    // The file system that changes from outside, and its snapshots.
    let outside = Ram::new();
    outside.file("/a.txt", b"a1\n").file("/b.txt", b"b1\n");
    let snap = Snapshot::of(outside);
    let copy = Tool::new(k, "copy", purebin::include_aligned!("../bin/copy"), &["/"], c_syscalls);
    let a = copy.run(&["copy", "/a.txt"], &[snap.into()]);
    let b = copy.run(&["copy", "/b.txt"], &[snap.into()]);
    let all = purebin::exit_code::first_failure(&[a, b]);
    k.exit_code(purebin::evaluate(purebin_timeline::steps(all, 4, move |step, _| {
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
fn c_syscalls(p: &'static purebin::Process, fds: &'static sys::fd::Fds, files: &'static sys::fs::Files) {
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
}
