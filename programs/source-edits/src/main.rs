//! Kernel for a tree the harness edits (`purebin_posix::fs::Source`, a
//! variable holding trees, as a host directory is): two runs of a tool
//! copy `/a.txt` and `/b.txt`. An edit of a file a run read makes only that
//! run execute again; a file added where nothing was listed or looked up
//! makes none. See NOTES.md.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;

use purebin_machine::{Kernel, Process, println};
use purebin_posix::fd::Fds;
use purebin_posix::fs::{Files, Source, Tree, Var};
use purebin_posix::{fd, mem, process};
use purebin_run::{Run, Tool, graph};

purebin_machine::entry!(setup);

/// What `run`'s output says.
fn out(run: &'static Run) -> String {
    run.output()
        .tree()
        .read("/copy.txt")
        .map_or(String::from("-"), |b| {
            String::from(String::from_utf8_lossy(&b).trim_end())
        })
}

fn setup(k: &mut Kernel) {
    let src = Source::new();
    src.file("/a.txt", b"a1\n").file("/b.txt", b"b1\n");
    let copy = Tool::new(k, "/bin/copy", &["/"], c_syscalls).files(
        "/bin",
        Tree::empty().file("/copy", purebin_machine::include_aligned!("../bin/copy")),
    );
    let a = copy.run(&["/a.txt"], &[src.into()]);
    let b = copy.run(&["/b.txt"], &[src.into()]);
    let all = graph::first_failure(&[a, b]);
    k.exit_code(purebin_run::task(async move {
        for step in 0.. {
            let status = purebin_run::wait(all).await;
            println!(
                "   a: {} (executed {}x), b: {} (executed {}x)",
                out(a),
                a.executions(),
                out(b),
                b.executions()
            );
            let edit = match step {
                0 => {
                    src.file("/a.txt", b"a2\n");
                    "a.txt edited"
                }
                1 => {
                    src.file("/c.txt", b"c\n");
                    "c.txt added (nothing listed /)"
                }
                2 => {
                    src.file("/b.txt", b"b2\n");
                    "b.txt edited"
                }
                _ => return status,
            };
            println!("-- {edit}");
        }
        unreachable!()
    }));
}

/// What the program here (musl, stdio) calls.
fn c_syscalls(p: &'static Process, fds: &'static Fds, files: &'static Files) {
    process::startup(p);
    mem::heap(p);
    fd::io(p, fds);
    purebin_machine::syscalls!(p, {
        OPENAT => files.openat(),
    });
}
