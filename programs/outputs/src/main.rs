//! Kernel for a tool's output: one program (`user/change.rs`) changes its
//! input at `/`. It appends to a file, deletes one, makes an empty
//! directory, a file in `/tmp` and its result in `/out`. Its output is
//! what it wrote but `/tmp`. The input with the output overlaid
//! (`Tree::overlay`) still has the deleted file: outputs have no
//! deletions, and the kernel reports it. `output().at("/out")` is a part
//! of it. Then a file it never reads (`/keep/c.txt`) changes: the run
//! doesn't execute again, and the overlay shows the new file. See
//! NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::str;

use purebin_machine::{Failure, Kernel, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Item, Source, Tree, Var};
use purebin_posix::{fd, process};
use purebin_run::{ExitCode, Tool};

purebin_machine::entry!(setup);

/// Prints `tree`, one line per path.
fn show(name: &str, tree: &Tree) {
    println!("{name}:");
    for (path, item) in tree.walk() {
        let path = String::from_utf8_lossy(&path);
        match item {
            Item::Dir => println!("  {path}/"),
            Item::File { bytes: Some(bytes) } => {
                println!("  {path}: {:?}", str::from_utf8(&bytes).unwrap_or("?"))
            }
            Item::File { bytes: None } => println!("  {path}: not here"),
            Item::Link(t) => println!("  {path} -> {}", str::from_utf8(&t).unwrap_or("?")),
        }
    }
}

fn setup(k: &mut Kernel) -> impl IntoFuture<Output = Result<(), Failure>> {
    let first = Tree::empty()
        .file("/a.txt", b"a\n")
        .file("/b.txt", b"b\n")
        .file("/keep/c.txt", b"c\n")
        .dir("/tmp")
        .dir("/out");
    // The second version changes only what the program never reads.
    let edited = first.file("/keep/c.txt", b"c, edited\n");
    let input = Source::new();
    input.set(first);
    let edits = [("/keep/c.txt edited", edited)];
    let tool = Tool::new(k, "/bin/change", c_syscalls).mount_read_only(
        "/bin",
        Tree::empty().file(
            "/change",
            purebin_machine::include_aligned!("../bin/change"),
        ),
    );
    let run = tool.mount("/", input).run(&[]);
    async move {
        let mut edits = edits.into_iter();
        let mut step = 0;
        loop {
            let status = purebin_run::wait(run).await;
            let overlaid = Tree::overlay(&[input.tree(), run.output().tree()]);
            if step == 0 {
                show(
                    &alloc::format!("its output (status {})", purebin_run::shown(run.status())),
                    &run.output().tree(),
                );
                println!(
                    "/out alone: {:?}",
                    run.output()
                        .at("/out")
                        .tree()
                        .walk()
                        .iter()
                        .map(|(p, _)| String::from_utf8_lossy(p))
                        .collect::<Vec<_>>()
                );
                show("the input with it overlaid", &overlaid);
            } else {
                show("the input with it overlaid", &overlaid);
                println!("executions: {}", run.executions());
            }
            let Some((label, tree)) = edits.next() else {
                return status;
            };
            input.set(tree);
            println!("-- {label}");
            step += 1;
        }
    }
}

/// What the program here (musl) calls.
fn c_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT   => files.openat(),
        UNLINKAT => files.unlinkat(),
        MKDIRAT  => files.mkdirat(),
    });
}
