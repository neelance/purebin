//! Kernel for a tool's output: one program (`user/change.c`) changes its
//! input at `/` (appends to a file, deletes one, makes an empty
//! directory, a file in `/tmp`, its result in `/out`). Its output is
//! what it wrote but `/tmp`; the input with the output overlaid
//! (`Tree::overlay`) has the deleted file still (outputs have no
//! deletions: the kernel reports it); `output().at("/out")` is a part of
//! it. Then a file it never reads (`/keep/c.txt`) changes: the run
//! doesn't execute again, the overlay shows the new file. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use purebin_graph::ExitCode;
use purebin_machine::{Kernel, println};
use purebin_posix::fs::{Item, Tree, Var};
use purebin_run::Tool;

purebin_machine::entry!(setup);

/// `tree`, one line per path.
fn show(name: &str, tree: &Tree) {
    println!("{name}:");
    for (path, item) in tree.walk() {
        match item {
            Item::Dir => println!("  {path}/"),
            Item::File { bytes, .. } => println!(
                "  {path}: {:?}",
                core::str::from_utf8(&bytes).unwrap_or("?")
            ),
            Item::Link(t) => println!("  {path} -> {}", core::str::from_utf8(&t).unwrap_or("?")),
        }
    }
}

fn setup(k: &mut Kernel) {
    let input = Tree::empty()
        .file("/a.txt", b"a\n")
        .file("/b.txt", b"b\n")
        .file("/keep/c.txt", b"c\n")
        .dir("/tmp")
        .dir("/out");
    // The second version changes only what the program never reads.
    let edited = input.file("/keep/c.txt", b"c, edited\n");
    let input =
        purebin_timeline::Timeline::new(&[("the input", input), ("/keep/c.txt edited", edited)]);
    let tool = Tool::new(k, "/bin/change", &["/"], c_syscalls).files(
        "/bin",
        Tree::empty().file(
            "/change",
            purebin_machine::include_aligned!("../bin/change"),
        ),
    );
    let run = tool.run(&[], &[input.into()]);
    k.exit_code(purebin_run::evaluate(purebin_timeline::steps(
        run,
        input.len(),
        move |step, _| {
            let overlaid = input.tree().overlay(&run.output().tree());
            if step == 0 {
                show(
                    &alloc::format!("its output (status {:?})", run.status()),
                    &run.output().tree(),
                );
                println!(
                    "/out alone: {:?}",
                    run.output()
                        .at("/out")
                        .tree()
                        .walk()
                        .iter()
                        .map(|(p, _)| p.as_str())
                        .collect::<alloc::vec::Vec<_>>()
                );
                show("the input with it overlaid", &overlaid);
            } else {
                show("the input with it overlaid", &overlaid);
                println!("executions: {}", run.executions());
            }
            if let Some(label) = input.next(step) {
                println!("-- {label}");
            }
        },
    )));
}

/// What the C program here (musl) calls, of process `p`.
fn c_syscalls(
    p: &'static purebin_machine::Process,
    fds: &'static purebin_posix::fd::Fds,
    files: &'static purebin_posix::fs::Files,
) {
    purebin_posix::process::startup(p);
    purebin_posix::fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT   => files.openat(),
        UNLINKAT => files.unlinkat(),
        MKDIRAT  => files.mkdirat(),
    });
}
