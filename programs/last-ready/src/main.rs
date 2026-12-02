//! Kernel for an input's last good value. `check` copies `/in.txt` of a
//! timeline, failing when it says "fail"; two runs copy check's output
//! on: `strict` takes it (ready only after a success: when check fails,
//! strict waits), `lenient` takes `last_ready` of it (the last value it
//! had while ready: a failure changes nothing for it, so it isn't
//! executed again and keeps its output). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin::exit_code::ExitCode;
use purebin::{Kernel, println};
use purebin_posix as sys;
use purebin_timeline::Timeline;
use sys::fs::{Tree, Var};
use sys::run::{Run, Tool};

purebin::entry!(setup);

/// What `run`'s output says (`/in.txt`), and how often it executed.
fn show(name: &str, run: &'static Run) {
    let out = run.output().tree().read("/out/in.txt").map(|b| alloc::string::String::from_utf8_lossy(&b[..]).trim_end().into()).unwrap_or(alloc::string::String::from("-"));
    println!("   {name}: status {:?}, executed {}x, output {out}", run.status(), run.executions());
}

fn setup(k: &mut Kernel) {
    let v0 = Tree::empty().file("/in.txt", b"one\n");
    let input = Timeline::new(&[("the input", v0.clone()), ("make check fail", v0.file("/in.txt", b"fail\n")), ("a new input", v0.file("/in.txt", b"two\n"))]);
    // "copy" (`user/copy.c`): its input at `/`.
    let copy = Tool::new(k, "copy", purebin::include_aligned!("../bin/copy"), &["/"], c_syscalls);
    let argv = &["copy", "/in.txt"];
    let check = copy.run(argv, &[input.into()]);
    let checked = check.output().at("/out");
    let strict = copy.run(argv, &[checked.into()]);
    let lenient = copy.run(argv, &[sys::fs::last_ready(checked).into()]);
    // Known once all three succeeded, or as soon as one failed (strict
    // then waits: its status stays unknown).
    let all = purebin::exit_code::first_failure(&[check, strict, lenient]);
    k.exit_code(purebin::evaluate(purebin_timeline::steps(all, input.len(), move |step, _| {
        show("check", check);
        show("strict", strict);
        show("lenient", lenient);
        if let Some(label) = input.next(step) {
            println!("-- {label}");
        }
    })));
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
