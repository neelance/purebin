//! Kernel for a program whose input is read by a process it starts: the
//! parent goes to `/src` and starts `reader`, which prints `in.txt`. The
//! parent is rerun when what was read changed, so an edit of `in.txt`
//! must count although only the reader read it. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use core::cell::Cell;

use purebin::syscall::Errno;
use purebin::{Kernel, Program, println};
use purebin_posix as sys;
use sys::fd::Fds;
use sys::fs::{Files, Namespace, Ram, Source};
use sys::rerun::{Action, Rule};

purebin::entry!(setup);

fn setup(k: &mut Kernel) {
    let procs = sys::spawn::Processes::new();
    let src = Source::new();
    src.file("/in.txt", b"one\n");
    // One namespace for the parent and the reader.
    let ns = Namespace::new(Ram::new(), move |files| {
        files.mount("/src", src);
    });
    // What both get: their files, stdio, exit.
    let common = move |p: &'static Program, fds: &'static Fds, files: &'static Files| {
        purebin::syscalls!(p, {
            SET_TID_ADDRESS => sys::process::set_tid_address,
            GETPID          => sys::process::getpid,
            IOCTL           => sys::console::ioctl_not_a_tty,
            OPENAT          => files.openat(),
            CHDIR           => files.chdir(),
            READ            => fds.read(),
            READV           => fds.readv(),
            WRITEV          => fds.writev(),
            CLOSE           => fds.close(),
            LSEEK           => fds.lseek(),
            SCHED_GETAFFINITY => sys::process::sched_getaffinity_one_cpu,
            MMAP            => sys::mem::mmap,
            MUNMAP          => sys::mem::munmap,
            BRK             => sys::mem::brk,
            EXIT_GROUP      => sys::process::exit,
        });
    };

    let reader = procs.template(k, "reader", purebin::include_aligned!("../bin/reader"), move |p, fds| {
        common(p, fds, ns.files(fds));
    });

    let parent = procs.program(k, purebin::include_aligned!("../bin/parent"), &["parent"], move |p, fds| {
        common(p, fds, ns.files(fds));
        purebin::syscalls!(p, {
            RT_SIGPROCMASK  => sys::signal::rt_sigprocmask_ignore,
            PIPE2           => sys::pipe::Pipes::new(fds).pipe2(),
            FCNTL           => fds.fcntl(),
            CLONE           => procs.clone(),
            EXECVE          => procs.execve(),
            WAIT4           => procs.wait4(),
        });
    });
    procs.on_exec(parent.template(), move |e| match e.path() {
        "/usr/bin/reader" => e.run(reader),
        _ => e.refuse(Errno::ENOENT),
    });

    // The driver comes first, the rule after: the driver must still act
    // only once the kernel is settled (the rule has nothing to do).
    let script: &'static Script = alloc::boxed::Box::leak(alloc::boxed::Box::new(Script { src, parent, rule: Cell::new(None), edited: Cell::new(false) }));
    k.when_settled(move || script.settled());
    script.rule.set(Some(sys::rerun::when_changed(parent, ns.get())));
}

/// Edits the input once the parent has run, then reports the restarts.
struct Script {
    src: &'static Source,
    parent: &'static Program,
    rule: Cell<Option<&'static Action>>,
    edited: Cell<bool>,
}

impl Script {
    fn settled(&self) -> bool {
        if self.parent.ended().is_none() {
            return false;
        }
        if !self.edited.replace(true) {
            println!("-- /src/in.txt edited");
            self.src.file("/in.txt", b"two\n");
            return true;
        }
        println!("parent restarted {}x", self.rule.get().map_or(0, |r| r.restarts()));
        purebin::exit(0);
    }
}
