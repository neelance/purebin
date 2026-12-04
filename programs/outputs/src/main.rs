//! Kernel for a tool's output: one program (`user/change.c`) changes its
//! input at `/` (appends to a file, deletes one, makes an empty
//! directory, a file in `/tmp`, its result in `/out`), run by three
//! tools whose filters keep different parts of its view at the end
//! (`Tool::keep`): what it wrote but `/tmp` (the default), everything
//! (the input with its changes: the deleted file simply isn't there),
//! and only what it wrote under `/out`. Then a file it never reads
//! (`/keep/c.txt`) changes: only the run whose output has it executes
//! again. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin_graph::ExitCode;
use purebin_machine::{Kernel, println};
use purebin_posix::fs::{Item, OutputEntry, Tree, Var};
use purebin_posix::run::{Run, Tool};

purebin_machine::entry!(setup);

/// `run`'s output, one line per path.
fn show(name: &str, run: &'static Run) {
    println!("{name} (status {:?}):", run.status());
    for (path, item) in run.output().tree().walk() {
        match item {
            Item::Dir => println!("  {path}/"),
            Item::File { bytes, .. } => println!("  {path}: {:?}", core::str::from_utf8(&bytes).unwrap_or("?")),
            Item::Link(t) => println!("  {path} -> {}", core::str::from_utf8(&t).unwrap_or("?")),
        }
    }
}

fn setup(k: &mut Kernel) {
    let input = Tree::empty().file("/a.txt", b"a\n").file("/b.txt", b"b\n").file("/keep/c.txt", b"c\n").dir("/tmp").dir("/out");
    // The second version changes only what the program never reads: the
    // run keeping everything has it in its output, so it depends on it.
    let edited = input.file("/keep/c.txt", b"c, edited\n");
    let input = purebin_timeline::Timeline::new(&[("the input", input), ("/keep/c.txt edited", edited)]);
    let tool = |k: &mut Kernel| Tool::new(k, "/bin/change", &["/"], c_syscalls).files("/bin", purebin_posix::fs::Tree::empty().executable("/change", purebin_machine::include_aligned!("../bin/change")));
    let written = tool(k).run(&[], &[input.into()]);
    let all = tool(k);
    all.keep(|_: &[u8], _: OutputEntry| true);
    let all = all.run(&[], &[input.into()]);
    let out = tool(k);
    out.keep(purebin_posix::fs::written_under(&["/out"]));
    let out = out.run(&[], &[input.into()]);
    let ran = purebin_posix::graph::first_failure(&[written, all, out]);
    k.exit_code(purebin_posix::evaluate(purebin_timeline::steps(ran, input.len(), move |step, _| {
        if step == 0 {
            show("written, but /tmp (the default)", written);
            show("everything", all);
            show("written under /out", out);
            println!("/out alone: {:?}", out.output().at("/out").tree().walk().iter().map(|(p, _)| p.as_str()).collect::<alloc::vec::Vec<_>>());
        } else {
            show("everything", all);
            println!("executions: written {}, everything {}, under /out {}", written.executions(), all.executions(), out.executions());
        }
        if let Some(label) = input.next(step) {
            println!("-- {label}");
        }
    })));
}

/// What the C program here (musl) calls, of process `p`.
fn c_syscalls(p: &'static purebin_machine::Process, fds: &'static purebin_posix::fd::Fds, files: &'static purebin_posix::fs::Files) {
    purebin_posix::process::startup(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT   => files.openat(),
        UNLINKAT => files.unlinkat(),
        MKDIRAT  => files.mkdirat(),
    });
}
