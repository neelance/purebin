//! Kernel for the cost of watching: a program reads one file of a
//! `Source`; then its reads are checked again 30 times with nothing
//! changed, as a rule watching it would, then after an edit. What it read
//! must be re-read once to start, and again only after the edit: not at
//! every check (the source holds the same tree). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::{Kernel, println};
use purebin_posix as sys;
use sys::fs::{Files, Source, Tree};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let src = Source::new();
    src.file("/in.txt", b"one\n");
    // `user/read.c`: prints /src/in.txt.
    let p = k.process(purebin::include_aligned!("../bin/read"), &["read"]);
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, Tree::empty());
    files.mount("/src", src);
    c_syscalls(p, fds, files);
    let reads = files.inputs()[1]; // [0]: the root's
    // The output: p's status; once known, its reads checked again as a
    // rule watching it would (each check is `Reads::changed`): 30 times
    // with nothing changed, then after an edit.
    k.exit_code(purebin_timeline::then(p, move |_| {
        let unchanged = (0..30).filter(|_| reads.changed().is_none()).count();
        println!("-- {unchanged} checks with nothing changed: re-read {}x", reads.rechecks());
        println!("-- edit /src/in.txt");
        src.file("/in.txt", b"two\n");
        let changed = reads.changed().map(|p| alloc::string::String::from_utf8_lossy(&p).into_owned()).unwrap_or_default();
        println!("-- the next check: {changed} changed; re-read {}x in all", reads.rechecks());
    }));
}

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(p: &purebin::Process, fds: &'static sys::fd::Fds, files: &'static sys::fs::Files) {
    purebin::syscalls!(p, {
        SET_TID_ADDRESS => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        IOCTL           => sys::console::ioctl_not_a_tty,
        OPENAT          => files.openat(),
        READV           => fds.readv(),
        WRITEV          => fds.writev(),
        CLOSE           => fds.close(),
        MMAP            => sys::mem::mmap,
        MUNMAP          => sys::mem::munmap,
        EXIT_GROUP      => sys::process::exit,
    });
}
