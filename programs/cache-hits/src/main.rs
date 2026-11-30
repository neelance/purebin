//! Kernel for a run that was never executed: `b` is a run of the tool
//! "copy" with the same arguments and inputs as `a` (a second tool of that
//! name: runs of one tool with the same arguments and inputs would be one
//! run), so its first decision waits for `a`'s execution in flight and is
//! then a cache hit. Another program (`c`) starting a run must not touch
//! `b`'s read sets, or an edit of their input wouldn't reach `b`. See
//! NOTES.md.

#![no_std]
#![no_main]

use purebin::{Kernel, Program, println};
use purebin_posix as sys;
use sys::fs::{Files, Ram, Tree};
use sys::run::Tool;
use purebin_timeline::Timeline;

purebin::entry!(setup);

/// Program `c` (`user/show.c`: shows what `/b/copy.txt` says), with
/// `/src` from `src`; its `Files`.
fn show(k: &mut Kernel, src: &'static Timeline) -> (&'static Program, &'static Files) {
    let p = k.program(purebin::include_aligned!("../bin/show"), &["show"]);
    p.named("c");
    let fds = sys::fd::Fds::new(p);
    let files = Files::new(fds, Ram::new());
    files.mount("/src", src);
    c_syscalls(p, fds, files);
    (p, files)
}

/// The tool "copy": `/src/in.txt` to `/out/copy.txt`, after a 50 ms sleep
/// (`bin/copy`, from `user/copy.c`): the scheduler takes steps while an
/// execution of it is in flight. Its root is a scratch tree.
fn copy(k: &mut Kernel) -> &'static Tool {
    Tool::new(k, "copy", purebin::include_aligned!("../bin/copy"), &["/src"], |p, fds, files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            CLOCK_NANOSLEEP => sys::thread::clock_nanosleep,
            NANOSLEEP       => sys::thread::nanosleep,
            BRK             => sys::mem::brk,
            MMAP            => sys::mem::mmap,
            MUNMAP          => sys::mem::munmap,
            OPENAT          => files.openat(),
            READ            => fds.read(),
            READV           => fds.readv(),
            WRITE           => fds.write(),
            WRITEV          => fds.writev(),
            LSEEK           => fds.lseek(),
            CLOSE           => fds.close(),
            IOCTL           => sys::console::ioctl_not_a_tty,
            EXIT_GROUP      => sys::process::exit,
        });
    })
}

fn setup(k: &mut Kernel) {
    let cache = purebin_host::cache::open(purebin_host::host_cache!());
    cache.use_for_runs();
    // Two versions of /src: the first, then /in.txt edited.
    let v0 = Tree::empty().file("/in.txt", b"one\n");
    let src = Timeline::new(&[("the first", v0.clone()), ("/src/in.txt edited", v0.file("/in.txt", b"two\n"))]);
    // a executes (a miss) and stores; b, the same run of another tool of
    // that name, waits for a's execution in flight: a hit.
    let a = copy(k).run(&["copy"], &[src.into()]);
    let b = copy(k).run(&["copy"], &[src.into()]);
    // c starts a run of its own once b has its output (it mounts it).
    let (c, c_files) = show(k, src);
    c_files.mount("/b", b.output().at("/out"));
    // The output: a's, b's and c's statuses, observed for each version of
    // /src. For the second, a and b decide again (the code is unknown
    // until they have); c ran once.
    let ran = purebin::exit_code::first_failure(&[a, b, c]);
    k.exit_code(purebin_timeline::steps(ran, src.len(), move |step, _| {
        match src.next(step) {
            Some(label) => println!("-- {label}"),
            None => println!("a: ran {}x, {} cache hits; b: ran {}x, {} cache hits", a.executions(), a.hits(), b.executions(), b.hits()),
        }
    }));
}

extern crate alloc;

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(p: &purebin::Program, fds: &'static sys::fd::Fds, files: &'static sys::fs::Files) {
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
