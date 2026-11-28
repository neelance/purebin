//! Kernel for the cost of watching: a program reads one file of a
//! `Source` under a rerun rule, then the kernel stays idle while nothing
//! changes, then the file is edited. The rule must re-read what the
//! program read once to start, and again only after the edit: not on
//! every idle check (the source holds the same tree). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use purebin::{Kernel, Next, println};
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
    // The output: the rule's status. While nothing changes, each call
    // asks again at once: the rule checks its reads each time.
    k.exit_code(sys::rerun::when_changed(p, files));
    let ticks = Cell::new(0u32);
    k.when_exit_code(move |_| {
        let n = ticks.get() + 1;
        ticks.set(n);
        match n {
            1..30 => Next::Again,
            30 => {
                println!("-- 30 idle checks with nothing changed: re-read {}x", reads.rechecks());
                println!("-- edit /src/in.txt");
                src.file("/in.txt", b"two\n");
                Next::Again
            }
            _ => {
                println!("-- re-read {}x in all", reads.rechecks());
                Next::Exit
            }
        }
    });
}
