//! Kernel for an input's last good value. `check` copies `/in.txt` of a
//! source set to three versions, failing when it says "fail", and two runs copy check's output
//! on. `strict` takes the output, ready only after a success, so when
//! check fails, strict is behind the failure. `lenient` takes `last_ready` of it, the last
//! value it had while ready: a failure changes nothing for it, so it isn't
//! executed again and keeps its output. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;

use purebin_graph::ExitCode;
use purebin_machine::{Failure, Kernel, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree, Var};
use purebin_posix::{fd, fs, mem, process};
use purebin_run::{Run, Tool};

purebin_machine::entry!(setup);

/// What `run`'s output says (`/in.txt`), and how often it executed.
fn show(name: &str, run: &'static Run) {
    let out = run
        .output()
        .tree()
        .read("/in.txt")
        .map(|b| String::from_utf8_lossy(&b[..]).trim_end().into())
        .unwrap_or(String::from("-"));
    println!(
        "   {name}: status {:?}, executed {}x, output {out}",
        run.status(),
        run.executions()
    );
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let v0 = Tree::empty().file("/in.txt", b"one\n");
    let input = Source::new();
    input.set(v0.clone());
    let edits = [
        ("make check fail", v0.file("/in.txt", b"fail\n")),
        ("a new input", v0.file("/in.txt", b"two\n")),
    ];
    let copy = Tool::new(k, "/bin/copy", c_syscalls).mount_read_only(
        "/bin",
        Tree::empty().file("/copy", purebin_machine::include_aligned!("../bin/copy")),
    );
    let args = &["/in.txt"];
    let check = copy.mount("/", input).run(args);
    let checked = check.output();
    let strict = copy.mount("/", checked).run(args);
    let lenient = copy.mount("/", fs::last_ready(checked)).run(args);
    // Known once all three have codes; when check fails, strict is behind
    // the failure (105) at once.
    let all = [check, strict, lenient];
    async move {
        let mut edits = edits.into_iter();
        loop {
            let status = purebin_run::first_failure(&all).await;
            show("check", check);
            show("strict", strict);
            show("lenient", lenient);
            let Some((label, tree)) = edits.next() else {
                return status;
            };
            input.set(tree);
            println!("-- {label}");
        }
    }
}

/// What the program here (musl, stdio) calls.
fn c_syscalls(p: &Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT => files.openat(),
    });
}
