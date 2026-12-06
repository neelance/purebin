//! Kernel for a program whose input is read by a process it starts: the
//! parent goes to `/src` and starts `reader`, which prints `in.txt`. The
//! reader's read must count as the program's: after the run, the
//! program's reads of `/src` include `in.txt`. See NOTES.md.

#![no_std]
#![no_main]

use purebin_machine::syscall::Errno;
use purebin_machine::{Kernel, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree};

purebin_machine::entry!(setup);

fn setup(k: &mut Kernel) {
    let procs = purebin_posix::spawn::Processes::new();
    let src = Source::new();
    src.file("/in.txt", b"one\n");
    // What both get: their files, stdio, exit.
    let common = move |p: &'static Process, fds: &'static Fds, files: &'static Files| {
        purebin_posix::process::startup(p);
        purebin_posix::mem::heap(p);
        purebin_posix::fd::io(p, fds);
        purebin_machine::syscalls!(p, {
            GETPID => purebin_posix::process::getpid,
            OPENAT => files.openat(),
            CHDIR  => files.chdir(),
        });
    };

    let reader = procs.program(
        k,
        "reader",
        purebin_machine::include_aligned!("../bin/reader"),
        common,
    );

    // The parent and the reader it starts: one file system.
    let parent = k.process(
        purebin_machine::include_aligned!("../bin/parent"),
        &["parent"],
    );
    let files = procs.process(parent, Tree::empty(), move |p, fds, files| {
        common(p, fds, files);
        purebin_machine::syscalls!(p, {
            RT_SIGPROCMASK  => purebin_posix::signal::rt_sigprocmask_ignore,
            PIPE2           => fds.pipe2(),
            FCNTL           => fds.fcntl(),
            CLONE           => procs.clone(),
            EXECVE          => procs.execve(),
            WAIT4           => procs.wait4(),
        });
    });
    files.mount("/src", src);
    procs.on_exec(parent.program(), move |e| match e.path() {
        "/usr/bin/reader" => e.run(reader),
        _ => e.refuse(Errno::ENOENT),
    });

    // The output: the parent's status; once known, what the program read
    // of /src: the reader's read counts as the parent's (they share one
    // read set), so a rule or a cache key would hold it.
    let reads = files.inputs()[1]; // [0]: the root's
    k.exit_code(purebin_machine::exit_code::phases(
        &[parent],
        move |_, _| {
            println!("-- the program's reads of /src:");
            for line in reads.lines() {
                println!("{line}");
            }
        },
    ));
}
