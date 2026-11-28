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
use sys::fs::{Files, Ram, Source};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let src = Source::new();
    src.file("/in.txt", b"one\n");
    let p = k.program(purebin::include_aligned!("../bin/lua"), &["lua", "/read.lua"]);
    let root = Ram::new();
    root.file("/read.lua", include_bytes!("../files/read.lua"));
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, root);
    files.mount("/src", src);
    purebin::syscalls!(p, {
        SET_TID_ADDRESS   => sys::process::set_tid_address,
        SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
        CLOCK_GETTIME     => sys::time::clock_gettime,
        MMAP              => sys::mem::mmap,
        MREMAP            => sys::mem::mremap_copy,
        MUNMAP            => sys::mem::munmap,
        OPENAT            => files.openat(),
        READ              => fds.read(),
        READV             => fds.readv(),
        WRITE             => fds.write(),
        WRITEV            => fds.writev(),
        LSEEK             => fds.lseek(),
        CLOSE             => fds.close(),
        RT_SIGACTION      => sys::signal::rt_sigaction_ignore,
        RT_SIGPROCMASK    => sys::signal::rt_sigprocmask_ignore,
        IOCTL             => sys::console::ioctl_not_a_tty,
        EXIT_GROUP        => sys::process::exit,
    });
    let reads = files.inputs()[0];
    // The output: p's status; once known, its reads checked again as a
    // rule watching it would (each check is `Reads::changed`): 30 times
    // with nothing changed, then after an edit.
    k.exit_code(purebin::exit_code::then(p, move |_| {
        let unchanged = (0..30).filter(|_| reads.changed().is_none()).count();
        println!("-- {unchanged} checks with nothing changed: re-read {}x", reads.rechecks());
        println!("-- edit /src/in.txt");
        src.file("/in.txt", b"two\n");
        let changed = reads.changed().map(|p| alloc::string::String::from_utf8_lossy(&p).into_owned()).unwrap_or_default();
        println!("-- the next check: {changed} changed; re-read {}x in all", reads.rechecks());
    }));
}
