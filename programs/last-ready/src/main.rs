//! Kernel for an input's last good value. `check` copies `/in.txt` of a
//! timeline, failing when it says "fail"; two runs copy check's output
//! on: `strict` takes it (ready only after a success: when check fails,
//! strict waits), `lenient` takes `last_ready` of it (the last value it
//! had while ready: a failure changes nothing for it, so it isn't
//! executed again and keeps its output). See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin_graph::ExitCode;
use purebin_machine::{Kernel, println};
use purebin_posix::fs::{Tree, Var};
use purebin_run::{Run, Tool};
use purebin_timeline::Timeline;

purebin_machine::entry!(setup);

/// What `run`'s output says (`/in.txt`), and how often it executed.
fn show(name: &str, run: &'static Run) {
    let out = run
        .output()
        .tree()
        .read("/in.txt")
        .map(|b| {
            alloc::string::String::from_utf8_lossy(&b[..])
                .trim_end()
                .into()
        })
        .unwrap_or(alloc::string::String::from("-"));
    println!(
        "   {name}: status {:?}, executed {}x, output {out}",
        run.status(),
        run.executions()
    );
}

fn setup(k: &mut Kernel) {
    let v0 = Tree::empty().file("/in.txt", b"one\n");
    let input = Timeline::new(&[
        ("the input", v0.clone()),
        ("make check fail", v0.file("/in.txt", b"fail\n")),
        ("a new input", v0.file("/in.txt", b"two\n")),
    ]);
    // "copy" (`user/copy.c`): its input at `/`.
    let copy = Tool::new(k, "/bin/copy", &["/"], c_syscalls).files(
        "/bin",
        Tree::empty().file("/copy", purebin_machine::include_aligned!("../bin/copy")),
    );
    let args = &["/in.txt"];
    let check = copy.run(args, &[input.into()]);
    let checked = check.output();
    let strict = copy.run(args, &[checked.into()]);
    let lenient = copy.run(args, &[purebin_posix::fs::last_ready(checked).into()]);
    // Known once all three succeeded, or as soon as one failed (strict
    // then waits: its status stays unknown).
    let all = purebin_run::graph::first_failure(&[check, strict, lenient]);
    k.exit_code(purebin_run::evaluate(purebin_timeline::steps(
        all,
        input.len(),
        move |step, _| {
            show("check", check);
            show("strict", strict);
            show("lenient", lenient);
            if let Some(label) = input.next(step) {
                println!("-- {label}");
            }
        },
    )));
}

/// What the C program here (musl, stdio) calls, of process `p`.
fn c_syscalls(
    p: &purebin_machine::Process,
    fds: &'static purebin_posix::fd::Fds,
    files: &'static purebin_posix::fs::Files,
) {
    purebin_posix::process::startup(p);
    purebin_posix::mem::heap(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT => files.openat(),
    });
}
